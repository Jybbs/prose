//! Runs the pipeline over a tracked buffer, bridging prose's engine to the
//! editor protocol.

use lsp_types::{Diagnostic as LspDiagnostic, TextEdit, Uri};
use ruff_source_file::PositionEncoding;

use super::conversion::{full_document_range, name_of, refusal_to_lsp, source_type_of, to_lsp};
use crate::{
    config::Config,
    pipeline::{Pipeline, Trips},
    source::Source,
    unstable::UnstableRewrite,
};

/// One formatting pass over a buffer.
#[derive(Default)]
pub(super) struct Formatted {
    /// The whole-document edit, `None` where the run leaves the text
    /// unchanged or the buffer fails to read.
    pub(super) edits: Option<Vec<TextEdit>>,
    /// The rewritten buffer held for a settle check the caller runs
    /// after the edits response is sent, `None` where the run left the
    /// text unchanged and its last trip edited nothing.
    pub(super) settled: Option<Settled>,
}

/// A rewrite held beside the pipeline that produced it and what the
/// run's trips came to, read by a later settle check.
pub(super) struct Settled {
    pipeline: Pipeline,
    source: Source,
    trips: Trips,
}

impl Settled {
    /// Runs the settle check over the held rewrite as a `format` run
    /// does, re-applying the rules that fired where every trip edited.
    pub(super) fn detect(&self, config: &Config, original: &str) -> Option<UnstableRewrite> {
        UnstableRewrite::detect_narrowed(
            &self.pipeline,
            config,
            original,
            &self.source,
            &self.trips,
        )
    }
}

/// Lints and format-checks the buffer of the document at `uri` against
/// `config`, mapping each finding to a protocol diagnostic in the
/// buffer's own coordinates. A buffer that does not parse yields
/// nothing, clearing any stale findings, and one holding syntax its
/// target rejects yields that refusal alone as an error.
pub(super) fn diagnostics(
    text: &str,
    uri: &Uri,
    encoding: PositionEncoding,
    config: &Config,
) -> Vec<LspDiagnostic> {
    let pipeline = Pipeline::with_defaults(config);
    let Some(source) = read(&pipeline, text, uri) else {
        return Vec::new();
    };
    if let Some(refusal) = pipeline.refusal(&source) {
        return vec![refusal_to_lsp(
            &source,
            &refusal,
            pipeline.target(),
            encoding,
        )];
    }
    pipeline
        .diagnose(&source)
        .iter()
        .map(|diagnostic| to_lsp(&source, diagnostic, encoding))
        .collect()
}

/// Formats the buffer of the document at `uri` against `config`,
/// returning one whole-document edit alongside the rewrite held for a
/// later settle check. A buffer that is already formatted, does not
/// parse, or holds syntax its target rejects yields neither.
pub(super) fn format_buffer(
    original: &str,
    uri: &Uri,
    encoding: PositionEncoding,
    config: &Config,
) -> Formatted {
    formatted(original, uri, encoding, Pipeline::with_defaults(config)).unwrap_or_default()
}

/// Reads `text` under the path of the document at `uri` and in the parse
/// mode that path implies, the name a rule reads matching the one a run
/// over the file on disk reads. `None` where `text` does not parse.
fn read(pipeline: &Pipeline, text: &str, uri: &Uri) -> Option<Source> {
    pipeline
        .read_named(text, &name_of(uri), source_type_of(uri))
        .ok()
}

/// Returns the edit and held rewrite for a buffer the pipeline
/// rewrote, or the rewrite alone where the run lands back on the
/// buffer with its last trip still editing, `None` where it does not
/// parse, holds syntax its target rejects, a rule's output is
/// rejected, or the run leaves the text unchanged and settled.
fn formatted(
    original: &str,
    uri: &Uri,
    encoding: PositionEncoding,
    pipeline: Pipeline,
) -> Option<Formatted> {
    let source =
        read(&pipeline, original, uri).filter(|source| pipeline.refusal(source).is_none())?;
    let range = full_document_range(&source, encoding);
    let (settled, _, trips) = pipeline.run(source).ok()?;
    let edits = settled.changed_from(original).map(|new_text| {
        vec![TextEdit {
            new_text: new_text.to_owned(),
            range,
        }]
    });
    (edits.is_some() || trips.capped).then(|| Formatted {
        edits,
        settled: Some(Settled {
            pipeline,
            source: settled,
            trips,
        }),
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use lsp_types::{DiagnosticSeverity, NumberOrString, Position};
    use rstest::rstest;
    use ruff_python_ast::PythonVersion;

    use super::*;
    use crate::{
        server::uri,
        testing::{BARE_IMPORT_LINT, never_settles, parse, stepping, toggling},
    };

    /// A package export and a binding of the module's own, the shape a
    /// package `__init__` holds its unread import in.
    const EXPORT: &str = "from .api import Widget\n\nvalue = 1\n";

    /// A plain module document.
    fn module() -> Uri {
        uri("file:///pkg/module.py")
    }

    /// The buffer `format_buffer` leaves for `text` at `document`.
    fn formatted_text(text: &str, document: &str) -> String {
        format_buffer(
            text,
            &uri(document),
            PositionEncoding::Utf16,
            &Config::default(),
        )
        .edits
        .and_then(|edits| edits.into_iter().next())
        .map_or_else(|| text.to_owned(), |edit| edit.new_text)
    }

    #[rstest]
    #[case::a_package_init("file:///pkg/__init__.py")]
    #[case::a_package_init_stub("file:///pkg/__init__.pyi")]
    #[case::a_virtual_package_init("memfs:///pkg/__init__.py")]
    #[case::a_virtual_package_init_stub("memfs:///pkg/__init__.pyi")]
    #[case::an_encoded_package_init("memfs:///my%20pkg/__init__%2Epy")]
    fn a_package_init_document_keeps_its_export_and_reports_it(#[case] document: &str) {
        let published = diagnostics(
            EXPORT,
            &uri(document),
            PositionEncoding::Utf16,
            &Config::default(),
        );

        let pruned: Vec<_> = published
            .iter()
            .filter(|diagnostic| {
                diagnostic.code == Some(NumberOrString::String("prune-inert-imports".to_owned()))
            })
            .collect();
        assert_matches!(
            pruned.as_slice(),
            [LspDiagnostic {
                severity: Some(DiagnosticSeverity::WARNING),
                ..
            }]
        );
        assert!(pruned[0].message.starts_with("`Widget` is imported"));
        assert_eq!(pruned[0].range.start, Position::new(0, 17));
        assert_eq!(pruned[0].range.end, Position::new(0, 23));
        assert_eq!(formatted_text(EXPORT, document), EXPORT);
    }

    #[rstest]
    #[case::a_file("file:///pkg/module.py")]
    #[case::a_virtual_document("memfs:///pkg/module.py")]
    #[case::an_unsaved_buffer("untitled:Untitled-1")]
    fn a_module_document_drops_its_unread_import(#[case] document: &str) {
        assert_eq!(formatted_text(EXPORT, document), "value = 1\n");
    }

    #[test]
    fn diagnostics_are_empty_for_clean_source() {
        assert!(
            diagnostics(
                "x = 1\n",
                &module(),
                PositionEncoding::Utf16,
                &Config::default()
            )
            .is_empty()
        );
    }

    #[test]
    fn diagnostics_are_empty_for_unparseable_source() {
        assert!(
            diagnostics(
                "def foo(",
                &module(),
                PositionEncoding::Utf16,
                &Config::default()
            )
            .is_empty()
        );
    }

    #[rstest]
    #[case::a_stub("file:///pkg/a.pyi", 1)]
    #[case::a_module("file:///pkg/a.py", 0)]
    fn diagnostics_read_a_buffer_in_its_document_mode(
        #[case] document: &str,
        #[case] refused: usize,
    ) {
        let config = Config {
            target_version: Some(PythonVersion::PY313),
            ..Config::default()
        };

        let published = diagnostics(
            "def f(x: (y := 1)) -> None: ...\n",
            &uri(document),
            PositionEncoding::Utf16,
            &config,
        );

        let errors = published
            .iter()
            .filter(|diagnostic| diagnostic.severity == Some(DiagnosticSeverity::ERROR))
            .count();
        assert_eq!(errors, refused);
    }

    #[test]
    fn diagnostics_report_a_refused_buffer_as_one_error() {
        let config = Config {
            target_version: Some(PythonVersion::PY314),
            ..Config::default()
        };

        let published = diagnostics(
            "lazy import os\n",
            &module(),
            PositionEncoding::Utf16,
            &config,
        );

        assert_matches!(
            published.as_slice(),
            [LspDiagnostic {
                code: Some(NumberOrString::String(code)),
                severity: Some(DiagnosticSeverity::ERROR),
                ..
            }] if code == "syntax-error"
        );
        assert_eq!(published[0].range.end, Position::new(0, 4));
        assert!(published[0].message.contains("`target-version = \"3.14\"`"));
    }

    #[test]
    fn diagnostics_surface_a_lint_finding_as_a_warning() {
        let published = diagnostics(
            BARE_IMPORT_LINT,
            &module(),
            PositionEncoding::Utf16,
            &Config::default(),
        );
        let only = published.first().expect("one diagnostic");

        assert_eq!(only.severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(only.source.as_deref(), Some("prose"));
        assert_matches!(&only.code, Some(NumberOrString::String(slug)) if slug == "bare-imports");
    }

    #[test]
    fn diagnostics_surface_format_drift_as_information() {
        let published = diagnostics(
            "alpha = 1\nb = 22\n",
            &module(),
            PositionEncoding::Utf16,
            &Config::default(),
        );
        assert!(
            published
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::INFORMATION)),
        );
    }

    #[test]
    fn format_buffer_holds_the_settle_report_for_a_settled_rewrite() {
        let formatted = format_buffer(
            "alpha = 1\nb = 22\n",
            &module(),
            PositionEncoding::Utf16,
            &Config::default(),
        );

        let settled = formatted.settled.expect("a rewrite is held");
        assert!(
            settled
                .detect(&Config::default(), "alpha = 1\nb = 22\n")
                .is_none()
        );
    }

    #[test]
    fn format_buffer_replaces_the_whole_document() {
        let edits = format_buffer(
            "alpha = 1\nb = 22\n",
            &module(),
            PositionEncoding::Utf16,
            &Config::default(),
        )
        .edits
        .expect("formatting changes the buffer");
        let edit = edits.first().expect("one edit");

        assert_eq!(
            edit.range.start,
            Position {
                character: 0,
                line: 0
            }
        );
        assert_eq!(
            edit.range.end,
            Position {
                character: 0,
                line: 2
            }
        );
        assert!(edit.new_text.contains("alpha = 1"));
    }

    #[rstest]
    #[case::a_run_settling_on_its_last_trip(stepping(8), false)]
    #[case::a_run_still_editing_past_its_last_trip(
        Pipeline::from_rules(vec![Box::new(never_settles("widener"))]),
        true
    )]
    fn a_held_rewrite_reports_only_a_run_whose_every_trip_edited(
        #[case] pipeline: Pipeline,
        #[case] reported: bool,
    ) {
        let (source, _, trips) = pipeline.run(parse("a = 1\n")).expect("the run succeeds");
        let settled = Settled {
            pipeline,
            source,
            trips,
        };

        let report = settled.detect(&Config::default(), "a = 1\n");

        assert_eq!(report.is_some(), reported);
    }

    #[test]
    fn a_run_landing_back_on_the_buffer_holds_it_for_the_settle_check() {
        let formatted = formatted("x = 1\n", &module(), PositionEncoding::Utf16, toggling())
            .expect("a run still editing is held");

        assert!(formatted.edits.is_none());
        let settled = formatted.settled.expect("the rewrite is held");
        assert!(settled.detect(&Config::default(), "x = 1\n").is_some());
    }

    #[test]
    fn format_buffer_yields_no_edits_for_a_refused_buffer() {
        let formatted = format_buffer(
            "alpha = 1\nb = 22\n\n\ndef f():\n    lazy import os\n",
            &module(),
            PositionEncoding::Utf16,
            &Config::default(),
        );

        assert!(formatted.edits.is_none());
    }

    #[test]
    fn format_buffer_yields_no_edits_for_formatted_source() {
        let formatted = format_buffer(
            "x = 1\n",
            &module(),
            PositionEncoding::Utf16,
            &Config::default(),
        );

        assert!(formatted.edits.is_none());
    }

    #[test]
    fn format_buffer_yields_no_edits_for_unparseable_source() {
        let formatted = format_buffer(
            "def foo(",
            &module(),
            PositionEncoding::Utf16,
            &Config::default(),
        );

        assert!(formatted.edits.is_none());
    }
}
