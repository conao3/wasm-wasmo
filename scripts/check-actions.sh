#!/usr/bin/env bash
# Checks that every action in .github/workflows agrees with actions.lock.
# An action the lock does not know is a warning, or an error with --strict.
set -euo pipefail

cd "$(dirname "$0")/../.github/workflows"
lock=actions.lock
strict="${1:-}"
status=0

fail() {
  echo "$1" >&2
  status=1
}

# Prints the actions the lock lists for one workflow.
listed() {
  awk -v key="    '.github/workflows/$1':" '
    $0 == key { found = 1; next }
    found && !/^        - / { exit }
    found { gsub(/\047/, "", $2); print $2 }
  ' "$lock"
}

for workflow in *.yml; do
  used=()
  while IFS= read -r line; do
    [[ "$line" =~ uses:\ +\.\.?/ ]] && continue
    if [[ ! "$line" =~ uses:\ +([^@[:space:]]+)@([^@[:space:]]+)$ ]]; then
      fail "$workflow: write 'uses: owner/repo@ref':$line"
      continue
    fi
    key="${BASH_REMATCH[1],,}@${BASH_REMATCH[2]}"
    used+=("$key")
    if ! listed "$workflow" | grep -qxF "$key"; then
      if [[ "$strict" == --strict ]]; then
        fail "$workflow: $key is not in $lock; run gh actions-lock"
      else
        echo "::warning file=.github/workflows/$workflow::$key is not in $lock; run gh actions-lock"
      fi
    fi
  done < <(grep -E '^ *(- )?uses:' "$workflow")
  while IFS= read -r key; do
    [[ -n "$key" ]] || continue
    [[ " ${used[*]} " == *" $key "* ]] || fail "$workflow: $lock lists $key, which the workflow does not use"
  done < <(listed "$workflow")
done
exit "$status"
