#!/usr/bin/env bash
# Checks that every action in .github/workflows is pinned to a commit and agrees with actions.lock.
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

# Prints the `ref` and `commit` of one dependency in the lock.
locked() {
  awk -v key="    '$1':" '
    $0 == key { found = 1; next }
    found && /^    [^ ]/ { exit }
    found && ($1 == "ref:" || $1 == "commit:") { gsub(/\047/, "", $2); print $2 }
  ' "$lock"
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
    if [[ ! "$line" =~ uses:\ +([^@[:space:]]+)@([0-9a-f]{40})\ \#\ (v[0-9]+\.[0-9]+\.[0-9]+)$ ]]; then
      fail "$workflow: write 'uses: owner/repo@<commit> # vX.Y.Z':$line"
      continue
    fi
    IFS=/ read -r owner repo _ <<< "${BASH_REMATCH[1],,}"
    commit="${BASH_REMATCH[2]}"
    version="${BASH_REMATCH[3]}"
    key="$owner/$repo@$commit"
    used+=("$key")
    entry="$(locked "$key" | tr '\n' ' ')"
    if [[ -z "$entry" ]]; then
      if grep -q "^    '$owner/$repo@" "$lock"; then
        fail "$workflow: $lock pins another commit of $owner/$repo than $commit"
      elif [[ "$strict" == --strict ]]; then
        fail "$workflow: $key is not in $lock; run gh actions-lock"
      else
        echo "::warning file=.github/workflows/$workflow::$key is not in $lock; run gh actions-lock"
      fi
    elif [[ "$entry" != "$version sha1-$commit " ]]; then
      fail "$workflow: $key is $version here and ${entry% } in $lock"
    elif ! listed "$workflow" | grep -qxF "$key"; then
      fail "$workflow: $lock does not list $key for this workflow"
    fi
  done < <(grep -E '^ *(- )?uses:' "$workflow")
  while IFS= read -r key; do
    [[ " ${used[*]} " == *" $key "* ]] || fail "$workflow: $lock lists $key, which the workflow does not use"
  done < <(listed "$workflow")
done
exit "$status"
