# Upstream

Vendored from `annotate-snippets` 0.12.18 (crates.io), source commit `56b9d04fddd97d0a981a893d813e4998795b601c`.

Changes from upstream, all leaving every rendered byte unchanged:

- A line that is printable ASCII skips the per-char width, replacement, and clipping work
- Line lookups by number or byte offset use the line table's order instead of a scan
- `StyledBuffer::render` resolves a style once per run of characters sharing one

Drop this folder and the `[patch.crates-io]` entry once an upstream release carries the same paths.
