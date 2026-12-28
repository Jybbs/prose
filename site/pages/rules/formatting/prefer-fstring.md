---
caption : "Converts printf-style `%` interpolation and `str.format()` calls to f-strings wherever both forms render the same text."
related : [normalize-literals, stack-adjacent-strings, modernize-annotations]
layout  : doc
---

# prefer-fstring

<RuleLayout rule="prefer_fstring">

`prefer-fstring` converts a `%`-formatted template or a `str.format()` call to the f-string that puts each expression inline where it renders, so `"%s=%s" % (key, value)` reads `f"{key}={value}"`.

Both facets read [`target-version`](/reference/configuration#top-level-keys) and neither runs until it names Python **3.6** or higher, the release that added f-strings. A project with no `target-version` set keeps every template as written.

## Templates Left as Written

The rewrite is written only where both forms render the same text, so several kinds of template stay as written.

The `%` operator has semantics a replacement field does not reproduce, so these templates stay:

1. A bare right-hand side, because `value` may be a one-element tuple that `%` unpacks and a replacement field does not.
2. A `%d`, `%i`, or `%u`, because it truncates a float where `{:d}` raises.
3. A `%c`, because it maps an ordinal.
4. A width or precision on `%s`, since the width renders `None` where `{:8}` raises and the precision cuts the rendered text where `{:.3}` measures the value itself.

An argument no field reads keeps the whole call as written, because removing it would remove its evaluation. An argument two fields read keeps the call unless it is a name or a literal, since the call evaluates it once where the fields would evaluate it twice, and even an attribute read such as `row.total` can run a property.

A template evaluates every value before it renders the first field, whereas an f-string renders each field before it evaluates the next. Names and literals convert in any order, so `"{1}{0}".format(key, value)` reads `f"{value}{key}"`. Any other value can change what a name holds or mutate the object behind it, so a template converts with at most one such value, read once, and with nothing but literals ahead of it in the arguments and in the fields:

- `"{} {}".format(items.pop(), items)` converts, because the call runs first in both forms
- `"{} {}".format(items, items.pop())` stays as written, because the f-string would render `items` before the call shortens it
- `"{0}{1}{0}".format(key, next(it))` stays as written, because `next(it)` can rebind `key` between the two reads
- `"{} {}".format(row.name, row.total)` stays as written, because reading `row.total` can run a property that changes what `row.name` returned
- `"{1}{0}".format(next(it), next(it))` and `"%(b)s%(a)s" % {"a": next(it), "b": next(it)}` stay as written, because the f-string would evaluate the second `next(it)` first
- `"{0:d}{1}".format(1.5, next(it))` stays as written, because the format spec raises `ValueError` and the f-string would raise it before the call runs

<Fixture rule="prefer_fstring" case="a_repeated_effectful_argument_holds" />

Where that one value carries a conversion or a format spec, only literals follow it in the fields. A spec runs the value's own `__format__`, and `!r` or `%r` runs its `__repr__`, either of which can rebind a name the f-string has yet to read. `"{:>3}{}".format(next(it), total)` and `"%(a)r%(b)s" % {"a": next(it), "b": total}` therefore stay as written, whereas `"{:>3}{}".format(next(it), 10)` converts.

<Fixture rule="prefer_fstring" case="a_format_spec_ahead_of_a_name_holds" />

An attribute or index inside a field can run a property or a `__getitem__`, and a template reads it only after it has evaluated every value. A template therefore converts only where nothing but literals follows its first such lookup, so `"{}: {.total}".format(key, row)` reads `f"{key}: {row.total}"`, whereas `"{0.first} {0.last}".format(row)` stays as written.

<Fixture rule="prefer_fstring" case="a_lookup_ahead_of_another_value_holds" />

A value the field itself cannot carry keeps the template too, covering a quote matching the delimiter the f-string opens with, a backslash, a line break, and a brace, which are the bounds every Python version accepts. A comment anywhere inside the template or the call keeps it as well, since an f-string has no place for one. A rewrite keeps the template too where its line would run past the budget with every rewrite on that line in place and the padding [[strip-stranded-padding]] removes already gone, because no layout rule reaches inside an f-string to wrap it back.

[[reflow-calls]], [[reflow-signatures]], and [[reflow-collections]] measure each template this rule converts at the width of its f-string, so a construct that fits on one row once converted lands on that row in the same pass.

<Fixture rule="composition" case="hung_entry_measures_its_template_as_an_fstring" />

<template #facets>

Both facets build the same replacement field, so a conversion and a format spec pass through unchanged wherever the f-string grammar matches the template's. The printf flags translate to their format-spec counterparts, so `-` reads as `<`.

### `rewrite-percent`

`rewrite-percent` converts a template the `%` operator formats, reading the template's specs in order and pairing each one with the value it renders. A tuple literal binds by position, a dict literal of identifier-shaped string keys binds by name through the parenthesized mapping key, and a lone spec also reads a literal right-hand side.

<Fixture rule="prefer_fstring" case="mapping_keys_bind_by_name" />

### `rewrite-str-format`

`rewrite-str-format` converts a `str.format()` call, resolving each field against the call's arguments, covering the automatic numbering of an empty field, an explicit index, and a keyword name, and it keeps any attribute or index the field name spelled attached to the value inline.

<Fixture rule="prefer_fstring" case="attribute_and_index_parts_follow_the_value" />

</template>

</RuleLayout>
