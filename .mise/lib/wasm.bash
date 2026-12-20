wasm_cargo() {
  local subcommand="$1"
  shift
  cargo "$subcommand" \
    --locked \
    --package prose_wasm \
    --profile wasm-release \
    --target wasm32-unknown-unknown \
    "$@"
}

# Keep the production and panic-test bindings in separate directories. Bind
# each Cargo artifact before building the next feature selection.
wasm_bind() {
  local out="$1" target
  shift
  target=$(
    cargo metadata --format-version 1 --locked --no-deps | jq -er .target_directory
  )
  wasm_cargo build "$@"
  wasm-bindgen \
    --experimental-reset-state-function \
    --out-dir "$out" \
    --target web \
    "$target/wasm32-unknown-unknown/wasm-release/prose_wasm.wasm"
  wasm-opt -O --output "$out/prose_wasm_bg.wasm" "$out/prose_wasm_bg.wasm"
}

wasm_smoke() {
  local stage="$1" file
  shift
  for file in prose_wasm.{js,d.ts} prose_wasm_bg.wasm{,.d.ts}; do
    [[ -s "$stage/web/$file" ]] || { echo "Missing $file" >&2; return 1; }
  done
  if grep -q panic_for_test "$stage/web/"*.{js,ts}; then
    echo 'Test binding in production module' >&2
    return 1
  fi
  wasm_bind "$stage/panic" --features smoke
  (
    cd site
    source "$MISE_PROJECT_ROOT/.mise/lib/browsers.bash"
    install_browsers chromium
    export PROSE_WASM_STAGE="$stage"
    vitest run --config .vitepress/vitest.config.ts --project wasm "$@"
  )
}
