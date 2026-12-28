//! Rewrites a printf-style `%` interpolation as an f-string.

use std::{borrow::Cow, str::FromStr};

use ruff_python_ast::{DictItem, Expr, ExprBinOp, ExprDict, Operator};
use ruff_python_literal::cformat::{
    CFormatConversion, CFormatPart, CFormatSpec, CFormatString, CFormatType,
};
use ruff_python_stdlib::identifiers::is_identifier;
use rustc_hash::FxHashMap;

use crate::{
    rules::prefer_fstring::{
        FieldRead, evaluates_in_order,
        field::{Placement, field_text},
        literal::{Template, escape_braces},
        spec::suffix,
    },
    source::Source,
};

/// The f-string text `binop` rewrites to, `None` wherever the two forms
/// would not render alike.
pub(super) fn rewritten(source: &Source, binop: &ExprBinOp) -> Option<String> {
    if binop.op != Operator::Mod {
        return None;
    }
    let template = Template::read(source, binop.left.as_string_literal_expr()?)?;
    let parsed = CFormatString::from_str(template.body).ok()?;
    let specs: Vec<&CFormatSpec> = parsed
        .iter()
        .filter_map(|(_, part)| match part {
            CFormatPart::Spec(spec) => Some(spec),
            CFormatPart::Literal(_) => None,
        })
        .collect();
    if specs.is_empty() {
        return None;
    }
    let mut values = bind(source, &specs, &binop.right)?.into_iter();
    let mut body = String::with_capacity(template.body.len());
    for (_, part) in parsed.iter() {
        match part {
            CFormatPart::Literal(text) => body.push_str(&escape_braces(text, template.raw())),
            CFormatPart::Spec(spec) => {
                body.push('{');
                body.push_str(&values.next().expect("bind yields one value per spec"));
                body.push_str(&suffix(spec)?);
                body.push('}');
            }
        }
    }
    Some(template.wrap(&body))
}

/// The rendered value each spec reads, in spec order, `None` wherever
/// the right-hand side does not settle which value each spec reads.
///
/// A tuple literal binds by position and a dict literal of identifier
/// keys binds by name, and a lone spec also reads a literal right-hand
/// side. Every other shape declines.
fn bind<'src>(
    source: &'src Source,
    specs: &[&CFormatSpec],
    right: &Expr,
) -> Option<Vec<Cow<'src, str>>> {
    let all_keyed = specs.iter().all(|spec| spec.mapping_key.is_some());
    let none_keyed = specs.iter().all(|spec| spec.mapping_key.is_none());
    match right {
        Expr::Dict(dict) if all_keyed => bind_dict(source, specs, dict),
        Expr::Tuple(tuple) if none_keyed && tuple.elts.len() == specs.len() => {
            let values: Vec<&Expr> = tuple.elts.iter().collect();
            let reads: Vec<FieldRead> = specs.iter().copied().enumerate().map(read).collect();
            rendered_fields(source, &values, &reads)
        }
        _ if none_keyed && right.is_literal_expr() => {
            let &[spec] = specs else { return None };
            rendered_fields(source, &[right], &[read((0, spec))])
        }
        _ => None,
    }
}

/// Binds each spec to the entry its mapping key names, `None` unless
/// every entry has a distinct identifier key.
fn bind_dict<'src>(
    source: &'src Source,
    specs: &[&CFormatSpec],
    dict: &ExprDict,
) -> Option<Vec<Cow<'src, str>>> {
    let mut entries: FxHashMap<&str, usize> = FxHashMap::default();
    for (index, DictItem { key, .. }) in dict.items.iter().enumerate() {
        let name = key.as_ref()?.as_string_literal_expr()?.value.to_str();
        if !is_identifier(name) || entries.insert(name, index).is_some() {
            return None;
        }
    }
    let reads = specs
        .iter()
        .map(|&spec| {
            let index = *entries.get(spec.mapping_key.as_deref()?)?;
            Some(read((index, spec)))
        })
        .collect::<Option<Vec<FieldRead>>>()?;
    let values: Vec<&Expr> = dict.items.iter().map(|item| &item.value).collect();
    rendered_fields(source, &values, &reads)
}

/// The read `spec` makes of the value at `index`. Every spec but a
/// string conversion carries a format spec into its field, and `%r` and
/// `%a` each carry a conversion.
fn read((index, spec): (usize, &CFormatSpec)) -> FieldRead {
    FieldRead {
        accessed: false,
        converted: matches!(
            spec.format_type,
            CFormatType::String(CFormatConversion::Ascii | CFormatConversion::Repr)
        ),
        formatted: !matches!(spec.format_type, CFormatType::String(_)),
        index,
    }
}

/// The value each of `reads` names rendered as a replacement field,
/// `None` when any one of them cannot be carried or the fields would not
/// evaluate `values` as the interpolation does.
fn rendered_fields<'src>(
    source: &'src Source,
    values: &[&Expr],
    reads: &[FieldRead],
) -> Option<Vec<Cow<'src, str>>> {
    if !evaluates_in_order(values, reads) {
        return None;
    }
    reads
        .iter()
        .map(|read| field_text(source, values[read.index], Placement::Whole))
        .collect()
}
