# Read the exact revisions from the installed Playwright CLI. Keep revisions
# another worktree uses, including when this checkout runs an older lockfile.
install_browsers() {
  local engine executable plan location locations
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
    if [[ $engine == chromium ]]; then
      unset PROSE_CHROMIUM
      while IFS= read -r location; do
        for executable in "$location"/chrome-headless-shell-*/chrome-headless-shell; do
          if [[ -f $executable ]]; then
            export PROSE_CHROMIUM="$executable"
            break 2
          fi
        done
      done <<< "$locations"
    fi
  done
}
