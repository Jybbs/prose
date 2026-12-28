baseline_binary() {
  (cd "$1" && unset CARGO_TARGET_DIR && PROSE_BASELINE_BUILD=1 built_binary)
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
  local profile requested="${PROSE_DELTA_PROFILE:-profiling}"
  profile=$(python -c '
import sys, tomllib
with open("Cargo.toml", "rb") as manifest:
    profiles = tomllib.load(manifest).get("profile", {})
print(sys.argv[1] if sys.argv[1] in profiles else "release")
' "$requested") || return
  if [[ $profile != "$requested" ]]; then
    echo "$PWD defines no $requested profile, building release instead" >&2
  fi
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
  local side="$1" binary="$2" width="$3" target="$4" status=0 work
  local root record
  root=$(cd "$stage" && pwd) || return
  record="$root/.git/$side-$width"
  work=$(mktemp -d "$root/$side-$width.XXXXXX")
  git -C "$stage" archive "$(< "$stage/.git/pristine")" | tar -x -C "$work"
  printf '%s\n' \
    "code-line-length = $width" \
    'report-unstable-output = false' \
    "target-version = \"$target\"" \
    > "$work/prose.toml"
  "$binary" format --no-cache --output-format json "$work" \
    2> "$record.log" \
    | "$reducer" "$work/" \
    > "$record.ndjson" || status=$?
  (( status <= 4 )) || fail_width "$binary exited $status" "$width" "$record"
  [[ -z $(record_lacks "$record.ndjson") ]] \
    || fail_width "$binary wrote no summary of visited files and rule counts" \
      "$width" "$record"
  GIT_INDEX_FILE="$record.index" git --git-dir="$stage/.git" --work-tree="$work" \
    add --all
  GIT_INDEX_FILE="$record.index" git --git-dir="$stage/.git" write-tree > "$record"
  rm -rf "$work" "$record.index"
}

format_widths() {
  local target="$1" pair pid pids=() reducer width failed=0
  shift
  reducer=$(probe_binary record probe --quiet) || return
  for width in $(delta_widths); do
    for pair in "$@"; do
      printf '%s at width %s\n' "${pair%%=*}" "$width"
      format_side "${pair%%=*}" "${pair#*=}" "$width" "$target" &
      pids+=("$!")
    done
  done
  for pid in "${pids[@]}"; do
    wait "$pid" || failed=1
  done
  (( ! failed ))
}

record_lacks() {
  jq -rs '
    if all(type == "object") | not then
      "only JSON objects"
    else
      map(select(.kind == "summary"))
      | if (length == 1 and .[0].files_visited > 0) | not then
          "one summary of visited files"
        elif
          .[0].rules_fired
          | type == "object"
            and all(.[]; type == "number" and (tojson | test("^[0-9]{1,19}$")))
        then
          empty
        else
          "whole, nonnegative rule counts"
        end
    end
  ' "$1" || echo "valid JSON"
}

stage_corpus() {
  local corpus="$1" git_dir="$stage/.git" tree
  git init -b delta -q "$stage" || return
  mkdir -p "$git_dir/info" || return
  printf '%s\n' '*' '!*/' '!*.py' '!*.pyi' '!*.pyw' > "$git_dir/info/exclude" || return

  tree=$(
    set -o pipefail
    git -c core.ignorecase=false --git-dir="$git_dir" --work-tree="$corpus" \
      ls-files -z --others --exclude-from="$git_dir/info/exclude" \
      | GIT_INDEX_FILE="$git_dir/corpus.index" git --git-dir="$git_dir" \
        --work-tree="$corpus" update-index -z --add --stdin || exit
    GIT_INDEX_FILE="$git_dir/corpus.index" git --git-dir="$git_dir" write-tree
  ) || return
  printf '%s\n' "$tree" > "$git_dir/pristine" || return
  rm -f "$git_dir/corpus.index"
}
