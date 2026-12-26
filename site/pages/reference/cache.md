---
description: "Covers the per-user cache, the `[cache]` keys, the `--no-cache` flag, and the `prose cache` subcommands."
---

# Cache

*Prose* caches each file's result, keyed on the file's bytes, its path as the run names it, the source type the run reads it as, the configuration that governs it, the rules the run selects, the *Prose* version, and the diagnostic anchor, meaning whether the entry's diagnostics refer to the text before or after a rewrite. A repeat `prose check` or `prose format` over an unchanged file then costs a stat, a hash, and a deserialize, because a cache hit prints the stored diagnostics without running the pipeline. For a `prose check` in the default `text` format, the entry also stores the rendered report compressed with LZ4 beside its color setting, so a repeat hit under the same color writes the stored block without rendering the snippets again. The [**`Cache`**](/architecture/cache) type page covers how the key is derived from those inputs and how eviction keeps the cache within its caps.

The cache is on by default, with the `[cache]` table tuning it, `--no-cache` bypassing it for one run, and `prose cache clean` emptying it.

A `prose format` run that rewrites a file stores no entry under the key of the bytes it replaces, because the rewrite changes them. When the run settled, it stores an entry under the rewrite-anchored key of the bytes it wrote, so that file's next `prose format` hits as well. Where the last trip landed no edit (*excluding a trip whose edits cancel out*), a settled plain `prose format` also stores that unchanged entry under the as-written key of the landed bytes, whether the run rewrote the file or left it unchanged, so a following `prose check` hits the cache without running the pipeline again. A run with a `json`, `sarif`, or `github` output format stores no settled-output entry, and neither does one that hit the trip cap, reported an unstable output, wrote a notebook, or wrote syntax the configured `target-version` refuses. A file the run leaves unchanged also gets its rewrite-anchored entry, which is why a second `prose format` over an already-formatted tree hits on every file. Immediately before replacing a file, *Prose* checks that the path still names the same file and that its bytes still match the input. If either changed and the file does not already hold the formatted output, the run reports a conflict and leaves the editor's save in place. A save landing between that check and the replacement can still be overwritten. After a successful module rewrite, *Prose* records the key of the bytes it wrote in the generation's ledger, so a later `prose format` run whose eighth pass still edits those bytes raises the [**unstable-output**](/reference/cli#unstable-output) notice and names the rules editing them.

## Location

The cache lives per user, at a path that depends on the platform:

| **Platform** | **Path** |
|---|---|
| Linux | `$XDG_CACHE_HOME/prose` (*default `~/.cache/prose`*) |
| macOS | `~/Library/Caches/prose` |
| Windows | `%LOCALAPPDATA%\prose` |

Each entry is one file named by the 64-character lowercase hex form of its key, stored in `postcard` for small size and fast deserialization, inside a generation subdirectory named `prose-` followed by 16 lowercase hex digits derived from the *Prose* version and the private entry-format version. One `ls` a level down shows the layout, and the [**LRU Eviction**](/architecture/cache#lru-eviction) section of the `Cache` Type page covers when an older generation is deleted.

`PROSE_CACHE_DIR` selects the directory that holds the generations. Choose a real directory you control. *Prose* rejects a symlink, your home directory, and the filesystem root. If it cannot open the cache, a formatting or checking run warns and continues without caching.

Give each account its own cache. On Linux and macOS, *Prose* creates a generation directory that only its owner can read or write (*mode `0700`*), so a second account running the same release against the same `PROSE_CACHE_DIR` gets the warning and runs without caching.

### Ownership and Migration

*Prose* writes a `.prose-cache` marker when it creates a generation. Cleanup removes files from a generation only where it has both a recognized name and a valid marker. It leaves links, unknown files, and nested directories alone, including those inside a marked generation. Files directly in the shared directory stay in place. A run that stops while creating a generation can leave a `.prose-<16 lowercase hex digits>.tmp` directory there, and cleanup removes it once it has sat for an hour and holds nothing beside the marker.

Older releases left unmarked directories or loose entries. A new release starts with a cold cache and builds its own generation as you work. To reclaim old space, stop older *Prose* processes and review the old files before removing only those you can identify as disposable. Leave uncertain files in place. Never add a marker by hand or run an older release's cleanup against a shared directory. An empty directory under a generation name, which an interrupted cleanup can leave, is replaced with a marked one. Where a directory under that name holds anything but no valid marker, choose a fresh directory with `PROSE_CACHE_DIR`.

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

`prose cache clean` removes keyed files, the `own-output` ledger, and temporary files named `.prose-<16 lowercase hex digits>.tmp` in owned generations. It prints the number of files removed and the bytes freed, with both figures leaving out `.prose-0000000000000000.tmp`, which on Linux and macOS holds the entry sizes that [**LRU Eviction**](/architecture/cache#lru-eviction) totals.

```bash
$ prose cache clean
removed 142 entries (8124416 bytes)
```

It exits `0` on success and `4` on a permission or filesystem failure, or where another process keeps a generation locked for five seconds, with the error printed to stderr.

## `prose cache compact`

`prose cache compact` runs the eviction pass immediately, evicting entries from a cache past its `[cache] max-size-mib` or `max-entries` cap and printing the bytes and entries it removed. Eviction otherwise runs at the end of a run over paths that wrote an entry, even if writing or flushing the output failed, so a project that lowers a cap sees the new cap take effect only after the next such run, or after `compact`.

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
