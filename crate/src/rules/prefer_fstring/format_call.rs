//! Rewrites a `str.format()` call as an f-string.

use std::{borrow::Cow, fmt::Write};

use ruff_python_ast::{Expr, ExprCall};
use ruff_python_literal::format::{
    FieldName, FieldNamePart, FieldType, FormatPart, FormatString, FromTemplate,
};

use crate::{
    rules::prefer_fstring::{
        FieldRead, evaluates_in_order,
        field::{Placement, field_text},
        literal::{Template, escape_braces},
    },
    source::Source,
};

/// One argument the call passes.
struct Argument<'src> {
    name: Option<&'src str>,
    value: &'src Expr,
}

/// The call's arguments in source order, positional before keyword,
/// holding the auto-numbering cursor, whether any field has named an
/// explicit index, and the read each field has made.
struct Arguments<'src> {
    auto: usize,
    manual: bool,
    reads: Vec<FieldRead>,
    slots: Vec<Argument<'src>>,
}

impl<'src> Arguments<'src> {
    /// Collects the call's arguments, `None` when it carries no
    /// argument or a `**` expansion.
    fn read(call: &'src ExprCall) -> Option<Self> {
        let slots = call
            .arguments
            .args
            .iter()
            .map(|value| Some(Argument { name: None, value }))
            .chain(call.arguments.keywords.iter().map(|keyword| {
                Some(Argument {
                    name: Some(keyword.arg.as_ref()?.as_str()),
                    value: &keyword.value,
                })
            }))
            .collect::<Option<Vec<_>>>()?;
        (!slots.is_empty()).then_some(Self {
            auto: 0,
            manual: false,
            reads: Vec::new(),
            slots,
        })
    }

    /// True when every argument is read by at least one field and the
    /// fields evaluate the arguments in the call's order.
    fn read_whole_in_order(&self) -> bool {
        let values: Vec<&Expr> = self.slots.iter().map(|slot| slot.value).collect();
        evaluates_in_order(&values, &self.reads)
    }

    /// The argument `field` names, recording the read, `converted` where
    /// the field names a conversion and `formatted` where it carries a
    /// format spec. `None` covers a field naming no argument, a numbered
    /// field reaching a keyword argument, and a template mixing automatic
    /// numbering with explicit indices, which `str.format` rejects.
    fn slot(
        &mut self,
        field: &FieldName,
        converted: bool,
        formatted: bool,
    ) -> Option<&Argument<'src>> {
        let index = match &field.field_type {
            FieldType::Auto => {
                self.auto += 1;
                self.auto - 1
            }
            FieldType::Index(index) => {
                self.manual = true;
                *index
            }
            FieldType::Keyword(name) => self
                .slots
                .iter()
                .position(|slot| slot.name == Some(name.as_str()))?,
        };
        if self.manual && self.auto > 0 {
            return None;
        }
        let slot = self.slots.get(index)?;
        if slot.name.is_some() && matches!(field.field_type, FieldType::Auto | FieldType::Index(_))
        {
            return None;
        }
        self.reads.push(FieldRead {
            accessed: !field.parts.is_empty(),
            converted,
            formatted,
            index,
        });
        Some(slot)
    }
}

/// The f-string text `call` rewrites to, `None` wherever the two forms
/// would not render alike.
pub(super) fn rewritten(source: &Source, call: &ExprCall) -> Option<String> {
    let attribute = call.func.as_attribute_expr()?;
    if attribute.attr.as_str() != "format" {
        return None;
    }
    let template = Template::read(source, attribute.value.as_string_literal_expr()?)?;
    let mut arguments = Arguments::read(call)?;
    let parsed = if template.raw() {
        FormatString::from_raw_str(template.body)
    } else {
        FormatString::from_str(template.body)
    }
    .ok()?;
    if !parsed
        .format_parts
        .iter()
        .any(|part| matches!(part, FormatPart::Field { .. }))
    {
        return None;
    }
    let mut body = String::with_capacity(template.body.len());
    for part in &parsed.format_parts {
        match part {
            FormatPart::Literal(text) => body.push_str(&escape_braces(text, template.raw())),
            FormatPart::Field {
                field_name,
                conversion_spec,
                format_spec,
            } => {
                body.push('{');
                let formatted = !format_spec.is_empty();
                body.push_str(&rendered(
                    source,
                    &mut arguments,
                    field_name,
                    conversion_spec.is_some(),
                    formatted,
                )?);
                if let Some(conversion) = conversion_spec {
                    if !matches!(conversion, 'a' | 'r' | 's') {
                        return None;
                    }
                    let _ = write!(body, "!{conversion}");
                }
                if formatted {
                    if format_spec.contains('{') {
                        return None;
                    }
                    let _ = write!(body, ":{format_spec}");
                }
                body.push('}');
            }
        }
    }
    arguments
        .read_whole_in_order()
        .then(|| template.wrap(&body))
}

/// The value text and trailing accessors the field named `field_name`
/// renders, `converted` where a conversion follows them and `formatted`
/// where a format spec does, `None` wherever the rewrite would not
/// render alike.
fn rendered<'src>(
    source: &'src Source,
    arguments: &mut Arguments,
    field_name: &str,
    converted: bool,
    formatted: bool,
) -> Option<Cow<'src, str>> {
    let field = FieldName::parse(field_name).ok()?;
    let slot = arguments.slot(&field, converted, formatted)?;
    if field.parts.is_empty() {
        return field_text(source, slot.value, Placement::Whole);
    }
    let mut text = field_text(source, slot.value, Placement::Accessed)?.into_owned();
    for part in &field.parts {
        match part {
            FieldNamePart::Attribute(name) => {
                let _ = write!(text, ".{name}");
            }
            FieldNamePart::Index(index) => {
                let _ = write!(text, "[{index}]");
            }
            FieldNamePart::StringIndex(_) => return None,
        }
    }
    Some(Cow::Owned(text))
}
