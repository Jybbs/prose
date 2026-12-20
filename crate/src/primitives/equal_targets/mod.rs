//! Builds the `=`-anchored alignment runs over single-target
//! assignments, augmented assignments, initialized annotated
//! assignments, PEP 695 `type` statements, exploded-call keyword
//! arguments, and annotated parameter defaults. `align_equals` consumes
//! the runs to emit alignment edits, and the `reserve` primitive
//! consumes them to predict the column `align_equals` shifts each value
//! to for both layout rules.

use ruff_python_ast::{
    AnyNodeRef, AnyParameterRef, ArgOrKeyword, ExprCall, ExprRef, Parameters, Stmt,
    token::TokenKind,
};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::{
    primitives::{aligner, binding::assigned_value, padding::Stranding},
    rules::RuleId,
    source::Source,
};

/// Collects the line-adjacent assignment runs of `rows`, each statement
/// paired with whether it opens on the line directly below the row before
/// it. A multi-line statement closes its run unless `joins` names it, and
/// a held one is transparent.
pub(crate) fn assignment_groups<'a>(
    source: &'a Source,
    rule: RuleId,
    rows: impl IntoIterator<Item = (&'a Stmt, bool)>,
    stranding: Stranding,
    joins: impl Fn(&'a Stmt) -> bool,
) -> Vec<Vec<aligner::Member>> {
    aligner::line_adjacent_groups(source, rows, rule, joins, |stmt| {
        assignment(source, stmt, stranding)
    })
}

/// Groups `call`'s keyword arguments into the runs `align_equals`
/// aligns, empty for a single-line call whose keywords stay condensed. A
/// positional argument, a `**` unpacking, or a keyword sharing its
/// physical line with another argument ends the active run, so a
/// condensed keyword keeps its tight `name=value`. A skip-held keyword
/// bridges the run without joining. `break_after_multiline` closes a run
/// after a keyword whose own value spans lines.
pub(crate) fn keyword_groups(
    source: &Source,
    rule: RuleId,
    call: &ExprCall,
    break_after_multiline: bool,
    stranding: Stranding,
) -> Vec<Vec<aligner::Member>> {
    if call.arguments.keywords.is_empty() || !source.contains_line_break(call.arguments.range()) {
        return Vec::new();
    }
    let args: Vec<_> = call.arguments.iter_source_order().collect();
    let shared_start: Vec<bool> = (0..args.len())
        .map(|i| {
            (i > 0 && source.same_line(args[i - 1].start(), args[i].start()))
                || (i + 1 < args.len() && source.same_line(args[i].start(), args[i + 1].start()))
        })
        .collect();
    let mut index = 0;
    aligner::adjacent_member_groups(source, args, break_after_multiline, |arg| {
        let shared = shared_start[index];
        index += 1;
        if shared {
            return aligner::Slot::Break;
        }
        let Some(member) = keyword(source, arg, stranding) else {
            return aligner::Slot::Break;
        };
        member.slot(source, rule)
    })
}

/// The runs of `params`' annotated defaults, where a multi-line default
/// closes the run after it and every held row is dropped.
pub(crate) fn parameter_groups(
    source: &Source,
    rule: RuleId,
    params: &Parameters,
    stranding: Stranding,
) -> Vec<Vec<aligner::Member>> {
    if !params
        .iter_non_variadic_params()
        .any(|param| param.annotation().is_some() && param.default.is_some())
    {
        return Vec::new();
    }
    aligner::adjacent_member_groups(source, params.iter_source_order(), true, |param| {
        parameter(source, param, stranding).into()
    })
    .into_iter()
    .map(|group| aligner::retain_unheld(source, rule, group))
    .collect()
}

/// Returns the alignment member for an annotated `x: int = 1`, plain
/// `x = 1`, augmented `x += 1`, or PEP 695 `type X[T] = list[T]`
/// statement, measuring the left-hand side paren-aware and a `type`
/// statement's head from its keyword through its type parameter list,
/// its item closing with the statement. `None` for any other shape or
/// when the span up to the operator breaks across lines.
fn assignment(source: &Source, stmt: &Stmt, stranding: Stranding) -> Option<aligner::Member> {
    let equals = |head: TextRange| {
        equal_member(
            source,
            head,
            assigned_value(stmt)?.into(),
            stmt.into(),
            stranding,
        )
    };
    let member = match stmt {
        Stmt::AnnAssign(a) => {
            let annotation = source.paren_aware_range(a.annotation.as_ref().into(), a.into());
            equals(a.target.range().cover(annotation))
        }
        Stmt::Assign(a) => {
            let [target] = a.targets.as_slice() else {
                return None;
            };
            equals(source.paren_aware_range(target.into(), a.into()))
        }
        Stmt::AugAssign(a) => {
            let op = a.op.as_str();
            let target_range = source.paren_aware_range(a.target.as_ref().into(), a.into());
            let value_start = source
                .paren_aware_range(a.value.as_ref().into(), a.into())
                .start();
            let member = aligner::range_anchored_member_single_line(
                source,
                target_range,
                TextRange::new(target_range.end(), value_start),
                |t| t.kind().as_augmented_assign_operator().is_some(),
                op.len(),
                stranding,
            )?;
            // `op` is the binary form (`+`), so the augmented operator
            // runs one column longer for its trailing `=`.
            let op_len = TextSize::of(op) + TextSize::of('=');
            Some(member.with_value_gap(op_len, value_start))
        }
        Stmt::TypeAlias(a) => {
            let head_end = a.type_params.as_deref().map_or(a.name.end(), Ranged::end);
            equals(TextRange::new(a.start(), head_end))
        }
        _ => None,
    };
    member.map(|member| member.through(stmt.end()))
}

/// Builds an `=`-anchored member with `target` as the LHS span,
/// anchoring the `=` between `target.end()` and `value`'s
/// parenthesis-aware start so the value-side gap stops before any
/// wrapping `(`.
fn equal_member(
    source: &Source,
    target: TextRange,
    value: ExprRef,
    parent: AnyNodeRef,
    stranding: Stranding,
) -> Option<aligner::Member> {
    let value_start = source.paren_aware_range(value, parent).start();
    let member = aligner::range_anchored_member_single_line(
        source,
        target,
        TextRange::new(target.end(), value_start),
        |t| t.kind() == TokenKind::Equal,
        0,
        stranding,
    )?;
    Some(member.with_value_gap(TextSize::of('='), value_start))
}

/// Returns the alignment member for a `name=value` keyword argument,
/// its item closing with the value, or `None` for a positional argument
/// or a `**` unpacking. A keyword whose value spans lines still
/// qualifies, since its `=` sits on the keyword's first line where
/// [`equal_member`] anchors it.
fn keyword(
    source: &Source,
    arg: ArgOrKeyword<'_>,
    stranding: Stranding,
) -> Option<aligner::Member> {
    let ArgOrKeyword::Keyword(keyword) = arg else {
        return None;
    };
    let name = keyword.arg.as_ref()?;
    equal_member(
        source,
        name.range(),
        (&keyword.value).into(),
        keyword.into(),
        stranding,
    )
    .map(|member| member.through(keyword.end()))
}

/// Returns the alignment member for an annotated function parameter
/// carrying a default value, its item closing with the default, or
/// `None` for any other shape. Width spans the parameter name through
/// the annotation's paren-aware end, and the
/// value-side gap is recovered against the parameter-with-default node so
/// a parenthesized default keeps its `(`.
fn parameter(
    source: &Source,
    param: AnyParameterRef<'_>,
    stranding: Stranding,
) -> Option<aligner::Member> {
    let AnyParameterRef::NonVariadic(with_default) = param else {
        return None;
    };
    let annotation = param.annotation()?;
    let default = param.default()?;
    let annotation_end = source
        .paren_aware_range(annotation.into(), param.as_parameter().into())
        .end();
    equal_member(
        source,
        TextRange::new(param.name().start(), annotation_end),
        default.into(),
        with_default.into(),
        stranding,
    )
    .map(|member| member.through(with_default.end()))
}
