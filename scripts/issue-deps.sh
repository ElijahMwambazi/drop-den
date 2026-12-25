#!/usr/bin/env bash
# Lists what a GitHub issue depends on, and whether each dependency is closed.
#
#   scripts/issue-deps.sh <issue-number>
#
# A dependency is every #<number> in a sentence that starts with "Depends on" in the issue body, so
# "Depends on #21, #40, #41 and #43." lists all four. The sentence ends at the first ". " or at the
# end of the line. "Part of #20" and "Refines #23" are not dependencies.
#
# Output: one "#<n> <open|closed|unreadable> <title>" line per dependency, or "no dependencies".
# Exit 0 if there are none or all are closed. Exit 1 if any is open or cannot be read. Exit 2 for
# bad usage. DROP_DEN_REPO=owner/name overrides the repository taken from the git remote.
set -uo pipefail

case "${1:-}" in
  '' | *[!0-9]*)
    echo "usage: scripts/issue-deps.sh <issue-number>" >&2
    exit 2
    ;;
esac
issue="$1"

repo_path="repos/{owner}/{repo}"
if [ -n "${DROP_DEN_REPO:-}" ]; then
  repo_path="repos/$DROP_DEN_REPO"
fi

body="$(gh api "$repo_path/issues/$issue" --jq '.body // ""' 2>/dev/null)" || {
  echo "#$issue unreadable (could not read the issue; check gh auth status)"
  exit 1
}

deps="$(
  printf '%s\n' "$body" | tr -d '\r' |
    grep -oiE 'depends on.*' |
    sed -E 's/^[Dd][Ee][Pp][Ee][Nn][Dd][Ss] [Oo][Nn]//; s/\. .*$//' |
    grep -oE '#[0-9]+' | tr -d '#' | sort -un
)"

rc=0
count=0
for dep in $deps; do
  [ "$dep" = "$issue" ] && continue
  count=$((count + 1))
  info="$(gh api "$repo_path/issues/$dep" --jq '[.state, .title] | @tsv' 2>/dev/null)"
  if [ -z "$info" ]; then
    echo "#$dep unreadable (could not read the issue; check gh auth status)"
    rc=1
    continue
  fi
  state="${info%%$'\t'*}"
  title="${info#*$'\t'}"
  echo "#$dep $state $title"
  [ "$state" = closed ] || rc=1
done

[ "$count" -eq 0 ] && echo "no dependencies"
exit "$rc"
