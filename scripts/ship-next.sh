#!/usr/bin/env bash
# Chooses the next issue for /ship from .claude/queue.md.
#
#   scripts/ship-next.sh          print "READY <n> <title>", or "STOP <reason>" and why
#   scripts/ship-next.sh --list   show the status of every queued and deferred item
#   scripts/ship-next.sh --check  check the queue order against each issue's "Depends on" list
#
# queue.md: items are lines starting "- #<number>". A "## " heading containing "Prerequisites" lists
# issues that must all be closed before anything else starts. A heading containing "Deferred" lists
# issues this script never picks. Every other heading is the queue, in file order. A line
# "Requires: #a #b" under a queue heading is a phase gate: nothing in that section is picked until
# every issue listed is closed.
#
# An item is ready when its issue is open, it has no open pull request (head branch ai/issue-<n>-*,
# or a "Closes #<n>" in the title or body) and no ai/issue-<n>-* branch on the remote, its section's
# gate issues are all closed, and every issue in its "Depends on" list is closed (see
# scripts/issue-deps.sh).
#
# Exit 0: READY, --list, or a passing --check. Exit 1: STOP or a failing --check. Exit 2: bad usage.
# Overrides for testing: DROP_DEN_REPO=owner/name, DROP_DEN_QUEUE_FILE=path, DROP_DEN_REMOTE=name.
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
QUEUE="${DROP_DEN_QUEUE_FILE:-$ROOT/.claude/queue.md}"
REMOTE="${DROP_DEN_REMOTE:-origin}"

mode=next
case "${1:-}" in
  '') ;;
  --list) mode=list ;;
  --check) mode=check ;;
  -h | --help)
    sed -n '2,17p' "$0"
    exit 0
    ;;
  *)
    echo "unknown option: $1 (try --help)" >&2
    exit 2
    ;;
esac

repo_path="repos/{owner}/{repo}"
if [ -n "${DROP_DEN_REPO:-}" ]; then
  repo_path="repos/$DROP_DEN_REPO"
fi

if [ ! -r "$QUEUE" ]; then
  echo "STOP cannot read the queue file: $QUEUE"
  exit 1
fi

prereqs=()
queue=()
deferred=()
gates_of=() # gates_of[i] is the comma-separated gate issues of queue[i]
while read -r kind n gates; do
  case "$kind" in
    prereq) prereqs+=("$n") ;;
    queue)
      queue+=("$n")
      gates_of+=("${gates:-}")
      ;;
    deferred) deferred+=("$n") ;;
  esac
done < <(awk '
  /^## / {
    heading = tolower($0); mode = "queue"; gates = ""
    if (heading ~ /prerequisite/) mode = "prereq"
    else if (heading ~ /deferred/) mode = "deferred"
    next
  }
  /^Requires:/ {
    line = $0; gates = ""
    while (match(line, /#[0-9]+/)) {
      gates = gates (gates == "" ? "" : ",") substr(line, RSTART + 1, RLENGTH - 1)
      line = substr(line, RSTART + RLENGTH)
    }
    next
  }
  /^- #[0-9]+/ {
    if (mode == "") next
    match($0, /#[0-9]+/)
    print mode, substr($0, RSTART + 1, RLENGTH - 1), (mode == "queue" ? gates : "")
  }
' "$QUEUE")

# info <n>: sets $state (open, closed, unreadable) and $title.
info() {
  local raw
  raw="$(gh api "$repo_path/issues/$1" --jq '[.state, .title] | @tsv' 2>/dev/null)"
  if [ -z "$raw" ]; then
    state=unreadable
    title="(could not read the issue; check gh auth status)"
  else
    state="${raw%%$'\t'*}"
    title="${raw#*$'\t'}"
  fi
}

# gate: fills $unmet with one line per prerequisite that is not closed.
unmet=()
gate() {
  local n
  unmet=()
  for n in ${prereqs[@]+"${prereqs[@]}"}; do
    info "$n"
    if [ "$state" = unreadable ]; then
      unmet+=("#$n could not be read: check gh auth status")
    elif [ "$state" != closed ]; then
      unmet+=("#$n is still open: $title")
    fi
  done
}

# gate_state <n>: sets $gstate (open, closed, unreadable), cached because many items share a gate.
gate_cache=" "
gate_state() {
  case "$gate_cache" in
    *" $1=closed "*) gstate=closed; return ;;
    *" $1=open "*) gstate=open; return ;;
  esac
  local saved_state="${state:-}" saved_title="${title:-}"
  info "$1"
  gstate="$state"
  gate_cache="$gate_cache$1=$state "
  state="$saved_state"
  title="$saved_title"
}

# Take one complete snapshot before selecting work. An empty result is valid only on success.
load_in_progress() {
  open_prs="$(gh api "$repo_path/pulls?state=open&per_page=100" --paginate --jq '.[] | [.head.ref, .title, ((.body // "") | gsub("[\r\n]+"; " "))] | join("\t")' 2>/dev/null)" || {
    echo "STOP could not read open pull requests. Check gh access and retry."
    exit 1
  }
  branches="$(git -C "$ROOT" ls-remote --heads "$REMOTE" 'ai/issue-*' 2>/dev/null)" || {
    echo "STOP could not read branches on $REMOTE. Check remote access and retry."
    exit 1
  }
}

# has_open_pr <n>: true if an open PR is on an ai/issue-<n>-* branch or says it closes the issue.
has_open_pr() {
  grep -qE "^ai/issue-$1-" <<<"$open_prs" && return 0
  grep -qiE "(close[sd]?|fix(e[sd])?|resolve[sd]?):? #$1([^0-9]|\$)" <<<"$open_prs"
}

# gates_for <n>: sets $item_gates to the comma-separated phase-gate issues of a queued item.
gates_for() {
  local i=0 q
  item_gates=""
  for q in ${queue[@]+"${queue[@]}"}; do
    if [ "$q" = "$1" ]; then
      item_gates="${gates_of[$i]:-}"
      return
    fi
    i=$((i + 1))
  done
}

# classify <n>: sets $st (done, in-review, blocked, ready, unreadable), $title and $why.
classify() {
  local n="$1" out rc waiting
  why=""
  info "$n"
  case "$state" in
    unreadable) st=unreadable; why="check gh auth status"; return ;;
    closed) st=done; return ;;
  esac
  if has_open_pr "$n"; then
    st=in-review; why="pull request open"; return
  fi
  if grep -q "refs/heads/ai/issue-$n-" <<<"$branches"; then
    st=in-review; why="branch ai/issue-$n-* exists on $REMOTE"; return
  fi
  gates_for "$n"
  if [ -n "$item_gates" ]; then
    waiting=""
    for g in $(printf '%s' "$item_gates" | tr ',' ' '); do
      gate_state "$g"
      [ "$gstate" = closed ] || waiting="$waiting #$g"
    done
    if [ -n "$waiting" ]; then
      st=blocked; why="phase gate waiting on${waiting}"; return
    fi
  fi
  out="$("$HERE/issue-deps.sh" "$n" 2>&1)"
  rc=$?
  if [ "$rc" -ne 0 ]; then
    waiting="$(printf '%s\n' "$out" | awk '$2 != "closed" && $1 ~ /^#[0-9]+$/ {print $1}' | paste -sd' ' -)"
    st=blocked; why="waiting on ${waiting:-its dependencies}"; return
  fi
  st=ready
}

if [ "$mode" = check ]; then
  earlier=" $(printf '%s ' ${prereqs[@]+"${prereqs[@]}"}) "
  problems=0
  for n in ${queue[@]+"${queue[@]}"}; do
    info "$n"
    if [ "$state" = closed ]; then
      earlier="$earlier$n "
      continue
    fi
    gates_for "$n"
    deps_out="$("$HERE/issue-deps.sh" "$n" 2>&1)"
    for g in $(printf '%s' "$item_gates" | tr ',' ' '); do
      case "$earlier" in *" $g "*) continue ;; esac
      gate_state "$g"
      [ "$gstate" = closed ] && continue
      problems=$((problems + 1))
      echo "  #$n is gated on #$g, which is not a prerequisite or queued earlier"
    done
    while read -r dep dstate _; do
      [ "$dstate" = closed ] && continue
      case "$dep" in '#'[0-9]*) ;; *) continue ;; esac
      d="${dep#\#}"
      case "$earlier" in *" $d "*) continue ;; esac
      problems=$((problems + 1))
      if printf ' %s ' ${deferred[@]+"${deferred[@]}"} | grep -q " $d "; then
        echo "  #$n depends on #$d, which is deferred"
      elif printf ' %s ' ${queue[@]+"${queue[@]}"} | grep -q " $d "; then
        echo "  #$n depends on #$d, which is queued after it"
      else
        echo "  #$n depends on #$d, which is open and not queued"
      fi
    done <<<"$deps_out"
    earlier="$earlier$n "
  done
  if [ "$problems" -eq 0 ]; then
    echo "queue order OK: every open dependency is a prerequisite or is queued earlier"
    exit 0
  fi
  echo "queue order has $problems problem(s); fix .claude/queue.md"
  exit 1
fi

gate

if [ "$mode" = next ]; then
  if [ "${#prereqs[@]}" -eq 0 ]; then
    echo "STOP $QUEUE lists no Prerequisites, so the gate cannot be checked. Restore the Prerequisites section."
    exit 1
  fi
  if [ "${#unmet[@]}" -gt 0 ]; then
    echo "STOP prerequisites are not complete, so the queue has not started."
    for line in "${unmet[@]}"; do echo "  $line"; done
    echo "These are finished by hand and listed under Prerequisites in .claude/queue.md. An issue"
    echo "closes when its pull request merges with \"Closes #<n>\" in the description. Merge that"
    echo "work, then run /ship next again."
    exit 1
  fi
  load_in_progress
  skipped=()
  open_items=0
  for n in ${queue[@]+"${queue[@]}"}; do
    classify "$n"
    case "$st" in
      ready)
        echo "READY $n $title"
        exit 0
        ;;
      done) ;;
      *)
        open_items=$((open_items + 1))
        skipped+=("#$n $st ($why): $title")
        ;;
    esac
  done
  if [ "$open_items" -eq 0 ]; then
    echo "STOP the queue is finished: every queued issue is closed."
  else
    echo "STOP no queued issue is ready. Skipped:"
    for line in "${skipped[@]}"; do echo "  $line"; done
  fi
  exit 1
fi

# --list
load_in_progress
echo "Prerequisites:"
for n in ${prereqs[@]+"${prereqs[@]}"}; do
  info "$n"
  printf '  %-10s #%-3s %s\n' "$([ "$state" = closed ] && echo done || echo "NOT MET")" "$n" "$title"
done
if [ "${#unmet[@]}" -gt 0 ]; then
  echo "  Nothing in the queue starts until every prerequisite is done."
fi
echo "Queue:"
first=""
for n in ${queue[@]+"${queue[@]}"}; do
  classify "$n"
  label="$st"
  if [ "$st" = ready ] && [ -z "$first" ] && [ "${#unmet[@]}" -eq 0 ] && [ "${#prereqs[@]}" -gt 0 ]; then
    first="$n"
    label="NEXT"
  fi
  printf '  %-10s #%-3s %s%s\n' "$label" "$n" "$title" "${why:+  ($why)}"
done
echo "Deferred (never picked by /ship next):"
for n in ${deferred[@]+"${deferred[@]}"}; do
  info "$n"
  printf '  %-10s #%-3s %s\n' "$state" "$n" "$title"
done
exit 0
