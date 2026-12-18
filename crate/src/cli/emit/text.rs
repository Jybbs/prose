//! Text emitter: rustc-style snippet rendering with carets and fix
//! suggestions, written directly for a diagnostic on one plain line and
//! through `annotate-snippets` for every other.

use std::{
    fmt::Display,
    io::{self, Write},
    iter, mem,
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
use ruff_source_file::{OneIndexed, SourceCode, SourceFile};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use super::{Emitter, EmitterSummary, Run};
use crate::diagnostics::Diagnostic;

/// Rows of context the renderer draws either side of a diagnostic.
const CONTEXT_LINES: usize = 2;

/// The row the renderer draws for lines it folds out of a snippet.
const ELLIPSIS: &str = "...";

/// The columns the renderer's gutter takes past the line number.
const GUTTER_PAD: usize = 3;

/// The lines the renderer draws past a span's opening line before it
/// folds the rest, which is its minimum vertical length for a span across
/// lines.
const SPAN_HEAD: usize = 4;

/// The columns the renderer's gutter takes past the line number beside
/// the bar joining a span across lines.
const SPAN_PAD: usize = 5;

/// The widest left margin, the lesser of a line's indent and its span's
/// column, the renderer draws without cutting the line, which is its
/// `LONG_WHITESPACE` of 20 plus its `ELLIPSIS_PASSING` of 6.
const UNCUT_MARGIN: usize = 26;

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
            if !self.render_direct(&mut out, run, diag)? {
                self.render_snippet(&mut out, run, diag)?;
            }
        }
        Ok(out)
    }

    /// Writes `diag` without `annotate-snippets` where a direct form
    /// takes it, true where one did. A notebook cell and a message
    /// other than printable ASCII go to the renderer.
    fn render_direct(
        &self,
        out: &mut Vec<u8>,
        run: &Run<'_>,
        diag: &Diagnostic,
    ) -> io::Result<bool> {
        if run.notebook_index.is_some() || !plain(&diag.message) {
            return Ok(false);
        }
        let path = run.file.name();
        if let Some(single) = SingleLine::new(run, diag) {
            single.write(out, path, diag, &self.palette)?;
        } else if let Some(spliced) = Spliced::new(run, diag) {
            spliced.write(out, path, diag, &self.palette)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// Renders `diag` through `annotate-snippets`.
    fn render_snippet(
        &self,
        out: &mut Vec<u8>,
        run: &Run<'_>,
        diag: &Diagnostic,
    ) -> io::Result<()> {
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
            let snippet =
                framed(text, line_start, path).patches(fix.edits().iter().map(|edit| {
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

/// The rows a warning draws over its span: the one line it marks with
/// carets, or the lines a span crossing them joins with a bar.
enum Annotation<'a> {
    Line {
        carets: usize,
        text: &'a str,
    },
    Span {
        /// The span's end column on its last line, less one.
        end: usize,
        /// The first line's text.
        opening: &'a str,
        /// Each later line drawn, by number and text, `None` for a fold.
        rows: Vec<Option<(usize, &'a str)>>,
        /// True where the span opens on the first line's indent.
        short: bool,
    },
}

/// The rows a fix draws under its title: each line of the spliced text
/// with its highlights, or the one spliced line above its markers.
enum Help {
    Lines {
        complete: String,
        highlights: Vec<Vec<Range<usize>>>,
    },
    Underline {
        cells: Vec<u8>,
        complete: String,
        highlights: Vec<Range<usize>>,
    },
}

/// A module's lines, numbered from one.
struct Lines<'a>(SourceCode<'a, 'a>);

impl<'a> Lines<'a> {
    /// The text of line `number`, without its line break.
    fn line(&self, number: usize) -> &'a str {
        let index = OneIndexed::from_zero_indexed(number - 1);
        self.0.slice(TextRange::new(
            self.0.line_start(index),
            self.0.line_end_exclusive(index),
        ))
    }

    /// The line `at` falls on and its column there, clamped to the line's
    /// text.
    fn locate(&self, at: TextSize) -> (usize, usize) {
        let number = self.0.line_index(at).get();
        (
            number,
            (at - self.start(number))
                .to_usize()
                .min(self.line(number).len()),
        )
    }

    /// The text `parts` splice from line `first` through the last line
    /// they touch, as the renderer splices its patches, beside the columns
    /// each spliced line highlights. `None` where no line holds one.
    fn splice(&self, first: usize, parts: &[Part<'_>]) -> Option<(String, Vec<Vec<Range<usize>>>)> {
        let mut complete = String::new();
        let mut highlights = Vec::new();
        let mut current = Vec::new();
        let mut shift = 0_isize;
        let mut prev = (first, 0);
        for part in parts {
            let (lo, hi) = (
                self.locate(part.range.start()),
                self.locate(part.range.end()),
            );
            if prev.0 == lo.0 {
                trailing(&mut complete, self.line(prev.0), prev.1, Some(lo.1));
            } else {
                shift = 0;
                highlights.push(mem::take(&mut current));
                trailing(&mut complete, self.line(prev.0), prev.1, None);
                for number in prev.0 + 1..lo.0 {
                    complete.push_str(self.line(number));
                    complete.push('\n');
                    highlights.push(mem::take(&mut current));
                }
                complete.push_str(&self.line(lo.0)[..lo.1]);
            }
            let mut segments = part.text.split('\n');
            let head = segments.next().map_or(0, str::len);
            let from = lo.1.checked_add_signed(shift)?;
            current.push(from..from + head);
            complete.push_str(part.text);
            shift += (lo.1 + head).cast_signed() - hi.1.cast_signed();
            prev = hi;
            for segment in segments {
                shift = 0;
                highlights.push(mem::take(&mut current));
                current.push(0..segment.len());
            }
        }
        highlights.push(current);
        if !complete.ends_with('\n') {
            trailing(&mut complete, self.line(prev.0), prev.1, None);
        }
        complete.truncate(complete.trim_end_matches('\n').len());
        (!highlights.iter().all(Vec::is_empty)).then_some((complete, highlights))
    }

    /// The rows a span from `column` of line `s` to `end` on line `e`
    /// draws, folding the lines the renderer folds. `None` where the
    /// renderer cuts a row at `width` digits of line number.
    fn span(
        &self,
        (s, e): (usize, usize),
        column: usize,
        end: TextSize,
        width: usize,
    ) -> Option<Annotation<'a>> {
        let keep = |number: usize| {
            let text = self.line(number).trim();
            (!text.starts_with("//") || text.starts_with("///") || text.starts_with("//!"))
                && !["", "{", "}", "(", ")", "[", "]"].contains(&text)
        };
        let middle = (s + SPAN_HEAD).min(e);
        let until = (s..middle)
            .rev()
            .find(|&number| keep(number))
            .map_or(s, |number| number + 1);
        let mut marked: Vec<usize> = (s..until.max(s + 1)).collect();
        if middle + 1 < e && keep(e - 1) {
            marked.push(e - 1);
        }
        marked.push(e);
        let mut rows = Vec::with_capacity(marked.len());
        for (&above, &below) in marked.iter().zip(&marked[1..]) {
            match below - above {
                2 => rows.push(Some((above + 1, self.line(above + 1)))),
                3.. => rows.push(None),
                _ => {}
            }
            rows.push(Some((below, self.line(below))));
        }
        let end = (end - self.start(e)).to_usize().saturating_sub(1);
        let margin = marked
            .iter()
            .map(|&number| self.line(number))
            .filter(|text| !text.trim().is_empty())
            .map(indent)
            .min()
            .unwrap_or(usize::MAX);
        let opening = self.line(s);
        (margin.min(column).min(end) <= UNCUT_MARGIN
            && iter::once(opening)
                .chain(rows.iter().flatten().map(|&(_, text)| text))
                .all(|text| text.len() + SPAN_PAD + width <= DEFAULT_TERM_WIDTH))
        .then(|| Annotation::Span {
            end,
            opening,
            rows,
            short: opening.bytes().take(column).all(|byte| byte == b' '),
        })
    }

    /// The offset line `number` opens at.
    fn start(&self, number: usize) -> TextSize {
        self.0.line_start(OneIndexed::from_zero_indexed(number - 1))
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

    /// Writes `text`, numbered `number`, and the caret row marking
    /// `carets` columns from `column` under the rule's name.
    fn annotate(
        &self,
        out: &mut Vec<u8>,
        width: usize,
        (number, column): (usize, usize),
        text: &str,
        carets: usize,
        rule: &str,
    ) -> io::Result<()> {
        let none = Style::new();
        let mut row = self.numbered(out, number, width)?;
        row.put(self.line_num, "|")?;
        if !text.is_empty() {
            row.put(none, " ")?.put(none, text)?;
        }
        row.end()?;
        self.gutter(out, width)?
            .fill(none, b' ', column + 1)?
            .fill(self.warning, b'^', carets)?
            .put(none, " ")?
            .put(self.warning, rule)?
            .end()
    }

    /// A row opened on `width + 1` blank columns and the gutter's bar.
    fn gutter<'o>(&self, out: &'o mut Vec<u8>, width: usize) -> io::Result<Row<'o>> {
        let mut row = Row::new(out);
        row.fill(Style::new(), b' ', width + 1)?
            .put(self.line_num, "|")?;
        Ok(row)
    }

    /// Writes the warning's title, the row naming `path` at `number` and
    /// `column`, and the bare gutter row under them.
    fn heading(
        &self,
        out: &mut Vec<u8>,
        path: &str,
        diag: &Diagnostic,
        width: usize,
        (number, column): (usize, usize),
    ) -> io::Result<()> {
        let none = Style::new();
        Row::new(out)
            .put(self.warning, "warning")?
            .put(self.emphasis, ": ")?
            .text(self.emphasis, &diag.message)?
            .end()?;
        Row::new(out)
            .fill(none, b' ', width)?
            .put(self.line_num, "--> ")?
            .put(none, format_args!("{path}:{number}:{}", column + 1))?
            .end()?;
        self.gutter(out, width)?.end()
    }

    /// Writes the bare gutter row closing the warning, then the fix's
    /// title above another.
    fn help(&self, out: &mut Vec<u8>, width: usize) -> io::Result<()> {
        self.gutter(out, width)?.end()?;
        Row::new(out)
            .put(self.help, "help")?
            .put(Style::new(), ": replace with")?
            .end()?;
        self.gutter(out, width)?.end()
    }

    /// A row opened on `number`, right-aligned to `width`, and the space
    /// after it.
    fn numbered<'o>(
        &self,
        out: &'o mut Vec<u8>,
        number: usize,
        width: usize,
    ) -> io::Result<Row<'o>> {
        let mut row = Row::new(out);
        row.put(self.line_num, format_args!("{number:>width$}"))?
            .put(Style::new(), " ")?;
        Ok(row)
    }
}

/// One edit of a fix narrowed to the text it inserts, as the renderer
/// trims a patch, beside the range the edit replaces.
struct Part<'e> {
    original: TextRange,
    range: TextRange,
    text: &'e str,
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
    number: usize,
}

impl<'a> SingleLine<'a> {
    /// The direct form of `diag`, `None` where the renderer draws it in
    /// a shape the direct path does not write.
    fn new(run: &Run<'a>, diag: &Diagnostic) -> Option<Self> {
        let lines = Lines(run.file.to_source_code());
        let (code, source) = (&lines.0, run.file.source_text());
        let span = annotated(diag);
        let index = code.line_index(span.start());
        let start = code.line_start(index);
        let line = lines.line(index.get());
        if span.end() > start + line.text_len()
            || line.is_empty()
            || !printable(&source[TextRange::new(start, code.line_end(index))])
        {
            return None;
        }
        let number = index.get();
        let column = (diag.range.start() - start).to_usize();
        let shortened =
            diag.fix.is_none() && diag.range.end() == start && digits(number - 1) != digits(number);
        let uncut = indent(line).min(column) <= UNCUT_MARGIN
            && line.len() + GUTTER_PAD + digits(number) <= DEFAULT_TERM_WIDTH;
        if shortened
            || !uncut
            || lone_return(
                &source
                    [TextRange::new(code.line_start(index.saturating_sub(CONTEXT_LINES)), start)],
            )
        {
            return None;
        }
        let fix = match &diag.fix {
            Some(fix) => Some(Splice::new(line, start, fix.edits())?),
            None => None,
        };
        Some(Self {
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
        let width = digits(self.number);
        let place = (self.number, self.column);
        palette.heading(out, path, diag, width, place)?;
        palette.annotate(
            out,
            width,
            place,
            self.line,
            self.carets,
            diag.rule.as_str(),
        )?;
        let Some(splice) = &self.fix else {
            return Ok(());
        };
        palette.help(out, width)?;
        let added = || splice.marks.iter().map(|mark| mark.added.clone());
        if splice.diff {
            palette
                .numbered(out, self.number, width)?
                .put(palette.removal, "- ")?
                .marked(
                    self.line,
                    splice.marks.iter().map(|mark| mark.removed.clone()),
                    palette.removal,
                )?
                .end()?;
            palette
                .numbered(out, self.number, width)?
                .put(palette.addition, "+ ")?
                .marked(&splice.complete, added(), palette.addition)?
                .end()?;
            return palette.gutter(out, width)?.end();
        }
        palette
            .numbered(out, self.number, width)?
            .put(palette.line_num, "| ")?
            .marked(&splice.complete, added(), palette.addition)?
            .end()?;
        let mut row = palette.gutter(out, width)?;
        let mut at = 0;
        for mark in splice
            .marks
            .iter()
            .filter(|mark| !mark.underline.is_empty())
        {
            row.fill(none, b' ', mark.underline.start + 1 - at)?.fill(
                palette.addition,
                mark.symbol,
                mark.underline.len(),
            )?;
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
        let mut complete = String::with_capacity(line.len());
        let mut diff = false;
        let mut marks = Vec::with_capacity(edits.len());
        let mut at = 0;
        for edit in edits {
            let content = edit.content().unwrap_or_default();
            if !plain(content) {
                return None;
            }
            let (span, text) = trimmed(line, edit.range() - start, content);
            let span = span.to_std_range();
            if span.start < at {
                return None;
            }
            let replaced = &line[span.clone()];
            diff |= destructive(replaced, text);
            complete.push_str(&line[at..span.start]);
            let added = complete.len()..complete.len() + text.len();
            let lead = indent(text);
            let (width, symbol) = marker(replaced, text);
            complete.push_str(text);
            marks.push(Mark {
                underline: added.start + lead..added.start + lead + width,
                added,
                removed: span.clone(),
                symbol,
            });
            at = span.end;
        }
        complete.push_str(&line[at..]);
        let sole = matches!(
            marks.as_slice(),
            [mark] if complete[mark.added.clone()].trim() == complete.trim()
        );
        (!complete.trim().is_empty() && complete != line && (diff || !sole)).then_some(Self {
            complete,
            diff,
            marks,
        })
    }
}

/// A module diagnostic whose fix splices text across lines or whose span
/// crosses them, in printable ASCII the renderer draws uncut, written
/// without it.
struct Spliced<'a> {
    annotation: Annotation<'a>,
    column: usize,
    /// The number of the first line the fix's rows draw.
    first: usize,
    help: Help,
    number: usize,
    width: usize,
}

impl<'a> Spliced<'a> {
    /// The direct form of `diag`, `None` where the renderer draws it in
    /// a shape the direct path does not write, or where its single-line
    /// form decides.
    fn new(run: &Run<'a>, diag: &Diagnostic) -> Option<Self> {
        let edits = diag.fix.as_ref()?.edits();
        let lines = Lines(run.file.to_source_code());
        let (code, source) = (&lines.0, run.file.source_text());
        let span = annotated(diag);
        let (top, bottom) = (code.line_index(span.start()), code.line_index(span.end()));
        let (s, e) = (
            code.line_index(diag.range.start()).get(),
            code.line_index(diag.range.end()).get(),
        );
        let breaks = edits
            .iter()
            .any(|edit| edit.content().is_some_and(|content| content.contains('\n')));
        let (window, window_first) = window(run.file, span);
        if (top == bottom && !breaks && !lines.line(top.get()).is_empty())
            || !(s < e || diag.range.is_empty() || breaks)
            || (span.end() == source.text_len() && source.ends_with('\n'))
            || !printable(&source[TextRange::new(code.line_start(top), code.line_end(bottom))])
            || !edits
                .iter()
                .all(|edit| printable(edit.content().unwrap_or_default()))
            || lone_return(&source[TextRange::new(window.start(), code.line_start(top))])
        {
            return None;
        }
        let mut parts: Vec<Part<'_>> = Vec::with_capacity(edits.len());
        for edit in edits {
            let (range, text) = trimmed(source, edit.range(), edit.content().unwrap_or_default());
            if parts
                .last()
                .is_some_and(|last| range.start() < last.range.end())
            {
                return None;
            }
            parts.push(Part {
                original: edit.range(),
                range,
                text,
            });
        }
        let lead = parts.first()?;
        let first = lines.locate(lead.original.start()).0;
        let (complete, mut highlights) = lines.splice(first, &parts)?;
        let breaks = complete.matches('\n').count();
        let whole = parts.len() == 1 && lead.text.trim() == complete.trim();
        let diff = parts
            .iter()
            .any(|part| destructive(&source[part.range], part.text));
        let help = if breaks > 0 {
            if whole
                && lead.text.ends_with('\n')
                && complete
                    .lines()
                    .zip(&highlights)
                    .any(|(text, marks)| marks.len() == 1 && attribute(text))
            {
                return None;
            }
            Help::Lines {
                complete,
                highlights,
            }
        } else if diff || whole || complete.trim().is_empty() || complete == lines.line(first) {
            return None;
        } else {
            let mut cells = Vec::new();
            let mut offsets: Vec<(usize, isize)> = Vec::with_capacity(parts.len());
            for part in &parts {
                let (from, to) = (
                    lines.locate(part.range.start()).1,
                    lines.locate(part.range.end()).1,
                );
                let replaced = &source[part.range];
                let (width, symbol) = marker(replaced, part.text);
                let shift: isize = offsets
                    .iter()
                    .filter(|(at, _)| from >= *at)
                    .map(|(_, by)| by)
                    .sum();
                let begin = (from + indent(part.text)).checked_add_signed(shift)?;
                if part.text != replaced && width > 0 {
                    if cells.len() < begin + width {
                        cells.resize(begin + width, b' ');
                    }
                    cells[begin..begin + width].fill(symbol);
                }
                offsets.push((
                    to,
                    (part.text.len() + from).cast_signed() - to.cast_signed(),
                ));
            }
            Help::Underline {
                cells,
                complete,
                highlights: highlights.swap_remove(0),
            }
        };
        let caused = &source[TextRange::new(window.start(), diag.range.end())];
        let cause =
            window_first + caused.matches('\n').count() - usize::from(caused.ends_with('\n'));
        let width = digits(cause.max(first + breaks));
        if digits(e) > width {
            return None;
        }
        let column = (diag.range.start() - lines.start(s)).to_usize();
        let annotation = if s == e {
            let text = lines.line(s);
            if indent(text).min(column) > UNCUT_MARGIN
                || text.len() + GUTTER_PAD + width > DEFAULT_TERM_WIDTH
            {
                return None;
            }
            Annotation::Line {
                carets: diag.range.len().to_usize().max(1),
                text,
            }
        } else {
            lines.span((s, e), column, diag.range.end(), width)?
        };
        Some(Self {
            annotation,
            column,
            first,
            help,
            number: s,
            width,
        })
    }

    /// Writes line `pos` of the spliced text under the symbol the
    /// renderer draws for `marks`, each mark's text highlighted.
    fn added(
        &self,
        out: &mut Vec<u8>,
        (pos, text): (usize, &str),
        marks: &[Range<usize>],
        palette: &Palette,
    ) -> io::Result<()> {
        let mut row = palette.numbered(out, self.first + pos, self.width)?;
        match marks {
            [mark] if *mark == (0..text.len()) => row.put(palette.addition, "+ ")?,
            [] | [Range { start: 0, end: 0 }] => {
                row.put(palette.line_num, "|")?;
                if text.is_empty() {
                    &mut row
                } else {
                    row.put(Style::new(), " ")?
                }
            }
            _ => row.put(palette.addition, "~ ")?,
        };
        row.marked(text, union(marks, text.len()).into_iter(), palette.addition)?
            .end()
    }

    /// Writes the row of dots standing for the lines the fix's rows fold.
    fn elided(&self, out: &mut Vec<u8>, palette: &Palette) -> io::Result<()> {
        Row::new(out)
            .fill(
                Style::new(),
                b' ',
                self.width.saturating_sub(ELLIPSIS.len()),
            )?
            .put(palette.line_num, ELLIPSIS)?
            .end()
    }

    /// Writes the warning, its annotation, and the fix in the renderer's
    /// rows.
    fn write(
        &self,
        out: &mut Vec<u8>,
        path: &str,
        diag: &Diagnostic,
        palette: &Palette,
    ) -> io::Result<()> {
        let none = Style::new();
        let width = self.width;
        let place = (self.number, self.column);
        let rule = diag.rule.as_str();
        palette.heading(out, path, diag, width, place)?;
        match &self.annotation {
            Annotation::Line { carets, text } => {
                palette.annotate(out, width, place, text, *carets, rule)?;
            }
            Annotation::Span {
                end,
                opening,
                rows,
                short,
            } => {
                let mut row = palette.numbered(out, self.number, width)?;
                row.put(palette.line_num, "|")?;
                if *short {
                    row.put(none, " ")?.put(palette.warning, "/")?;
                    if !opening.is_empty() {
                        row.put(none, " ")?.put(none, opening)?;
                    }
                    row.end()?;
                } else {
                    row.put(none, "   ")?.put(none, opening)?.end()?;
                    palette
                        .gutter(out, width)?
                        .put(none, " ")?
                        .put(palette.warning, " ")?
                        .fill(palette.warning, b'_', self.column + 1)?
                        .put(palette.warning, "^")?
                        .end()?;
                }
                for drawn in rows {
                    let Some((number, text)) = drawn else {
                        Row::new(out)
                            .put(palette.line_num, ELLIPSIS)?
                            .fill(none, b' ', width)?
                            .put(palette.warning, "|")?
                            .end()?;
                        continue;
                    };
                    let mut row = palette.numbered(out, *number, width)?;
                    row.put(palette.line_num, "|")?
                        .put(none, " ")?
                        .put(palette.warning, "|")?;
                    if !text.is_empty() {
                        row.put(none, " ")?.put(none, text)?;
                    }
                    row.end()?;
                }
                palette
                    .gutter(out, width)?
                    .put(none, " ")?
                    .put(palette.warning, "|")?
                    .fill(palette.warning, b'_', end + 1)?
                    .put(palette.warning, "^")?
                    .put(none, " ")?
                    .put(palette.warning, rule)?
                    .end()?;
            }
        }
        palette.help(out, width)?;
        match &self.help {
            Help::Lines {
                complete,
                highlights,
            } => {
                let mut lines = complete.lines();
                let mut pending = Vec::new();
                for (pos, (text, marks)) in lines.by_ref().zip(highlights).enumerate() {
                    if marks.is_empty() {
                        pending.push((pos, text));
                        continue;
                    }
                    if let [first, _, _, .., last] = pending[..] {
                        self.added(out, first, &[], palette)?;
                        self.elided(out, palette)?;
                        self.added(out, last, &[], palette)?;
                    } else {
                        for &unmarked in &pending {
                            self.added(out, unmarked, &[], palette)?;
                        }
                    }
                    pending.clear();
                    self.added(out, (pos, text), marks, palette)?;
                }
                if lines.next().is_some() {
                    self.elided(out, palette)
                } else {
                    palette.gutter(out, width)?.end()
                }
            }
            Help::Underline {
                cells,
                complete,
                highlights,
            } => {
                palette
                    .numbered(out, self.first, width)?
                    .put(palette.line_num, "| ")?
                    .marked(
                        complete,
                        union(highlights, complete.len()).into_iter(),
                        palette.addition,
                    )?
                    .end()?;
                let mut row = palette.gutter(out, width)?;
                if !cells.is_empty() {
                    row.put(none, " ")?;
                }
                for &cell in cells {
                    let style = if cell == b' ' { none } else { palette.addition };
                    row.fill(style, cell, 1)?;
                }
                row.end()
            }
        }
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

/// True where `text` reads as an item attribute, `#[` through `]`, which
/// the renderer follows with a row of its own under an inserted line.
fn attribute(text: &str) -> bool {
    let text = text.trim();
    text.starts_with("#[") && text.ends_with(']')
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

/// True where an edit replacing `replaced` with `text` removes source
/// text, which the renderer draws as a diff. That holds where `replaced`
/// is not blank and `text` is blank or does not keep it whole around an
/// insertion.
fn destructive(replaced: &str, text: &str) -> bool {
    let (replaced, text) = (replaced.trim(), text.trim());
    !replaced.is_empty() && (text.is_empty() || sandwiched(replaced, text).is_none())
}

/// The count of decimal digits in `number`.
fn digits(number: usize) -> usize {
    iter::successors(Some(number), |&rest| (rest >= 10).then_some(rest / 10)).count()
}

/// The snippet frame both the warning and the fix suggestion draw on,
/// `text` numbered from `line_start` under `path`.
fn framed<'a, T: Clone>(text: &'a str, line_start: usize, path: &'a str) -> Snippet<'a, T> {
    Snippet::source(text).line_start(line_start).path(path)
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

/// The width of the whitespace `text` opens on, zero where `text` is
/// blank.
fn indent(text: &str) -> usize {
    if text.trim().is_empty() {
        0
    } else {
        text.len() - text.trim_start().len()
    }
}

/// True where `text` holds a carriage return no line feed follows, a
/// line break the renderer does not count.
fn lone_return(text: &str) -> bool {
    text.split('\r')
        .skip(1)
        .any(|after| !after.starts_with('\n'))
}

/// The width and symbol of the marker row under an edit replacing
/// `replaced` with `text`, the width spanning `text` less its surrounding
/// whitespace, or all of it where it is blank, and the symbol `+` for a
/// pure insertion and `~` for any other edit.
fn marker(replaced: &str, text: &str) -> (usize, u8) {
    let width = if text.trim().is_empty() {
        text.len()
    } else {
        text.trim().len()
    };
    let symbol = if replaced.trim().is_empty() && !text.is_empty() {
        b'+'
    } else {
        b'~'
    };
    (width, symbol)
}

/// True where every byte of `text` is printable ASCII, a space included,
/// the text the renderer draws one column per byte with no substitution.
fn plain(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte == b' ' || byte.is_ascii_graphic())
}

/// True where every line of `text` is `plain`, each ending on a line
/// feed alone.
fn printable(text: &str) -> bool {
    text.split('\n').all(plain)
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

/// Appends `line` from column `from` up to `to` as the renderer splices
/// the text between two patches, through the line's end and a line feed
/// where `to` is absent.
fn trailing(out: &mut String, line: &str, from: usize, to: Option<usize>) {
    if from < line.len() {
        match to {
            Some(to) if to < line.len() => {
                if to > from {
                    out.push_str(&line[from..to]);
                }
            }
            _ => out.push_str(&line[from..]),
        }
    }
    if to.is_none() {
        out.push('\n');
    }
}

/// The span and text of an edit replacing `span` of `source` with `text`,
/// narrowed to the inserted text where the replacement keeps the
/// replaced text whole around it, as the renderer trims a patch.
fn trimmed<'a>(source: &str, span: TextRange, text: &'a str) -> (TextRange, &'a str) {
    let original = &source[span];
    match sandwiched(original, text) {
        Some((prefix, inserted, suffix)) if !text.is_empty() => (
            TextRange::new(
                span.start() + TextSize::of(&original[..prefix]),
                span.end() - TextSize::of(&original[original.len() - suffix..]),
            ),
            inserted,
        ),
        _ => (span, text),
    }
}

/// The union of `marks` cut to `len`, in order, each nonempty.
fn union(marks: &[Range<usize>], len: usize) -> Vec<Range<usize>> {
    let mut cut: Vec<Range<usize>> = marks
        .iter()
        .map(|mark| mark.start.min(len)..mark.end.min(len))
        .filter(|mark| !mark.is_empty())
        .collect();
    cut.sort_by_key(|mark| mark.start);
    cut.into_iter().fold(Vec::new(), |mut joined, mark| {
        match joined.last_mut() {
            Some(last) if mark.start <= last.end => last.end = last.end.max(mark.end),
            _ => joined.push(mark),
        }
        joined
    })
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

    use super::*;
    use crate::{
        cli::emit::{emitted_runs, emitted_string},
        rules::RuleId,
        source::Source,
        testing::{
            format_diagnostic, notebook, notebook_index, parse, range, rendered, replacement,
        },
    };

    /// Statements the property sweep joins into a module, among them
    /// lines the renderer folds out of a span's rows.
    const BLOCKS: [&str; 6] = [
        "a = 1",
        "bb = 22",
        "",
        "x = (\n    1,\n)",
        "y = [\n]",
        "# c",
    ];

    /// A two-cell notebook whose comment column aligns across the cell
    /// boundary, the shape a rule reading the concatenated source
    /// produces.
    const COMMENTED_CELLS: [&str; 2] = ["x = 1  # a\n", "yy = 2  # bb\n"];

    /// Five short lines, the third, `ccc = 333`, spanning bytes 14 to 23.
    const LINES: &str = "a = 1\nbb = 22\nccc = 333\nd = 4\ne = 5\n";

    /// `LINES` and two more, the seventh, `g = 7`, spanning bytes 42 to 47.
    const SEVEN: &str = "a = 1\nbb = 22\nccc = 333\nd = 4\ne = 5\nf = 6\ng = 7\n";

    /// Ten lines, the tenth opening at byte 54.
    const TEN_LINES: &str =
        "a = 1\na = 1\na = 1\na = 1\na = 1\na = 1\na = 1\na = 1\na = 1\nb = 2\n";

    /// Twelve lines of nine bytes, `v01 = 1` through `v12 = 12`, the
    /// tenth spanning bytes 72 to 80.
    const TWELVE_LINES: &str = "v01 = 1\nv02 = 2\nv03 = 3\nv04 = 4\nv05 = 5\nv06 = 6\nv07 = 7\nv08 = 8\nv09 = 9\nv10 = 10\nv11 = 11\nv12 = 12\n";

    /// Asserts the direct path takes `diag` over `source` exactly where
    /// `taken` says, writing the renderer's bytes under both color
    /// settings wherever it does.
    fn assert_direct(source: &Source, diag: &Diagnostic, taken: bool) {
        let run = Run::new(source.source_file(), std::slice::from_ref(diag), None);
        for color in [false, true] {
            let text = Text::new(color);
            let mut direct = Vec::new();
            let took = text.render_direct(&mut direct, &run, diag).expect("writes");
            assert_eq!(took, taken, "{diag:?}");
            if took {
                assert_eq!(
                    String::from_utf8(direct).expect("utf-8"),
                    rendered(|out| text.render_snippet(out, &run, diag).expect("renders")),
                    "{diag:?} color {color}",
                );
            }
        }
    }

    /// True where the direct path takes `diag` over `source`.
    fn direct(source: &Source, diag: &Diagnostic) -> bool {
        let run = Run::new(source.source_file(), std::slice::from_ref(diag), None);
        Text::new(false)
            .render_direct(&mut Vec::new(), &run, diag)
            .expect("writes")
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

    /// A diagnostic carrying `edits` as its fix, its range covering them.
    fn fixed(edits: &[Edit]) -> Diagnostic {
        Diagnostic::format(
            RuleId::from("rewrite-x"),
            edits.to_vec(),
            "rewrite x to y".to_owned(),
        )
    }

    fn render_to_string(source: &Source, diag: &Diagnostic) -> String {
        emitted_string(
            &Text::new(false),
            source.source_file(),
            std::slice::from_ref(diag),
            &EmitterSummary::default(),
        )
    }

    /// A diagnostic over `span` with no fix.
    fn unfixed(span: TextRange) -> Diagnostic {
        Diagnostic {
            fix: None,
            ..format_diagnostic(span)
        }
    }

    #[test]
    fn appends_help_block_when_fix_is_available() {
        let source = parse("x = 1\n");
        let rendered = render_to_string(&source, &format_diagnostic(range(0, 1)));
        assert!(rendered.contains("warning: rewrite x to y"));
        assert!(rendered.contains("help: replace with"));
        assert!(rendered.contains('y'));
    }

    #[test]
    fn direct_path_leaves_a_notebook_cell_to_the_renderer() {
        let source = notebook(&COMMENTED_CELLS);
        let index = notebook_index(&COMMENTED_CELLS);
        let diag = unfixed(range(0, 1));

        let run = Run::new(
            source.source_file(),
            std::slice::from_ref(&diag),
            Some(&index),
        );

        assert!(
            !Text::new(false)
                .render_direct(&mut Vec::new(), &run, &diag)
                .expect("writes")
        );
    }

    #[rstest]
    #[case::align_two_lines(SEVEN, fixed(&[replacement(" ", 1, 1), replacement(" ", 17, 17)]), true)]
    #[case::align_five_lines(SEVEN, fixed(&[replacement(" ", 1, 1), replacement(" ", 33, 33)]), true)]
    #[case::align_seven_lines(SEVEN, fixed(&[replacement(" ", 1, 1), replacement(" ", 43, 43)]), true)]
    #[case::align_twelve_lines(TWELVE_LINES, fixed(&[replacement(" ", 1, 1), replacement(" ", 80, 80)]), true)]
    #[case::reflow_one_line(SEVEN, fixed(&[replacement("ccc = (\n    333\n)", 14, 23)]), true)]
    #[case::insert_newline(SEVEN, fixed(&[replacement("\n", 17, 17)]), true)]
    #[case::grow_a_line_break("# c\na = 1\nbb = 22\n", fixed(&[edit("\n\n\n", 3, 4), replacement("(", 4, 4)]), true)]
    #[case::join_two_lines("# c\ny = [\n]\n", fixed(&[edit("", 3, 4)]), true)]
    #[case::swap_lines(SEVEN, fixed(&[replacement("bb = 22\na = 1\n", 0, 14)]), true)]
    #[case::rewrite_two_lines(SEVEN, fixed(&[replacement("a=1", 0, 5), replacement("bb=22", 6, 13)]), true)]
    #[case::replace_two_lines(SEVEN, fixed(&[replacement("aa = 1\nb = 22", 0, 13)]), true)]
    #[case::bracket_lines_folded("x = (\n    1,\n)\ny = [\n]\nz = 2\n", fixed(&[replacement(" ", 1, 1), replacement(" ", 21, 21)]), true)]
    #[case::replace_to_column_zero(SEVEN, fixed(&[replacement("x = 1\n", 14, 24)]), false)]
    #[case::delete_line(SEVEN, fixed(&[edit("", 6, 14)]), false)]
    #[case::crlf_lines("a = 1\r\nbb = 22\r\n", fixed(&[replacement(" ", 1, 1), replacement(" ", 10, 10)]), false)]
    #[case::at_the_end_of_file(SEVEN, fixed(&[replacement(" ", 1, 1), replacement(" ", 48, 48)]), false)]
    #[case::overlapping_edits_across_lines(SEVEN, fixed(&[replacement("x\ny", 14, 17), replacement("z", 15, 16)]), false)]
    #[case::inserted_attribute_lines(SEVEN, fixed(&[replacement("#[x]\n#[y]\n", 14, 14)]), false)]
    #[case::line_break_past_the_margin("if x:\n                           y = 1\n", fixed(&[replacement("\n", 34, 34)]), false)]
    #[case::span_ending_where_the_gutter_widens(TWELVE_LINES, Diagnostic { range: range(64, 72), ..fixed(&[replacement("\n", 65, 65)]) }, false)]
    #[case::two_insertions_under_a_span_across_lines(SEVEN, Diagnostic { range: range(14, 26), ..fixed(&[replacement(" ", 17, 17), replacement(" ", 19, 19)]) }, true)]
    fn direct_path_takes_a_fix_across_lines_and_writes_the_renderers_bytes(
        #[case] source: &str,
        #[case] diag: Diagnostic,
        #[case] taken: bool,
    ) {
        assert_direct(&parse(source), &diag, taken);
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
    #[case::crlf_line("a = 1\r\nbb = 22\r\nccc = 333\r\n", fixed(&[replacement(" ", 19, 19)]), false)]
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

            assert_direct(&source, &diag, direct(&source, &diag));
        }

        /// Wherever the direct path takes a fix of up to three edits over
        /// any lines, it writes the renderer's bytes under both color
        /// settings.
        #[test]
        fn direct_path_writes_the_renderers_bytes_for_any_fix_across_lines(
            blocks in prop::collection::vec(
                prop::sample::select(&BLOCKS[..]),
                1..=8,
            ),
            cuts in prop::collection::vec(any::<prop::sample::Index>(), 2..=6),
            texts in prop::collection::vec("[ x(\n]{0,5}", 3),
        ) {
            let text = blocks.join("\n") + "\n";
            let mut at: Vec<u32> = cuts
                .iter()
                .map(|cut| u32::try_from(cut.index(text.len())).expect("fits"))
                .collect();
            at.sort_unstable();
            let edits: Vec<Edit> = at
                .as_chunks::<2>()
                .0
                .iter()
                .zip(&texts)
                .filter(|([lo, hi], content)| lo < hi || !content.is_empty())
                .map(|(&[lo, hi], content)| edit(content, lo, hi))
                .collect();
            prop_assume!(!edits.is_empty());
            let source = parse(&text);
            let diag = fixed(&edits);

            assert_direct(&source, &diag, direct(&source, &diag));
        }
    }
}
