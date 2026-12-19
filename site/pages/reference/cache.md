---
description: "Covers the per-user cache, the `[cache]` keys, the `--no-cache` flag, and the `prose cache` subcommands."
---

# Cache

*Prose* caches each file's result, keyed on the file's bytes, its path as the run names it, the source type the run reads it as, the configuration that governs it, the rules the run selects, the *Prose* version, and the diagnostic anchor, meaning whether the entry's diagnostics refer to the text before or after a rewrite. A repeat `prose check` or `prose format` over an unchanged file then costs a stat, a hash, and a deserialize, because a cache hit prints the stored diagnostics without running the pipeline. The [**`Cache`**](/architecture/cache) type page covers how the key is derived from those inputs and how eviction keeps the cache within its caps.

The cache is on by default, with the `[cache]` table tuning it, `--no-cache` bypassing it for one run, and `prose cache clean` emptying it.

A `prose format` run that rewrites a file stores no entry under the key of the bytes it replaces, because the rewrite changes them. When the run settled, it stores an entry under the rewrite-anchored key of the bytes it wrote, so that file's next `prose format` hits as well. Where the last trip landed no edit (*excluding a trip whose edits cancel out*), a settled plain `prose format` also stores that unchanged entry under the as-written key of the landed bytes, whether the run rewrote the file or left it unchanged, so a following `prose check` hits the cache without running the pipeline again. A run with a `json`, `sarif`, or `github` output format stores no settled-output entry, and neither does one that hit the trip cap, reported an unstable output, wrote a notebook, or wrote syntax the configured `target-version` refuses. A file the run leaves unchanged also gets its rewrite-anchored entry, which is why a second `prose format` over an already-formatted tree hits on every file. The rewriting run records the key of the bytes it wrote in the generation's ledger, so a later `prose format` run whose eighth pass still edits those bytes raises the [**unstable-output**](/reference/cli#unstable-output) notice and names the rules editing them.

## Location

The cache lives per user, at a path that depends on the platform:

| **Platform** | **Path** |
|---|---|
| Linux | `$XDG_CACHE_HOME/prose` (*default `~/.cache/prose`*) |
| macOS | `~/Library/Caches/prose` |
| Windows | `%LOCALAPPDATA%\prose` |

Each entry is one file named by the 64-character lowercase hex form of its key, stored in `postcard` for small size and fast deserialization, inside a generation subdirectory named by a digest of the *Prose* version and the private entry-format version. One `ls` a level down shows the layout, and the [**LRU Eviction**](/architecture/cache#lru-eviction) section of the `Cache` Type page covers when an older generation is deleted.

`PROSE_CACHE_DIR` overrides the platform default and is used exactly as given, with no subdirectory appended, so a CI runner or a test harness can pin the cache to a known path whatever the runner's home directory looks like. The platform default comes from the [`dirs`](https://docs.rs/dirs) crate, which reads `XDG_CACHE_HOME` on Linux.

## Configuration

The keys under the `[cache]` table (*`[tool.prose.cache]` in a `pyproject.toml`*):

<ConfigKeys section="cache" />

The sample below raises both caps above their defaults, for a tree whose entries outgrow them:

```toml config
[cache]
enabled      = true
max-entries  = 25000
max-size-mib = 250
```

## `--no-cache`

`--no-cache` skips both lookups and writes for one run of `prose check` or `prose format`, overriding a configured `enabled = true`.

```bash
prose check --no-cache .
prose format --no-cache src/
```

## `prose cache clean`

`prose cache clean` deletes every entry, along with any `.tmp` file an interrupted insert left, and prints the bytes freed and the number of entries deleted.

```bash
$ prose cache clean
removed 142 entries (8124416 bytes)
```

It exits `0` on success and `4` on a permission or filesystem failure, with the error printed to stderr.

## `prose cache compact`

`prose cache compact` runs the eviction pass immediately, evicting entries from a cache past its `[cache] max-size-mib` or `max-entries` cap and printing the bytes and entries it removed. Eviction otherwise runs only at the end of a run over paths that wrote an entry, so a project that lowers a cap sees the new cap take effect only after the next such run, or after `compact`.

```bash
$ prose cache compact
removed 17 entries (2097152 bytes)
```

## `prose cache info`

`prose cache info` prints the cache directory's resolved path, its entry count, its total size in bytes, and the mtimes of its oldest and newest entries as relative ages. It shows whether `PROSE_CACHE_DIR` resolved to the expected path and whether recent runs are writing entries.

```bash
$ prose cache info
path: ~/Library/Caches/prose
entries: 142
bytes: 8124416
oldest: 2d ago
newest: 5m ago
```

## Hit-Miss Telemetry

The global `--verbose` flag prints one line of cache counts to stderr ahead of the closing summary of each `prose check` or `prose format` run:

```bash
$ prose --verbose check src/
cache: 23 hits, 4 misses, 27 files
```

When `--no-cache` is set or `[cache] enabled = false`, the line reads `cache: bypassed`.

## Corrupt-Entry Recovery

A read or write error never fails a run. A corrupt entry counts as a miss, the run formats the file in full, and the next insert overwrites the corrupt entry.
