//! Merges each reparsed window's tokens into the stream a source holds.

use ruff_python_ast::{
    Stmt,
    token::{Token, TokenFlags, TokenKind, Tokens},
};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::{deltas::Deltas, flags::retargeted, window::is_code};

/// One window's held span and the span the woven text holds it at,
/// whether it is a window of the module body, which any count of
/// statements may fill, the statements its reparse produced, the
/// tokens of that reparse the merge reads, and the levels its end
/// moved.
pub(super) struct Reparsed {
    /// The levels the window's end moved past its start, which the
    /// `Dedent` run past the window closes in addition.
    pub(super) delta: isize,
    pub(super) fresh: Vec<Token>,
    pub(super) held: TextRange,
    pub(super) run: bool,
    pub(super) slid: TextRange,
    pub(super) stmts: Vec<Stmt>,
}

/// The `Dedent` run the merge holds back until the code token it
/// closes blocks ahead of, and the levels the window behind it moved
/// its end, which that run closes in addition.
#[derive(Default)]
struct Dedents {
    held: Vec<Token>,
    owed: isize,
}

impl Dedents {
    /// Appends the run at `at`, its count moved by the levels owed,
    /// and clears both. A window's end never drops below its start and
    /// the next code token never sits deeper than that start, so the
    /// count never goes negative.
    fn seat(&mut self, merged: &mut Vec<Token>, at: TextSize) {
        if self.held.is_empty() && self.owed == 0 {
            return;
        }
        let count = self.held.len().cast_signed() + self.owed;
        debug_assert!(
            count >= 0,
            "a window closes no fewer levels than its start opened"
        );
        let template = self.held.first().copied();
        merged.extend((0..count.max(0)).map(|_| {
            template.map_or_else(
                || Token::new(TokenKind::Dedent, TextRange::empty(at), TokenFlags::empty()),
                |dedent| retargeted(dedent, TextRange::empty(at)),
            )
        }));
        self.held.clear();
        self.owed = 0;
    }
}

/// `held` with every token inside a window dropped, every token outside
/// one slid past the edits, and each window's own tokens merged in.
///
/// A window's reparse closes on zero-width tokens at its own end, where
/// the held stream carries the real ones, so the merge takes only those
/// opening before it, and opens on none of the `Dedent` run the held
/// stream carries at its start. Every held `Dedent` run is seated where
/// the lexer emits it, ahead of the next code token or at `len`, the
/// woven text's end, its count moved by the levels the window ahead of
/// it moved its end.
pub(super) fn spliced(
    held: &Tokens,
    len: TextSize,
    deltas: &Deltas,
    windows: &[Reparsed],
) -> Tokens {
    let fresh: usize = windows.iter().map(|window| window.fresh.len()).sum();
    let mut merged = Vec::with_capacity(held.len() + fresh);
    let (still, mut moving) = windows.first().map_or((&held[..], &[][..]), |window| {
        held.split_at(window.held.start())
    });
    merged.extend_from_slice(still);
    let mut dedents = Dedents::default();
    for window in windows {
        let (ahead, rest) =
            moving.split_at(moving.partition_point(|token| token.start() < window.held.end()));
        let kept = ahead.partition_point(|token| !reparsed(window.held, token.range()));
        merge_held(&mut merged, &ahead[..kept], deltas, &mut dedents);
        merge_window(&mut merged, window, &mut dedents);
        moving = rest;
    }
    merge_held(&mut merged, moving, deltas, &mut dedents);
    dedents.seat(&mut merged, len);
    debug_assert!(
        merged.is_sorted_by_key(Ranged::start),
        "the merged token stream ascends, as its binary searches read it",
    );
    Tokens::new(merged)
}

/// Appends `held`, ascending and outside every window, one run at a
/// time, each run the tokens between two markers, which one delta moves
/// alike, and a token spanning a marker slid alone.
fn merge_held(merged: &mut Vec<Token>, mut held: &[Token], deltas: &Deltas, dedents: &mut Dedents) {
    while let Some(&first) = held.first() {
        let (marker, limit) = deltas.run(first.start());
        let count = limit.map_or(held.len(), |limit| {
            held.partition_point(|token| token.start() < limit && token.end() <= limit)
        });
        if count == 0 {
            push_held(merged, first, deltas.slide_token(first.range()), dedents);
            held = &held[1..];
            continue;
        }
        let (run, rest) = held.split_at(count);
        for &token in run {
            let slid = marker.map_or(token.range(), |marker| {
                token.range() - marker.source() + marker.dest()
            });
            push_held(merged, token, slid, dedents);
        }
        held = rest;
    }
}

/// Appends `window`'s fresh tokens, seating the held `Dedent` run ahead
/// of the first code token the window holds, where the lexer emits it
/// once the trivia above that token has passed, or at the window's end
/// where it holds none, and leaves the levels the window's end moved
/// owed to the run past it.
fn merge_window(merged: &mut Vec<Token>, window: &Reparsed, dedents: &mut Dedents) {
    let at = window
        .fresh
        .iter()
        .find(|token| is_code(token.kind()))
        .map_or(window.slid.end(), Ranged::start);
    let split = window.fresh.partition_point(|token| token.start() < at);
    merged.extend_from_slice(&window.fresh[..split]);
    dedents.seat(merged, at);
    merged.extend_from_slice(&window.fresh[split..]);
    dedents.owed = window.delta;
}

/// Appends `token` over `slid`, holding a `Dedent` back for the code
/// token it closes blocks ahead of.
fn push_held(merged: &mut Vec<Token>, token: Token, slid: TextRange, dedents: &mut Dedents) {
    if token.kind() == TokenKind::Dedent {
        dedents.held.push(token);
        return;
    }
    if is_code(token.kind()) {
        dedents.seat(merged, slid.start());
    }
    merged.push(if slid == token.range() {
        token
    } else {
        retargeted(token, slid)
    });
}

/// True where a token over `range` is one `window`'s own reparse
/// produces again. A zero-width token at the window's start is not,
/// being the `Dedent` run closing a block the reparse never opened.
fn reparsed(window: TextRange, range: TextRange) -> bool {
    window.contains(range.start()) && !(range.is_empty() && range.start() == window.start())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use ruff_diagnostics::Edit;
    use ruff_python_parser::parse_module;

    use super::*;
    use crate::testing::{range, replacement, woven};

    #[rstest]
    #[case::no_edit(vec![])]
    #[case::an_insertion_at_a_token_end(vec![Edit::insertion("X".to_owned(), 8u32.into())])]
    #[case::an_edit_inside_a_token(vec![replacement("XYZ", 4, 6)])]
    #[case::edits_around_a_dedent(vec![
        Edit::range_deletion(range(18, 19)),
        Edit::insertion("Z".to_owned(), 23u32.into()),
        replacement("QQQ", 29, 30),
    ])]
    #[case::an_insertion_at_the_closing_newline(vec![
        Edit::insertion("Z".to_owned(), 32u32.into()),
    ])]
    fn merge_held_slides_each_token_as_the_token_slide_does(#[case] edits: Vec<Edit>) {
        let text = "if alpha:\n    beta = 1\ngamma = 2";
        let parsed = parse_module(text).expect("the sample parses");
        let (woven, map) = woven(text, edits);
        let len = TextSize::of(woven.as_str());

        let (mut runs, mut dedents) = (Vec::new(), Dedents::default());
        merge_held(&mut runs, parsed.tokens(), &Deltas::new(&map), &mut dedents);
        dedents.seat(&mut runs, len);
        let deltas = Deltas::new(&map);
        let (mut each, mut dedents) = (Vec::new(), Dedents::default());
        for &token in parsed.tokens().iter() {
            push_held(
                &mut each,
                token,
                deltas.slide_token(token.range()),
                &mut dedents,
            );
        }
        dedents.seat(&mut each, len);

        assert_eq!(runs, each);
    }

    #[rstest]
    #[case::ahead_of_the_window(range(2, 4), false)]
    #[case::opening_the_window(range(10, 14), true)]
    #[case::inside_the_window(range(12, 16), true)]
    #[case::closing_the_window(range(18, 20), true)]
    #[case::at_the_window_end(range(20, 22), false)]
    #[case::past_the_window(range(24, 26), false)]
    #[case::zero_width_at_the_window_start(range(10, 10), false)]
    #[case::zero_width_inside_the_window(range(15, 15), true)]
    #[case::zero_width_at_the_window_end(range(20, 20), false)]
    fn reparsed_reads_which_tokens_a_window_produces_again(
        #[case] token: TextRange,
        #[case] expected: bool,
    ) {
        assert_eq!(reparsed(range(10, 20), token), expected);
    }
}
