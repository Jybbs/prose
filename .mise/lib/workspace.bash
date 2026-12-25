PROOF_TARGETS=(corpus settle)

nextest() {
  if ((${#forwarded[@]})); then
    cargo nextest run "$@" --no-tests=pass "${forwarded[@]}"
  else
    cargo nextest run "$@"
  fi
}

doctests() {
  local packages
  packages=$(cargo metadata --format-version 1 --locked --no-deps \
    | jq -r '.packages[] | select(any(.targets[]; .doctest)) | "--package=" + .name')
  if [[ -n $packages ]]; then
    cargo test --doc --locked $packages ${forwarded[@]+"${forwarded[@]}"}
  fi
}

split_proof() {
  cargo nextest run \
    ${PROSE_PROOF_PROFILE:+--cargo-profile "$PROSE_PROOF_PROFILE"} \
    --exclude prose_wasm \
    --locked \
    "${PROOF_TARGETS[@]/#/--test=}" \
    --workspace
}

split_suite() {
  local targets
  targets=$(suite_targets) || return

  "$@" --bins --exclude prose_wasm --lib --locked --workspace $targets
  vendored "$@"
}

vendored() {
  "$@" --lib --locked --package annotate-snippets@0.12.18
}

split_workspace() {
  "$@" --exclude prose_wasm --locked --workspace
  "$@" --locked --package prose_wasm
}

suite_targets() {
  cargo metadata --format-version 1 --no-deps \
    | jq --args -r '
        .packages[].targets[]
        | select(.kind == ["test"] and (.name | IN($ARGS.positional[]) | not))
        | "--test=" + .name' \
      "${PROOF_TARGETS[@]}"
}

wasm_reach() {
  cargo metadata --format-version 1 --no-deps \
    | jq -r '
        .workspace_root as $root
        | (.packages
            | map({
                key: (.manifest_path | rtrimstr("/Cargo.toml")),
                value: [.dependencies[] | select(.path and .kind != "dev") | .path]
              })
            | from_entries) as $paths
        | def reach: ., ($paths[.][]? | reach);
          [.packages[]
            | select(.name == "prose_wasm")
            | .manifest_path
            | rtrimstr("/Cargo.toml")
            | reach]
        | unique[]
        | ltrimstr($root + "/")'
}

workspace_members() {
  cargo metadata --format-version 1 --no-deps \
    | jq -r '
        .workspace_root as $root
        | .packages[].manifest_path
        | ltrimstr($root + "/")
        | rtrimstr("/Cargo.toml")'
}
