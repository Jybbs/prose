//! Reduces a `prose format --output-format json` stream on stdin to the
//! records `delta` reads, written to stdout.
//!
//! Each diagnostic or syntax-error line becomes a `{code, filename}` record
//! with the stage prefix cut from its filename, and the summary line passes
//! through as written where its `schema_version` is 1. Every other field of
//! a diagnostic is skipped unread, which keeps the reduction to one pass over
//! the stream on the reading side of the pipe.

use std::{
    borrow::Cow,
    error::Error,
    io::{self, BufRead, BufWriter, Write},
};

use clap::Parser;
use serde::{Deserialize, Serialize};

/// Reduces a `prose` JSON stream to the records `delta` reads.
#[derive(Parser)]
struct Args {
    /// The prefix cut from the start of each filename.
    prefix: String,
}

/// The fields of one stream line the reduction reads.
#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow)]
    code: Option<Cow<'a, str>>,
    #[serde(borrow)]
    filename: Option<Cow<'a, str>>,
    #[serde(borrow)]
    kind: Option<Cow<'a, str>>,
    schema_version: Option<u64>,
}

/// One record `delta` folds into a cycle's per-rule file sets.
#[derive(Serialize)]
struct Fix<'a> {
    code: Option<&'a str>,
    filename: Option<&'a str>,
}

fn main() -> Result<(), Box<dyn Error>> {
    let Args { prefix } = Args::parse();
    let mut out = BufWriter::new(io::stdout().lock());
    reduce(io::stdin().lock(), &mut out, &prefix)?;
    out.flush()?;
    Ok(())
}

fn reduce(input: impl BufRead, out: &mut impl Write, prefix: &str) -> Result<(), Box<dyn Error>> {
    for text in input.lines() {
        let text = text?;
        let line: Line = serde_json::from_str(&text)?;
        if line.kind.as_deref() == Some("summary") {
            if line.schema_version == Some(1) {
                writeln!(out, "{text}")?;
            }
            continue;
        }
        let filename = line
            .filename
            .as_deref()
            .map(|name| name.strip_prefix(prefix).unwrap_or(name));
        let code = line.code.as_deref();
        serde_json::to_writer(&mut *out, &Fix { code, filename })?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reduced(input: &str) -> String {
        let mut out = Vec::new();
        reduce(input.as_bytes(), &mut out, "/stage/").unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn diagnostic_keeps_code_and_filename_without_the_prefix() {
        let input = r#"{"code":"E1","filename":"/stage/a/b.py","fix":{"x":1},"kind":"diagnostic"}"#;
        assert_eq!(
            reduced(input),
            "{\"code\":\"E1\",\"filename\":\"a/b.py\"}\n"
        );
    }

    #[test]
    fn escaped_filename_is_cut_after_unescaping() {
        let input = r#"{"code":"E1","filename":"/stage/a\"b.py"}"#;
        assert_eq!(
            reduced(input),
            "{\"code\":\"E1\",\"filename\":\"a\\\"b.py\"}\n"
        );
    }

    #[test]
    fn filename_outside_the_prefix_stays_whole() {
        let input = r#"{"code":"E1","filename":"/other/b.py"}"#;
        assert_eq!(
            reduced(input),
            "{\"code\":\"E1\",\"filename\":\"/other/b.py\"}\n"
        );
    }

    #[test]
    fn malformed_line_fails() {
        assert!(reduce("not json\n".as_bytes(), &mut Vec::new(), "/stage/").is_err());
    }

    #[test]
    fn missing_fields_become_null() {
        assert_eq!(
            reduced(r#"{"kind":"diagnostic"}"#),
            "{\"code\":null,\"filename\":null}\n"
        );
    }

    #[test]
    fn stream_with_a_refused_file_reduces_to_the_record_delta_reads() {
        assert_eq!(
            reduced(include_str!(
                "../../../tests/scripts/fixtures/delta/stream.ndjson"
            )),
            include_str!("../../../tests/scripts/fixtures/delta/record.ndjson")
        );
    }

    #[test]
    fn summary_of_another_schema_is_dropped() {
        assert_eq!(reduced(r#"{"kind":"summary","schema_version":2}"#), "");
    }

    #[test]
    fn summary_of_schema_one_passes_through_as_written() {
        let input = r#"{"kind":"summary", "schema_version":1,"files_visited":3}"#;
        assert_eq!(reduced(input), format!("{input}\n"));
    }

    #[test]
    fn summary_without_a_schema_is_dropped() {
        assert_eq!(reduced(r#"{"kind":"summary"}"#), "");
    }

    #[test]
    fn syntax_error_keeps_a_null_code_and_the_filename_without_the_prefix() {
        let input = r#"{"kind":"syntax_error","end_location":{"row":1,"column":2},"filename":"/stage/a.py","location":{"row":1,"column":1},"message":"m"}"#;
        assert_eq!(reduced(input), "{\"code\":null,\"filename\":\"a.py\"}\n");
    }
}
