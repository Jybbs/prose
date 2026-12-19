//! Header-only reparse-and-compare for compound statements whose spliced
//! range sits strictly inside a header ahead of the suite colon. Each
//! clause body and every sibling clause is stubbed to `pass`, so the
//! oracle parses and compares only the header AST rather than an entire
//! compound body.

use ruff_python_ast::{
    Arguments, Decorator, ExceptHandler, Expr, Parameter, ParameterWithDefault, Parameters, Stmt,
    TypeParam, TypeParams, WithItem,
    comparable::{ComparableExpr, ComparableKeyword, ComparablePattern},
    token::TokenKind,
};
use ruff_python_parser::parse_module;
use ruff_python_trivia::indentation_at_offset;
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::source::Source;

/// Reports whether splicing `range` inside `stmt`'s header through
/// `splice` preserves that header's AST when its suite is stubbed to
/// `pass`, or `None` when `stmt` is not a compound statement whose
/// header strictly precedes its suite colon or whose indentation cannot
/// be reconstructed as a standalone suite.
pub(super) fn header_preserved(
    source: &Source,
    stmt: &Stmt,
    range: TextRange,
    splice: impl FnOnce(TextRange) -> Option<String>,
) -> Option<bool> {
    match stmt {
        Stmt::ClassDef(class) => {
            let body = class.body.first()?;
            let indent = line_indent(source, class.start())?;
            let (header, stub) =
                header_and_stub(source, class.start(), body.start(), range, indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(indent, &format!("{spliced}{stub}"));
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::ClassDef(other))
                    if is_pass_body(&other.body)
                        && other.name.as_str() == class.name.as_str()
                        && decorators_equal(&other.decorator_list, &class.decorator_list)
                        && type_params_equal(other.type_params.as_deref(), class.type_params.as_deref())
                        && arguments_equal(other.arguments.as_deref(), class.arguments.as_deref())
            ))
        }
        Stmt::For(for_stmt) => {
            let body = for_stmt.body.first()?;
            let indent = line_indent(source, for_stmt.start())?;
            let (header, stub) =
                header_and_stub(source, for_stmt.start(), body.start(), range, indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(indent, &format!("{spliced}{stub}"));
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::For(other))
                    if is_pass_body(&other.body)
                        && other.orelse.is_empty()
                        && other.is_async == for_stmt.is_async
                        && ComparableExpr::from(&*other.target) == ComparableExpr::from(&*for_stmt.target)
                        && ComparableExpr::from(&*other.iter) == ComparableExpr::from(&*for_stmt.iter)
            ))
        }
        Stmt::FunctionDef(func) => {
            let body = func.body.first()?;
            let indent = line_indent(source, func.start())?;
            let (header, stub) =
                header_and_stub(source, func.start(), body.start(), range, indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(indent, &format!("{spliced}{stub}"));
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::FunctionDef(other))
                    if is_pass_body(&other.body)
                        && other.is_async == func.is_async
                        && other.name.as_str() == func.name.as_str()
                        && decorators_equal(&other.decorator_list, &func.decorator_list)
                        && type_params_equal(other.type_params.as_deref(), func.type_params.as_deref())
                        && parameters_equal(&other.parameters, &func.parameters)
                        && opt_expr_equal(other.returns.as_deref(), func.returns.as_deref())
            ))
        }
        Stmt::If(if_stmt) => {
            if let Some(body) = if_stmt.body.first()
                && let Some(indent) = line_indent(source, if_stmt.start())
                && let Some((header, stub)) =
                    header_and_stub(source, if_stmt.start(), body.start(), range, indent)
            {
                let spliced = splice(header)?;
                let parsed = parse_at_indent(indent, &format!("{spliced}{stub}"));
                return Some(matches!(
                    parsed.as_ref(),
                    Some(Stmt::If(other))
                        if is_pass_body(&other.body)
                            && other.elif_else_clauses.is_empty()
                            && ComparableExpr::from(&*other.test) == ComparableExpr::from(&*if_stmt.test)
                ));
            }
            let clause = if_stmt
                .elif_else_clauses
                .iter()
                .find(|clause| clause.test.is_some() && clause.range().contains_range(range))?;
            let body = clause.body.first()?;
            let indent = line_indent(source, clause.start())?;
            let (header, stub) =
                header_and_stub(source, clause.start(), body.start(), range, indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(indent, &format!("if 1: pass\n{indent}{spliced}{stub}"));
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::If(other))
                    if is_pass_body(&other.body)
                        && matches!(
                            other.elif_else_clauses.as_slice(),
                            [other_clause]
                                if is_pass_body(&other_clause.body)
                                    && opt_expr_equal(other_clause.test.as_ref(), clause.test.as_ref())
                        )
            ))
        }
        Stmt::Match(match_stmt) => {
            let first_case = match_stmt.cases.first()?;
            if let Some(header) = header_span(source, match_stmt.start(), first_case.start(), range)
            {
                let indent = line_indent(source, match_stmt.start())?;
                let case_indent = line_indent(source, first_case.start())
                    .filter(|s| s.len() > indent.len() && s.starts_with(indent))?;
                let spliced = splice(header)?;
                let parsed =
                    parse_at_indent(indent, &format!("{spliced}\n{case_indent}case _: pass"));
                return Some(matches!(
                    parsed.as_ref(),
                    Some(Stmt::Match(other))
                        if other.cases.len() == 1
                            && is_pass_body(&other.cases[0].body)
                            && ComparableExpr::from(&*other.subject)
                                == ComparableExpr::from(&*match_stmt.subject)
                ));
            }
            let case = match_stmt
                .cases
                .iter()
                .find(|case| case.range().contains_range(range))?;
            let body = case.body.first()?;
            let stmt_indent = line_indent(source, match_stmt.start())?;
            let case_indent = line_indent(source, case.start())
                .filter(|s| s.len() > stmt_indent.len() && s.starts_with(stmt_indent))?;
            let (header, stub) =
                header_and_stub(source, case.start(), body.start(), range, case_indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(
                stmt_indent,
                &format!("match 1:\n{case_indent}{spliced}{stub}"),
            );
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::Match(other))
                    if matches!(
                        other.cases.as_slice(),
                        [other_case]
                            if is_pass_body(&other_case.body)
                                && ComparablePattern::from(&other_case.pattern)
                                    == ComparablePattern::from(&case.pattern)
                                && opt_expr_equal(other_case.guard.as_deref(), case.guard.as_deref())
                    )
            ))
        }
        Stmt::Try(try_stmt) => {
            let handler = try_stmt.handlers.iter().find_map(|handler| {
                let ExceptHandler::ExceptHandler(inner) = handler;
                inner.range().contains_range(range).then_some(inner)
            })?;
            let body = handler.body.first()?;
            let indent = line_indent(source, handler.start())?;
            let (header, stub) =
                header_and_stub(source, handler.start(), body.start(), range, indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(indent, &format!("try: pass\n{indent}{spliced}{stub}"));
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::Try(other))
                    if is_pass_body(&other.body)
                        && other.is_star == try_stmt.is_star
                        && other.orelse.is_empty()
                        && other.finalbody.is_empty()
                        && matches!(
                            other.handlers.as_slice(),
                            [ExceptHandler::ExceptHandler(other_handler)]
                                if is_pass_body(&other_handler.body)
                                    && opt_expr_equal(
                                        other_handler.type_.as_deref(),
                                        handler.type_.as_deref(),
                                    )
                                    && other_handler.name.as_deref() == handler.name.as_deref()
                        )
            ))
        }
        Stmt::While(while_stmt) => {
            let body = while_stmt.body.first()?;
            let indent = line_indent(source, while_stmt.start())?;
            let (header, stub) =
                header_and_stub(source, while_stmt.start(), body.start(), range, indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(indent, &format!("{spliced}{stub}"));
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::While(other))
                    if is_pass_body(&other.body)
                        && other.orelse.is_empty()
                        && ComparableExpr::from(&*other.test)
                            == ComparableExpr::from(&*while_stmt.test)
            ))
        }
        Stmt::With(with_stmt) => {
            let body = with_stmt.body.first()?;
            let indent = line_indent(source, with_stmt.start())?;
            let (header, stub) =
                header_and_stub(source, with_stmt.start(), body.start(), range, indent)?;
            let spliced = splice(header)?;
            let parsed = parse_at_indent(indent, &format!("{spliced}{stub}"));
            Some(matches!(
                parsed.as_ref(),
                Some(Stmt::With(other))
                    if is_pass_body(&other.body)
                        && other.is_async == with_stmt.is_async
                        && with_items_equal(&other.items, &with_stmt.items)
            ))
        }
        _ => None,
    }
}

/// True where two optional call/class argument lists match structurally.
fn arguments_equal(left: Option<&Arguments>, right: Option<&Arguments>) -> bool {
    let left_args = left.map_or(&[][..], |a| a.args.as_slice());
    let right_args = right.map_or(&[][..], |a| a.args.as_slice());
    let left_keywords = left.map_or(&[][..], |a| a.keywords.as_slice());
    let right_keywords = right.map_or(&[][..], |a| a.keywords.as_slice());
    left_args
        .iter()
        .map(ComparableExpr::from)
        .eq(right_args.iter().map(ComparableExpr::from))
        && left_keywords
            .iter()
            .map(ComparableKeyword::from)
            .eq(right_keywords.iter().map(ComparableKeyword::from))
}

/// True where two decorator lists match structurally.
fn decorators_equal(left: &[Decorator], right: &[Decorator]) -> bool {
    left.iter()
        .map(|d| ComparableExpr::from(&d.expression))
        .eq(right.iter().map(|d| ComparableExpr::from(&d.expression)))
}

/// The header range `[header_start, colon.end()]` and its `pass` stub
/// suffix for a compound clause at `indent` whose first body statement
/// begins at `body_start`, or `None` when `range` does not end before
/// the colon or the body's indentation is not strictly deeper than
/// `indent` (for example after a backslash line continuation).
fn header_and_stub(
    source: &Source,
    header_start: TextSize,
    body_start: TextSize,
    range: TextRange,
    indent: &str,
) -> Option<(TextRange, String)> {
    let header = header_span(source, header_start, body_start, range)?;
    let stub = if source.same_line(header.end(), body_start) {
        " pass".to_owned()
    } else {
        let body_indent = line_indent(source, body_start)
            .filter(|s| s.len() > indent.len() && s.starts_with(indent))?;
        format!("\n{body_indent}pass")
    };
    Some((header, stub))
}

/// The range `[header_start, colon.end()]` ending at the suite colon
/// ahead of `body_start`, provided `range` sits strictly inside
/// `[header_start, colon.start()]`.
fn header_span(
    source: &Source,
    header_start: TextSize,
    body_start: TextSize,
    range: TextRange,
) -> Option<TextRange> {
    if range.start() < header_start || range.end() > body_start {
        return None;
    }
    let colon = source
        .tokens()
        .in_range(TextRange::new(header_start, body_start))
        .iter()
        .rfind(|token| token.kind() == TokenKind::Colon)?;
    (range.end() <= colon.start()).then(|| TextRange::new(header_start, colon.end()))
}

/// True where `body` is a single `pass` statement.
fn is_pass_body(body: &[Stmt]) -> bool {
    matches!(body, [Stmt::Pass(_)])
}

/// The horizontal spaces and tabs leading `offset`'s physical line,
/// `Some("")` at column zero, and `None` when non-whitespace text
/// precedes `offset` on its line.
fn line_indent(source: &Source, offset: TextSize) -> Option<&str> {
    indentation_at_offset(offset, source.text())
        .filter(|indent| indent.bytes().all(|byte| matches!(byte, b' ' | b'\t')))
}

/// True where two optional expressions match structurally.
fn opt_expr_equal(left: Option<&Expr>, right: Option<&Expr>) -> bool {
    left.map(ComparableExpr::from) == right.map(ComparableExpr::from)
}

/// True where two optional parameters match structurally.
fn opt_param_equal(left: Option<&Parameter>, right: Option<&Parameter>) -> bool {
    match (left, right) {
        (Some(a), Some(b)) => param_equal(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// True where two parameter declarations match structurally.
fn param_equal(left: &Parameter, right: &Parameter) -> bool {
    left.name.as_str() == right.name.as_str()
        && opt_expr_equal(left.annotation.as_deref(), right.annotation.as_deref())
}

/// True where two parameter-with-default slices match structurally.
fn params_with_default_equal(
    left: &[ParameterWithDefault],
    right: &[ParameterWithDefault],
) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            param_equal(&a.parameter, &b.parameter)
                && opt_expr_equal(a.default.as_deref(), b.default.as_deref())
        })
}

/// True where two function parameter lists match structurally.
fn parameters_equal(left: &Parameters, right: &Parameters) -> bool {
    params_with_default_equal(&left.posonlyargs, &right.posonlyargs)
        && params_with_default_equal(&left.args, &right.args)
        && opt_param_equal(left.vararg.as_deref(), right.vararg.as_deref())
        && params_with_default_equal(&left.kwonlyargs, &right.kwonlyargs)
        && opt_param_equal(left.kwarg.as_deref(), right.kwarg.as_deref())
}

/// Parses `statement_src` at `indent`, wrapping non-empty indentation
/// under an `if 1:` header, and returns its single parsed statement.
fn parse_at_indent(indent: &str, statement_src: &str) -> Option<Stmt> {
    if indent.is_empty() {
        let mut parsed = parse_module(statement_src).ok()?.into_syntax().body;
        return (parsed.len() == 1).then(|| parsed.pop()).flatten();
    }
    let mut parsed = parse_module(&format!("if 1:\n{indent}{statement_src}"))
        .ok()?
        .into_syntax()
        .body;
    if parsed.len() != 1 {
        return None;
    }
    let Stmt::If(mut outer) = parsed.pop()? else {
        return None;
    };
    if !outer.elif_else_clauses.is_empty() || outer.body.len() != 1 {
        return None;
    }
    outer.body.pop()
}

/// True where two optional PEP 695 type-parameter lists match
/// structurally.
fn type_params_equal(left: Option<&TypeParams>, right: Option<&TypeParams>) -> bool {
    let a = left.map_or(&[][..], |t| t.type_params.as_slice());
    let b = right.map_or(&[][..], |t| t.type_params.as_slice());
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (TypeParam::TypeVar(x), TypeParam::TypeVar(y)) => {
                x.name.as_str() == y.name.as_str()
                    && opt_expr_equal(x.bound.as_deref(), y.bound.as_deref())
                    && opt_expr_equal(x.default.as_deref(), y.default.as_deref())
            }
            (TypeParam::TypeVarTuple(x), TypeParam::TypeVarTuple(y)) => {
                x.name.as_str() == y.name.as_str()
                    && opt_expr_equal(x.default.as_deref(), y.default.as_deref())
            }
            (TypeParam::ParamSpec(x), TypeParam::ParamSpec(y)) => {
                x.name.as_str() == y.name.as_str()
                    && opt_expr_equal(x.default.as_deref(), y.default.as_deref())
            }
            _ => false,
        })
}

/// True where two `with`-item slices match structurally.
fn with_items_equal(left: &[WithItem], right: &[WithItem]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            ComparableExpr::from(&a.context_expr) == ComparableExpr::from(&b.context_expr)
                && opt_expr_equal(a.optional_vars.as_deref(), b.optional_vars.as_deref())
        })
}
