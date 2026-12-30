# Contributing

***Prose*** formats Python to be legible at a glance, and every rule it ships answers to a snapshot fixture holding the exact source it reads and the exact source it produces. That pairing is what makes a contribution here cheap to review, because a change to behavior arrives as a readable before-and-after in Python rather than as a claim about Rust.

This page walks a change through each step in the order a contributor takes it, from setting up a clone and filing or picking up an issue, through the fixture case a fix is reviewed against, the corpus sweeps that test it, the style its source keeps, and the pins it lifts, to the commit, the pull request, the checks that run on it, and the release that ships it. The [**rule catalog**](https://prose.fyi/rules/) covers what each rule does, and the [**configuration reference**](https://prose.fyi/reference/configuration) covers every key.

---

## 🗜️ Setting Up

`.github/README.md` carries the provisioning steps, and once a clone is provisioned, these conventions hold:

| **Convention** | **Rule** |
|---|---|
| Tools | Every tool comes from `.mise/config.toml` at the version it pins, with `.mise/mise.lock` recording the checksum of each download mise resolves on every platform the lockfile holds, the set every `mise lock` refreshes (*Linux, macOS, and Windows on x64 and arm64*). The config's `min_version` names the oldest mise that reads it, and `locked = true` under its `[tool_config]` stops `mise install` on any tool in its `[tools]` table that has no lockfile entry |
| Tasks | A command runs through its mise task rather than the `cargo`, `bun`, or `maturin` call the task wraps, because the task carries the flags CI runs with. `mise tasks` lists them all, and most developer tasks also run under a one-word alias (*`mise ci` for `repo:ci`, `mise review` for `rust:review`*) |
| Command lookup | With `activate_aggressive = true`, mise puts the project's tools and `.mise/bin` first on `PATH`, so `prose` runs the checkout's code even when you have a separate installation |
| Virtualenv | The first mise command in a clone creates `crate/.venv`, and `mise wheel` builds the extension into it through `maturin develop` |
| Lockfiles | An edit to any manifest in the `manifests` input group of `.mise/config.toml`, meaning a `Cargo.toml`, `crate/pyproject.toml`, `site/package.json`, or the config itself, takes a `mise relock` in the same commit, since the `🪵 Lockfile` row (*a row being one of the jobs a workflow runs*) fails a pull request whose lockfile lags its manifest |
| Between edits | `mise affected` runs three tasks, one per surface, each running only the tests that the changes since `origin/main`, committed or not, reach. `rust:affected` runs `rust:suite` once a change reaches a workspace member `cargo metadata` lists, the integration tests and fixtures under `tests/rust/`, the shared fixtures under `tests/scripts/fixtures/`, the vendored library under `vendor/`, the workspace `Cargo.toml` or `Cargo.lock`, `.cargo/clippy.toml`, `.cargo/config.toml`, or the tool pins in `.mise/config.toml`, and the `prose_wasm` tests once a change reaches `wasm/`, a member it depends on outside its dev dependencies, `Cargo.toml`, or `Cargo.lock`. `repo:affected` runs the `tests/scripts` module named for each task file a change reaches, every module beneath a changed `conftest.py`, `repo:vitest` once a change reaches a TypeScript file under `.github/scripts/` or `tests/scripts/`, and the whole pytest suite once a change reaches `.mise/lib/`, `.mise/config.toml`, or the `crate/pyproject.toml` and `crate/uv.lock` that pin its packages. A change to any other file runs what a change to each task or test file naming its path would run, and for a fixture, a file naming the folder under `tests/scripts/fixtures/` that holds it counts as well. `site:affected` runs the docs-site test files the changes reach through their imports, counting each page, stylesheet, and site source a module reads from disk, and each Rust source of the `prose` binary a module runs, as one of its imports, and all of them once a change reaches `Cargo.toml`, `Cargo.lock`, `crate/Cargo.toml`, `crate/pyproject.toml`, `site/package.json`, `site/bun.lock`, `.github/scripts/platforms.toml`, a dependency patch under `site/.vitepress/patches`, the Vitest config or a module it imports, the fixture tree of `prose`, a fixture of the docs-site tests, or an icon or other asset the site ships. Each task hands its arguments to the runner it wraps, whereas `mise ci` and CI run every test |
| Local sweep | `mise ci` runs what the `🪻 CI` and `🪻 Deploy` workflows run, short of uploading coverage |

---

## 🧵 Filing an Issue

Every issue opens from a template, because the chooser offers no blank issue. It links the rule catalog, the configuration reference, and the sandbox in its place, and one of those usually answers a question about what *Prose* does before an issue is needed.

| **Template** | **For** | **Labels** |
|---|---|---|
| `Unstable output` | *A rewrite a second run would change again, reported through the link the formatter prints, with every field that fits in that link already filled* | `🐞 bug` |
| `Bug` | *Any other defect, such as a wrong rewrite, a crash, or a flag or key that does not do what its reference says, with fields for the version, the command, the resolved configuration, the source, and what happened beside what should have* | `🐞 bug` |
| `Issue spec` | *A unit of work, opening on what is wrong today and what has to change, with numbered requirements only where the work needs three or more steps a reader would not assume* | The labels the author picks |

The formatter fills in the `Unstable output` form from the run itself, and the next section walks through that report in full.

---

## 🐞 Reporting an Unstable Rewrite

Running *Prose* twice should leave the second run nothing to do, and that promise holds for whichever subset of rules a project enables rather than for the default set alone. A `prose format` run therefore repeats its rules over a file it rewrites until a pass changes nothing, up to eight passes that edit. Where a rule would still edit the output past the last one, the run says so:

```console
$ prose format src/module.py
🐞 prose rewrote src/module.py to output a second run would change.
...
    prose format --select align-equals src/module.py
```

The [**CLI reference**](https://prose.fyi/reference/cli#unstable-output) carries the whole notice, including the pre-filled form link, the diff between the two passes, and how a run over a tree folds several files into one block.

The `--select` list is not every rule that ran, but the smallest subset that still reproduces, narrowed to one rule where one rule suffices and to a rule pair where two only disagree together. That narrowing is what turns a whole-pipeline symptom into a located defect, and it is the same search the repository's own corpus probe runs.

The rewrite still landed, and the run's exit code reads off that rewrite alone. The defect belongs to the formatter rather than to the source beneath it, so refusing to write would punish the file for the tool's fault. A project that would rather gate CI on the promise opts in through `prose check --validate`, which prints the same notice and takes the failing status that flag already carries.

The invocation is the same one that confirms the fix. Running it again after upgrading either reproduces the defect or prints nothing, so nobody has to wait on a release note to find out. Each run rewrites the file again, so capturing the two passes the form expects goes through the `--stdin` shape the form itself shows rather than through the in-place invocation.

Opening the link lands the form with the version, the reproducing slugs, the resolved `[tool.prose]` table, the source, and both passes already filled. A large file overflows what a URL carries, so a field that arrives blank is one to paste in from the run.

An editor sees the notice through `prose server`, which sends it once per document per session rather than on every save and offers the pre-filled form as an action beside the message where the client advertises `window/showDocument`.

Turning the notice off entirely is one key:

```toml
report-unstable-output = false
```

---

## 🗺️ Picking Up an Issue

An issue carries its labels, and its milestone where it has one, before work on it starts, because both are copied onto its pull request, where GitHub reads the labels to file the pull request under a release-notes category. A milestone groups only the issues a minor release closes and is named for that release's line (*`0.12`*), so an issue shipping in a patch release carries none.

1. Pick an open issue, from an open milestone where it ships in a minor release, and assign it to yourself
2. Confirm the issue carries at least one label from the table below, adding the label for the rule family or area it touches where none is set
3. Cut a branch named `<issue>/<slug>` from an up-to-date `main`, the slug holding at most three terms from the issue's title (*`55/fmt-suppression`*)
4. Commit the work on that branch, and open the pull request once `mise ci` passes

Setting the labels, the assignee, and the milestone takes triage access on the repository, so a contributor without it leaves those three fields to a maintainer.

| **Label** | **Covers** |
|---|---|
| `🐞 bug` | A defect in what the formatter writes or reports, or in a CI workflow |
| `🦉 engine` | Parser integration, the pipeline, `Source`, and the primitives under `crate/src/primitives/` |
| `🪜 alignment` | Rules that pad the space before a shared token so consecutive rows read as columns |
| `🪉 ordering` | Rules that reorder sibling nodes by a fixed key while keeping each node's comments with it |
| `🧺 layout` | Rules that explode a bracketed construct across rows once it outgrows its line |
| `🪶 formatting` | Rules that rewrite a token, a line, or a spelling once a statement's layout is settled |
| `🧶 lint` | Rules that report a finding without rewriting the source |
| `🪄 cli` | Command-line interface, config loader, diff output |
| `📰 docs` | Docstring rules, the README, the contributor guide, rule pages, and in-code doc comments |
| `🗝️ site` | Documentation-site infrastructure, content, and theming |
| `🗺️ architecture` | Cross-cutting structural or design changes |
| `🗜️ build` | `Cargo.toml`, maturin, dependencies, CI workflows, mise tasks, and release plumbing |

`.github/labels.toml` is the registry declaring every label's name, color, and description, so a label is added, renamed, or recolored there rather than in the repository settings. `mise run repo:labels` creates or updates each registry label on GitHub, so a label renamed in the registry is created as a new label beside the old one. The task lists every label on GitHub the registry omits rather than deleting it, leaving a maintainer to rename or delete it by hand. `mise run repo:audit` fails on any of these:

- `.github/release.yml` or an issue template names a label the registry lacks, or the table above names or describes a label differently
- A registry label sits in no release-notes category, or in more than one
- A color is not six lowercase hex digits, or two labels share it
- A rule family's label differs from the color or the description the docs site gives that family

---

## 🗞️ Turning a Report Into a Fixture Case

A report becomes a fix fastest when it arrives as a case directory. The harness discovers cases by walking the tree, so adding one is creating a directory and nothing else:

```
tests/rust/fixtures/<domain>/<case>/
├── config.toml      optional, a [tool.prose] table for this case alone
├── input.py         the Python the rule reads
└── meta.toml        the title and description the docs site renders
```

### Picking the Domain

The domain is the parent directory, and it decides which rules run over the input. A rule's own slug in snake_case (*`align_equals`, `reflow_collections`, `wrap_docstrings`*) runs that rule alone, which is what an unstable-rewrite report calls for, since the snapshot then shows one rule's effect with no second rule's edits mixed in. The `composition` and `thematic` buckets run the full default pipeline instead, for a case whose point is how several rules compose.

Where the report named an ordered pair rather than a single rule, the pair's shared behavior belongs in `composition`, with the case description naming both slugs.

### Naming the Case

A case name stands on its own and is unique across the whole fixture tree, so a failing test names its scenario without leaning on the directory above it. Write what the case pins:

- `second_pass_widens_the_column` says what happens
- `basic`, `nested`, and `idempotent` say nothing, and a tree-wide `idempotent` tells a reader nothing about which rule broke
- `align_equals_column` repeats the domain the parent directory already carries

Uniqueness is machine-checked, so a duplicate name fails the suite naming both domains.

### Writing the Input

`input.py` opens directly at the code the rule acts on and carries no narration docstring, because what the case pins lives in the `meta.toml` description where it typesets as Markdown:

```python
alpha     = 1
beta      = 2
long_name = 3
```

One trap is worth knowing, in that a case under a rule-slug domain runs that rule alone, so an input pre-carrying a column some *other* rule would have set renders a broken column in the snapshot, reading as though the rule under test did the damage. Keep a column whose driver the rule leaves alone, and drop one whose driver it rewrites.

The exception to the no-docstring rule is a docstring that is itself the subject, which is every case under `wrap_docstrings`, `frame_docstrings`, and `expand_docstrings`, plus any case whose docstring is the structural element under test.

### Writing the Metadata

Every case carries a `meta.toml` with a `[docs]` table:

```toml
[docs]
previewable = true
title       = "A Second Pass Widens the Aligned Column"

description = '''
The first run aligns the `=` column across the three bindings and a second run
widens it again, because the rule measures the row it read rather than the row
it writes.
'''
```

| **Key** | **Meaning** |
|---|---|
| `title` | Title-case sentence naming what the case pins |
| `description` | Markdown prose the rule's docs page renders beneath the example |
| `previewable` | Whether the case joins the More Examples list on its rule's page |
| `canonical` | Marks the one lead example per rule page, implying `previewable` |
| `sandbox` | Opts the case into the interactive sandbox's seed pool |

A coverage-only case sets `previewable = false` and still carries a title and description, so it stays self-documented in the tree without crowding the rule's page.

### Running and Reviewing

The suite generates each snapshot beside its input, and reviewing them is what accepts the output as correct:

```bash
mise run rust:test
mise review
```

`rust:test` and `rust:suite` each take a filter after `--` and pass it to nextest and the separate doctests, behind the flags the task sets, so `mise run rust:suite -- reflow_parentheses` runs only the tests whose names hold `reflow_parentheses`. The arguments after a second `--` reach the test binaries in the same way. A `--test` target is not a filter, since the `prose_wasm` run of `rust:test` holds no test target and fails on one, and `rust:suite` runs it beside the targets it already names.

`mise review` opens every pending snapshot as a diff. Read the Python it proposes as a reader would rather than only checking that the branch is covered, and accept only what reads the way the rule should leave it, since an accepted snapshot becomes the living specification of what that rule produces.

---

## ⚓ Sweeping a Corpus

A fixture case pins one shape, whereas the corpus tasks run the formatter over a whole body of Python at every line length, which is how a defect surfaces before anyone reports it and how a fix is shown to reach every file it should. The corpus tasks below are the ones that matter most while chasing an unstable rewrite:

| **Task** | **What It Does** |
|---|---|
| `mise run rust:proof` | Sweeps the fixture tree at every line length for a rewrite a second pass would change, a reported fix the output never took, and a rule or ordered rule pair that does not settle alone, which is the settling half of `rust:test`. Given the name of a proof binary, it runs that binary alone, as `🥃 Proof · Corpus` and `🥃 Proof · Settle` each do, and `PROSE_PROOF_PROFILE` names a Cargo profile to build under in place of the default one |
| `mise run rust:settle` | Sweeps a corpus at every line length for rewrites a second pass would change and fixes the output never took |
| `mise run rust:mutations` | Sweeps every mutation of a corpus at the default line length for rewrites a second trip through the rules would change, generating the set under a budget into the directory `PROSE_SETTLE_MUTATIONS` names, or a scratch one, when that directory is absent |
| `mise run rust:subsets` | Probes each rule alone and each ordered rule pair over a corpus for one-pass settling, and holds each rule declaring `PRESERVES_TREE` to its input's tree |
| `mise run rust:imports` | Imports each module of a corpus before and after formatting and reports the modules the rewrite breaks, each attributed to the frame it raises in and the rules whose fixes reach it |
| `mise run rust:delta` | Formats a corpus with this tree at every line length and reports what differs from the baseline worktree `rust:baseline` adds, or from a stage `rust:bake` wrote, rule by rule and file by file |
| `mise run rust:baseline` | Adds the missing `main` worktree beside the clone as a step of its own, the one step of the delta that writes a worktree, so `rust:delta` and `rust:bake` write no ref and no worktree |
| `mise run rust:bake` | Formats a corpus with one tree at every line length into a stage of recorded tree ids and writes its mutation set, so a later `rust:delta` or `rust:mutations` reads the baseline rather than rebuilding it |

Every corpus task defaults to the interpreter's own standard library and takes a directory argument to aim elsewhere, `rust:delta` taking it after the baseline worktree it compares against. `rust:imports` is the exception, taking a single module instead, narrowing the run rather than moving the corpus, because it executes what it formats and so answers to the interpreter that owns the tree. `rust:settle` answers whether a defect reproduces at all and over how many files, whereas `rust:subsets` locates it in the rule that carries it rather than in whichever pipeline happened to surface it, and `rust:delta` shows what a fix changed across the corpus once it lands. A fix answers to the second. `rust:delta` and `rust:bake` build the formatter they run on the `profiling` profile, which keeps the release optimizations except the fat link-time optimization, unless `PROSE_DELTA_PROFILE` names another profile. Every other build a corpus task makes uses the `probe` profile, `rust:proof` aside, which builds under Cargo's default profile unless `PROSE_PROOF_PROFILE` names one. The `probe` profile keeps `debug_assert!` and unwinding while skipping the link-time optimization the release profile pays for, and `rust:probe` builds that profile's binary, corpus binaries, and harnesses ahead of a sweep. `PROSE_SETTLE_WIDTHS` names the line lengths a sweep covers as a space-separated list, `PROSE_SETTLE_AXES` narrows the settle sweep to any of the `code`, `docstring`, `import`, and `fallback` budget axes, and `PROSE_DELTA_WIDTHS` does the same for the delta's width set. Every corpus task sets `target-version` to the pinned interpreter's own `major.minor`, the version `rust:imports` already formats at. That version sits at or above every rule's version floor, so each rule gated on a target edits during a sweep. `rust:proof` sweeps the fixture tree under two settings, the shipped default of no `target-version` and the newest stable version the parser models. For the settle and subset sweeps, `PROSE_SETTLE_TARGETS` overrides both defaults, the pinned version and the fixture tree's pair, with a space-separated list of `major.minor` versions, where `unset` stands for no setting at all. Each defect the settle and subset sweeps report names the version beside its width, and `rust:mutations`, `rust:delta`, and `rust:imports` name the version in each report.

`rust:mutations` mutates the corpus `rust:settle` sweeps and runs the same sweep over each variant at the default line length, taking one trip through the rules per file, so a rewrite that settles over the corpus as written but not over a parseable edit of it still surfaces. Each mutation edits the module's concrete syntax tree, reordering top-level statements and class-body members, widening and narrowing identifiers, wrapping a sample of calls' arguments in redundant parentheses, injecting comments and suppression directives, and converting the line endings to CRLF, with every variant compiled before it lands so the report names a defect in *Prose* rather than one the mutation introduced. A second positional argument moves the pass off its sixty-second budget, and `PROSE_SETTLE_MUTATIONS` names the directory the set lives in, one `rust:bake` wrote or one the pass writes itself when the directory is absent. The sweep leaves that set as it was written, so one directory serves every later run. A module the tree parser does not model, a template string among them, yields no variant, so read the denominator on every count before comparing two runs.

`rust:imports` checks what the settle probes cannot, whether a rewrite that settles still imports. It copies the corpus and formats the copy with `target-version` set to the interpreter's own version. It then executes every importable module of the corpus outside its entry points from both trees, each in a fresh interpreter with its own tree first on `sys.path`, so a relative import resolves and a rewrite of one module reaches every module importing it, whether or not the formatter rewrote the importer. It runs as a `cargo test` target beside the settle and subset sweeps, formatting through the library rather than the binary, and the only Python it carries is the probe that loads one module inside the interpreter under test and reports the names it bound. A module counts as broken where the original imports cleanly and the formatted copy raises, times out, or binds a different namespace, with a second run of both sides confirming it. A file the pipeline read but could not format counts as broken too, whereas a file it could not read or parse is counted and left out, as the settle sweep leaves it. Where the second run of the original binds some names differently from the first (*a function address that address-space randomization moves, a timestamp taken on import*), those names are set aside rather than the whole module. The module still counts as broken wherever the formatted copy differs outside them, and the number of names set aside never fails a run on its own.

Where a recorded fix removed the binding of a name, whichever rule wrote that fix, the comparison leaves that name out of the module the fix edited. Every module of the corpus runs, so one that reads the removed name raises as a break of its own, naming that module and the rule. A module outside the corpus that reads a removed name never runs, so the sweep holds no evidence about it. Once a module runs, the probe reads its `__annotations__` the way a consumer reads them, so the comparison covers which names the module annotates at module scope, and a formatted copy whose module annotations raise when read counts as broken. The probe then reads the annotations of each function and class the module defines, and of each function in such a class's body, the way `annotationlib.get_annotations` reads them, so a formatted copy where one of them raises counts as broken, whereas a definition whose annotations raise in the original too is set aside.

The gate requires zero breaks, and it also fails a run on any condition below, each of which leaves it unable to judge whether a module broke:

- A module left no record
- The format pass rewrote no file
- The run compared no module
- A module's original run raised from an import naming the module itself or a package holding it, which means the harness's loader failed rather than the module

The report keys each break by the frame it raises in, why it broke, and the rules whose fixes cover that line or dropped the binding of the name it misses, carrying one line per distinct defect with the modules it reached counted, the diff around the row it names, and the one-module command that reproduces it. It also lists each module whose original run raised or timed out beside how that run ended, and each name the comparison left out beside the fix that removed it. `PROSE_IMPORTS_PYTHON` names the interpreter whose standard library the sweep runs, `PROSE_SETTLE_WIDTHS` adds widths beside the default, and `PROSE_IMPORTS_TIMEOUT` bounds one module's run.

The fixture tree is itself a corpus, and the same probe sweeps it on every `cargo test`, failing the suite on any subset that needs a second pass at any swept `code-line-length`, because a subset that settles at one budget can still edit its own output at another. A pair the registry's independence table declares independent also runs as one pipeline splicing both rules into a single buffer, failing the suite wherever that run differs from the chained one, and a pointed sweep reports how many files each undeclared pair's spliced run agreed on, which is the evidence a table entry rests on. `rust:subsets` is that probe aimed at a wider corpus, narrowed to the shipped default budget so the pointed sweep's wall clock holds, with `PROSE_SETTLE_RULES` keeping only the subsets that touch the rules it names, `PROSE_SETTLE_PAIRS` choosing whether a scoped run claims every pair touching its rules or only the pairs its own rules open, `PROSE_SETTLE_SHARD` taking one `k/n` share of the pairs, and `PROSE_SETTLE_VERIFY` folding every pair beside its chained run and failing on a divergence. A set of runs whose scopes partition the catalog takes the second claim, so each pair is probed once across the set rather than once per endpoint. Adding the reported case to the tree therefore turns the report into a permanent guard in the same stroke.

The subset probe also holds every rule whose type declares the `PRESERVES_TREE` constant as `true` to the tree its input parses to. Each rewrite such a rule makes, pair runs included, has to parse to a body equal to its input's statement by statement under `ComparableStmt`, the `ruff_python_ast` form that ignores positions, parentheses, comments, and implicit string concatenation. Every such rule also runs together in one pipeline under the same comparison. An equal tree means the rule changed no node the parser builds, so for these rules the probe reaches every function body in the corpus, including the ones `rust:imports` never executes because nothing calls them while the module loads. A rule that changes the tree by design declares `false` and answers to `rust:imports` alone. Each violation reports the rule, the file, and the width beside a diff of the innermost statement whose tree changed and the command that sweeps that file alone. Over the fixture tree, the suite also fails on a rule declaring `false` when none of its rewrites changes a tree, including a rule that rewrites no fixture at all. Without that check, a rule could declare `false` with no rewrite to back it and drop out of the check without failing anything. Each run reporting such a rule also runs it over every fixture as each pair touching it constructs it, so the verdict holds in a run that probes none of those pairs.

The `🪻 Corpus` workflow runs the sweeps against the pinned interpreter's standard library on every pull request touching the crate or the corpus binaries, the mutation pass as its own `🎨 Mutations` job beside `⚓ Settle`, restoring the stage `rust:bake` writes on each `main` push and the mutation set it writes once per revision of the generator, its manifest, or the lockfile, gating on the settle, mutation, import, and subset verdicts, rendering the delta into its job's log as a report, and running the subset probe as one row per rule family named by the family's badge, each scoped to the rules the pull request touches under `crate/src/rules/` where nothing else the workflow watches changed and carrying the whole family otherwise. The `🪟 Imports` job reads nothing but the corpus and the tree under test, so it fails a pull request on any module the rewrite breaks, whether or not `main` breaks that module too.

---

## 🪻 Code Style

The Rust and the Python in the repository each answer to a formatter run through a mise task, and a row of the `🪻 CI` workflow fails a pull request whose source that formatter would still change:

| **Source** | **Rewrites With** | **Checks With** | **Row** |
|---|---|---|---|
| Rust | `mise format`, running `rustfmt` | `mise check` | `🪶 Format` |
| Python outside the fixture trees | `mise run py:format`, running the checkout's own *Prose* | `mise lint` | `🪻 Prose` |

That Python is the task scripts under `.mise/tasks/`, the pytest suite under `tests/scripts/`, and the probe `rust:imports` runs inside the interpreter under test, whereas each `input.py` under `tests/rust/fixtures/` and `tests/site/rules/fixtures/` holds whatever shape its rule acts on and stays out of the set, as does `site/.vitepress/lib/readme/retry.py`, the source the README recording formats. Both Python tasks read the set from `git ls-files`, so a new file joins it once git tracks it. Both also pass `--no-cache`, because the cache key covers the crate's version rather than the code the checkout builds. `mise lint` reports each rewrite and lint finding without applying any, as GitHub Actions annotations when the `🪻 Prose` row runs it. A `# prose: skip` keeps a statement as written where the order the formatter would sort carries meaning, and a `# prose: ignore[<rule>]` silences the lint rules it names on its line, as the [**suppression guide**](https://prose.fyi/guide/suppression) sets out.

A task script written in Python carries a `.py` suffix, which mise drops from the task's name, so `.mise/tasks/repo/audit.py` runs as `repo:audit`. `mise run repo:audit` fails on a tracked file without the suffix that runs through `uv run --script` or carries a [**PEP 723**](https://peps.python.org/pep-0723/) `script` block, since `mise lint` reads only `.py` files. A docstring in that Python opens on a verb in the third person (*"Returns the config"* rather than *"Return the config"*).

---

### Local tools and caches

If a checkout already has a Cargo target directory, run `mise run rust:adopt` to move it under `mr-boxington` management. The command keeps eligible build products and leaves a link to the managed target. No global setup is needed.

Bun and uv share their default download caches. Worktrees can share Playwright revisions by linking `.cache/playwright` to the project store. Each checkout keeps its own virtual environment, installed packages, browser contexts, Vitest module cache, reports, and site bundle.

The Chromium-only tasks launch the revision pinned by Playwright through `agent-browser` with audio muted. The WebAssembly smoke tests open their Vitest page directly. The page suites and README recorder connect through the Chrome DevTools Protocol for isolated contexts, input, and frame capture. Runs that include the render suite share one Playwright server each for Chromium and WebKit.

On Intel Macs, mise builds `hk` from source with Cargo at the same version as the prebuilt binaries for other platforms.

After `mise bake`, run `mise x -- hk check` for staged files or `mise run repo:style` for the whole checkout. Both check for merge conflicts and oversized files, validate TOML syntax and formatting with `taplo`, and check TypeScript with `oxfmt` and `oxlint`. The pre-commit hook calls `.mise/bin/oxfmt` and `.mise/bin/oxlint` directly, so it uses the versions installed by `mise bake` even when `.mise/bin` is absent from `PATH`. To format a TOML file, run `mise x -- taplo fmt --config .mise/taplo.toml <file>`.

The Rust suites, including `rust:proof` and the corpus sweeps, run under `cargo-nextest`. `PROSE_PROOF_PROFILE` selects the Cargo build profile. `rust:test` and `rust:suite` run documentation tests separately with `cargo test --doc`.

## 🪵 Lifting a Pin

Every tool, crate, package, and action the repository depends on is pinned to an exact release, and `mise lift` lists each pin behind its newest release in one Markdown table, giving its current and newest versions, whether the lift is major, how many days ago the newest release was published, and each open Dependabot alert the lift clears. It reads each pin from every home it is written in, meaning `.mise/config.toml`, the workspace's Cargo manifests, `site/package.json`, `crate/pyproject.toml` with its lockfile, the PEP 723 block of each task script, the actions the workflows and composite actions use, and the Rust badge in `.github/README.md`. The task runs by hand rather than on a CI row. A stale pin moves through it, so only a major lift that needs code to change earns an issue of its own.

| **Flag** | **Effect** |
|---|---|
| `--try` | Lifts every pin in a scratch clone carrying the checkout's uncommitted and untracked files, installs the tools the clone then pins, and runs `mise ci` there under the clone's own config, logging each attempt under `.cache/lift/`. Where that attempt fails and a major lift is left to hold back, the task tries again with every major lift held back, which is one retry for a lone major lift, and that lift stays held back where the retry passes. A failure that remains, or a first failure with no major lift left to hold back, ends the trial with a report that the failure remains with every major lift held back. Where holding back two or more major lifts passes, the task retries with each one held back in turn and stops at the first attempt that passes, naming the lift that breaks the tree. Where no single hold passes, every major lift stays held back |
| `--write` | Uses `mise upgrade --bump` for tools, `bun update --latest` for stable docs-site packages, and `pinact` for actions without a YAML anchor. When the `hk` release in the mise report is still in cooldown on another platform, `mise lift` writes the newest release eligible on every platform directly into both `hk` declarations only if that release is newer than the current pin. It updates the remaining pins, preserves each manifest's layout, locks and installs the upgraded tools, updates the package lockfiles, and runs `mise relock`. If the Python pin changes, it removes `crate/.venv`, which mise creates again on the new interpreter. With `--try`, it writes only after a successful trial and keeps the pins held back in that trial |
| `--hold <pin>` | Leaves the pin where it stands under either flag while the table still lists it, and passes the hold on to each attempt's clone. A name the table omits exits `2` before any trial or write |

These rules decide what a row of the table holds:

- A lift is major where it changes the left-most non-zero part of the version, so a lift between two `0.x.y` releases is major when the minor part changes, a lift between two `0.0.z` releases when the patch part changes, and a lift between two calendar versions only when the year changes
- Pins sharing a name take one row and move together, which covers every set `mise run repo:audit` holds equal, and the `ruff_*` crates take one row with the `ruff` tool and the release `[package.metadata.ruff]` names
- The reports of mise, Cargo, uv, and bun give the newest release of the pins they cover, and a pin none of them covers, such as the `wranglerVersion` input or an `overrides` entry naming no declared package, takes it from its registry. A docs-site pin standing on a prerelease takes the highest PEP 440 version its registry lists that the `minimumReleaseAge` window has cleared, since `bun outdated` reads only the `latest` dist-tag
- A tool release younger than mise's [**`minimum_release_age`**](https://mise.jdx.dev/configuration/settings.html#minimum_release_age) cutoff, a crate release younger than the [**`global-min-publish-age`**](https://doc.rust-lang.org/cargo/reference/config.html#registryglobal-min-publish-age) that `.cargo/config.toml` sets, a docs-site package younger than the [**`minimumReleaseAge`**](https://bun.sh/docs/runtime/bunfig#install-minimumreleaseage) that `site/bunfig.toml` sets, or a Python package `crate/pyproject.toml` declares younger than the [**`exclude-newer`**](https://docs.astral.sh/uv/reference/settings/#exclude-newer) it sets, or an action release younger than the `--min-age` that `pinact` runs with, takes no row until it clears, because mise leaves the tool out of its report and Cargo, Bun, uv, and `pinact` resolve the package to the newest release the cooldown allows. A second table lists each such release beside the time it clears, and no write takes one before then
- The `min_version` in `.mise/config.toml` names the oldest mise that reads the config rather than a release to lift to, so it takes no row

---

## ☕ Committing

Every commit on a branch follows the [**Conventional Commits**](https://www.conventionalcommits.org/) shape below. A squash merge folds a branch's commits into one on `main`, whereas the closed pull request keeps each of them as the record of how the change was built.

```
type(scope): concise description

- First thematic change
- Second thematic change
```

| **Part** | **Rule** |
|---|---|
| Type | `feat`, `fix`, `refactor`, `chore`, `docs`, or `test` |
| Scope | `cli`, `config`, `pipeline`, `source`, `aligner`, `orderer`, `rules`, `docs`, `build`, or a rule's slug (*`align-equals`*) |
| Title | Lowercase after the prefix, naming the whole change |
| Body | One hyphen bullet per thematic change, opening on a verb and kept near **fifteen words**, with a backticked token counting as one word |
| Casing | Each bullet's first word capitalized, unless the bullet opens on a backticked identifier |
| One bullet | A body that would hold one bullet folds it into a more descriptive title instead, leaving the commit title-only |
| Left out of the body | Style-only fixes, doc-only updates, and formatting tweaks |
| Attribution | No co-author line and no tool attribution |

Pass the message through a single-quoted heredoc, even for a title-only commit, because the shell runs a backtick inside a double-quoted `-m "..."` string as command substitution, whereas the text a quoted heredoc produces is never expanded:

```bash
git commit -m "$(cat <<'EOF'
chore(build): declare the labels in a registry the audit reads

- Add `.github/labels.toml` with every label's color and description
- Fail `repo:audit` where `.github/release.yml` names a label the registry lacks
EOF
)"
```

A change carries its own evidence in the same commit as the code, which means fixture cases for a change in rule behavior, inline tests for a change in a primitive, and the documentation page for a change in a public surface. The [**pipeline order**](https://prose.fyi/reference/pipeline-order) reference explains where a rule sits and what it may assume the rules ahead of it have already settled, which is usually the first question a rule fix has to answer.

---

## 🪻 Opening a Pull Request

When a pull request is opened in the browser, GitHub pre-fills its body from `.github/PULL_REQUEST_TEMPLATE.md`. The template carries every section below apart from Implementation Notes, and its comments give the title format, the fields to copy from the issue, and the condition for adding Implementation Notes.

| **Field** | **Value** |
|---|---|
| Title | `[N]` followed by the issue's title, where `N` is the number of the issue the pull request closes, keeping every backtick the title places around a rule slug or code token (*`` [576] Rename the `sweeps` workspace member to `corpus` ``*) |
| Labels | The issue's labels |
| Assignee | The issue's assignee |
| Milestone | The issue's milestone |
| Merge | A squash merge, landing one commit on `main` titled with the pull request's title and number, then deleting the branch |

Where a contributor lacks triage access, a maintainer copies the labels, the assignee, and the milestone across instead.

When GitHub generates a release's notes, it files each pull request under the first category in `.github/release.yml` that lists one of the pull request's labels, so a pull request labeled `🐞 bug` beside a family label lands under `🐞 Bugs`, and one carrying no label lands under `Other`.

The body runs through these sections, separated by `---` dividers:

| **Section** | **Holds** |
|---|---|
| `🪻 Quick Summary` | Two or three sentences naming what the pull request delivers |
| `🗞️ Key Changes` | One concrete change per bullet, opening on a third-person verb (*"Adds", "Pins"*) rather than the imperative a commit bullet takes, and naming the function, file, rule slug, or task it touches, with a blank line between bullets |
| `☕ Implementation Notes` | Optional and usually absent, kept only for a point a reviewer needs that no bullet can carry |
| `🧵 Related Issues` | `Closes #N` lines and nothing else |


---

## 🪷 Checks Every Pull Request Runs

Every pull request runs `🪻 CI`, whose `🗺️ Plan` job reads the changed paths and calls on each set of checks they select. The run ends on one `🗞️ Brief` job, which waits on every other, fails where any check or the plan itself failed or was cancelled, and lists each failed check beside the preview address in one run summary. A set left out by the paths counts as passed, and `🦋 Delta` reports without gating:

| **Checks** | **Run on a Pull Request Touching** |
|---|---|
| `🪻 CI` | Any file other than Markdown, `LICENSE`, and the docs site and its tests, though the docs site's Markdown and the vendored Markdown still count |
| `🪻 Deploy` | The docs site and its tests, the crate's source and manifests, the fixtures under `tests/rust/`, `prose_wasm`, the workspace manifest and lockfile, the wheel platform list, the scripts, tasks, and libraries under `.mise/`, the tool pins and their lockfile, the composite actions, the issue templates, every Markdown file directly under `.github/`, or `LICENSE` |
| `🪻 Corpus` | The crate's source, the corpus binaries, harnesses, and tasks, the workspace manifests and lockfile, the tool pins, or the composite actions |
| `🪻 Release` | The crate and workspace manifests, `Cargo.lock`, `vendor/`, the wheel platform list, the release workflow, or the composite actions and `gha` tasks its builds run. The tool pins and their lockfile fire it too, and its builds skip unless the change reaches a pin, a setting, or an environment variable a wheel build reads |

The paths for `🪻 CI`, `🪻 Deploy`, and `🪻 Release` are declared in `.github/scripts/checks.toml`, and `🪻 Corpus` takes the paths of its own push trigger. Where a pull request selects both `🪻 CI` and `🪻 Deploy`, the `🪵 Lockfile`, `🪷 Audit`, and `🧵 Style` rows the two share run once, under `🪻 CI`, and `🪃 Browser` runs once, under `🪻 Deploy`, whose later rows read the module it tests. Every run that takes `🪻 CI` without `🪻 Deploy`, whether a pull request selecting `🪻 CI` alone or beside `🪻 Corpus` or `🪻 Release`, or a run started by hand, runs `🪃 Browser` there, beside the other rows.

A draft pull request still triggers `🪻 CI`, but every job in it skips until the pull request is marked ready. The final job takes the name `🗞️ Brief` only off a draft, so a draft's run never satisfies the required check, and the pull request waits until the ready run's `🗞️ Brief` reports after every other job finishes. A run on a push, on a tag, or started by hand ends on `🗒️ Summary` instead, so starting one on a pull request's branch reports no second `🗞️ Brief`. `mise run repo:audit` fails on a `pull_request` trigger that leaves out any of the `opened`, `synchronize`, `reopened`, and `ready_for_review` types, and on a job whose condition lets it run on a draft.

`🗞️ Brief` is the one check the `main` ruleset requires, so a pull request can merge once that job reports green. The rulesets are recorded under `.github/rulesets/` and the merge, commit sign-off, feature, security, release, and Actions settings in `.github/settings.toml`, which `mise run repo:rulesets` applies together (*squash as the only merge method, the head branch deleted on merge, the security features, immutable releases, every action pinned to a commit, a read-only workflow token*). Under `--declared`, that task prints the calls and rulesets it would send as JSON and calls GitHub for nothing. The About box has one source in `crate/pyproject.toml`, whose description, `homepage` URL, and `keywords` the task sends as the description, the homepage, and the topics. `mise run repo:audit` fails when the checks `.github/rulesets/main.json` requires differ from the names of the jobs the pull-request workflows end on, or when that job leaves another out of its `needs`, so renaming the `🗞️ Brief` job cannot leave every pull request waiting on a check that never reports. It also fails on any of these:

- More than one pull-request workflow ends on the same name
- The final job takes no fallback name outside a ready pull request (*as `🗞️ Brief` falls back to `🗒️ Summary`*), or the fallback is itself a required check
- The final job's `if` is anything but `${{ always() && !github.event.pull_request.draft }}`, since GitHub counts a skipped job as passed
- The `pull_request` trigger filters on `paths` or `paths-ignore`, since a pull request the filter leaves out reports no check

The table lists each row beside the task that runs the same check locally:

| **Row** | **Workflow** | **Runs Locally As** | **What It Checks** |
|---|---|---|---|
| `🪶 Format` | `🪻 CI` | `mise run rust:check` | Rust source matches `rustfmt` |
| `🪵 Lockfile` | `🪻 CI`, `🪻 Deploy` | `mise run lock:check` | Every lockfile matches its manifest |
| `🪲 Advisories` | `🪻 CI` | `mise run lock:audit` | `uv audit --locked` checks the Python lockfile. `mise audit` and `bun audit` find no published advisory against a tool `.mise/config.toml` pins or a package `site/bun.lock` resolves, and `mise audit` lists no tool as unchecked unless an `AUDIT_IGNORE` entry names it. The `AUDIT_IGNORE` variable of `.mise/config.toml` sets an advisory aside beside its reason only while it names no patched release, and an ignored advisory that gains one fails the row, naming the entry to delete and the release to lift to |
| `🪷 Audit` | `🪻 CI`, `🪻 Deploy` | `mise run repo:audit` | Every invariant the docstring at the head of `.mise/tasks/repo/audit.py` lists holds, from cross-config pin parity to the pull-request path filters, and the pytest suite under `tests/scripts` passes, as does the `vitest` suite of the release scripts there, which `mise run repo:vitest` runs alone |
| `🧷 Workflows` | `🪻 CI` | `mise run repo:lint` | `zizmor` reports no finding across the workflows and composite actions |
| `🪓 Unused` | `🪻 CI` | `mise run rust:unused` | Every dependency resolves the same features under `--workspace --exclude prose_wasm`, `-p prose`, and `-p prose -p prose_harness`, and `cargo-shear` reports no unused or misplaced dependency and no empty or unlinked source file |
| `🛂 Crates` | `🪻 CI` | `mise run rust:deny` | `cargo-deny` finds no vulnerable or yanked crate, no unmaintained crate a workspace member lists directly, no license outside the allow list, no source but crates.io, no wildcard requirement, and no second version of a crate unless `.cargo/deny.toml` skips it |
| `📎 Clippy` | `🪻 CI` | `mise run rust:lint` | `clippy` reports nothing across every target or in the build without the `native` feature |
| `🧵 Style` | `🪻 CI`, `🪻 Deploy` | `mise run repo:style` | All tracked files pass the pre-commit checks, including TOML formatting with `taplo` and TypeScript formatting with `oxfmt` |
| `🧬 Parity` | `🪻 CI` | `mise run rust:parity` | Building the `prose` binary after the workspace tests compiles the `prose` library no second time |
| `🥃 Proof · Corpus` | `🪻 CI` | `PROSE_PROOF_PROFILE=probe mise run rust:proof corpus` | The fixture tree settles in one pass at every line length and budget axis under both `target-version` settings, with every reported fix applied |
| `🥃 Proof · Settle` | `🪻 CI` | `PROSE_PROOF_PROFILE=probe mise run rust:proof settle` | Each rule alone and each ordered rule pair settles the fixture tree in one pass at every line length under both `target-version` settings, every seating that result rests on is declared in the registry, and each rule declaring `PRESERVES_TREE` keeps its input's tree |
| `🪻 Prose` | `🪻 CI` | `mise run py:lint` | The checkout's own build of *Prose* reports no rewrite and no lint finding in the repository's Python outside the fixture trees |
| `🛶 Wasm` | `🪻 CI` | `mise run wasm:lint` | `clippy` reports nothing in `prose_wasm` for the wasm target |
| `🪃 Browser` | `🪻 CI`, `🪻 Deploy` | `mise run wasm:pack`, `mise run wasm:smoke` | The packed web module formats Python in a browser smoke test, and under `🪻 Deploy` the docs site the later rows read serves that same module |
| `☂️ Coverage` | `🪻 CI`, `🪻 Deploy` | `mise run rust:coverage`, `mise run site:coverage` | The locked Rust workspace tests run under `cargo llvm-cov`, with `prose_wasm` tested separately against `prose` built without `native`. The vendored library sits outside the workspace, so its tests run under `cargo nextest run` before eligible doctests run under `cargo test --doc`. The Rust and docs-site coverage reports reach Codecov, whose status checks fail below **95%** on the project total and on each patch |
| `🪡 Typecheck` | `🪻 Deploy` | `mise run site:typecheck` | `tsc` reports no type error in the docs site |
| `🧶 Lint` | `🪻 Deploy` | `mise run site:lint` | The site's TypeScript passes `oxfmt` and `oxlint`, and contains no lint suppressions |
| `🧹 Cruft` | `🪻 Deploy` | `mise run site:cruft` | `knip` finds no dead code or unused dependency in the docs site |
| `🎞️ Press` | `🪻 Deploy` | `mise run site:links` | The docs site builds and every internal link resolves |
| `🖋️ Render` | `🪻 Deploy` | `mise run site:bake`, `mise run site:provision`, `mise run site:render` | Chromium computes the expected value for the marks, narrow breakpoints, and neutral surfaces the render suite lists on the pressed docs site, the shell card's language label clears its code, and in Chromium and WebKit the rules index eases its height with its rows through a family filter and keeps each slug on one line |
| `🦯 Axe · Light`, `🦯 Axe · Dark` | `🪻 Deploy` | `mise run site:bake`, `mise run site:sweep` | Every built page of the docs site reports no `axe-core` violation in Chromium in the color scheme the row names, which `PROSE_PAGES=light` or `PROSE_PAGES=dark` picks locally, color contrast included, measured from the rendered pixels for a lone character, a glyph outside the Basic Multilingual Plane, a translucent text color, and a text whose ground `axe-core` cannot resolve |
| `🧤 Handle` | `🪻 Deploy` | `mise run site:bake`, `mise run site:sweep` | In both color schemes, each built page passes the accessibility checks for the cards, tabs, listboxes, hovered links and buttons, and search matches available on that page. The sandbox checks include a sample configuration with a flagged key. Set `PROSE_PAGES=opened` to run these checks locally |
| `🍋 Squeeze` | `🪻 Deploy` | `mise run site:bake`, `mise run site:fit` | Every built page of the docs site fits a wide and a narrow viewport in Chromium, holds each inline code chip and the punctuation after it on one line, and gives each scrolling region a tab stop |
| `⚓ Settle` | `🪻 Corpus` | `mise run rust:settle` | The standard library settles in one pass at every line length, so a file whose formatting takes a second editing trip through the rules fails the row |
| `🎨 Mutations` | `🪻 Corpus` | `mise run rust:mutations` | The job reports every mutation of the standard library that one pass leaves unsettled, and fails only where the sweep itself does |
| `🦋 Delta` | `🪻 Corpus` | `mise run rust:delta` | The job reports how the branch changes the standard library's formatting against `main`. It reuses a matching baseline after checking the baseline label, each width's records, and every object reachable from the original and formatted corpus trees, and logs the reason whenever it rebuilds |
| `🪟 Imports` | `🪻 Corpus` | `mise run rust:imports` | Every standard-library module that imports before formatting still imports after it, each break attributed to the rules whose fixes reach it |
| `🪜 Subsets · Alignment`, one row per family | `🪻 Corpus` | `mise run rust:subsets` | The family's rules settle in one pass alone and in every ordered pair, and each one declaring `PRESERVES_TREE` keeps the tree its input parses to |
| `🎻` one row per platform, `🚢 sdist`, `🕯️ Validate` | `🪻 Release` | `mise run rust:wheel` | A wheel builds for every platform, the sdist builds and installs, and one wheel installs offline and runs. The local task builds the extension for the current platform alone |

`mise run repo:audit` holds this table to the workflow files, failing on any of these:

- A row naming no check or no workflow
- A row naming a workflow or a check the workflows do not carry, or a task `mise tasks` does not list
- A check running a task outside the `gha` group that its row does not match
- A matrix check with no row

A check's task matches its row where the row names that task, one of its aliases, or a task it depends on, so the `☂️ Coverage` rows pass while running `rust:upload` and `site:upload`. The family subset rows and the per-platform `🎻` rows take their names from `gha:plan` when the workflow runs, so one row of the table covers each set by naming one of its checks or the job name's text outside its matrix expression, as the `🎻` row does.

The corpus rows sweep the pinned interpreter's standard library rather than the fixture tree, and [**Sweeping a Corpus**](#-sweeping-a-corpus) above covers their tasks, the variables that narrow them, and how the `🪻 Corpus` workflow scopes its subset rows.

---

## 🚢 Releasing

The repository holds one draft release for the version `crate/Cargo.toml` names on `main`, which the `🪻 Draft` workflow keeps current as pull requests land. Publishing that draft lands the bare tag (*`1.2.3`*) that starts the `🪻 Release` workflow, which builds the wheels and the sdist and sends them to [**PyPI**](https://docs.pypi.org/trusted-publishers/). `.github/settings.toml` turns on [**immutable releases**](https://docs.github.com/en/code-security/supply-chain-security/understanding-your-software-supply-chain/immutable-releases), so neither a published release nor its version can be replaced.

`mise release` takes a release from that draft to the next one. Run it at a terminal, from a clean checkout of `main` at the commit GitHub holds, with `gh` signed in to an account that may write to the repository. Before anything publishes, it checks that:

- One draft of the version is open, and no tag carries the version yet
- The checkout is clean, at the head of `main`
- The workflow runs on that commit have passed, `🪻 Draft` among them, waiting for any still running
- No [**Dependabot alert**](https://docs.github.com/en/code-security/concepts/supply-chain-security/about-dependabot-alerts) is open
- GitHub matches the tracked settings, rulesets, About box, and labels
- The milestone of a minor release holds no open item

### Questions at a Terminal

A run asks each of these as it reaches it. A yes is `y` or `yes`, and any other answer to a yes-or-no question leaves the write it names unmade.

| **Question** | **Asked** |
|---|---|
| `What will the next version be?` | At the start, where `--next` is absent and `main` still names the version releasing. A blank answer takes the version offered, which is the next patch, or the one an open issue already names |
| `Approve these notes?` | After the checks pass, beneath the draft's generated notes |
| `Publish 1.2.3 at <commit>?` | Once the notes are approved, as the last question before the release is public |
| `Look again?` | Where a confirming step is still waiting after publishing |
| `Close milestone 1.2?` | Only where a run finds the release already published and its minor milestone still open. The question names the open items too where `--defer-open` moves them |

Once the notes and the publish are approved, the run makes every later write without asking again. It publishes the draft at the checked commit with the approved notes as its body, reads the tag back, runs the confirming steps, closes the milestone of a minor release, and, given a next version, numbers the next release. A rerun picks up where the last one stopped, and where it finds the release published, `--publish <commit>` naming the released commit answers the milestone question, beside `--approve-notes <digest>` where items are to move.

Away from a terminal, and under `--json` anywhere, nothing is asked. Where an approval is needed, the run stops with exit `11` and names the flags that approve what it showed, first `--approve-notes <digest>` for the notes and then `--publish <commit>` for the commit.

### Flags

| **Flag** | **Effect** |
|---|---|
| `--next <version>` | Numbers the next release once this one is confirmed |
| `--dry-run` | Rehearses the release, running the checks, showing the notes, and naming each later step, while sending nothing. It takes no `--publish` |
| `--defer-open` | Moves the open items of a minor release's milestone to the open milestone of the next minor line, or out of every milestone where none is open, in place of blocking on them |
| `--approve-notes <digest>` | Approves the notes, and any open items deferred with them, that the digest names |
| `--publish <commit>` | Approves publishing at that full commit SHA |
| `--no-wait` | Exits at once where the run would otherwise wait |
| `--json` | Writes each step as one [**JSON line**](https://jsonlines.org/) as it happens, with all other output on standard error |

### Confirming Steps

After publishing, the run reads the tag back and then takes each of these steps in turn, watching a workflow run that is still going:

| **Step** | **Passes Once** |
|---|---|
| `release-workflow` | The `🪻 Release` run the tag started succeeds |
| `deploy-workflow` | The `🪻 Deploy` run that workflow dispatches on `main` succeeds |
| `install` | `uv` installs `prose-formatter` at the version from PyPI into a throwaway environment, and `prose --version` prints it |

A step that fails stops the run with exit `13`, and one still waiting away from a terminal, or under `--no-wait`, stops it with exit `75`, each naming the command that finishes the release.

### Numbering the Next Release

With a next version, the run finishes by making these writes in order:

1. Files the issue that numbers the release, assigned to the account `gh` is signed in as
2. Pushes a branch holding `mise bump <version>`, made in a temporary checkout of `main`
3. Opens the pull request that closes the issue, holding the bump alone
4. Turns on [**auto-merge**](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/automatically-merging-a-pull-request) for that pull request and no other, so it merges once its required checks pass, and `🪻 Draft` then opens the next draft

A rerun with the same `--next` makes only the writes still missing, and merges `main` into the branch where the branch has fallen behind. A next version that is not above the one releasing, or that a release or tag already holds, is refused. Away from a terminal and without `--next`, the run ends with exit `0` and a last line saying the bump is still owed.

`mise bump` also runs by hand, taking `patch`, `minor`, `major`, or an exact version above the present one (*`mise bump 1.2.3`*), and moving both `crate/Cargo.toml` and the `prose` entry of `Cargo.lock`.

### Exit Codes

| **Code** | **Meaning** |
|---|---|
| `0` | Done. A bump may still be owed where no next version was given, and the last line says so |
| `1` | An error |
| `2` | Bad usage |
| `10` | Blocked, by a check, an open milestone item, a misplaced tag, or a next version refused before publishing |
| `11` | Awaiting approval |
| `12` | `main` moved from the commit `--publish` names, so approve the new one |
| `13` | The release is out, and a later step failed or `--next` was refused |
| `75` | Waiting, on GitHub, on PyPI, or on another run of the same checkout. A rehearsal that passes also ends here |
