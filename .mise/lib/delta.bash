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
  python -c '
import json, sys
from collections import Counter

def integer(text):
    return float(text) if text.startswith("-") else int(text)

def is_count(value):
    return type(value) is int and value < 2**64

def is_fix(record):
    return (
        record.keys() == {"code", "filename"}
        and (record["code"] is None or isinstance(record["code"], str))
        and isinstance(record["filename"], str)
    )

def lacks(records):
    if not all(isinstance(record, dict) for record in records):
        return "only JSON objects"
    summaries = [record for record in records if record.get("kind") == "summary"]
    visited   = [summary.get("files_visited") for summary in summaries]
    if len(visited) != 1 or not is_count(visited[0]) or visited[0] == 0:
        return "one summary of visited files"
    version = summaries[0].get("schema_version")
    if not is_count(version) or version != 1:
        return "a summary of schema version 1"
    counts = summaries[0].get("rules_fired")
    if not isinstance(counts, dict) or not all(map(is_count, counts.values())):
        return "whole, nonnegative rule counts"
    fixes = [record for record in records if record is not summaries[0]]
    if not all(map(is_fix, fixes)):
        return "a filename and code per fix"
    fired = Counter(fix["code"] for fix in fixes if fix["code"] is not None)
    total = summaries[0].get("diagnostics_total", fired.total())
    if not is_count(total) or total != fired.total() or Counter(counts) != fired:
        return "a fix per diagnostic its summary counts"

def read(line):
    record = decode(line)
    if "\\" in line or "kind" in line:
        json.dumps(record, allow_nan=False, ensure_ascii=False).encode()
    return record

def unique(pairs):
    record = dict(pairs)
    if len(record) < len(pairs):
        raise ValueError("a key repeats")
    return record

decode = json.JSONDecoder(
    object_pairs_hook=unique, parse_constant=sys.exit, parse_int=integer
).decode
try:
    with open(sys.argv[1], encoding="utf-8") as lines:
        missing = lacks([read(line) for line in lines if line.strip(" \t\r\n")])
except (RecursionError, ValueError) as error:
    sys.exit(f"{sys.argv[1]}: {error}")
if missing:
    print(missing)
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
