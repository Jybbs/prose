---
caption : "Removes a collection constructor wrapped around a literal, comprehension, or generator that already builds that collection, and replaces a comprehension that copies its input unchanged with the constructor call."
related : [reflow-collections, reflow-parentheses]
layout  : doc
---

# simplify-comprehensions

<RuleLayout rule="simplify_comprehensions">

`simplify-comprehensions` removes the layer that does no work, so a constructor wrapped around a literal, a comprehension, or a generator is replaced by the form underneath it, and `set([row.width for row in rows])` reads `{row.width for row in rows}`. `set([x for x in xs])` builds a list, throws it away, and builds a set from it, and the reader unwinds two constructions to reach one value, so that call reads `set(xs)`. `dict()` becomes `{}`, `tuple([1])` becomes `(1,)`, and `dict(alpha=1)` becomes `{"alpha": 1}`.

The brace form is written only where it is unambiguous. An empty `set()` stays a call because `{}` names an empty dict rather than an empty set, so `set([])` becomes `set()` and never `{}`. A `dict(...)` call becomes the brace form only where its argument carries key-value pairs a literal or a dict comprehension can express, so `dict(**defaults)` and `dict(defaults, extra=1)` stay as written.

Each keyword of a `dict(...)` call sets where its key falls in the mapping's iteration order, so the literal the call becomes sorts only where every use of it is a lookup, the test [[alphabetize-siblings]] applies to every dict literal. A call bound to a name the module only subscripts sorts its keys as it becomes a literal, whereas one whose name `list()` reads keeps the keyword order, and the `sort-dict-keys` facet and `# prose: keep` still decline the sort outright.

<FixtureCards rule="simplify_comprehensions" cases="keyword_call_sorts_only_as_a_lookup" />

A comprehension whose element repeats the one name its target binds spells a copy, so `[row for row in rows]` becomes `list(rows)`, whereas `[(key, value) for key, value in rows]` stays as written, because it builds a new tuple from each row. A guard or a second generator makes the comprehension do work no constructor call does, and both forms stay as written. Where a wrapper and a copy meet, the rewrite settles in one step, so `list(row for row in rows)` becomes `list(rows)` directly rather than passing through an intermediate comprehension. It stops short of `list(list(rows))`, since a doubled constructor reads no better than the comprehension it would replace. An f-string or t-string replacement field is not visited, so a call written inside one keeps whatever form its author gave it.

A dict comprehension unpacking pairs is rewritten only where the result and any exception stay the same:

- `{key: value for key, value in [[first, 1], [second, 2]]}` becomes `dict([[first, 1], [second, 2]])`, because each member is written out as a list or a tuple
- `{key: value for key, value in rows}` stays as written, because `dict()` copies the entries of a mapping whereas the comprehension unpacks each of its keys, and a plain name may hold a mapping
- `{key: value for key, value in [row]}` stays as written, because `dict()` reads `row` to its end whereas the comprehension stops at a third value, so a generator that fails late raises only under `dict()`
- `{__key: _Table__key for __key, _Table__key in [[1, 2]]}` stays as written, because Python reads `__key` as `_Table__key` inside `class Table`, per [private name mangling](https://docs.python.org/3/reference/expressions.html#private-name-mangling), which leaves both targets binding one variable

A constructor call around a list or a generator is held to the same test, because assigning each member to the loop's target can raise an exception of its own. A plain name such as `row` never does, so `dict([(row.key, row.width) for row in rows])` becomes `{row.key: row.width for row in rows}`, whereas a target that unpacks a row, or assigns an attribute or a subscript, keeps the call:

- `dict([(key, value) for key, value in rows])` and `set([(key, value) for key, value in rows])` stay as written, because the list unpacks every row before the call hashes the first one
- `dict((key, value) for key, value in rows)` stays as written, because a `StopIteration` raised while a row unpacks leaves a generator as a `RuntimeError`, per [PEP 479](https://peps.python.org/pep-0479/), and leaves a comprehension unchanged
- `dict((key, value) for key, value in [[first, 1], [second, 2]])` becomes `dict([[first, 1], [second, 2]])`, because unpacking a list or a tuple never raises `StopIteration`
- `dict({key: value for key, value in rows})` and `list([(key, value) for key, value in rows])` lose the call, because each argument already builds the collection the call copies

A generator of pairs also stays a generator wherever it can run code of its own, because that code can raise the `StopIteration` that only a generator turns into a `RuntimeError`. The call is removed only where the generator has one `for` clause and no filter, and each pair holds nothing but names, literals, and lists, tuples, or literal-keyed dicts of those. `dict((row, total) for row in rows)` therefore becomes `{row: total for row in rows}`, whereas these stay as written:

- `dict((row, next(steps)) for row in rows)`, because the call can raise
- `dict((row.key, row.width) for row in rows)`, because an attribute can be a property
- `dict((row, -row) for row in rows)`, because an operator runs a method of its operand
- `dict((row, total) for row in rows if row)`, because a filter runs the `__bool__` of what it tests

`{key: value for key, value in ((row, next(steps)) for row in rows)}` becomes `dict((row, next(steps)) for row in rows)`, which keeps the generator that runs the call.

<FixtureCards rule="simplify_comprehensions" cases="pair_generator_running_code_stays_a_generator" />

`set`, `dict`, `list`, and `tuple` are builtins a module is free to rebind, and a rebound name no longer names the constructor. A module that binds any of the four to something of its own therefore keeps every call to that name exactly as written, while the other three still collapse.

</RuleLayout>
