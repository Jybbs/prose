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

/// The merged stream, the `Dedent` run held back for the next code
/// token, and the levels the last window moved its end, which that run
/// closes in addition.
#[derive(Default)]
struct Merged {
    dedents: Vec<Token>,
    owed: isize,
    tokens: Vec<Token>,
}

impl Merged {
    /// Appends `held`, ascending and outside every window, one run at a
    /// time. A run is the tokens between two markers, which one delta
    /// moves alike, and a token spanning a marker slides alone.
    fn merge_held(&mut self, mut held: &[Token], deltas: &Deltas) {
        while let Some((&first, tail)) = held.split_first() {
            let (marker, limit) = deltas.run(first.start());
            let count = limit.map_or(held.len(), |limit| {
                held.partition_point(|token| token.start() < limit && token.end() <= limit)
            });
            if count == 0 {
                self.push_held(first, deltas.slide_token(first.range()));
                held = tail;
                continue;
            }
            let (run, rest) = held.split_at(count);
            for &token in run {
                let slid = marker.map_or(token.range(), |marker| {
                    token.range() - marker.source() + marker.dest()
                });
                self.push_held(token, slid);
            }
            held = rest;
        }
    }

    /// Appends `window`'s fresh tokens, seating the held `Dedent` run
    /// ahead of the first code token the window holds, where the lexer
    /// emits it once the trivia above that token has passed, or at the
    /// window's end where it holds none, and leaves the levels the
    /// window's end moved owed to the run past it.
    fn merge_window(&mut self, window: &Reparsed) {
        let at = window
            .fresh
            .iter()
            .find(|token| is_code(token.kind()))
            .map_or(window.slid.end(), Ranged::start);
        let split = window.fresh.partition_point(|token| token.start() < at);
        self.tokens.extend_from_slice(&window.fresh[..split]);
        self.seat(at);
        self.tokens.extend_from_slice(&window.fresh[split..]);
        self.owed = window.delta;
    }

    /// Appends `token` over `slid`, holding a `Dedent` back for the next
    /// code token.
    fn push_held(&mut self, token: Token, slid: TextRange) {
        if token.kind() == TokenKind::Dedent {
            self.dedents.push(token);
            return;
        }
        if is_code(token.kind()) {
            self.seat(slid.start());
        }
        self.tokens.push(if slid == token.range() {
            token
        } else {
            retargeted(token, slid)
        });
    }

    /// Appends the held run at `at`, its count moved by the levels owed,
    /// and clears both. A window's end never drops below its start and
    /// the next code token never sits deeper than that start, so the
    /// count never goes negative.
    fn seat(&mut self, at: TextSize) {
        if self.dedents.is_empty() && self.owed == 0 {
            return;
        }
        let count = self.dedents.len().cast_signed() + self.owed;
        debug_assert!(
            count >= 0,
            "a window closes no fewer levels than its start opened"
        );
        let template = self.dedents.first().copied();
        self.tokens.extend((0..count.max(0)).map(|_| {
            template.map_or_else(
                || Token::new(TokenKind::Dedent, TextRange::empty(at), TokenFlags::empty()),
                |dedent| retargeted(dedent, TextRange::empty(at)),
            )
        }));
        self.dedents.clear();
        self.owed = 0;
    }
}

/// `held` with every token past the first edit shifted by `deltas`
/// directly, used for horizontal-space edits between existing tokens
/// where no token is added, removed, or re-lexed.
pub(super) fn shifted(held: &Tokens, deltas: &Deltas) -> Tokens {
    let Some(first_edit) = deltas.first_source() else {
        return held.clone();
    };
    let (still, mut moving) = held.split_at(first_edit);
    let mut tokens = Vec::with_capacity(held.len());
    tokens.extend_from_slice(still);
    while let Some((&first, tail)) = moving.split_first() {
        let (marker, limit) = deltas.run(first.start());
        let count = limit.map_or(moving.len(), |limit| {
            moving.partition_point(|token| token.start() < limit && token.end() <= limit)
        });
        if count == 0 {
            let slid = deltas.slide_token(first.range());
            tokens.push(if slid == first.range() {
                first
            } else {
                retargeted(first, slid)
            });
            moving = tail;
            continue;
        }
        let (run, rest) = moving.split_at(count);
        match marker {
            None => tokens.extend_from_slice(run),
            Some(marker) if marker.source() == marker.dest() => tokens.extend_from_slice(run),
            Some(marker) => {
                let src = marker.source();
                let dst = marker.dest();
                tokens.extend(
                    run.iter()
                        .map(|&token| retargeted(token, token.range() - src + dst)),
                );
            }
        }
        moving = rest;
    }
    debug_assert!(
        tokens.is_sorted_by_key(Ranged::start),
        "the shifted token stream ascends, as its binary searches read it",
    );
    Tokens::new(tokens)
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
    let mut merged = Merged {
        tokens: Vec::with_capacity(held.len() + fresh),
        ..Merged::default()
    };
    let (still, mut moving) = windows.first().map_or((&held[..], &[][..]), |window| {
        held.split_at(window.held.start())
    });
    merged.tokens.extend_from_slice(still);
    for window in windows {
        let (ahead, rest) =
            moving.split_at(moving.partition_point(|token| token.start() < window.held.end()));
        let kept = ahead.partition_point(|token| !reparsed(window.held, token.range()));
        merged.merge_held(&ahead[..kept], deltas);
        merged.merge_window(window);
        moving = rest;
    }
    merged.merge_held(moving, deltas);
    merged.seat(len);
    debug_assert!(
        merged.tokens.is_sorted_by_key(Ranged::start),
        "the merged token stream ascends, as its binary searches read it",
    );
    Tokens::new(merged.tokens)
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
    #[case::an_insertion_at_the_start(vec![Edit::insertion("X".to_owned(), 0u32.into())])]
    #[case::an_insertion_at_a_token_end(vec![Edit::insertion("X".to_owned(), 8u32.into())])]
    #[case::an_edit_inside_a_token(vec![replacement("XYZ", 4, 6)])]
    #[case::a_deletion_inside_a_token(vec![Edit::range_deletion(range(15, 17))])]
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

        let deltas = Deltas::new(&map);
        let mut runs = Merged::default();
        runs.merge_held(parsed.tokens(), &deltas);
        runs.seat(len);
        let mut each = Merged::default();
        for &token in parsed.tokens().iter() {
            each.push_held(token, deltas.slide_token(token.range()));
        }
        each.seat(len);

        assert_eq!(runs.tokens, each.tokens);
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
