---
consumedBy: [cli, wasm]
consumes: [edit, rule-id, source, suppression-map]
layer: orchestration
stability: public
summary: "Runs the registered rules in a fixed order, splicing each batch of independent rules in one pass and reparsing between batches, and returns the rewritten source with its diagnostics or the rules that still edit it."
tagline: deterministic rule runner
---

# The `Pipeline` Type

<PrimitiveLayout primitive="pipeline">

*Pipeline* is the value `prose format` and `prose check` build and run. It carries the registered rules in their canonical order and reads them in a few ways. `run` splices the edits of each batch of consecutive rules the registry declares independent into a fresh buffer in one pass, reparses between batches so every later rule reads a settled AST, repeats the rules until none edits, and returns the final [[source]] beside its diagnostics and the set of rules that edited. `diagnose` collects every rule's findings against the source as written, for reporting. `settle_report` reads a buffer a run has already produced and names what still changes it, and `unsettled` returns the first part of that report alone.

## Public Surface

`Pipeline` is fully public, so a downstream Rust consumer builds one through the entry points below, runs it against a [[source]], and reads the returned text and diagnostics. `Pipeline` is `Send + Sync`, so one instance can be shared across `rayon` workers through `Arc`, and the same instance can drive many `run` calls in sequence, because `run` takes `&self` and consumes only the `Source` passed in.

### Constructors

1. `Pipeline::empty() -> Self` returns a pipeline with no rules, for tests or a caller building its own rule set.
2. `Pipeline::with_defaults(config: &Config) -> Self` builds the canonical pipeline from every rule whose `enabled` flag is set in `[tool.prose]`. The `prose server` formatting and diagnostics paths and the WebAssembly bindings call this, and the CLI reaches the same set through `with_filters` with no flags.
3. `Pipeline::with_filters(config: &Config, select: &[RuleId], ignore: &[RuleId]) -> Self` applies the CLI's `--select` and `--ignore` semantics. A non-empty `select` replaces the configured-enabled set, an empty `select` falls back to it, and `ignore` subtracts from that base, giving `select - ignore`.
4. `Pipeline::for_rule(name: &str, config: &Config) -> Option<Self>` builds a single-rule pipeline, for isolating one rule's diagnostics and for the exact-rule path of `prose check --select <rule>`. Returns `None` for an unrecognized slug.
5. `Pipeline::sharing(self, sharing: Sharing) -> Self` sets which rules a run lets share one splice and one parse. `Sharing::Declared`, the default, follows the registry's shared-splice column. `Sharing::Never` reparses after every editing rule, which is the run the subset probe measures a batched pair against. `Sharing::Always` batches every rule and reports a batch the reparse rejects as `PipelineError::Batch`, which is how the probe tests whether a pair's edits are independent.
6. `Pipeline::trips(self, most: usize) -> Self` sets how many trips through the rules a run takes at most, eight unless set. The fixture harness and the corpus sweep set one, so a rule that leaves its own output for a second trip fails there rather than settling unseen.

### Enumeration

`Pipeline::known_ids() -> &'static [RuleId]` returns the full registered-rule list in canonical order, the same list the CLI's `--help` reads. A consumer driving its own UI over the catalog reads from this.

### Splitting

`split(self) -> Vec<(RuleId, Self)>` breaks a pipeline into one single-rule pipeline per rule it carries, in order, each keeping its rule exactly as the parent's selection built it. Several rules read a sibling's flag off the resolved selection, `band-constants` and `alphabetize-siblings` among them reading whether `group-imports` is enabled, so a rule built alone through `for_rule` is not the rule that runs beside its sibling. `split` is how a consumer runs the two one at a time without changing what either read.

`fingerprint(&self) -> String` renders every carried rule's settings, equal for two pipelines whose rules resolved alike, so a consumer with many single-rule pipelines can share the ones that would behave the same.

`fingerprints(&self) -> Vec<String>` renders one fingerprint per carried rule in registration order, each equal to what that rule's own single-rule pipeline renders, so a consumer comparing two selections position by position reads them without splitting either.

### Reading

`read(&self, text: &str, source_type: PySourceType) -> Result<Source, ParseError>` parses an in-memory buffer named `<source>` at the pipeline's `target-version`, the read `prose server` and the WebAssembly bindings give every buffer, and `read_path` reads a file the way the command line does, returning `None` for one the target refuses. `read` fails only on a parse error, whereas `read_path` also fails where the file does not read or a notebook's JSON is invalid.

`refusal(&self, source: &Source) -> Option<Refusal>` reports the syntax a source holds that the target rejects, meaning a construct the target version does not support or a semantic syntax error such as a `lazy` import inside a function. The rules run first and the check reads their output, so a refusal the rules rewrite away passes, as a late `from __future__` import that [[group-imports]] moves to the front does, and a file a `# prose: off` or `# fmt: off` at its head suppresses skips the check. With no `target-version` set, only syntax every version the parser models rejects counts, and a notebook is checked one cell at a time, the way IPython compiles it.

### Execution

`run(&self, source: Source) -> Result<(Source, Vec<Diagnostic>, Trips), PipelineError>` reads through the registered rules in their canonical order. Each batch of consecutive rules the registry declares independent computes its edits against one buffer, and the pipeline splices them in a single pass and rebuilds the tree through [[source]], which reparses only the statements those edits reached where it can and the whole file where it cannot. The new *Source* feeds the next batch, carrying every table of the previous buffer that all of the batch's edits left standing. A rule the registry does not declare independent of every rule already in the batch, or whose edits overlap one already batched, opens the next batch against the reparsed buffer. When a batch of several rules produces a splice the reparse rejects, the pipeline replays them one at a time under the default sharing, so the error names the rule whose own edits fail. One read through the rules is a trip, and `run` takes another over the text the last one left until a trip leaves its text as it found it, up to eight trips that edit, with `trips` lowering that limit for a pipeline that should take fewer.

A trip that opens at the first rule also reads again the rules an edit reaches, so a rule whose input a later rule changes settles inside the trip rather than on the next one. After a rule lands edits, the trip marks the rule itself, each later rule whose dependency column reaches it directly or through other rules' columns, and each rule its own column names. Once the last rule has read, the trip closes its batch and reads the marked rules again in registration order, a rule that edits marking its own set in turn, until no mark stands. Each such pass counts against the trip limit, and a trip whose passes reach it ends unsettled. A trip that ends with no mark standing has left no rule an edit to land, so `run` ends there and reports the trip as settled, skipping the confirming trip that would read every rule against text no rule changes. A run that opens past the first rule, one whose reads reach the trip limit, and a pipeline limited to one trip, which reads nothing again, keep the confirming trip, so the fixture harness and the corpus sweep still name a rule that leaves its own output for later.

The final text, the diagnostics of every trip, and a `Trips` return to the caller, the `Trips` holding the set of rules whose edits landed on any trip and whether the last trip the run allows still edited, so a settle check runs only where it did.

Suppression is applied inside `run`, with every `# fmt: off` block, `# fmt: skip` marker, and `# prose: ignore[<rule>]` directive read at the point edits are emitted, so a suppressed fix group or lint diagnostic never reaches the returned vector. A fix group is dropped whole as soon as one of its edits falls under a directive, leaving a rule's co-dependent edits either all applied or all withheld. Once the lint diagnostics settle, a finding on a line a skip covers closes its message on the `# prose: ignore[<rule>]` that silences it, and each rule's audit reads what the `ignore` directives silenced, which is how [[inert-directives]] reports a directive that holds nothing out.

`format(&self, source: Source) -> Result<Source, PipelineError>` takes the same trips and returns the settled text alone, skipping the diagnostics `run` collects and the lint pass it ends with, so a consumer that needs only the rewrite calls this. `format_span(&self, source: Source, seats: Range<usize>) -> Result<Source, PipelineError>` takes one trip through the rules at the positions in `seats`, so a caller that already has the text produced by a prefix of the trip resumes after it rather than re-deriving it, with the compile gate reading the segment's entry source. The corpus sweep runs its width-and-axis slices as a tree through it, each budget-narrowed slice resuming after the positions it shares with an earlier slice.

`diagnose(&self, source: &Source) -> Vec<Diagnostic>` collects every enabled rule's findings against the unmodified source, applying no edits and never reparsing, so each range points into the source as written rather than into an intermediate rewrite. `prose check`, `prose server`, and a structured `format` report through `diagnose`, where a rendered diagnostic points at the file the author wrote, whereas `run` produces the rewritten text behind `prose format`'s diff, on-disk rewrite, and would-reformat summary. Both read the same [[suppression-map]] and rule set, and differ only in that `diagnose` reads every rule against the original where `run` reads each against the buffer its batch opened on.

`unsettled(&self, source: &Source) -> Vec<RuleId>` names every rule this pipeline carries whose edits would still rewrite `source`, and returns empty for a buffer that has settled. It reads the subset the pipeline was built with rather than the default set, so a `--select` run answers for that selection alone, and a file carrying a file-level `# prose: off` answers empty because no rule reaches it. A `prose format` run makes this pass over each file it rewrote whose last trip still edited, narrowed through `unsettled_among` to the rules that edited on some trip, and raises the [**unstable-output notice**](/reference/cli#unstable-output) where it names any rule. `prose check --validate` and the corpus sweeps keep the full pass, and the sweep over each rule alone and each ordered rule pair is where a rule that depends on a later rule to finish its work shows up.

`unsettled_among(&self, source: &Source, trips: &Trips) -> Vec<RuleId>` makes that same pass over `trips.fired` alone, the rules that edited on some trip, and returns empty without a pass where the last trip edited nothing. The docs-site sandbox reads it through the wasm bindings to name what a second run would still change.

`settle_report(&self, source: &Source) -> SettleReport` makes the same pass once and returns three things `unsettled` collapses into one. `editing` is the rules whose edits still rewrite `source`, in registration order, `unlanded` is the rules with a fix group that splices back to the same text or does not apply, and `witness` is the first editing rule paired with the text its edits produce, which a report shows as the rewrite. `unsettled` makes the same pass without producing the witness and returns `editing` alone. The corpus sweep reads `settle_report` over every file a run produced, so a rule that is stable and incomplete at once shows up beside a rule that keeps editing.

```rust
pub struct SettleReport {
    pub editing  : Vec<RuleId>,              // the rules whose edits still rewrite the buffer
    pub unlanded : Vec<RuleId>,              // the rules reporting a fix the weave never lands
    pub witness  : Option<(RuleId, String)>, // the first editing rule and the text it weaves
}
```

`Diagnostic` carries the per-finding payload returned in the `Vec`:

```rust
pub struct Diagnostic {
    pub fix      : Option<Fix>,       // the fix and its edits, display-only on a lint, or `None`
    pub message  : String,            // human-readable explanation of the finding
    pub range    : TextRange,         // source span the finding points at
    pub rule     : RuleId,            // slug of the rule that emitted the finding
    pub severity : Severity,          // `Format` for a rewrite, `Lint` for report-only
}
```

`Severity::Format` carries a `Some(fix)` payload the pipeline applies, whereas `Severity::Lint` reports a finding the user resolves by hand, its `fix` either `None` or a display-only suggestion the pipeline never applies. A consumer building a structured output format *(JSON, SARIF, GitHub annotations)* routes by `rule` to tie each finding to the slug that emitted it.

`PipelineError` is `pub` and carries one variant per failure the pipeline can report:

```rust
pub enum PipelineError {
    Batch { rules: Vec<RuleId> },
    Cell { cell: OneIndexed, rule: RuleId, source: ParseError },
    Compile { error: SemanticSyntaxError, rule: RuleId },
    Reparse { rule: RuleId, source: ParseError },
}
```

Every variant names the rule whose output failed:

- A `Batch` error names every rule of a batch whose one-pass splice the reparse rejected, which only `Sharing::Always` reports.
- A `Cell` error means a notebook cell that parsed on its own before the rule ran no longer does, naming that cell by its position in the notebook.
- A `Compile` error means the output parses yet fails the semantic-syntax check <Tool slug="python" />'s own `compile` applies.
- A `Reparse` error means a rule produced syntactically invalid Python.

The last three are rule-authoring bugs rather than conditions a consumer recovers from. The intermediate `Source` is dropped either way, so the caller gets no partial output to inspect.

## Determinism

Rule order is fixed and the same on every run, so a given source and configuration always produce the same output, and the [**Pipeline Order**](/reference/pipeline-order) reference covers where the registry pins that order and why each rule sits where it does. The pipeline applies the edits of no two rules to one *Source* at once, though it reads the rules concurrently where it only collects findings *(`diagnose`, and the settle check)*, and it returns them in rule order. Parallelism across sources *(two files at once)* belongs to the path-mode CLI, which the walker drives above the pipeline.

## Independent Rules Share a Parse

A run pays one parse per batch rather than one per editing rule, and which rules may share a batch is declared rather than assumed, in a shared-splice column each rule carries beside its dependency column in the registry. A pair joins that column on two kinds of evidence:

1. The subset probe finding the two rules editing a standard-library file together, with the batched splice matching the rule-by-rule result on every such file at every line length.
2. A reading of the later rule's `apply` that finds nothing it measures among what the earlier rule rewrites, meaning the text a column is computed from, the adjacency of the rows a run spans, a statement's position, a name binding, or a docstring's rows.

A row's fit against the budget is left to the probe alone, so a rule that measures only that shares a splice with one rewriting the row's value side. The probe re-checks every declared pair on each `cargo test` over the fixture tree and on every corpus sweep. It runs the pair both ways, splicing both rules into one buffer and then running them one after the other, and fails where the two runs produce different text.

## Internal Surface

`Pipeline::from_rules` is `pub(crate)`, so a downstream crate cannot register a hand-built rule list. The `Rule` trait that concrete rules implement is also `pub(crate)`. Each rule declares through its `preserves_bindings` method whether its edits leave every binding standing, which controls whether the next *Source* inherits the binding table across the reparse, and a rule reading the run's own directives reports through its `audit` method once the lint diagnostics settle.

## Re-Using This Primitive

The canonical form for a downstream Rust consumer is:

```rust
use prose::config::Config;
use prose::pipeline::Pipeline;
use prose::source::Source;

let config   = Config::default();
let pipeline = Pipeline::with_defaults(&config);
let source   = Source::from_path("example.py")?;
let (formatted, diagnostics, trips) = pipeline.run(source)?;
println!("{}", formatted.text());
```

For a single-rule isolation, `Pipeline::for_rule("align-equals", &config)` returns a pipeline that runs only `align-equals` against the source.

<template #related>

- [[source]] is the value the pipeline reads and returns, reparsed between batches of independent rules so each later rule reads a settled AST.
- [[rule-id]] is the handle each rule registers under, which the pipeline's fixed ordering reads and `known_ids` returns.
- [[suppression-map]] filters the pipeline's emitted edits and lint diagnostics, dropping suppressed entries before they reach the caller.
- [[binding-analysis]] builds on first read and feeds the rules that read it.

</template>

</PrimitiveLayout>
