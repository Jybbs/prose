//! Source-text wrapper bundling parsed AST, token stream, and line index.

use std::{path::Path, str::FromStr, sync::OnceLock};

use ruff_diagnostics::{Edit, SourceMap};
use ruff_notebook::{CellOffsets, Notebook, NotebookError};
use ruff_python_ast::{ModModule, PySourceType, PythonVersion, token::Tokens};
use ruff_python_parser::{
    ParseError, ParseOptions, Parsed, UnsupportedSyntaxError, parse,
    semantic_errors::SemanticSyntaxError,
};
use ruff_python_stdlib::builtins::is_python_builtin;
use ruff_python_trivia::CommentRanges;
use ruff_source_file::{LineEnding, OneIndexed, SourceFile, SourceFileBuilder, find_newline};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};
use rustc_hash::FxHashSet;
use thiserror::Error;

use crate::{
    primitives::{
        binding::BindingAnalysis,
        edit::{apply_edits_mapped, forward_offsets},
        padding::Stranding,
        reserve::{Carry, Columns, Reservations},
    },
    rules::{
        align_colons::AlignColons,
        expand_docstrings::ExpandDocstrings,
        frame_docstrings::FrameDocstrings,
        prefer_fstring::PreferFstring,
        reflow_calls::{ReflowCalls, Seating},
        stack_method_chains::StackMethodChains,
        wrap_docstrings::{Rewrap, WrapDocstrings},
    },
    suppression::SuppressionMap,
};

mod brackets;
mod cells;
mod lines;
#[cfg(feature = "native")]
mod native;
mod reparse;
#[cfg(test)]
pub(crate) use reparse::slid_range;
mod tables;
use tables::StrandedCarry;
pub(crate) mod trace;
mod validity;
pub use validity::{Refusal, Target};

/// The name a source read from a buffer rather than a file carries in
/// its diagnostics.
pub(crate) const BUFFER_NAME: &str = "<source>";

/// The version whose builtins [`Source::is_builtin`] reads where no
/// `target-version` is set.
const UNTARGETED_BUILTINS: PythonVersion = PythonVersion::PY310;

/// The versions a source is checked against where no `target-version`
/// is set, the oldest and the newest the parser models. A semantic
/// syntax error fails such a source only where both report it, and every
/// version check the checker makes is a threshold, so both reporting it
/// means every version between them does.
const UNTARGETED_SYNTAX: [PythonVersion; 2] = [PythonVersion::lowest(), PythonVersion::latest()];

/// Owned wrapper around a parsed Python source file.
///
/// Holds the source text, the syntax tree, the token stream, a lazy
/// line index, the `CommentRanges` and `SuppressionMap` indexes derived
/// from that token stream, and the `BindingAnalysis`, alignment-column,
/// and stranded-padding walks each built on first read or carried
/// across a reparse from the source before it. A reparse drops the
/// f-string forecast, call seating, dict colon padding, chain breaks,
/// docstring framings, expansions and rewraps, spanning pairs, and the
/// fix groups of `shed-super-args` and `simplify-comprehensions`. `semantic`
/// holds the semantic-syntax errors the first check found beside the
/// target it ran at, and `unsupported` the constructs the version a read
/// parsed at does not support, `read_at` naming the target of that read.
/// `source_type` is the parse mode and `line_ending` the sequence the
/// text breaks its lines with, leaving `cell_offsets` and `cell_numbers`
/// to carry a notebook's cell boundaries and positions, empty for a
/// module.
#[derive(Debug)]
pub struct Source {
    ast: ModModule,
    binding_analysis: OnceLock<Box<BindingAnalysis>>,
    call_seating: OnceLock<Box<(ReflowCalls, Seating)>>,
    cell_numbers: Box<[OneIndexed]>,
    cell_offsets: CellOffsets,
    chain_breaks: OnceLock<Box<(StackMethodChains, Vec<Vec<Edit>>)>>,
    columns: OnceLock<Box<(Reservations, Columns)>>,
    columns_carry: OnceLock<Box<(Reservations, Carry)>>,
    comment_ranges: CommentRanges,
    dict_colon_padding: OnceLock<Box<(AlignColons, Vec<Edit>)>>,
    docstring_rewraps: OnceLock<Box<(WrapDocstrings, Vec<Rewrap>)>>,
    expandable_literals: OnceLock<Vec<TextRange>>,
    expanded_docstrings: OnceLock<Box<(ExpandDocstrings, Vec<Vec<Edit>>)>>,
    explodable_arguments: OnceLock<Vec<TextRange>>,
    file: SourceFile,
    first_newline_end: u32,
    framed_docstrings: OnceLock<Box<(FrameDocstrings, Vec<Vec<Edit>>)>>,
    fstring_rewrites: OnceLock<Box<(PreferFstring, Vec<Edit>)>>,
    interpolation_spans: OnceLock<Vec<TextRange>>,
    line_ending: LineEnding,
    lookup_dicts: OnceLock<FxHashSet<TextRange>>,
    paren_followers: OnceLock<FxHashSet<TextSize>>,
    read_at: Target,
    semantic: OnceLock<Box<(Target, Vec<SemanticSyntaxError>)>>,
    shed_super_args: OnceLock<Vec<Vec<Edit>>>,
    simplified_comprehensions: OnceLock<Vec<Vec<Edit>>>,
    source_type: PySourceType,
    spanning_pairs: OnceLock<Vec<TextRange>>,
    stranded_carry: OnceLock<Box<StrandedCarry>>,
    stranded_padding: OnceLock<Box<(Stranding, Vec<Edit>)>>,
    suppression: Box<SuppressionMap>,
    tokens: Tokens,
    unsupported: Box<[UnsupportedSyntaxError]>,
}

impl Source {
    /// Wraps an already-parsed module in its indexes, splitting the
    /// tree from the token stream this source then owns separately.
    fn from_parsed(
        text: String,
        name: impl Into<Box<str>>,
        source_type: PySourceType,
        cell_offsets: CellOffsets,
        parsed: Parsed<ModModule>,
    ) -> Self {
        let tokens = parsed.tokens().clone();
        let ast = parsed.into_syntax();
        let comment_ranges = CommentRanges::from(&tokens);
        let (line_ending, first_newline_end) = detect_line_ending(&text, &tokens);
        let file = SourceFileBuilder::new(name, text).finish();
        let first_code_offset = ast.body.first().map(Ranged::start);
        let suppression = Box::new(SuppressionMap::from_comments(
            &file.to_source_code(),
            &comment_ranges,
            &tokens,
            first_code_offset,
            &cell_offsets,
        ));
        Self::from_indexed(
            file,
            source_type,
            cell_offsets,
            ast,
            tokens,
            comment_ranges,
            line_ending,
            first_newline_end,
            suppression,
        )
    }

    /// Assembles a `Source` from already-computed syntax, comment,
    /// line-ending, and suppression indexes, shared by full parses and
    /// incremental splices.
    #[allow(clippy::too_many_arguments)]
    fn from_indexed(
        file: SourceFile,
        source_type: PySourceType,
        cell_offsets: CellOffsets,
        ast: ModModule,
        tokens: Tokens,
        comment_ranges: CommentRanges,
        line_ending: LineEnding,
        first_newline_end: u32,
        suppression: Box<SuppressionMap>,
    ) -> Self {
        Self {
            ast,
            binding_analysis: OnceLock::new(),
            call_seating: OnceLock::new(),
            cell_numbers: Box::default(),
            cell_offsets,
            chain_breaks: OnceLock::new(),
            columns: OnceLock::new(),
            columns_carry: OnceLock::new(),
            comment_ranges,
            dict_colon_padding: OnceLock::new(),
            docstring_rewraps: OnceLock::new(),
            expandable_literals: OnceLock::new(),
            expanded_docstrings: OnceLock::new(),
            explodable_arguments: OnceLock::new(),
            file,
            first_newline_end,
            framed_docstrings: OnceLock::new(),
            fstring_rewrites: OnceLock::new(),
            interpolation_spans: OnceLock::new(),
            line_ending,
            lookup_dicts: OnceLock::new(),
            paren_followers: OnceLock::new(),
            read_at: Target::Unset,
            semantic: OnceLock::new(),
            shed_super_args: OnceLock::new(),
            simplified_comprehensions: OnceLock::new(),
            source_type,
            spanning_pairs: OnceLock::new(),
            stranded_carry: OnceLock::new(),
            stranded_padding: OnceLock::new(),
            suppression,
            tokens,
            unsupported: Box::default(),
        }
    }

    /// Reads a file from disk and parses it. An `.ipynb` routes through
    /// the notebook reader, parsing its concatenated code cells.
    ///
    /// # Errors
    ///
    /// Returns `SourceError::Io` if the read fails, `SourceError::Notebook`
    /// if an `.ipynb` is not a valid notebook, and `SourceError::Parse`
    /// if the parsed source is not a valid module.
    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Self, SourceError> {
        Self::read_path(path, Target::Unset)
    }

    /// Parses `text` in `source_type`'s mode under `name` at `target`,
    /// holding each construct that target does not support for
    /// [`refusals`](Self::refusals) to report, which is how the CLI, the
    /// language server, and the sandbox read every file they receive.
    ///
    /// # Errors
    ///
    /// Returns `ParseError` where `text` does not parse.
    pub(crate) fn read(
        text: String,
        name: impl Into<Box<str>>,
        source_type: PySourceType,
        target: Target,
    ) -> Result<Self, ParseError> {
        Self::read_cells(text, name, source_type, CellOffsets::default(), target)
    }

    /// Builds the source [`read`](Self::read) describes, carrying
    /// `cell_offsets`.
    fn read_cells(
        text: String,
        name: impl Into<Box<str>>,
        source_type: PySourceType,
        cell_offsets: CellOffsets,
        target: Target,
    ) -> Result<Self, ParseError> {
        let version = match target {
            Target::Unset => PythonVersion::latest(),
            Target::Version(version) => version,
        };
        let options = ParseOptions::from(source_type).with_target_version(version);
        let parsed = parse_typed_module(&text, options)?;
        let unsupported = parsed.unsupported_syntax_errors().into();
        let mut source = Self::from_parsed(text, name, source_type, cell_offsets, parsed);
        source.read_at = target;
        source.unsupported = unsupported;
        Ok(source)
    }

    fn build(
        text: String,
        name: impl Into<Box<str>>,
        source_type: PySourceType,
        cell_offsets: CellOffsets,
    ) -> Result<Self, ParseError> {
        let parsed = parse_typed_module(&text, ParseOptions::from(source_type))?;
        Ok(Self::from_parsed(
            text,
            name,
            source_type,
            cell_offsets,
            parsed,
        ))
    }

    /// Builds a source carrying no notebook cell boundaries.
    pub(crate) fn build_module(
        text: String,
        name: impl Into<Box<str>>,
        source_type: PySourceType,
    ) -> Result<Self, ParseError> {
        Self::build(text, name, source_type, CellOffsets::default())
    }

    pub fn ast(&self) -> &ModModule {
        &self.ast
    }

    /// Returns this source's text when it differs from `original`, or
    /// `None` when they match.
    pub fn changed_from(&self, original: &str) -> Option<&str> {
        (self.text() != original).then_some(self.text())
    }

    /// Returns the comment-range index built during parsing.
    pub fn comment_ranges(&self) -> &CommentRanges {
        &self.comment_ranges
    }

    /// This source reparsed with the sorted, disjoint `ranges` deleted,
    /// beside the map from its offsets to the copy's, or `None` where
    /// the shortened text does not parse.
    pub(crate) fn deleting(&self, ranges: &[TextRange]) -> Option<(Self, SourceMap)> {
        self.editing(ranges.iter().copied().map(Edit::range_deletion).collect())
    }

    /// This source reparsed with the disjoint `edits` applied, beside the
    /// map from its offsets to the copy's, or `None` where the edits
    /// overlap or the edited text does not parse.
    pub(crate) fn editing(&self, edits: Vec<Edit>) -> Option<(Self, SourceMap)> {
        let (text, map) = apply_edits_mapped(self.text(), edits)?;
        let cell_offsets = forward_offsets(&self.cell_offsets, &map, text.text_len());
        let copy = self.reparse_carrying(text, cell_offsets).ok()?;
        Some((copy, map))
    }

    /// This source reparsed with the disjoint `edits` applied, or `None`
    /// where they overlap or the edited text does not parse.
    pub(crate) fn edited(&self, edits: Vec<Edit>) -> Option<Self> {
        self.editing(edits).map(|(copy, _)| copy)
    }

    /// This source's buffer beside its parse mode, the pair
    /// [`build_module`](Self::build_module) rebuilds an equal source
    /// from. `SourceFile` is `Arc`-backed, so the clone is a refcount
    /// bump.
    pub(crate) fn entry_buffer(&self) -> (SourceFile, PySourceType) {
        (self.file.clone(), self.source_type)
    }

    /// Returns `true` when at least one comment lies within `ranged`.
    pub fn intersects_comment<R: Ranged>(&self, ranged: R) -> bool {
        self.comment_ranges.intersects(ranged.range())
    }

    /// True where `name` is a builtin of `target`, or of 3.10 where no
    /// target is set, the IPython builtins counting inside a notebook.
    pub(crate) fn is_builtin(&self, name: &str, target: Option<PythonVersion>) -> bool {
        is_python_builtin(
            name,
            target.unwrap_or(UNTARGETED_BUILTINS).minor,
            self.is_notebook(),
        )
    }

    /// Returns the range spanning the entire source text.
    pub fn module_range(&self) -> TextRange {
        TextRange::up_to(self.text().text_len())
    }

    /// Parses Python source from an in-memory string, carrying `name`
    /// the way a file-backed source carries its path.
    ///
    /// # Errors
    ///
    /// Returns `ParseError` when `text` is not a valid Python module.
    pub fn parse_named(text: String, name: &str) -> Result<Self, ParseError> {
        Self::build_module(text, name, PySourceType::default())
    }

    /// Reads the file at `path` the way [`read`](Self::read) reads a
    /// buffer at `target`, routing an `.ipynb` through the notebook
    /// reader.
    ///
    /// # Errors
    ///
    /// Returns `SourceError::Io` if the read fails, `SourceError::Notebook`
    /// if an `.ipynb` is not a valid notebook, and `SourceError::Parse`
    /// if the text does not parse.
    pub(crate) fn read_path<P: AsRef<Path>>(path: P, target: Target) -> Result<Self, SourceError> {
        let path = path.as_ref();
        let text = fs_err::read_to_string(path)?;
        let source_type = PySourceType::try_from_path(path).unwrap_or_default();
        let name = path.display().to_string();
        if source_type.is_ipynb() {
            let notebook = Notebook::from_source_code(&text)?;
            return Self::read_notebook(&notebook, name, target).map_err(Into::into);
        }
        Self::read(text, name, source_type, target).map_err(Into::into)
    }

    /// Reparses `text` under the original name, carrying `cell_offsets`
    /// forward through [`Self::recut_cells`]. Diagnostic labels keep the
    /// original path or `<source>` placeholder.
    ///
    /// # Errors
    ///
    /// Returns `ParseError` if `text` is not a valid Python module.
    pub(crate) fn reparse_carrying(
        &self,
        text: String,
        cell_offsets: CellOffsets,
    ) -> Result<Self, ParseError> {
        let parsed = parse_typed_module(&text, ParseOptions::from(self.source_type))?;
        let cell_offsets = self.recut_cells(cell_offsets, &parsed.syntax().body, &text);
        let mut next = Self::from_parsed(
            text,
            self.file.name(),
            self.source_type,
            cell_offsets,
            parsed,
        );
        next.cell_numbers.clone_from(&self.cell_numbers);
        Ok(next)
    }

    /// Returns this source's text read again at `target`, the way
    /// [`read`](Self::read) reads a file, under its name and carrying its
    /// cell boundaries and numbering.
    ///
    /// # Errors
    ///
    /// Returns `ParseError` where the text does not parse.
    pub(crate) fn reread(&self, target: Target) -> Result<Self, ParseError> {
        let mut next = Self::read_cells(
            self.text().to_owned(),
            self.file.name(),
            self.source_type,
            self.cell_offsets.clone(),
            target,
        )?;
        next.cell_numbers.clone_from(&self.cell_numbers);
        Ok(next)
    }

    /// Returns the byte slice spanned by anything `Ranged`.
    ///
    /// Accepts a raw `TextRange` or any AST node. The returned `&str`
    /// is guaranteed to fall on `char` boundaries.
    pub fn slice<R: Ranged>(&self, ranged: R) -> &str {
        &self.text()[ranged.range()]
    }

    /// Borrows the underlying `SourceFile`.
    pub fn source_file(&self) -> &SourceFile {
        &self.file
    }

    /// Returns the suppression index built during parsing.
    pub(crate) fn suppression_map(&self) -> &SuppressionMap {
        &self.suppression
    }

    pub fn text(&self) -> &str {
        self.file.source_text()
    }

    /// Borrows the token stream produced during parsing.
    pub fn tokens(&self) -> &Tokens {
        &self.tokens
    }
}

/// Clones the text, tree, tokens, and comment indexes, leaving each
/// lazy cache to fill on the copy's own first read.
impl Clone for Source {
    fn clone(&self) -> Self {
        Self {
            ast: self.ast.clone(),
            binding_analysis: OnceLock::new(),
            call_seating: OnceLock::new(),
            cell_numbers: self.cell_numbers.clone(),
            cell_offsets: self.cell_offsets.clone(),
            chain_breaks: OnceLock::new(),
            columns: OnceLock::new(),
            columns_carry: OnceLock::new(),
            comment_ranges: self.comment_ranges.clone(),
            dict_colon_padding: OnceLock::new(),
            docstring_rewraps: OnceLock::new(),
            expandable_literals: OnceLock::new(),
            expanded_docstrings: OnceLock::new(),
            explodable_arguments: OnceLock::new(),
            file: self.file.clone(),
            first_newline_end: self.first_newline_end,
            framed_docstrings: OnceLock::new(),
            fstring_rewrites: OnceLock::new(),
            interpolation_spans: OnceLock::new(),
            line_ending: self.line_ending,
            lookup_dicts: OnceLock::new(),
            paren_followers: OnceLock::new(),
            read_at: self.read_at,
            semantic: OnceLock::new(),
            shed_super_args: OnceLock::new(),
            simplified_comprehensions: OnceLock::new(),
            source_type: self.source_type,
            spanning_pairs: OnceLock::new(),
            stranded_carry: OnceLock::new(),
            stranded_padding: OnceLock::new(),
            suppression: self.suppression.clone(),
            tokens: self.tokens.clone(),
            unsupported: self.unsupported.clone(),
        }
    }
}

/// Parses Python source from an in-memory string.
///
/// The resulting `Source` carries the synthetic name `<source>` for
/// diagnostics.
impl FromStr for Source {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse_named(text.to_owned(), BUFFER_NAME)
    }
}

/// Failure to load and parse a source file from disk.
#[derive(Debug, Error)]
pub enum SourceError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Notebook(#[from] NotebookError),
    #[error(transparent)]
    Parse(#[from] ParseError),
}

/// Returns the line ending of the first break a `Newline` or
/// `NonLogicalNewline` token in `tokens` covers alongside that token's
/// end offset (or `0` where no newline token carries a break), a break
/// inside a string literal counting only where no other break exists,
/// and `LineEnding::Lf` where `text` carries none.
fn detect_line_ending(text: &str, tokens: &Tokens) -> (LineEnding, u32) {
    if let Some((end, ending)) = tokens
        .iter()
        .filter(|token| token.kind().is_any_newline())
        .find_map(|token| {
            find_newline(&text[token.range()]).map(|(_, ending)| (token.end(), ending))
        })
    {
        return (ending, end.to_u32());
    }
    let ending = find_newline(text).map_or(LineEnding::Lf, |(_, ending)| ending);
    (ending, 0)
}

/// Parses `text` as a module under `options`.
fn parse_typed_module(text: &str, options: ParseOptions) -> Result<Parsed<ModModule>, ParseError> {
    let Some(parsed) = parse(text, options)?.try_into_module() else {
        unreachable!("module-mode parse never yields a bare expression");
    };
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use rstest::rstest;

    use super::*;
    use crate::testing::{assert_send_sync, parse, range};

    #[test]
    fn build_with_ipynb_parses_a_line_magic() {
        let s = Source::build(
            "%matplotlib inline\nx = 1\n".to_owned(),
            "<nb>",
            PySourceType::Ipynb,
            CellOffsets::default(),
        )
        .expect("ipython mode parses a magic");
        assert_eq!(s.ast().body.len(), 2);
    }

    #[test]
    fn build_with_python_rejects_a_line_magic() {
        let result = Source::build(
            "%matplotlib inline\n".to_owned(),
            "<mod>",
            PySourceType::Python,
            CellOffsets::default(),
        );
        assert!(result.is_err());
    }

    #[test]
    fn changed_from_returns_none_when_text_matches() {
        let s = parse("x = 1\n");
        assert!(s.changed_from("x = 1\n").is_none());
    }

    #[test]
    fn changed_from_returns_text_when_it_differs() {
        let s = parse("x = 1\n");
        assert_eq!(s.changed_from("y = 2\n"), Some("x = 1\n"));
    }

    #[test]
    fn clone_carries_the_text_tree_and_suppression() {
        let source = parse("# prose: off\nx = 1\n");

        let copy = source.clone();

        assert_eq!(copy.text(), source.text());
        assert_eq!(copy.ast().body.len(), source.ast().body.len());
        assert!(copy.suppression_map().file_is_suppressed());
    }

    #[test]
    fn comment_ranges_indexes_each_comment_in_the_source() {
        let s = parse("# top\nx = 1  # trail\n");
        let ranges = s.comment_ranges();
        assert!(ranges.intersects(range(0, 1)));
        assert!(ranges.intersects(range(13, 14)));
    }

    #[test]
    fn empty_input_parses_as_empty_module() {
        let s = parse("");
        assert_eq!(s.text(), "");
        assert!(s.ast().body.is_empty());
    }

    #[test]
    fn from_path_bad_syntax_returns_parse_error() {
        let tmp = tempfile::NamedTempFile::new().expect("temp file creates");
        std::fs::write(tmp.path(), b"def foo(").expect("temp file writes");

        let result = Source::from_path(tmp.path());
        assert_matches!(result, Err(SourceError::Parse(_)));
    }

    #[test]
    fn from_path_malformed_notebook_returns_notebook_error() {
        let tmp = tempfile::Builder::new()
            .suffix(".ipynb")
            .tempfile()
            .expect("temp file creates");
        std::fs::write(tmp.path(), b"{not valid json").expect("temp file writes");

        let result = Source::from_path(tmp.path());
        assert_matches!(result, Err(SourceError::Notebook(_)));
    }

    #[test]
    fn from_path_missing_file_returns_io_error() {
        let result = Source::from_path("/definitely/does/not/exist.py");
        assert_matches!(result, Err(SourceError::Io(_)));
    }

    #[test]
    fn from_path_reads_and_parses_an_existing_file() {
        let tmp = tempfile::NamedTempFile::new().expect("temp file creates");
        std::fs::write(tmp.path(), b"x = 1\n").expect("temp file writes");

        let s = Source::from_path(tmp.path()).expect("existing file parses");
        assert_eq!(s.text(), "x = 1\n");
        assert_eq!(s.ast().body.len(), 1);
    }

    #[test]
    fn parse_error_returns_ruff_parse_error() {
        let result: Result<Source, ParseError> = Source::from_str("def foo(");
        assert!(result.is_err());
    }

    #[test]
    fn parse_named_carries_the_name_a_file_backed_source_would() {
        let named =
            Source::parse_named("x = 1\n".to_owned(), "probe.py").expect("a named source parses");

        assert_eq!(named.source_file().name(), "probe.py");
        assert_eq!(parse("x = 1\n").source_file().name(), "<source>");
    }

    #[rstest]
    #[case::a_lazy_import_at_module_scope_untargeted("lazy import os\n", None)]
    #[case::a_unary_plus_pattern_at_its_version(
        "match 1:\n    case +1:\n        pass\n",
        Some(PythonVersion::PY315)
    )]
    #[case::a_unary_plus_pattern_untargeted("match 1:\n    case +1:\n        pass\n", None)]
    #[case::a_walrus_annotation_untargeted("x: (y := 1) = 2\n", None)]
    fn refusals_clear_syntax_some_version_accepts(
        #[case] text: &str,
        #[case] version: Option<PythonVersion>,
    ) {
        let target = Target::from(version);
        let source = Source::read(text.to_owned(), "<t>", PySourceType::Python, target)
            .expect("the text parses");
        assert_eq!(source.refusals(target), Vec::new());
    }

    #[rstest]
    #[case::a_lazy_import_below_its_version(
        "lazy import os\n",
        Some(PythonVersion::PY314),
        range(0, 4)
    )]
    #[case::a_lazy_import_in_a_function(
        "def f():\n    lazy import os\n",
        Some(PythonVersion::PY315),
        range(13, 27)
    )]
    #[case::a_lazy_import_in_a_function_untargeted(
        "def f():\n    lazy import os\n",
        None,
        range(13, 27)
    )]
    #[case::a_unary_plus_pattern_below_its_version(
        "match 1:\n    case +1:\n        pass\n",
        Some(PythonVersion::PY314),
        range(18, 20)
    )]
    #[case::a_walrus_annotation_at_3_14(
        "x: (y := 1) = 2\n",
        Some(PythonVersion::PY314),
        range(4, 10)
    )]
    fn refusals_name_the_range_the_target_rejects(
        #[case] text: &str,
        #[case] version: Option<PythonVersion>,
        #[case] location: TextRange,
    ) {
        let target = Target::from(version);
        let source = Source::read(text.to_owned(), "<t>", PySourceType::Python, target)
            .expect("the text parses");
        let refusals = source.refusals(target);
        assert_eq!(refusals.first().map(Ranged::range), Some(location));
    }

    /// Returns the one refusal `text` holds under `target`.
    fn sole_refusal(text: &str, target: Target) -> Refusal {
        let source = Source::read(text.to_owned(), "<t>", PySourceType::Python, target)
            .expect("the text parses");
        let [refusal] = <[Refusal; 1]>::try_from(source.refusals(target)).expect("one refusal");
        refusal
    }

    #[test]
    fn refusal_message_names_the_target_it_was_checked_against() {
        let refusal = sole_refusal("def f():\n    lazy import os\n", Target::Unset);
        assert!(
            refusal
                .message(Target::Unset)
                .ends_with(", which no Python version accepts, with no `target-version` set")
        );
        assert!(
            refusal
                .message(Target::Version(PythonVersion::PY315))
                .ends_with(" under `target-version = \"3.15\"`")
        );
    }

    #[test]
    fn refusals_at_another_target_read_the_source_again() {
        let source = Source::read(
            "def f():\n    lazy import os\n".to_owned(),
            "<t>",
            PySourceType::Python,
            Target::Unset,
        )
        .expect("the text parses");
        let untargeted = source.refusals(Target::Unset);
        assert_eq!(untargeted.len(), 1);
        assert_eq!(
            source.refusals(Target::Version(PythonVersion::PY314)).len(),
            2
        );
        assert_eq!(source.refusals(Target::Unset).len(), untargeted.len());
    }

    #[test]
    fn same_kind_tells_a_semantic_refusal_from_an_unsupported_one() {
        let semantic = sole_refusal(
            "def f():\n    lazy import os\n",
            Target::Version(PythonVersion::PY315),
        );
        let unsupported = sole_refusal(
            "match 1:\n    case +1:\n        pass\n",
            Target::Version(PythonVersion::PY314),
        );
        assert!(semantic.same_kind(&semantic));
        assert!(unsupported.same_kind(&unsupported));
        assert!(!semantic.same_kind(&unsupported));
        assert!(!unsupported.same_kind(&semantic));
    }

    #[test]
    fn reparse_preserves_ipython_mode() {
        let s = Source::build(
            "%matplotlib inline\nx = 1\n".to_owned(),
            "<nb>",
            PySourceType::Ipynb,
            CellOffsets::default(),
        )
        .expect("parses");
        // Reparse carries the Ipython parse mode forward, so a magic in
        // the replacement source still parses as a node rather than a
        // syntax error.
        let reparsed = s
            .reparse_carrying(
                "%matplotlib inline\ny = 2\n".to_owned(),
                CellOffsets::default(),
            )
            .expect("reparses");
        assert_eq!(reparsed.ast().body.len(), 2);
    }

    #[test]
    fn reparse_returns_parse_error_for_bad_replacement() {
        let s = parse("x = 1\n");
        let result = s.reparse_carrying("def foo(".to_owned(), CellOffsets::default());
        assert!(result.is_err());
    }

    #[test]
    fn single_character_input_parses() {
        let s = parse("x");
        assert_eq!(s.text(), "x");
        assert_eq!(s.ast().body.len(), 1);
    }

    #[test]
    fn slice_accepts_ast_nodes_via_ranged() {
        let s = parse("x = 1\n");
        let stmt = s.ast().body.first().expect("one statement");
        assert_eq!(s.slice(stmt), "x = 1");
    }

    #[test]
    fn slice_at_multibyte_boundary_returns_full_codepoint() {
        let src = "α = 1";
        let s = parse(src);
        let alpha = s.slice(range(0, 2));
        assert_eq!(alpha, "α");
    }

    #[test]
    fn source_is_send_and_sync() {
        assert_send_sync::<Source>();
    }

    #[test]
    fn tokens_returns_non_empty_stream_for_non_empty_source() {
        let s = parse("x = 1");
        assert!(s.tokens().iter().next().is_some());
    }
}
