//! Text emitter: rustc-style snippet rendering with carets and fix
//! suggestions, written directly for a diagnostic on one plain line and
//! through `annotate-snippets` for every other.

use std::{
    fmt::Display,
    io::{self, Write},
    iter,
    ops::Range,
};

use annotate_snippets::{
    AnnotationKind, Level, Patch, Renderer, Snippet,
    renderer::{
        DEFAULT_ADDITION_STYLE, DEFAULT_EMPHASIS_STYLE, DEFAULT_HELP_STYLE, DEFAULT_LINE_NUM_STYLE,
        DEFAULT_REMOVAL_STYLE, DEFAULT_TERM_WIDTH, DEFAULT_WARNING_STYLE, Style,
    },
};
use ruff_diagnostics::{Edit, Fix};
use ruff_notebook::NotebookIndex;
use ruff_source_file::{OneIndexed, SourceFile};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use super::{Emitter, EmitterSummary, Run};
use crate::diagnostics::Diagnostic;

/// Rows of context the renderer draws either side of a diagnostic.
const CONTEXT_LINES: usize = 2;

/// The widest left margin, the lesser of a line's indent and its span's
/// column, the renderer draws without cutting the line: its
/// `LONG_WHITESPACE` of 20 plus its `ELLIPSIS_PASSING` of 6.
const UNCUT_MARGIN: usize = 26;

/// The columns the renderer's gutter takes past the line number.
const GUTTER_PAD: usize = 3;

pub(crate) struct Text {
    color: bool,
    palette: Palette,
    renderer: Renderer,
}

impl Text {
    /// Builds the emitter, with a styled renderer where `color` is set.
    pub(crate) fn new(color: bool) -> Self {
        Self {
            color,
            palette: if color {
                Palette::STYLED
            } else {
                Palette::PLAIN
            },
            renderer: if color {
                Renderer::styled()
            } else {
                Renderer::plain()
            },
        }
    }

    /// True where the renderer styles its output with color codes.
    pub(in crate::cli) fn color(&self) -> bool {
        self.color
    }

    /// Renders one file's diagnostics into an owned buffer.
    pub(in crate::cli) fn render_run(&self, run: &Run<'_>) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        for diag in run.diagnostics {
            match SingleLine::new(run, diag) {
                Some(single) => single.write(&mut out, run.file.name(), diag, &self.palette)?,
                None => self.render_snippet(&mut out, run, diag)?,
            }
        }
        Ok(out)
    }

    /// Renders `diag` through `annotate-snippets`.
    fn render_snippet(&self, out: &mut Vec<u8>, run: &Run<'_>, diag: &Diagnostic) -> io::Result<()> {
        let path = run.file.name();
        let (base, header, text, line_start) = view(run.file, run.notebook_index, annotated(diag));
        if let Some(header) = header {
            writeln!(out, "{header}")?;
        }
        let shift = |range: TextRange| (range - base).to_std_range();
        let warning = Level::WARNING.primary_title(diag.message.as_str()).element(
            framed(text, line_start, path).annotation(
                AnnotationKind::Primary
                    .span(shift(diag.range))
                    .label(diag.rule.as_str()),
            ),
        );
        let mut groups = vec![warning];
        if let Some(fix) = &diag.fix {
            let snippet = framed(text, line_start, path).patches(fix.edits().iter().map(|edit| {
                Patch::new(shift(edit.range()), edit.content().unwrap_or_default())
            }));
            groups.push(Level::HELP.secondary_title("replace with").element(snippet));
        }
        writeln!(out, "{}", self.renderer.render(&groups))
    }
}

impl Emitter for Text {
    /// Renders each run and writes it in source order.
    fn emit(
        &self,
        writer: &mut dyn Write,
        runs: &[Run<'_>],
        _summary: &EmitterSummary,
    ) -> io::Result<()> {
        runs.iter()
            .try_for_each(|run| writer.write_all(&self.render_run(run)?))
    }
}

/// One edit of a fix spliced into its line: the columns it fills in the
/// new line, the columns it replaces in the old, and the marker row's
/// columns and symbol.
struct Mark {
    added: Range<usize>,
    removed: Range<usize>,
    symbol: u8,
    underline: Range<usize>,
}

/// The styles the renderer's sheet sets for each element the direct
/// path writes.
struct Palette {
    addition: Style,
    emphasis: Style,
    help: Style,
    line_num: Style,
    removal: Style,
    warning: Style,
}

impl Palette {
    const PLAIN: Self = Self {
        addition: Style::new(),
        emphasis: Style::new(),
        help: Style::new(),
        line_num: Style::new(),
        removal: Style::new(),
        warning: Style::new(),
    };
    const STYLED: Self = Self {
        addition: DEFAULT_ADDITION_STYLE,
        emphasis: DEFAULT_EMPHASIS_STYLE,
        help: DEFAULT_HELP_STYLE,
        line_num: DEFAULT_LINE_NUM_STYLE,
        removal: DEFAULT_REMOVAL_STYLE,
        warning: DEFAULT_WARNING_STYLE,
    };
}

/// One output row, written with a reset at each change of style and at
/// its end, as the renderer's styled buffer writes one.
struct Row<'o> {
    out: &'o mut Vec<u8>,
    style: Style,
}

impl<'o> Row<'o> {
    fn new(out: &'o mut Vec<u8>) -> Self {
        Self {
            out,
            style: Style::new(),
        }
    }

    /// Closes the row with a reset and a newline.
    fn end(&mut self) -> io::Result<()> {
        writeln!(self.out, "{:#}", self.style)
    }

    /// Writes `count` copies of `byte`, nothing where `count` is zero.
    fn fill(&mut self, style: Style, byte: u8, count: usize) -> io::Result<&mut Self> {
        if count > 0 {
            self.restyle(style)?;
            self.out.extend(iter::repeat_n(byte, count));
        }
        Ok(self)
    }

    /// Writes `text` with each range of `marks` under `style`, and the
    /// rest unstyled.
    fn marked(
        &mut self,
        text: &str,
        marks: impl Iterator<Item = Range<usize>>,
        style: Style,
    ) -> io::Result<&mut Self> {
        let mut at = 0;
        for mark in marks.filter(|mark| !mark.is_empty()) {
            self.text(Style::new(), &text[at..mark.start])?
                .text(style, &text[mark.clone()])?;
            at = mark.end;
        }
        self.text(Style::new(), &text[at..])
    }

    fn put(&mut self, style: Style, text: impl Display) -> io::Result<&mut Self> {
        self.restyle(style)?;
        write!(self.out, "{text}")?;
        Ok(self)
    }

    /// Resets the current style and opens `style` where the two differ.
    fn restyle(&mut self, style: Style) -> io::Result<()> {
        if style != self.style {
            write!(self.out, "{:#}{style}", self.style)?;
            self.style = style;
        }
        Ok(())
    }

    /// Writes `text`, nothing where it is empty.
    fn text(&mut self, style: Style, text: &str) -> io::Result<&mut Self> {
        if text.is_empty() {
            return Ok(self);
        }
        self.put(style, text)
    }
}

/// A module diagnostic whose span and every edit sit on one line of
/// printable ASCII the renderer draws uncut, written without it.
struct SingleLine<'a> {
    carets: usize,
    column: usize,
    fix: Option<Splice>,
    line: &'a str,
    number: String,
}

impl<'a> SingleLine<'a> {
    /// The direct form of `diag`, `None` where the renderer draws it in
    /// a shape the direct path does not write.
    fn new(run: &Run<'a>, diag: &Diagnostic) -> Option<Self> {
        if run.notebook_index.is_some() || !plain(&diag.message) {
            return None;
        }
        let code = run.file.to_source_code();
        let source = run.file.source_text();
        let span = annotated(diag);
        let index = code.line_index(span.start());
        let start = code.line_start(index);
        let end = code.line_end_exclusive(index);
        let line = &source[TextRange::new(start, end)];
        if span.end() > end || line.is_empty() || !plain(line) {
            return None;
        }
        let window = &source[TextRange::new(
            code.line_start(index.saturating_sub(CONTEXT_LINES)),
            code.line_end(index),
        )];
        let number = index.to_string();
        let column = (diag.range.start() - start).to_usize();
        let indent = if line.trim().is_empty() {
            0
        } else {
            line.len() - line.trim_start().len()
        };
        let shortened = diag.fix.is_none()
            && diag.range.end() == start
            && (index.get() - 1).to_string().len() != number.len();
        let uncut = indent.min(column) <= UNCUT_MARGIN
            && line.len() + GUTTER_PAD + number.len() <= DEFAULT_TERM_WIDTH;
        let fix = match &diag.fix {
            Some(fix) => Some(Splice::new(line, start, fix.edits())?),
            None => None,
        };
        (!shortened
            && uncut
            && window
                .match_indices('\r')
                .all(|(at, _)| window[at + 1..].starts_with('\n')))
        .then(|| Self {
            carets: diag.range.len().to_usize().max(1),
            column,
            fix,
            line,
            number,
        })
    }

    /// Writes the warning, its caret, and the fix in the renderer's rows.
    fn write(
        &self,
        out: &mut Vec<u8>,
        path: &str,
        diag: &Diagnostic,
        palette: &Palette,
    ) -> io::Result<()> {
        let none = Style::new();
        let gutter = self.number.len() + 1;
        Row::new(out)
            .put(palette.warning, "warning")?
            .put(palette.emphasis, ": ")?
            .text(palette.emphasis, &diag.message)?
            .end()?;
        Row::new(out)
            .fill(none, b' ', gutter - 1)?
            .put(palette.line_num, "--> ")?
            .put(
                none,
                format_args!("{path}:{}:{}", self.number, self.column + 1),
            )?
            .end()?;
        bar(out, gutter, palette)?;
        Row::new(out)
            .put(palette.line_num, &self.number)?
            .put(none, " ")?
            .put(palette.line_num, "|")?
            .put(none, " ")?
            .put(none, self.line)?
            .end()?;
        Row::new(out)
            .fill(none, b' ', gutter)?
            .put(palette.line_num, "|")?
            .fill(none, b' ', self.column + 1)?
            .fill(palette.warning, b'^', self.carets)?
            .put(none, " ")?
            .put(palette.warning, diag.rule.as_str())?
            .end()?;
        let Some(splice) = &self.fix else {
            return Ok(());
        };
        bar(out, gutter, palette)?;
        Row::new(out)
            .put(palette.help, "help")?
            .put(none, ": replace with")?
            .end()?;
        bar(out, gutter, palette)?;
        let added = || splice.marks.iter().map(|mark| mark.added.clone());
        if splice.diff {
            Row::new(out)
                .put(palette.line_num, &self.number)?
                .put(none, " ")?
                .put(palette.removal, "- ")?
                .marked(
                    self.line,
                    splice.marks.iter().map(|mark| mark.removed.clone()),
                    palette.removal,
                )?
                .end()?;
            Row::new(out)
                .put(palette.line_num, &self.number)?
                .put(none, " ")?
                .put(palette.addition, "+ ")?
                .marked(&splice.complete, added(), palette.addition)?
                .end()?;
            return bar(out, gutter, palette);
        }
        Row::new(out)
            .put(palette.line_num, &self.number)?
            .put(none, " ")?
            .put(palette.line_num, "| ")?
            .marked(&splice.complete, added(), palette.addition)?
            .end()?;
        let mut row = Row::new(out);
        row.fill(none, b' ', gutter)?.put(palette.line_num, "|")?;
        let mut at = 0;
        for mark in splice.marks.iter().filter(|mark| !mark.underline.is_empty()) {
            row.fill(none, b' ', mark.underline.start + 1 - at)?
                .fill(palette.addition, mark.symbol, mark.underline.len())?;
            at = mark.underline.end + 1;
        }
        row.end()
    }
}

/// A fix spliced into its line as the renderer splices its patches,
/// each edit first narrowed to the text it inserts.
struct Splice {
    complete: String,
    diff: bool,
    marks: Vec<Mark>,
}

impl Splice {
    /// The splice of `edits` into `line`, which opens at `start`. `None`
    /// where an edit carries text other than printable ASCII, two edits
    /// overlap once narrowed, or the renderer draws the new line in
    /// another shape: blank, unchanged, or one edit's text alone.
    fn new(line: &str, start: TextSize, edits: &[Edit]) -> Option<Self> {
        let mut edits: Vec<&Edit> = edits.iter().collect();
        edits.sort_by_key(|edit| edit.start());
        let mut complete = String::with_capacity(line.len());
        let mut diff = false;
        let mut marks = Vec::with_capacity(edits.len());
        let mut at = 0;
        for edit in edits {
            let content = edit.content().unwrap_or_default();
            if !plain(content) {
                return None;
            }
            let (span, text) = trimmed(line, (edit.range() - start).to_std_range(), content);
            if span.start < at {
                return None;
            }
            let replaced = line[span.clone()].trim();
            let blank = text.trim().is_empty();
            diff |= !replaced.is_empty()
                && (blank || sandwiched(replaced, text.trim()).is_none());
            complete.push_str(&line[at..span.start]);
            let added = complete.len()..complete.len() + text.len();
            let lead = if blank {
                0
            } else {
                text.len() - text.trim_start().len()
            };
            let width = if blank { text.len() } else { text.trim().len() };
            complete.push_str(text);
            marks.push(Mark {
                underline: added.start + lead..added.start + lead + width,
                added,
                removed: span.clone(),
                symbol: if replaced.is_empty() && !text.is_empty() {
                    b'+'
                } else {
                    b'~'
                },
            });
            at = span.end;
        }
        complete.push_str(&line[at..]);
        let sole = match marks.as_slice() {
            [mark] => complete[mark.added.clone()].trim() == complete.trim(),
            _ => false,
        };
        (!marks.is_empty() && !complete.trim().is_empty() && complete != line && (diff || !sole))
            .then_some(Self {
                complete,
                diff,
                marks,
            })
    }
}

/// The source span a diagnostic renders against, its own range widened
/// to cover every edit its fix would apply.
fn annotated(diag: &Diagnostic) -> TextRange {
    diag.fix
        .iter()
        .flat_map(Fix::edits)
        .fold(diag.range, |span, edit| span.cover(edit.range()))
}

/// Writes the gutter's bare separator row, its bar in column `gutter`.
fn bar(out: &mut Vec<u8>, gutter: usize, palette: &Palette) -> io::Result<()> {
    Row::new(out)
        .fill(Style::new(), b' ', gutter)?
        .put(palette.line_num, "|")?
        .end()
}

/// The notebook cells `range` runs across, paired with the byte range
/// they span, walked from the first cell's row to the row opening the
/// cell past the last. `None` for an offset outside every cell.
fn cell_slice(
    file: &SourceFile,
    index: &NotebookIndex,
    range: TextRange,
) -> Option<(OneIndexed, OneIndexed, TextRange)> {
    let code = file.to_source_code();
    let first = index.cell(code.line_index(range.start()))?;
    let last_byte = if range.is_empty() {
        range.start()
    } else {
        range.end() - TextSize::from(1)
    };
    let last = index.cell(code.line_index(last_byte))?;
    let mut start = None;
    let mut end = file.source_text().text_len();
    for cell_start in index.iter() {
        let byte = code.line_start(cell_start.start_row());
        if cell_start.cell_index() > last {
            end = byte;
            break;
        }
        if cell_start.cell_index() == first {
            start = Some(byte);
        }
    }
    start.map(|start| (first, last, TextRange::new(start, end)))
}

/// The snippet frame both the warning and the fix suggestion draw on,
/// `text` numbered from `line_start` under `path`.
fn framed<'a, T: Clone>(text: &'a str, line_start: usize, path: &'a str) -> Snippet<'a, T> {
    Snippet::source(text).line_start(line_start).path(path)
}

/// True where every byte of `text` is printable ASCII, a space included,
/// the text the renderer draws one column per byte with no substitution.
fn plain(text: &str) -> bool {
    text.bytes().all(|byte| byte == b' ' || byte.is_ascii_graphic())
}

/// The prefix length, the inserted text, and the suffix length where
/// `suggestion` is `original` with text inserted at one point, matched
/// as the renderer's `as_substr` matches: a whole prefix, then a whole
/// suffix, then the common prefix with the rest as a suffix.
fn sandwiched<'a>(original: &str, suggestion: &'a str) -> Option<(usize, &'a str, usize)> {
    suggestion
        .strip_prefix(original)
        .map(|inserted| (original.len(), inserted, 0))
        .or_else(|| {
            suggestion
                .strip_suffix(original)
                .map(|inserted| (0, inserted, original.len()))
        })
        .or_else(|| {
            let prefix = iter::zip(original.bytes(), suggestion.bytes())
                .take_while(|(old, new)| old == new)
                .count();
            suggestion[prefix..]
                .strip_suffix(&original[prefix..])
                .map(|inserted| (prefix, inserted, original.len() - prefix))
        })
}

/// The span and text of an edit replacing `span` of `line` with `text`,
/// narrowed to the inserted text where the replacement keeps the
/// replaced text whole around it, as the renderer trims a patch.
fn trimmed<'a>(line: &str, span: Range<usize>, text: &'a str) -> (Range<usize>, &'a str) {
    match sandwiched(&line[span.clone()], text) {
        Some((prefix, inserted, suffix)) if !text.is_empty() => {
            (span.start + prefix..span.end - suffix, inserted)
        }
        _ => (span, text),
    }
}

/// The snippet view for a diagnostic spanning `range`: the byte offset
/// its rendered text begins at, a cell header for a notebook, that text,
/// and the one-based line its first row carries. A module renders the
/// lines around `range` with no header and their own numbering, whereas
/// a notebook renders the cells the range reaches, from line one, under
/// a header naming them.
fn view<'a>(
    file: &'a SourceFile,
    index: Option<&NotebookIndex>,
    range: TextRange,
) -> (TextSize, Option<String>, &'a str, usize) {
    let source = file.source_text();
    match index.and_then(|index| cell_slice(file, index, range)) {
        Some((first, last, span)) => (span.start(), Some(header(first, last)), &source[span], 1),
        None => {
            let (span, first) = window(file, range);
            (span.start(), None, &source[span], first)
        }
    }
}

/// The header a notebook snippet draws above its cells, reading as
/// `cell 3` for one and `cells 3 to 5` for a range.
fn header(first: OneIndexed, last: OneIndexed) -> String {
    if first == last {
        format!("cell {first}")
    } else {
        format!("cells {first} to {last}")
    }
}

/// The line-bounded slice of `file` covering `range` with `CONTEXT_LINES`
/// rows either side, paired with the one-based number of its first row.
fn window(file: &SourceFile, range: TextRange) -> (TextRange, usize) {
    let code = file.to_source_code();
    let first = code.line_index(range.start()).saturating_sub(CONTEXT_LINES);
    let last = code
        .line_index(range.end())
        .saturating_add(CONTEXT_LINES)
        .min(OneIndexed::from_zero_indexed(
            code.line_count().saturating_sub(1),
        ));
    (
        TextRange::new(code.line_start(first), code.line_end(last)),
        first.get(),
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;
    use ruff_diagnostics::Fix;

    use super::*;
    use crate::{
        cli::emit::{emitted_runs, emitted_string},
        diagnostics::Diagnostic,
        rules::RuleId,
        source::Source,
        testing::{
            format_diagnostic, notebook, notebook_index, parse, range, rendered, replacement,
        },
    };

    /// A two-cell notebook whose comment column aligns across the cell
    /// boundary, the shape a rule reading the concatenated source
    /// produces.
    const COMMENTED_CELLS: [&str; 2] = ["x = 1  # a\n", "yy = 2  # bb\n"];

    /// Five short lines, the third, `ccc = 333`, spanning bytes 14 to 23.
    const LINES: &str = "a = 1\nbb = 22\nccc = 333\nd = 4\ne = 5\n";

    /// Ten lines, the tenth opening at byte 54.
    const TEN_LINES: &str =
        "a = 1\na = 1\na = 1\na = 1\na = 1\na = 1\na = 1\na = 1\na = 1\nb = 2\n";

    /// Asserts the direct path takes `diag` over `source` exactly where
    /// `taken` says, writing the renderer's bytes under both color
    /// settings wherever it does.
    fn assert_direct(source: &Source, diag: &Diagnostic, taken: bool) {
        for color in [false, true] {
            let text = Text::new(color);
            let run = Run::new(source.source_file(), std::slice::from_ref(diag), None);
            let single = SingleLine::new(&run, diag);
            assert_eq!(single.is_some(), taken, "{diag:?} color {color}");
            if let Some(single) = single {
                assert_eq!(
                    rendered(|out| single
                        .write(out, run.file.name(), diag, &text.palette)
                        .expect("writes")),
                    rendered(|out| text.render_snippet(out, &run, diag).expect("renders")),
                    "{diag:?} color {color}",
                );
            }
        }
    }

    /// An edit writing `content` over `start..end`, a deletion where
    /// `content` is empty.
    fn edit(content: &str, start: u32, end: u32) -> Edit {
        if content.is_empty() {
            Edit::range_deletion(range(start, end))
        } else {
            replacement(content, start, end)
        }
    }

    /// A diagnostic carrying `edits` as its fix, its range covering them.
    fn fixed(edits: &[Edit]) -> Diagnostic {
        Diagnostic::format(
            RuleId::from("rewrite-x"),
            edits.to_vec(),
            "rewrite x to y".to_owned(),
        )
    }

    /// A diagnostic over `span` with no fix.
    fn unfixed(span: TextRange) -> Diagnostic {
        Diagnostic {
            fix: None,
            ..format_diagnostic(span)
        }
    }

    /// Emits `sources` as one run apiece, each carrying a diagnostic
    /// over its first three bytes, and returns the rendered stream.
    fn emit_runs(sources: &[Source], color: bool) -> String {
        let diag = format_diagnostic(range(0, 3));
        let runs: Vec<Run<'_>> = sources
            .iter()
            .map(|s| Run::new(s.source_file(), std::slice::from_ref(&diag), None))
            .collect();
        let buf = emitted_runs(&Text::new(color), &runs, &EmitterSummary::default());
        String::from_utf8(buf).expect("utf-8")
    }

    fn render_to_string(source: &Source, diag: &Diagnostic) -> String {
        emitted_string(
            &Text::new(false),
            source.source_file(),
            std::slice::from_ref(diag),
            &EmitterSummary::default(),
        )
    }

    #[test]
    fn appends_help_block_when_fix_is_available() {
        let source = parse("x = 1\n");
        let rendered = render_to_string(&source, &format_diagnostic(range(0, 1)));
        assert!(rendered.contains("warning: rewrite x to y"));
        assert!(rendered.contains("help: replace with"));
        assert!(rendered.contains('y'));
    }

    #[rstest]
    #[case::no_fix(LINES, unfixed(range(14, 17)), true)]
    #[case::empty_span_on_line_one(LINES, unfixed(range(0, 0)), true)]
    #[case::empty_span_opening_a_line(LINES, unfixed(range(14, 14)), true)]
    #[case::empty_span_at_line_end(LINES, unfixed(range(23, 23)), true)]
    #[case::replacement_as_diff(LINES, fixed(&[replacement("cc", 14, 17)]), true)]
    #[case::equal_replacement_as_diff(LINES, fixed(&[replacement("xyz", 14, 17)]), true)]
    #[case::deletion_as_diff(LINES, fixed(&[edit("", 14, 18)]), true)]
    #[case::insertion_marked(LINES, fixed(&[replacement("  ", 17, 17)]), true)]
    #[case::growth_narrowed_to_insertion(LINES, fixed(&[replacement("cccc", 14, 17)]), true)]
    #[case::blank_deletion_unmarked(LINES, fixed(&[edit("", 17, 18)]), true)]
    #[case::two_insertions(LINES, fixed(&[replacement(" ", 17, 17), replacement(" ", 19, 19)]), true)]
    #[case::crlf_line("a = 1\r\nbb = 22\r\nccc = 333\r\n", fixed(&[replacement(" ", 19, 19)]), true)]
    #[case::two_digit_line(TEN_LINES, fixed(&[replacement("c", 54, 55)]), true)]
    #[case::empty_span_under_a_shorter_line(TEN_LINES, unfixed(range(48, 48)), true)]
    #[case::empty_span_opening_line_ten(TEN_LINES, unfixed(range(54, 54)), false)]
    #[case::span_across_lines(LINES, unfixed(range(14, 26)), false)]
    #[case::edit_across_lines(LINES, fixed(&[replacement("x", 22, 25)]), false)]
    #[case::tab("x =\t1\n", unfixed(range(0, 1)), false)]
    #[case::non_ascii("\u{e9} = 1\n", unfixed(range(0, 2)), false)]
    #[case::non_ascii_edit(LINES, fixed(&[replacement("\u{e9}", 14, 15)]), false)]
    #[case::lone_carriage_return_above("a = 1\rbb = 2\n", unfixed(range(6, 8)), false)]
    #[case::unchanged_line(LINES, fixed(&[replacement("c", 14, 15)]), false)]
    #[case::emptied_line(LINES, fixed(&[edit("", 14, 23)]), false)]
    #[case::sole_insertion_is_the_line(" \n", fixed(&[replacement("x", 0, 0)]), false)]
    #[case::overlapping_edits(LINES, fixed(&[replacement("x", 14, 17), replacement("y", 15, 16)]), false)]
    fn direct_path_takes_one_plain_line_and_writes_the_renderers_bytes(
        #[case] source: &str,
        #[case] diag: Diagnostic,
        #[case] taken: bool,
    ) {
        assert_direct(&parse(source), &diag, taken);
    }

    #[rstest]
    #[case::indent_at_the_margin(26, 40, true)]
    #[case::indent_past_the_margin(27, 40, false)]
    #[case::line_at_the_width(4, 136, true)]
    #[case::line_past_the_width(4, 137, false)]
    fn direct_path_takes_only_a_line_the_renderer_leaves_uncut(
        #[case] indent: usize,
        #[case] length: usize,
        #[case] taken: bool,
    ) {
        let body = format!("{:indent$}y = {}", "", "1".repeat(length - indent - 4));
        let start = u32::try_from(6 + indent).expect("fits");

        assert_direct(
            &parse(&format!("if x:\n{body}\n")),
            &unfixed(range(start, start + 1)),
            taken,
        );
    }

    #[test]
    fn direct_path_leaves_a_notebook_cell_to_the_renderer() {
        let source = notebook(&COMMENTED_CELLS);
        let index = notebook_index(&COMMENTED_CELLS);
        let diag = unfixed(range(0, 1));

        let run = Run::new(source.source_file(), std::slice::from_ref(&diag), Some(&index));

        assert!(SingleLine::new(&run, &diag).is_none());
    }

    #[test]
    fn emit_writes_each_runs_block_in_source_order() {
        let sources = [parse("aaa = 1\n"), parse("bbb = 2\n"), parse("ccc = 3\n")];

        let rendered = emit_runs(&sources, false);

        let seats: Vec<usize> = ["aaa", "bbb", "ccc"]
            .iter()
            .map(|name| rendered.find(name).expect("every run renders"))
            .collect();
        assert!(seats.is_sorted());
    }

    #[test]
    fn help_block_renders_every_edit_in_a_group() {
        let source = parse("x = 1\ny = 2\n");
        let rendered = render_to_string(
            &source,
            &Diagnostic {
                fix: Some(Fix::safe_edits(
                    replacement("aaa", 0, 1),
                    [replacement("bbb", 6, 7)],
                )),
                ..format_diagnostic(range(0, 7))
            },
        );
        assert!(rendered.contains("help: replace with"));
        assert!(rendered.contains("aaa"));
        assert!(rendered.contains("bbb"));
    }

    #[rstest]
    #[case::inside_one_cell(range(13, 15), "cell 2")]
    #[case::across_two_cells(range(7, 20), "cells 1 to 2")]
    fn notebook_snippet_names_every_cell_its_range_reaches(
        #[case] span: TextRange,
        #[case] expected: &str,
    ) {
        let source = notebook(&COMMENTED_CELLS);
        let index = notebook_index(&COMMENTED_CELLS);
        let diag = format_diagnostic(span);

        let buf = emitted_runs(
            &Text::new(false),
            &[Run::new(
                source.source_file(),
                std::slice::from_ref(&diag),
                Some(&index),
            )],
            &EmitterSummary::default(),
        );

        let rendered = String::from_utf8(buf).expect("utf-8");
        assert!(rendered.contains(expected), "rendered {rendered:?}");
    }

    #[rstest]
    #[case::styled(true, true)]
    #[case::plain(false, false)]
    fn renderer_paints_the_snippet_only_under_color(#[case] color: bool, #[case] painted: bool) {
        let rendered = emit_runs(std::slice::from_ref(&parse("aaa = 1\n")), color);

        assert_eq!(rendered.contains('\u{1b}'), painted);
    }

    #[test]
    fn renders_path_line_column_message_and_caret() {
        let source = parse("x = 1\n");
        let rendered = render_to_string(
            &source,
            &Diagnostic {
                fix: None,
                ..format_diagnostic(range(0, 1))
            },
        );
        assert!(rendered.contains("warning: rewrite x to y"));
        assert!(rendered.contains("--> <source>:1:1"));
        assert!(rendered.contains("rewrite-x"));
        assert!(rendered.contains("x = 1"));
    }

    proptest! {
        /// Wherever the direct path takes a span or fix on `LINES`'s third
        /// line, it writes the renderer's bytes under both color settings.
        #[test]
        fn direct_path_writes_the_renderers_bytes_for_any_span_and_edit_on_a_line(
            start in 14u32..=23,
            width in 0u32..=9,
            text in prop::option::of("[ cx=34]{0,4}"),
            second in prop::option::of(0u32..=9),
        ) {
            let end = (start + width).min(23);
            let diag = match text {
                None => unfixed(range(start, end)),
                Some(text) => {
                    let mut edits = vec![edit(&text, start, end)];
                    edits.extend(second.map(|offset| {
                        let at = (end + offset).min(23);
                        replacement("x", at, at)
                    }));
                    fixed(&edits)
                }
            };
            let source = parse(LINES);
            let run = Run::new(source.source_file(), std::slice::from_ref(&diag), None);

            assert_direct(&source, &diag, SingleLine::new(&run, &diag).is_some());
        }
    }
}
