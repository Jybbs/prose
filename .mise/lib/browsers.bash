# Read the exact revisions from the installed Playwright CLI. Keep revisions
# another worktree uses, including when this checkout runs an older lockfile.
install_browsers() {
  local engine plan location locations
  for engine in "$@"; do
    plan=$(playwright install --dry-run --only-shell "$engine")
    locations=$(sed -n 's/^ *Install location: *//p' <<< "$plan")
    if [[ -z $locations ]]; then
      echo "No Playwright install location for $engine" >&2
      return 1
    fi
    while IFS= read -r location; do
      if [[ ! -f "$location/INSTALLATION_COMPLETE" ]]; then
        playwright install --only-shell "$engine"
        break
      fi
    done <<< "$locations"
  done
}
