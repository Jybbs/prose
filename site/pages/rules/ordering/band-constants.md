---
caption : "Moves module-level constants into a leading band below the imports and a trailing band below the definitions, and sorts each band."
related : [alphabetize-siblings, group-imports, space-statements, align-equals, miscased-constants, reassigned-constants]
layout  : doc
---

# band-constants

<RuleLayout rule="band_constants">

`band-constants` moves module-level constants into two bands and sorts each, a leading band directly below the imports and a trailing band below the definitions, so a module reads top to bottom as its imports, its leading constants, its definitions, then the constants derived from them.

| Band | Members |
|---|---|
| Leading | a constant whose value reads only imports, builtins, literals, or other leading constants |
| Trailing | a constant that names a function or class defined later in the module |

The rule moves a constant into its band, and each band sorts by `(tier, subcategory, name)`. A constant that reads another band member climbs one evaluation tier, and the tiers open blank-separated sub-bands up to the [`max-tiers`](#max-tiers) cap, so derived values read apart from the primitives they build on. A tier with a single constant sits tight below the tier above and aligns with it through [[align-equals]].

A band carries its own order, whereas [[group-imports]] moves an import into its section and leaves the order within it to [[alphabetize-siblings]]. The split follows what each order costs to get wrong, in that import siblings reorder freely whereas a constant's slot binds every reference to it, so the move is only safe under the evaluation analysis this rule already runs.

Only an evaluation-time reference binds the order, covering a right-hand side, a decorator, a default argument, a base class, and a non-deferred annotation, so a constant a function reads inside its body still joins the leading band. An annotation is deferred under `from __future__ import annotations`, which stores it as a string, and from `target-version` 3.14, which runs it only when something reads it, so under either `LIMIT: Zed = 1` joins the leading band above `class Zed`, and a definition's annotations count at the timing [[alphabetize-siblings]] reads.

<FixtureCards rule="band_constants" cases="annotated_constant_trails_its_type lazy_annotated_constant_leads_its_type stringified_annotated_constant_leads_its_type" />

The deferral the directive brings holds only where [[prune-inert-imports]] would keep the directive once the constants move. Where the order seated under the directive would leave it inert, and no `noqa` comment, `__all__` entry, self-alias, or suppression directive holds it, the rule seats the order the module takes without the directive, so the file settles in one run. A class whose body annotation reads an import below it, beside a constant reaching through an attribute into that import, then keeps both the directive and its place above them.

Several cases pin a constant where the author left it:

- A reassigned name.
- A value naming an unresolved reference.
- A line under a suppression directive or a `# prose: keep` marker.
- A statement a trailing `noqa` comment marks, either bare or naming `E402`, the code the wider ecosystem reports a late import under.
- A row a `\` line join continues.
- A `__lazy_modules__` assignment, which <Tool slug="python" /> reads as it runs each import below it, so it keeps its line above the imports it names.
- Every constant in a reference cycle.

A constant also stays put wherever moving it would change which object a name resolves to while the module runs. That covers:

1. A constant whose own name shadows a builtin some definition above it already reads.
2. A value reaching through an attribute or a subscript into a name a definition above it reads at evaluation time.
3. A value resolving a name against a builtin or an earlier module-scope write that a definition below it rebinds, where a write inside a branch, an import inside a guard, and a `global` write from a call the module makes each count as that earlier binding.

Each case resolves one object before the move and a different one after, without raising, so the constant keeps its slot instead.

A statement reading a dunder the module later rebinds keeps the whole region in source order, because the loader binds every module dunder before the body runs, so placing the rebind above the read would give it the new value. Every other name is unbound until its own statement runs, so a move above a reader can only resolve a reference, never change one.

Only an inert value bands, meaning one that reads names and builds a result (*a literal, a name, an attribute or subscript read, a display or operator expression, or a `lambda`*), whereas an effectful value carries a call, a comprehension, or an `await`, and moving it would reorder that work. `RANDOM_SEED = 42` moves into the leading band whereas `wide_trainer = L.Trainer(**trainer_kwargs)` stays where it is.

A PEP 695 `type` statement reads as inert whatever its value holds, because Python binds the alias's name when the statement runs and evaluates the value only when something reads the alias's `__value__` or calls its `evaluate_value`. A call inside the value (*`type Meters = Annotated[int, Field(ge=0)]`*) pins nothing, and a name the value reads neither lifts the alias a tier nor sends it to the trailing band, so each alias that bands sits in the leading band's base tier and sorts by name ahead of the `SCREAMING_CASE` constants. A statement that reads an alias as the module runs (*`ALL = (Meters, Latitude)`*) still sits a tier below it and takes on every name the alias's value reads, so `VALUE = Scored.__value__` stays below a function that value calls.

A constant the analysis pins for a reassigned or unresolved name, a resolution hazard, or an effectful value still spaces as a member of the band beside it, so its pair with a banded constant sits tight, a tier boundary between them opens one blank line, and a heading standing a blank line above the pinned constant keeps one blank line above it. Every other pinned member keeps the gap the source wrote.

An own-line comment above a member travels with it wherever the rule places it. A lone comment above the first constant or import of a band whose other members carry none reads as the band's heading and stays at the top while the constants sort beneath it. Once another member carries a comment of its own, the first member's comment travels with it too. A comment on the line directly below a member, with a blank line between it and the next member, documents the member above instead, and moves with it as its trailing comment where each takes one line and the joined line fits `code-line-length`, or on the line above it otherwise. A [**section marker**](/rules/ordering/) keeps its slot and divides the module into sections that each band on their own, so a band never crosses one. A notebook has the same reach as a module, with each cell boundary bounding the move.

The move and its spacing settle in one run, so the file reaches its final layout on the first format.

<FixtureConvergence rule="band_constants" case="stacked_comment_blocks_keep_their_blank" />

<template #configuration>

<RuleConfigTable />

The `imports.first-party` list under `[imports]` *(see the [configuration reference](/reference/configuration#imports))* sets which imports the leading band sits below, since a first-party package's imports group with the local-package section.

</template>

<template #facets>

The facets below tune the band without switching it off, whereas `band-constants = false` leaves every constant in place among its neighbors.

### `group-subcategories`

`group-subcategories` clusters each band by subcategory, putting the aliases ahead of the `SCREAMING_CASE` constants and those ahead of the remaining module state. A binding whose name is not `SCREAMING_CASE` sorts as an alias wherever its value names an object already built, a choice through `or` or `and` among such objects included (*`opener = TarFile.open`, `scanstring = c_scanstring or py_scanstring`*). Setting it to `false` sorts on `(tier, name)` alone, so each tier reads as one alphabetical run.

### `max-tiers`

`max-tiers` caps how many evaluation tiers open their own blank-separated sub-band, merging every deeper tier into the last. It defaults to <ConfigDefault rule="band-constants" facet="max-tiers" /> so a band reads as its base plus one derived sub-band, where `1` keeps the whole band together and `false` gives every tier a sub-band of its own.

</template>

</RuleLayout>
