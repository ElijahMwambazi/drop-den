#!/usr/bin/env bash
# Lists what a GitHub issue depends on, and whether each dependency is closed.
#
#   scripts/issue-deps.sh <issue-number>
#
# Read every "Depends on" sentence, including multiple sentences on one line and lists wrapped
# after a comma or "and". "Part of #20" and "Refines #23" are not dependencies.
#
# Also read Markdown "## Depends on" sections and explicit per-item dependencies in the queue.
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

queue="${DROP_DEN_QUEUE_FILE:-$(dirname "${BASH_SOURCE[0]}")/../.claude/queue.md}"
extras="$(awk -v item="#$issue" '
  previous && /^  Depends on:/ { print }
  { previous = ($1 == "-" && $2 == item) }
' "$queue")" || {
  echo "#$issue unreadable (cannot check dependencies in $queue)"
  exit 1
}

deps="$(
  printf '%s\n' "$body" "$extras" | tr -d '\r' |
    awk '
      function references(text) {
        while (match(text, /#[0-9]+/)) {
          print substr(text, RSTART + 1, RLENGTH - 1)
          text = substr(text, RSTART + RLENGTH)
        }
      }
      /^#+[[:space:]]/ {
        wrapped = 0
        # A bare "## Depends on" heading opens a section. Any other heading falls through to the
        # sentence parser below, so "## Depends on #12" still names its dependency.
        section = (tolower($0) ~ /^#+[[:space:]]+depends on:?[[:space:]]*$/)
        if (section) next
      }
      section { references($0); next }
      {
        # Keep notes like "(e.g. storage)" together when splitting sentences.
        line = ""
        depth = 0
        for (i = 1; i <= length($0); i++) {
          c = substr($0, i, 1)
          if (c == "(") depth++
          if (c == ")" && depth > 0) depth--
          line = line (depth && c == "." ? " " : c)
        }
        count = split(line, sentences, /\.[[:space:]]+/)
        for (i = 1; i <= count; i++) {
          part = sentences[i]
          if (i == 1 && wrapped && tolower(part) ~ /^[[:space:]]*(and[[:space:]]+)?#[0-9]/) {
            references(part)
          } else if (match(tolower(part), /depends[[:space:]]+on/)) {
            references(substr(part, RSTART + RLENGTH))
          } else {
            wrapped = 0
            continue
          }
          wrapped = (i == count && tolower(part) ~ /(,|[[:space:]]and)[[:space:]]*$/)
        }
        if (!count) wrapped = 0
      }
    ' | sort -un
)" || {
  echo "#$issue unreadable (cannot parse dependencies)"
  exit 1
}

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
