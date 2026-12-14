baseline_binary() {
  (cd "$1" && unset CARGO_TARGET_DIR && built_binary)
}

baseline_label() {
  printf '%s (%s)\n' "$1" "$(git -C "$1" describe --always --dirty)"
}

baseline_root() {
  local tree
  tree=$(baseline_tree "${1:-main}")
  [[ -d "$tree" ]] || {
    echo "no baseline worktree at $tree, add it with mise run rust:baseline" >&2
    return 1
  }
  git -C "$tree" rev-parse --show-toplevel
}

baseline_tree() {
  local tree="$1"
  [[ -d "$tree" ]] || tree="$MISE_PROJECT_ROOT/../$1"
  printf '%s\n' "$tree"
}

built_binary() {
  local profile="${PROSE_DELTA_PROFILE:-profiling}"
  grep -q "^\[profile\.$profile\]" Cargo.toml || {
    echo "$PWD defines no $profile profile, building release instead" >&2
    profile=release
  }
  probe_binary prose "$profile"
}

delta_widths() {
  echo "${PROSE_DELTA_WIDTHS:-40 50 60 79 88 100}"
}

fail_width() {
  echo "$1 at width $2, stderr at $3.log" >&2
  exit 1
}

format_side() {
  local side="$1" binary="$2" width="$3" target="$4" work="$5" status=0
  local record="$stage/.git/$side-$width"
  printf '%s\n' \
    "code-line-length = $width" \
    'report-unstable-output = false' \
    "target-version = \"$target\"" \
    > "$work/prose.toml"
  "$binary" format --no-cache --output-format json "$work" \
    2> "$record.log" \
    | jq --arg stage "$work/" -c '
        if .kind == "summary" then select(.schema_version == 1)
        else {code, filename: (.filename | ltrimstr($stage))} end' \
    > "$record.ndjson" || status=$?
  (( status <= 4 )) || fail_width "$binary exited $status" "$width" "$record"
  jq -es 'map(select(.kind == "summary")) | length == 1 and .[0].files_visited > 0' \
    "$record.ndjson" > /dev/null \
    || fail_width "$binary visited no file" "$width" "$record"
  GIT_INDEX_FILE="$record.index" GIT_DIR="$stage/.git" GIT_WORK_TREE="$work" \
    git add --all
  GIT_INDEX_FILE="$record.index" GIT_DIR="$stage/.git" git write-tree > "$record"
  rm -rf "$work" "$record.index"
}

format_widths() {
  local target="$1" pair pid pids=() width work failed=0
  shift
  for width in $(delta_widths); do
    for pair in "$@"; do
      printf '%s at width %s\n' "${pair%%=*}" "$width"
      work=$(mktemp -d "$(cd "$stage" && pwd)/${pair%%=*}-$width.XXXXXX")
      staged archive "$(< "$stage/.git/pristine")" | tar -x -C "$work"
      format_side "${pair%%=*}" "${pair#*=}" "$width" "$target" "$work" &
      pids+=("$!")
    done
  done
  for pid in "${pids[@]}"; do
    wait "$pid" || failed=1
  done
  (( ! failed ))
}

stage_corpus() {
  staged init -b delta -q
  mkdir -p "$stage/.git/info"
  printf '%s\n' '*' '!*/' '!*.py' '!*.pyi' '!*.pyw' > "$stage/.git/info/exclude"

  GIT_DIR="$stage/.git" GIT_WORK_TREE="$1" \
    git ls-files -z --others --exclude-from="$stage/.git/info/exclude" \
    | GIT_INDEX_FILE="$stage/.git/corpus.index" GIT_DIR="$stage/.git" \
      GIT_WORK_TREE="$1" git update-index -z --add --stdin
  GIT_INDEX_FILE="$stage/.git/corpus.index" GIT_DIR="$stage/.git" git write-tree \
    > "$stage/.git/pristine"
  rm -f "$stage/.git/corpus.index"
}

staged() {
  git -C "$stage" -c gc.auto=0 "$@"
}
