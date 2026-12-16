baseline_binary() {
  (cd "$1" && unset CARGO_TARGET_DIR && built_binary)
}

baseline_label() {
  printf '%s (%s)\n' "$1" "$(git -C "$1" describe --always --dirty)"
}

baseline_root() {
  local name="${1:-main}" tree
  tree="$name"
  [[ -d "$tree" ]] || tree="$MISE_PROJECT_ROOT/../$name"
  if [[ "$name" == main && ! -d "$tree" ]]; then
    git worktree add --detach "$tree" main >&2 || return
  fi
  git -C "$tree" rev-parse --show-toplevel
}

built_binary() {
  local profile="${PROSE_DELTA_PROFILE:-probe}"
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
  git_in "$work" commit --allow-empty -am "$side at width $width" -q
  staged tag -f "$side-$width" "$(git_in "$work" rev-parse HEAD)" > /dev/null
  staged worktree remove --force "$work"
}

format_widths() {
  local target="$1" pair pid pids=() width work failed=0
  shift
  for width in $(delta_widths); do
    for pair in "$@"; do
      printf '%s at width %s\n' "${pair%%=*}" "$width"
      work=$(scratch_dir "delta-${pair%%=*}-$width")
      staged worktree add -q --detach "$work" pristine
      format_side "${pair%%=*}" "${pair#*=}" "$width" "$target" "$work" &
      pids+=("$!")
    done
  done
  for pid in "${pids[@]}"; do
    wait "$pid" || failed=1
  done
  (( ! failed ))
}

git_in() {
  local dir="$1"
  shift
  git -C "$dir" \
    -c commit.gpgsign=false \
    -c gc.auto=0 \
    -c tag.gpgsign=false \
    -c user.email=delta@prose.fyi \
    -c user.name=prose-delta \
    "$@"
}

stage_corpus() {
  local commit git_dir="$stage/.git" tree
  [[ "$git_dir" == /* ]] || git_dir="$PWD/$git_dir"
  staged init -b delta -q || return
  mkdir -p "$git_dir/info" || return
  printf '%s\n' '*' '!*/' '!*.py' '!*.pyi' '!*.pyw' > "$git_dir/info/exclude" || return

  tree=$(
    set -o pipefail
    cd "$1" || exit
    export GIT_DIR="$git_dir" GIT_INDEX_FILE="$git_dir/corpus.index" GIT_WORK_TREE=.
    git -c core.ignorecase=false ls-files -z --others \
      --exclude-from="$git_dir/info/exclude" \
      | git update-index -z --add --stdin || exit
    git write-tree
  ) || return
  commit=$(staged commit-tree -m pristine "$tree") || return
  staged update-ref refs/heads/delta "$commit" || return
  staged tag pristine delta
}

staged() {
  git_in "$stage" "$@"
}
