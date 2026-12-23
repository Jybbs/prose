# Upstream

Vendored from `annotate-snippets` 0.12.18 (crates.io), source commit `56b9d04fddd97d0a981a893d813e4998795b601c`.

Changes from upstream, all leaving every rendered byte unchanged:

- A line that is printable ASCII skips the per-char width, replacement, and clipping work, and a char index into an ASCII line is its byte offset
- Line lookups by number or byte offset use the line table's order instead of a scan
- `StyledBuffer::render` resolves a style once per run of characters sharing one
- Unit tests in `graphics.rs`, `source_map.rs`, and `styled_buffer.rs` check each fast path against the per-char walk

Drop this folder, the `[patch.crates-io]` entry, and the `path` on the dependency in `crate/Cargo.toml` once an upstream release carries the same paths.
