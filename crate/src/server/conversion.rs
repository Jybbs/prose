//! Maps Prose's byte-offset model onto the protocol's line/character
//! positions and diagnostic shape, and the protocol's document URIs
//! onto filesystem paths and the names their buffers read under.

pub(super) use crate::file_uri::to_path;

use std::path::PathBuf;

use lsp_types::{
    Diagnostic as LspDiagnostic, DiagnosticSeverity, NumberOrString, Position, Range, Uri,
};
use ruff_python_ast::PySourceType;
use ruff_source_file::PositionEncoding;
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::{
    diagnostics::{Diagnostic, Severity},
    source::{BUFFER_NAME, Refusal, Source, Target},
};

/// The `code` a refused buffer's diagnostic carries.
const SYNTAX_CODE: &str = "syntax-error";

/// The range spanning the whole document, from the start to the position
/// past its final character.
pub(super) fn full_document_range(source: &Source, encoding: PositionEncoding) -> Range {
    range_of(source, source.module_range(), encoding)
}

/// Renders a Prose diagnostic as a protocol diagnostic, tagging it with
/// the rule slug and the `prose` source.
pub(super) fn to_lsp(
    source: &Source,
    diagnostic: &Diagnostic,
    encoding: PositionEncoding,
) -> LspDiagnostic {
    LspDiagnostic {
        code: Some(NumberOrString::String(diagnostic.rule.as_str().to_owned())),
        message: diagnostic.message.clone(),
        range: range_of(source, diagnostic.range, encoding),
        severity: Some(severity_of(diagnostic.severity)),
        source: Some("prose".to_owned()),
        ..LspDiagnostic::default()
    }
}

/// Renders the syntax a buffer holds that `target` rejects as an
/// error-severity protocol diagnostic at the refused range.
pub(super) fn refusal_to_lsp(
    source: &Source,
    refusal: &Refusal,
    target: Target,
    encoding: PositionEncoding,
) -> LspDiagnostic {
    LspDiagnostic {
        code: Some(NumberOrString::String(SYNTAX_CODE.to_owned())),
        message: refusal.message(target),
        range: range_of(source, refusal.range(), encoding),
        severity: Some(DiagnosticSeverity::ERROR),
        source: Some("prose".to_owned()),
        ..LspDiagnostic::default()
    }
}

/// Returns the path the document at `uri` is classified by, its
/// filesystem path where `uri` names a file and otherwise the decoded
/// path of a URI naming a Python file under another scheme. The path may
/// name nothing on disk, so it only ever labels a buffer.
fn document_path(uri: &Uri) -> Option<PathBuf> {
    to_path(uri).or_else(|| {
        let decoded = uri
            .path()
            .as_estr()
            .decode()
            .into_string_lossy()
            .into_owned();
        Some(PathBuf::from(decoded)).filter(|path| PySourceType::try_from_path(path).is_some())
    })
}

/// Returns the name the document at `uri` reads under, its path where it
/// has one per [`document_path`] and the `<source>` buffer name where it
/// has none.
pub(super) fn name_of(uri: &Uri) -> String {
    document_path(uri).map_or_else(|| BUFFER_NAME.to_owned(), |path| path.display().to_string())
}

/// Returns the parse mode the document at `uri` reads in, a stub for a
/// `.pyi` path and a plain module for any other.
pub(super) fn source_type_of(uri: &Uri) -> PySourceType {
    document_path(uri)
        .and_then(PySourceType::try_from_path)
        .filter(|source_type| !source_type.is_ipynb())
        .unwrap_or_default()
}

/// Maps a byte offset to a protocol position in the negotiated encoding.
fn position_of(source: &Source, offset: TextSize, encoding: PositionEncoding) -> Position {
    let location = source.source_location(offset, encoding);
    let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    Position {
        character: clamp(location.character_offset.to_zero_indexed()),
        line: clamp(location.line.to_zero_indexed()),
    }
}

/// Maps a byte range to a protocol range in the negotiated encoding.
fn range_of(source: &Source, range: TextRange, encoding: PositionEncoding) -> Range {
    Range {
        end: position_of(source, range.end(), encoding),
        start: position_of(source, range.start(), encoding),
    }
}

/// Maps Prose's severity onto the protocol's: format findings to
/// `INFORMATION`, lint findings to `WARNING`.
fn severity_of(severity: Severity) -> DiagnosticSeverity {
    match severity {
        Severity::Format => DiagnosticSeverity::INFORMATION,
        Severity::Lint => DiagnosticSeverity::WARNING,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::{server::uri, testing::parse};

    #[test]
    fn full_document_range_covers_a_multiline_buffer() {
        let range = full_document_range(&parse("a = 1\nbb = 2\n"), PositionEncoding::Utf16);
        assert_eq!(
            range.start,
            Position {
                character: 0,
                line: 0
            }
        );
        assert_eq!(
            range.end,
            Position {
                character: 0,
                line: 2
            }
        );
    }

    #[test]
    fn full_document_range_ends_past_the_last_char_without_newline() {
        let range = full_document_range(&parse("x = 1"), PositionEncoding::Utf16);
        assert_eq!(
            range.end,
            Position {
                character: 5,
                line: 0
            }
        );
    }

    #[test]
    fn full_document_range_of_empty_buffer_is_zero_width() {
        let range = full_document_range(&parse(""), PositionEncoding::Utf16);
        assert_eq!(range.start, range.end);
        assert_eq!(
            range.end,
            Position {
                character: 0,
                line: 0
            }
        );
    }

    #[test]
    fn position_of_counts_utf16_code_units_past_an_astral_char() {
        // The astral `😀` is one UTF-32 scalar, two UTF-16 code units,
        // and four UTF-8 bytes, so the column past it diverges by
        // encoding while the byte offset stays the same.
        let src = parse("x = \"😀y\"\n");
        let y_offset = TextSize::from(9); // byte offset of `y`
        assert_eq!(
            position_of(&src, y_offset, PositionEncoding::Utf16).character,
            7,
        );
        assert_eq!(
            position_of(&src, y_offset, PositionEncoding::Utf8).character,
            9,
        );
    }

    #[test]
    fn position_of_maps_line_starts() {
        let src = parse("a\nbb\nccc\n");
        assert_eq!(
            position_of(&src, TextSize::from(2), PositionEncoding::Utf16),
            Position {
                character: 0,
                line: 1
            },
        );
    }

    #[rstest]
    #[case(Severity::Format, DiagnosticSeverity::INFORMATION)]
    #[case(Severity::Lint, DiagnosticSeverity::WARNING)]
    fn severity_maps_each_variant(
        #[case] severity: Severity,
        #[case] expected: DiagnosticSeverity,
    ) {
        assert_eq!(severity_of(severity), expected);
    }

    #[rstest]
    #[case::a_module("file:///pkg/a.py", PySourceType::Python)]
    #[case::a_stub("file:///pkg/a.pyi", PySourceType::Stub)]
    #[case::a_notebook_document("file:///pkg/a.ipynb", PySourceType::Python)]
    #[case::a_scheme_naming_no_file("untitled:Untitled-1", PySourceType::Python)]
    #[case::a_virtual_module("memfs:///pkg/a.py", PySourceType::Python)]
    #[case::a_virtual_stub("memfs:///pkg/a.pyi", PySourceType::Stub)]
    #[case::a_virtual_stub_with_an_encoded_dot("memfs:///pkg/a%2Epyi", PySourceType::Stub)]
    #[case::a_virtual_notebook_cell("vscode-notebook-cell:/pkg/a.ipynb#W0", PySourceType::Python)]
    fn source_type_of_reads_the_parse_mode_off_the_path(
        #[case] document: &str,
        #[case] expected: PySourceType,
    ) {
        assert_eq!(source_type_of(&uri(document)), expected);
    }

    #[cfg(unix)]
    #[rstest]
    #[case::a_file_document("file:///pkg/__init__.py", "/pkg/__init__.py")]
    #[case::a_scheme_naming_no_file("untitled:Untitled-1", "<source>")]
    fn name_of_reads_the_document_path(#[case] document: &str, #[case] expected: &str) {
        assert_eq!(name_of(&uri(document)), expected);
    }

    #[rstest]
    #[case::a_virtual_path("memfs:///pkg/__init__.py", "/pkg/__init__.py")]
    #[case::a_virtual_stub("memfs:///pkg/__init__.pyi", "/pkg/__init__.pyi")]
    #[case::an_authority("vscode-vfs://github/pkg/__init__.py", "/pkg/__init__.py")]
    #[case::a_query("git:/pkg/__init__.py?ref=main", "/pkg/__init__.py")]
    #[case::an_encoded_space("memfs:///my%20pkg/__init__.py", "/my pkg/__init__.py")]
    #[case::an_encoded_file_name("memfs:///pkg/%5F%5Finit__%2Epy", "/pkg/__init__.py")]
    #[case::an_encoded_separator("memfs:///pkg%2F__init__.py", "/pkg/__init__.py")]
    #[case::a_non_utf8_directory("memfs:///%FF/__init__.py", "/\u{fffd}/__init__.py")]
    #[case::an_archive_member(
        "jar:file:///lib.jar!/pkg/__init__.py",
        "file:///lib.jar!/pkg/__init__.py"
    )]
    #[case::an_unsaved_file("untitled:/pkg/__init__.py", "/pkg/__init__.py")]
    #[case::an_unsaved_buffer("untitled:Untitled-1", "<source>")]
    #[case::an_empty_path("memfs://host", "<source>")]
    fn name_of_reads_a_virtual_document_path(#[case] document: &str, #[case] expected: &str) {
        assert_eq!(name_of(&uri(document)), expected);
        assert!(to_path(&uri(document)).is_none());
    }

    #[test]
    fn to_path_decodes_percent_escapes() {
        assert_eq!(
            to_path(&uri("file:///tmp/a%20b.py")),
            Some(PathBuf::from("/tmp/a b.py")),
        );
    }

    #[test]
    fn to_path_rejects_a_non_file_scheme() {
        assert!(to_path(&uri("untitled:Untitled-1")).is_none());
    }

    #[test]
    fn to_path_rejects_a_non_utf8_percent_escape() {
        assert!(to_path(&uri("file:///%FF.py")).is_none());
    }

    #[cfg(unix)]
    #[rstest]
    #[case("/C:/project/100%.py")]
    #[case("/tmp/My Project/mod.py")]
    #[case("/tmp/café/mod.py")]
    #[case("/tmp/a#b?c[d]/mod.py")]
    fn to_path_round_trips_from_path(#[case] path: &str) {
        let document = crate::file_uri::from_path(path);
        assert_eq!(to_path(&uri(&document)), Some(PathBuf::from(path)));
    }

    #[cfg(unix)]
    #[test]
    fn only_local_authorities_name_posix_paths() {
        assert_eq!(
            to_path(&uri("file://LOCALHOST/C:/test")),
            Some(PathBuf::from("/C:/test"))
        );
        assert!(to_path(&uri("file://remote/share/test")).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn to_path_strips_a_windows_drive_slash() {
        assert_eq!(
            to_path(&uri("file:///C:/Users/x.py")),
            Some(PathBuf::from("C:/Users/x.py")),
        );
    }
}
