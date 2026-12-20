//! The body-rewrite recursion `alphabetize-siblings` drives: the
//! per-body layout each scope resolves, the recursion splicing a
//! rewritten body back into its parent, the edits it makes inside a
//! statement a suppression pins, and the divider an import-run collapse
//! seats, beside the rows a class body's sort seats, which a rule
//! forecasting the sort reads.

use std::{borrow::Cow, cell::OnceCell, iter, slice};

use ruff_diagnostics::Edit;
use ruff_python_ast::{
    Stmt,
    helpers::{is_compound_statement, is_docstring_stmt},
};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::{
    AlphabetizeSiblings,
    enums::{Enumerations, class_orders_members},
    leaves::has_edits_in,
    section_runs::{RunFlags, SectionRuns, fenced_runs},
};
use crate::{
    primitives::{
        constructor::keyword_field_start,
        decorator::is_decorated,
        edit::{apply_inline_edits, narrowed_replacement, splice_bodies},
        imports::{import_blank_lines, import_sort_key, sectioned_import_runs},
        orderer::{
            Assembly, Seatings, adjacent_slots, any_sibling_shares_line, is_identity,
            member_blocks, permute_runs, rendered_member_blocks, seated_rows,
        },
        range::blocks_span,
        scope::{BodyScope, scoped_body, splice_compound_arms, sub_bodies, sub_bodies_keep_order},
        sections::Sections,
        tiering::{Annotations, Evaluated, definition_names, fenced_slots},
        walk::any_over_stmts,
    },
    source::Source,
};

/// The reorder layout of one body, its assembly beside the edits made
/// inside each member a suppression pins and the new-order slots whose
/// import neighbor collapses onto one line. [`rewrite_body`] folds it
/// into the combined `Cow` and the notebook path splits it per cell.
pub(super) struct BodyLayout<'a> {
    assembly: Assembly<'a>,
    pub(super) held: Vec<Edit>,
    import_run_slots: ImportRunSlots,
}

impl<'a> BodyLayout<'a> {
    /// Returns the reordered body's text beside the span it covers,
    /// borrowing the source where nothing moves.
    fn or_borrow(&self, source: &'a Source) -> (Cow<'a, str>, TextRange) {
        let slots = &self.import_run_slots;
        self.assembly
            .or_borrow(source, slots.forced(), |i| slots.import_gap(source, i))
    }

    /// Returns the edits each notebook cell of the reordered body takes,
    /// closing the gap between each pair of same-group imports.
    pub(super) fn cell_edits(&self, source: &'a Source) -> Vec<Vec<Edit>> {
        let slots = &self.import_run_slots;
        self.assembly
            .cell_edits(source, slots.forced(), |i| slots.import_gap(source, i))
    }
}

/// The new-order slots of one body whose import neighbor collapses onto
/// one line, as [`seat_body`] seats them.
pub(super) struct ImportRunSlots(Vec<usize>);

impl ImportRunSlots {
    /// True when a same-group import pair collapses, which forces a
    /// rewrite even where the order stands.
    fn forced(&self) -> bool {
        !self.0.is_empty()
    }

    /// Returns the one-newline divider an import-run collapse inserts
    /// after new-order slot `i`, written in the ending `source` carries.
    /// `None` where the neighbors do not collapse onto one line.
    fn import_gap(&self, source: &Source, i: usize) -> Option<&'static str> {
        self.0
            .binary_search(&i)
            .is_ok()
            .then_some(source.newline_str())
    }
}

/// Context threaded through the body-rewrite recursion, every field
/// invariant but `keeps_order`, `keyword_fields_from`, and
/// `orders_members`, which `rewrite_stmt` refreshes at each class
/// header, `keeps_order` also clearing at each function header, for the
/// body it opens and for every arm nested inside it.
#[derive(Clone, Copy)]
pub(super) struct RewriteCtx<'a> {
    pub(super) annotations: &'a OnceCell<Annotations>,
    pub(super) enumerations: &'a Enumerations<'a>,
    pub(super) first_party: &'a [String],
    pub(super) group_imports: bool,
    pub(super) group_methods: bool,
    pub(super) keeps_order: bool,
    pub(super) keyword_fields_from: TextSize,
    pub(super) leaf_edits: &'a [Edit],
    pub(super) orders_members: bool,
    pub(super) rule: &'a AlphabetizeSiblings,
    pub(super) sort_definitions: bool,
    pub(super) source: &'a Source,
}

impl RewriteCtx<'_> {
    fn annotations(&self) -> Annotations {
        *self
            .annotations
            .get_or_init(|| self.rule.annotations(self.source))
    }
}

/// Computes the reorder of `body`: renders each member, then permutes the
/// slots through [`seat_body`], leaving the assembly to the caller. A
/// member a suppression pins keeps its text, and the rewrites inside it
/// land in `held` per [`held_edits`].
pub(super) fn body_layout<'a>(
    ctx: RewriteCtx<'a>,
    body: &'a [Stmt],
    outer: TextRange,
    scope: BodyScope,
) -> BodyLayout<'a> {
    let source = ctx.source;
    let has_suppression = source.suppression_map().has_format_suppression();
    let mut held: Vec<Edit> = Vec::new();
    let mut pinned_starts: Vec<TextSize> = Vec::new();
    let Assembly {
        blocks,
        mut order,
        rendered,
    } = rendered_member_blocks(source, body, outer, |stmt, block| {
        if has_suppression && pins(source, block) {
            pinned_starts.push(stmt.start());
            held.extend(held_edits(ctx, stmt, block, scope));
            return Cow::Borrowed(source.slice(block));
        }
        rewrite_stmt(ctx, stmt, block, scope)
    });
    let import_run_slots = seat_body(ctx, body, &blocks, &mut order, scope, &pinned_starts);
    BodyLayout {
        assembly: Assembly {
            blocks,
            order,
            rendered,
        },
        held,
        import_run_slots,
    }
}

/// Records in `seatings` the rows of the body the class `stmt` opens,
/// and of each compound arm inside it, wherever the sort seats them other
/// than as written, per [`body_seatings`].
pub(super) fn class_seatings<'a>(ctx: RewriteCtx<'a>, stmt: &'a Stmt, seatings: &mut Seatings) {
    if let Some((body, scope)) = scoped_body(stmt) {
        body_seatings(scoped_ctx(ctx, stmt), body, stmt.range(), scope, seatings);
    }
}

/// Options guiding [`seat_runs`].
#[derive(Clone, Copy)]
struct SeatOptions {
    annotations: Annotations,
    flags: RunFlags,
    keyword_fields_from: TextSize,
}

/// Permutes `order`, seeded to the module body order `band-constants`
/// leaves (or source order when unbanded), by the module-scope
/// definition sort at `annotations`, grouping functions as methods when
/// `group_methods`. A member a suppression pins keeps its slot.
pub(crate) fn seat_module(
    source: &Source,
    order: &mut [usize],
    annotations: Annotations,
    group_methods: bool,
) {
    let body = &source.ast().body;
    let defs = body
        .iter()
        .filter(|stmt| matches!(stmt, Stmt::ClassDef(_) | Stmt::FunctionDef(_)))
        .take(2)
        .count();
    if defs < 2 || any_sibling_shares_line(source, body) {
        return;
    }
    let blocks = member_blocks(source, body, source.module_range());
    let sections = Sections::of(source, &blocks);
    let pinned_starts: Vec<TextSize> = if source.suppression_map().has_format_suppression() {
        body.iter()
            .zip(&blocks)
            .filter(|&(_, &block)| pins(source, block))
            .map(|(member, _)| member.start())
            .collect()
    } else {
        Vec::new()
    };
    seat_runs(
        source,
        body,
        &sections,
        order,
        &pinned_starts,
        SeatOptions {
            annotations,
            flags: RunFlags {
                group_methods,
                in_class: false,
                orders_members: false,
                sort_definitions: true,
            },
            keyword_fields_from: TextSize::default(),
        },
    );
}

/// Seats `body` as the sort does, returning its member blocks, the body
/// index each slot holds in the sorted order, and the slots whose import
/// neighbor collapses onto one line, per [`seat_body`]. A member a
/// suppression pins keeps its slot.
fn seated_body<'a>(
    ctx: RewriteCtx<'a>,
    body: &'a [Stmt],
    outer: TextRange,
    scope: BodyScope,
) -> (Vec<TextRange>, Vec<usize>, ImportRunSlots) {
    let source = ctx.source;
    let blocks = member_blocks(source, body, outer);
    let pinned_starts: Vec<TextSize> = if source.suppression_map().has_format_suppression() {
        body.iter()
            .zip(&blocks)
            .filter(|&(_, &block)| pins(source, block))
            .map(|(member, _)| member.start())
            .collect()
    } else {
        Vec::new()
    };
    let mut order: Vec<usize> = (0..body.len()).collect();
    let import_run_slots = seat_body(ctx, body, &blocks, &mut order, scope, &pinned_starts);
    (blocks, order, import_run_slots)
}

/// Records in `seatings` the rows of `body` wherever the sort seats them
/// other than as written, keyed by the start of its first statement, each
/// slot in the order the sort seats it beside whether it opens on the line
/// directly below the slot before it, per [`seated_rows`]. Each compound
/// arm beneath it follows under the same `scope`, as the rewrite sorts it.
fn body_seatings<'a>(
    ctx: RewriteCtx<'a>,
    body: &'a [Stmt],
    outer: TextRange,
    scope: BodyScope,
    seatings: &mut Seatings,
) {
    let Some(first) = body.first() else {
        return;
    };
    if body.len() >= 2 {
        let source = ctx.source;
        let (blocks, order, import_run_slots) = seated_body(ctx, body, outer, scope);
        if let Some(rows) = seated_rows(
            source,
            body,
            &blocks,
            &order,
            |i| import_run_slots.import_gap(source, i),
            |slot| source.slice(blocks[slot]),
        ) {
            seatings.insert(first.start(), rows);
        }
    }
    for (arm, outer) in body
        .iter()
        .filter(|stmt| scoped_body(stmt).is_none())
        .flat_map(sub_bodies)
    {
        body_seatings(ctx, arm, outer, scope, seatings);
    }
}

/// Returns the edits the rewrite makes inside `block`, the block of a
/// statement a suppression pins, which keeps its text everywhere else.
/// Each sub-body contributes the edits its own layout makes, and each
/// stretch of `block` between sub-bodies contributes its leaf edits as
/// one narrowed edit, so no edit reaches text a sub-body pins.
fn held_edits(
    ctx: RewriteCtx<'_>,
    stmt: &Stmt,
    block: TextRange,
    parent_scope: BodyScope,
) -> Vec<Edit> {
    let source = ctx.source;
    let (body_ctx, scope) = scoped_body(stmt).map_or((ctx, parent_scope), |(_, scope)| {
        (scoped_ctx(ctx, stmt), scope)
    });
    let mut edits = Vec::new();
    let mut cursor = block.start();
    let mut stretches = Vec::new();
    for (body, outer) in sub_bodies(stmt) {
        let layout = body_layout(body_ctx, body, outer, scope);
        let span = blocks_span(&layout.assembly.blocks);
        stretches.push(TextRange::new(cursor, span.start()));
        cursor = span.end();
        edits.extend(layout.cell_edits(source).into_iter().flatten());
        edits.extend(layout.held);
    }
    stretches.push(TextRange::new(cursor, block.end()));
    edits.extend(stretches.into_iter().filter_map(|stretch| {
        narrowed_replacement(
            source,
            stretch,
            apply_inline_edits(source, stretch, ctx.leaf_edits),
        )
    }));
    edits
}

/// Reports whether a suppression pins `block` for `alphabetize-siblings`.
fn pins(source: &Source, block: TextRange) -> bool {
    source
        .suppression_map()
        .pins(block, AlphabetizeSiblings::SLUG)
}

/// Rewrites a non-empty body, returning the rewritten text alongside
/// the block-extent span it covers. The text is `Cow::Owned` when any
/// sibling reorder fires, any descendant rewrite produces owned
/// content, or any leaf edit lands inside, falling back to
/// `Cow::Borrowed` over `source.slice(span)`. `scope` selects which
/// family sorts apply. A pinned member pins every block holding it, so
/// a body this path reaches holds none.
fn rewrite_body<'a>(
    ctx: RewriteCtx<'a>,
    body: &'a [Stmt],
    outer: TextRange,
    scope: BodyScope,
) -> (Cow<'a, str>, TextRange) {
    let layout = body_layout(ctx, body, outer, scope);
    debug_assert!(
        layout.held.is_empty(),
        "a body under an unpinned statement holds no pinned member",
    );
    layout.or_borrow(ctx.source)
}

/// Recurses into each sub-body of a compound statement, splicing
/// rewritten bodies back into the parent block while leaving header,
/// keyword, and inter-arm regions to leaf-level edits.
fn rewrite_compound<'a>(
    ctx: RewriteCtx<'a>,
    stmt: &'a Stmt,
    block: TextRange,
    scope: BodyScope,
) -> Cow<'a, str> {
    splice_compound_arms(ctx.source, stmt, block, ctx.leaf_edits, |body, outer| {
        rewrite_body(ctx, body, outer, scope)
    })
}

/// Rewrites a single statement. Classes and functions fold their body
/// via `rewrite_body` and splice the result. Compound statements
/// (`if`, `for`, `while`, `with`, `try`, `match`) recurse into each
/// sub-body with the inherited `parent_scope`, so module-level reorders
/// (imports, classes, top-level functions) fire inside `if TYPE_CHECKING`
/// and other body-bearing arms. Other shapes apply leaf edits in place.
fn rewrite_stmt<'a>(
    ctx: RewriteCtx<'a>,
    stmt: &'a Stmt,
    block: TextRange,
    parent_scope: BodyScope,
) -> Cow<'a, str> {
    let Some((body, scope)) = scoped_body(stmt) else {
        if is_compound_statement(stmt) {
            if compound_holds_as_written(ctx, stmt, block, parent_scope) {
                return Cow::Borrowed(ctx.source.slice(block));
            }
            return rewrite_compound(ctx, stmt, block, parent_scope);
        }
        return apply_inline_edits(ctx.source, block, ctx.leaf_edits);
    };
    if body.is_empty()
        || (scope == BodyScope::Function && holds_as_written(ctx, body, block))
        || (body.len() == 1
            && !has_edits_in(ctx.leaf_edits, block)
            && !is_compound_statement(&body[0])
            && scoped_body(&body[0]).is_none())
    {
        return apply_inline_edits(ctx.source, block, ctx.leaf_edits);
    }
    let ctx = scoped_ctx(ctx, stmt);
    let (body_text, body_span) = rewrite_body(ctx, body, stmt.range(), scope);
    splice_bodies(ctx.source, block, [(body_text, body_span)], ctx.leaf_edits)
}

/// True when a compound statement under `parent_scope` holds nothing
/// the rewrite can change: no leaf edit lies inside `block`, and no
/// statement in its subtree belongs to a family `parent_scope` can
/// reorder or descend into.
fn compound_holds_as_written(
    ctx: RewriteCtx<'_>,
    stmt: &Stmt,
    block: TextRange,
    parent_scope: BodyScope,
) -> bool {
    if has_edits_in(ctx.leaf_edits, block) {
        return false;
    }
    !any_over_stmts(slice::from_ref(stmt), |s| match parent_scope {
        BodyScope::Function => {
            matches!(s, Stmt::ClassDef(_) | Stmt::Import(_) | Stmt::ImportFrom(_))
        }
        BodyScope::Module => matches!(
            s,
            Stmt::ClassDef(_) | Stmt::FunctionDef(_) | Stmt::Import(_) | Stmt::ImportFrom(_)
        ),
        BodyScope::Class => matches!(
            s,
            Stmt::ClassDef(_)
                | Stmt::FunctionDef(_)
                | Stmt::Import(_)
                | Stmt::ImportFrom(_)
                | Stmt::Assign(_)
                | Stmt::AnnAssign(_)
        ),
    })
}

/// True when `body` inside a function scope holds nothing the rewrite
/// can change: no leaf edit lies inside `block`, and no class or import
/// sits in its subtree, since a function scope orders nothing but import
/// runs.
fn holds_as_written(ctx: RewriteCtx<'_>, body: &[Stmt], block: TextRange) -> bool {
    if has_edits_in(ctx.leaf_edits, block) {
        return false;
    }
    !any_over_stmts(body, |stmt| {
        matches!(
            stmt,
            Stmt::ClassDef(_) | Stmt::Import(_) | Stmt::ImportFrom(_)
        )
    })
}

/// Returns `ctx` for the body the class or function `stmt` opens, with
/// `keeps_order` taken per [`sub_bodies_keep_order`] and, for a class,
/// the keyword-field offset and the member-order flag its header sets.
fn scoped_ctx<'a>(ctx: RewriteCtx<'a>, stmt: &Stmt) -> RewriteCtx<'a> {
    let ctx = RewriteCtx {
        keeps_order: sub_bodies_keep_order(ctx.source, stmt, ctx.keeps_order),
        ..ctx
    };
    stmt.as_class_def_stmt().map_or(ctx, |class| RewriteCtx {
        keyword_fields_from: keyword_field_start(class),
        orders_members: class_orders_members(class, ctx.enumerations),
        ..ctx
    })
}

/// Seats each attribute docstring of `body` in the slot below the
/// assignment it documents, wherever the sort carried that assignment.
/// Per PEP 257 an attribute docstring is a string literal statement
/// directly after a simple assignment, here one `sections` keeps in the
/// assignment's section. The permutations hold each docstring in its
/// slot, so the members around them keep their sorted order.
fn seat_attribute_docstrings(order: &mut Vec<usize>, body: &[Stmt], sections: &Sections) {
    let documents = |i: usize| {
        body.get(i).is_some_and(is_docstring_stmt)
            && i.checked_sub(1)
                .is_some_and(|above| matches!(body[above], Stmt::Assign(_) | Stmt::AnnAssign(_)))
            && !sections.is_boundary(i)
    };
    if !(0..body.len()).any(documents) {
        return;
    }
    *order = order
        .iter()
        .copied()
        .filter(|&i| !documents(i))
        .flat_map(|i| iter::once(i).chain(documents(i + 1).then_some(i + 1)))
        .collect();
}

/// Permutes `order` across each fenced section of `sections` to a fixed
/// point under `options`, holding each member whose start
/// `pinned_starts` carries.
fn seat_runs<'a>(
    source: &'a Source,
    body: &'a [Stmt],
    sections: &Sections,
    order: &mut [usize],
    pinned_starts: &[TextSize],
    options: SeatOptions,
) {
    let SeatOptions {
        annotations,
        flags,
        keyword_fields_from,
    } = options;
    let pinned = |stmt: &Stmt| pinned_starts.binary_search(&stmt.start()).is_ok();
    let holds = |stmt: &Stmt| (!flags.in_class && is_decorated(stmt)) || pinned(stmt);
    let defined = definition_names(body);
    let fences = fenced_slots(body, order, &defined);
    let evaluated = Evaluated::lazy(source, body, defined, annotations, |stmt| {
        if flags.in_class {
            matches!(
                stmt,
                Stmt::ClassDef(_) | Stmt::FunctionDef(_) | Stmt::Assign(_) | Stmt::AnnAssign(_)
            )
        } else {
            matches!(stmt, Stmt::ClassDef(_) | Stmt::FunctionDef(_))
        }
    });
    let evaluation = evaluated.evaluation();
    let initial = order.to_vec();
    let prepared: Vec<SectionRuns<'_, 'a>> = sections
        .ranges()
        .iter()
        .flat_map(|section| fenced_runs(section, &fences))
        .map(|section| SectionRuns::of(body, &initial, section, evaluation, flags))
        .collect();
    // A permutation reverted for a reference that a later permutation
    // relocates becomes legal once that one lands, so the section's
    // permutations run to a fixed point. Each run tiers once ahead of
    // the loop, only the arrangement changing per pass.
    let mut settled: Vec<usize> = Vec::with_capacity(order.len());
    for _ in 0..body.len().max(1) {
        settled.clear();
        settled.extend_from_slice(order);
        for section in &prepared {
            section.permute(order, body, holds, keyword_fields_from);
        }
        if *order == settled {
            break;
        }
    }
}

/// Reports whether `body` carries enough members to run definition/field
/// sorting and whether it carries at least two imports that can sort or
/// collapse adjacent blank lines.
fn body_reorder_needs(
    body: &[Stmt],
    scope: BodyScope,
    keeps_order: bool,
    orders_members: bool,
    sort_definitions: bool,
) -> (bool, bool) {
    let mut classes = 0usize;
    let mut functions = 0usize;
    let mut assigns = 0usize;
    let mut imports = 0usize;
    for stmt in body {
        match stmt {
            Stmt::ClassDef(_) => classes += 1,
            Stmt::FunctionDef(_) => functions += 1,
            Stmt::Assign(_) | Stmt::AnnAssign(_) => assigns += 1,
            Stmt::Import(_) | Stmt::ImportFrom(_) => imports += 1,
            _ => {}
        }
    }
    let can_sort_defs = !keeps_order
        && match scope {
            BodyScope::Function => false,
            BodyScope::Module => sort_definitions && classes + functions >= 2,
            BodyScope::Class => {
                (sort_definitions && (classes >= 2 || functions >= 2))
                    || (!orders_members && assigns >= 2)
            }
        };
    (can_sort_defs, imports >= 2)
}

/// Permutes `order`, seeded to source order over `body`'s member
/// `blocks`, within each section by the family sorts and import grouping
/// that `scope` enables, and returns the new-order slots whose import
/// neighbor collapses onto one line. The section partition walls each
/// notebook cell, so no permutation crosses a cell. A body under
/// `keeps_order` skips every permutation while its import neighbors still
/// collapse. A member whose start `pinned_starts` holds keeps its slot
/// while the definitions around it sort past it and the imports on either
/// side sort apart, and the gaps beside it stay as written.
fn seat_body<'a>(
    ctx: RewriteCtx<'a>,
    body: &'a [Stmt],
    blocks: &[TextRange],
    order: &mut Vec<usize>,
    scope: BodyScope,
    pinned_starts: &[TextSize],
) -> ImportRunSlots {
    if body.len() < 2 {
        return ImportRunSlots(Vec::new());
    }
    let RewriteCtx {
        first_party,
        group_imports,
        group_methods,
        keeps_order,
        keyword_fields_from,
        orders_members,
        sort_definitions,
        source,
        ..
    } = ctx;
    let (can_sort_defs, has_import_pair) =
        body_reorder_needs(body, scope, keeps_order, orders_members, sort_definitions);
    if (!can_sort_defs && !has_import_pair) || any_sibling_shares_line(source, body) {
        return ImportRunSlots(Vec::new());
    }
    let in_class = scope == BodyScope::Class;
    let sections = Sections::of(source, blocks);
    let pinned_sections = source
        .suppression_map()
        .has_format_suppression()
        .then(|| Sections::pinning(source, blocks, AlphabetizeSiblings::SLUG));
    let import_sections = pinned_sections.as_ref().unwrap_or(&sections);
    if can_sort_defs {
        seat_runs(
            source,
            body,
            &sections,
            order,
            pinned_starts,
            SeatOptions {
                annotations: ctx.annotations(),
                flags: RunFlags {
                    group_methods,
                    in_class,
                    orders_members,
                    sort_definitions,
                },
                keyword_fields_from,
            },
        );
        if !is_identity(order) {
            seat_attribute_docstrings(order, body, import_sections);
        }
    }
    let mut import_run_slots: Vec<usize> = Vec::new();
    if has_import_pair {
        if !keeps_order {
            permute_runs(
                order,
                body,
                sectioned_import_runs(import_sections, body),
                |s| import_sort_key(s, first_party, group_imports),
            );
        }
        // Same-group import neighbors collapse to one line, except across a
        // section marker or beside a pinned member. A slot gap holding a
        // comment and a member block opening on a bound run both keep
        // their source gap.
        import_run_slots = adjacent_slots(order, |slot, a, b| {
            import_blank_lines(&body[a], &body[b], first_party, group_imports) == Some(0)
                && !import_sections.is_boundary(slot + 1)
                && source
                    .comment_ranges()
                    .comments_in_range(TextRange::new(blocks[slot].end(), blocks[slot + 1].start()))
                    .is_empty()
                && blocks[b].start() == source.text().line_start(body[b].start())
        });
    }
    ImportRunSlots(import_run_slots)
}
