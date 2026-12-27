#!/usr/bin/env bash
# Tests scripts/ship-next.sh and scripts/issue-deps.sh against a fake `gh`, so no network access or
# GitHub login is needed. Run it after changing either script or the queue format.
#
#   scripts/test-ship-next.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -r "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/fx"

# Fake `gh api <path> --jq <expr>`: answers from fixture files in $FAKE_FX.
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
path="$2"
expr=""
while [ $# -gt 0 ]; do
  [ "$1" = --jq ] && expr="$2"
  shift
done
case "$path" in
  */issues/*)
    n="${path##*/}"
    [ -f "$FAKE_FX/$n.state" ] || exit 1
    case "$expr" in
      *@tsv*) printf '%s\t%s\n' "$(cat "$FAKE_FX/$n.state")" "$(cat "$FAKE_FX/$n.title")" ;;
      *.body*) cat "$FAKE_FX/$n.body" 2>/dev/null ;;
    esac
    ;;
  */pulls*) cat "$FAKE_FX/pulls.txt" 2>/dev/null ;;
  *) exit 1 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

export PATH="$tmp/bin:$PATH"
export FAKE_FX="$tmp/fx"
export DROP_DEN_REPO="o/r"
export DROP_DEN_REMOTE="$tmp/remote.git"
git init -q --bare "$DROP_DEN_REMOTE" || exit 1
export DROP_DEN_QUEUE_FILE="$tmp/queue.md"
: >"$DROP_DEN_QUEUE_FILE"

issue() { # issue <n> <open|closed> <title> [body]
  printf '%s' "$2" >"$FAKE_FX/$1.state"
  printf '%s' "$3" >"$FAKE_FX/$1.title"
  printf '%s\n' "${4:-}" >"$FAKE_FX/$1.body"
}

pass=0
fail=0
check() { # check <description> <condition: 0 = ok>
  if [ "$2" -eq 0 ]; then
    pass=$((pass + 1))
    echo "  ok    $1"
  else
    fail=$((fail + 1))
    echo "  FAIL  $1"
    echo "        output was:"
    printf '%s\n' "$out" | sed 's/^/        | /'
  fi
}
has() { printf '%s\n' "$out" | grep -qF -- "$1"; }
lacks() { ! has "$1"; }

reset_fx() {
  rm -f "$FAKE_FX"/*
  : >"$FAKE_FX/pulls.txt"
}

echo "issue-deps.sh"
reset_fx
issue 20 open "Epic"
issue 25 open "Purpose"
issue 29 closed "Expiry"
issue 31 open "Foundation"
issue 33 open "Review screen" "Part of #20. Refines #23. Depends on #31, #25 (reference, purpose, classification) and #29 (expiry). Mockups: see #77."
out="$("$HERE/issue-deps.sh" 33)"
rc=$?
check "lists every issue in the Depends on sentence" $([ "$(printf '%s\n' "$out" | grep -c '^#')" -eq 3 ] && echo 0 || echo 1)
check "reports each state" $(has "#25 open" && has "#29 closed" && has "#31 open" && echo 0 || echo 1)
check "ignores Part of, Refines and later mentions" $(lacks "#20" && lacks "#23" && lacks "#77" && echo 0 || echo 1)
check "exits 1 while any dependency is open" $([ "$rc" -eq 1 ] && echo 0 || echo 1)
issue 25 closed "Purpose"
issue 31 closed "Foundation"
out="$("$HERE/issue-deps.sh" 33)"
rc=$?
check "exits 0 when all are closed" $([ "$rc" -eq 0 ] && echo 0 || echo 1)
issue 34 open "No deps" "Part of #20."
out="$("$HERE/issue-deps.sh" 34)"
rc=$?
check "reports no dependencies" $(has "no dependencies" && [ "$rc" -eq 0 ] && echo 0 || echo 1)
issue 35 open "Missing dep" "Depends on #404."
out="$("$HERE/issue-deps.sh" 35)"
rc=$?
check "an unreadable dependency blocks" $(has "#404 unreadable" && [ "$rc" -eq 1 ] && echo 0 || echo 1)

echo "ship-next.sh: prerequisites"
cat >"$tmp/queue.md" <<'EOF'
# Queue
## Prerequisites
- #1 First
- #5 Fifth
## Phase 0
- #10 Ten
EOF
reset_fx
issue 1 open "First"
issue 5 open "Fifth"
issue 10 open "Ten"
out="$("$HERE/ship-next.sh")"
rc=$?
check "stops when both prerequisites are open" $([ "$rc" -eq 1 ] && has "STOP prerequisites" && has "#1 is still open" && has "#5 is still open" && echo 0 || echo 1)
check "does not start the queue" $(lacks "READY" && echo 0 || echo 1)
out="$("$HERE/ship-next.sh" --list)"
check "list has no NEXT with unmet prerequisites" $(lacks "NEXT" && echo 0 || echo 1)
issue 1 closed "First"
out="$("$HERE/ship-next.sh")"
rc=$?
check "names only the prerequisite that is still open" $([ "$rc" -eq 1 ] && has "#5 is still open" && lacks "#1 is still open" && echo 0 || echo 1)
issue 5 closed "Fifth"
out="$("$HERE/ship-next.sh")"
rc=$?
check "starts once both are closed" $([ "$rc" -eq 0 ] && has "READY 10 Ten" && echo 0 || echo 1)
issue 6 open "Later dependency"
issue 10 open "Ten" "Depends on #5. Refines #99. Depends on #6. See #77."
out="$("$HERE/issue-deps.sh" 10)"
rc=$?
check "every dependency sentence counts, unrelated references do not" $([ "$rc" -eq 1 ] && has "#5 closed" && has "#6 open" && lacks "#99" && lacks "#77" && echo 0 || echo 1)
out="$("$HERE/ship-next.sh")"
rc=$?
check "a later sentence blocks automatic selection" $([ "$rc" -eq 1 ] && has "waiting on #6" && lacks "READY" && echo 0 || echo 1)
issue 6 closed "Later dependency"
out="$("$HERE/ship-next.sh")"
rc=$?
check "closing the last dependency releases the item" $([ "$rc" -eq 0 ] && has "READY 10 Ten" && echo 0 || echo 1)
issue 6 open "Later dependency"
issue 10 open "Ten" $'Depends on #5 (e.g. storage),\n  #6. Refines #99.'
out="$("$HERE/issue-deps.sh" 10)"
rc=$?
check "a wrapped list keeps dependencies after a parenthetical note" $([ "$rc" -eq 1 ] && has "#6 open" && lacks "#99" && echo 0 || echo 1)
issue 10 open "Ten"
rm -f "$FAKE_FX/5.state"
out="$("$HERE/ship-next.sh")"
rc=$?
check "an unreadable prerequisite stops the queue" $([ "$rc" -eq 1 ] && has "#5 could not be read" && echo 0 || echo 1)
printf '# Queue\n## Phase 0\n- #10 Ten\n' >"$tmp/queue.md"
out="$("$HERE/ship-next.sh")"
rc=$?
check "a queue with no Prerequisites section stops" $([ "$rc" -eq 1 ] && has "lists no Prerequisites" && echo 0 || echo 1)

echo "ship-next.sh: choosing an issue"
cat >"$tmp/queue.md" <<'EOF'
# Queue
## Prerequisites
- #1 First
## Phase 0
- #10 In review
- #11 Two open dependencies
- #12 Already done
- #16 One closed, one open dependency
- #15 Ready
- #17 Also ready
## Deferred: later
- #99 Deferred but ready
EOF
reset_fx
issue 1 closed "First"
issue 10 open "In review"
printf 'ai/issue-10-something\nsome/other-branch\n' >"$FAKE_FX/pulls.txt"
issue 11 open "Two open dependencies" "Part of #20. Depends on #13, #14 and #12."
issue 12 closed "Already done"
issue 13 open "Dep A"
issue 14 open "Dep B"
issue 16 open "One closed, one open dependency" "Depends on #12 and #13."
issue 15 open "Ready" "Depends on #12."
issue 17 open "Also ready"
issue 99 open "Deferred but ready"
out="$("$HERE/ship-next.sh")"
rc=$?
check "picks the first ready item" $([ "$rc" -eq 0 ] && has "READY 15 Ready" && echo 0 || echo 1)
out="$("$HERE/ship-next.sh" --list)"
check "an open pull request marks an item in-review" $(printf '%s\n' "$out" | grep -E 'in-review +#10' | grep -q 'pull request open' && echo 0 || echo 1)
check "every open dependency is reported, not just the first" $(printf '%s\n' "$out" | grep -E 'blocked +#11' | grep -q '#13' && printf '%s\n' "$out" | grep -E 'blocked +#11' | grep -q '#14' && echo 0 || echo 1)
check "a closed dependency does not hide an open one" $(printf '%s\n' "$out" | grep -E 'blocked +#16' | grep -q '#13' && echo 0 || echo 1)
check "closed issues show as done" $(printf '%s\n' "$out" | grep -qE 'done +#12' && echo 0 || echo 1)
check "marks one item NEXT" $([ "$(printf '%s\n' "$out" | grep -c 'NEXT')" -eq 1 ] && printf '%s\n' "$out" | grep -qE 'NEXT +#15' && echo 0 || echo 1)
check "lists deferred items separately" $(printf '%s\n' "$out" | sed -n '/^Deferred/,$p' | grep -q '#99' && echo 0 || echo 1)
issue 15 closed "Ready"
issue 17 closed "Also ready"
issue 13 closed "Dep A"
out="$("$HERE/ship-next.sh")"
rc=$?
check "stays blocked while one of several dependencies is open" $(lacks "READY 11" && echo 0 || echo 1)
check "a deferred item is never picked, even when ready" $(lacks "READY 99" && echo 0 || echo 1)
issue 14 closed "Dep B"
out="$("$HERE/ship-next.sh")"
rc=$?
check "becomes ready once every dependency is closed" $([ "$rc" -eq 0 ] && has "READY 11 Two open dependencies" && echo 0 || echo 1)

echo "ship-next.sh: duplicate work checks"
rm "$FAKE_FX/pulls.txt"
out="$("$HERE/ship-next.sh")"
rc=$?
check "unreadable PRs stop selection" $([ "$rc" -eq 1 ] && has "STOP" && has "pull requests" && lacks "READY" && echo 0 || echo 1)
: >"$FAKE_FX/pulls.txt"
out="$(DROP_DEN_REMOTE="$tmp/missing" "$HERE/ship-next.sh")"
rc=$?
check "an unreachable remote stops selection" $([ "$rc" -eq 1 ] && has "STOP" && has "branches" && lacks "READY" && echo 0 || echo 1)
issue 10 closed "Done"
git -C "$DROP_DEN_REMOTE" -c user.name=Test -c user.email=test@example.invalid commit-tree "$(git -C "$DROP_DEN_REMOTE" mktree </dev/null)" -m fixture >"$tmp/commit" || exit 1
git -C "$DROP_DEN_REMOTE" update-ref refs/heads/ai/issue-11-work "$(cat "$tmp/commit")" || exit 1
out="$("$HERE/ship-next.sh")"
check "a remote branch without a PR reserves the issue" $(has "READY 16" && lacks "READY 11" && echo 0 || echo 1)

echo "ship-next.sh: Office profile dependencies"
reset_fx
# Exercise the real queue through #21 with its two predecessors in review.
sed '/^- #41 /,$d' "$HERE/../.claude/queue.md" >"$tmp/queue.md"
for n in 1 5 2 6 4 7 8 9 17 52; do issue "$n" closed Done; done
issue 39 open Isolation
issue 40 open Identity
issue 21 open Profile "Apply #39 before cleanup. Use #40 for Office identity."
printf 'work/a\tCloses #39\nwork/b\tCloses #40\n' >"$FAKE_FX/pulls.txt"
out="$("$HERE/ship-next.sh")"
rc=$?
check "both Office dependencies in review block #21" $([ "$rc" -eq 1 ] && has "waiting on #39 #40" && lacks "READY" && echo 0 || echo 1)
issue 40 closed Identity
out="$("$HERE/ship-next.sh")"
rc=$?
check "open #39 alone blocks #21" $([ "$rc" -eq 1 ] && has "waiting on #39" && lacks "READY" && echo 0 || echo 1)
issue 40 open Identity
issue 39 closed Isolation
out="$("$HERE/issue-deps.sh" 21)"
rc=$?
check "explicit #21 also waits for #40" $([ "$rc" -eq 1 ] && has "#39 closed" && has "#40 open" && echo 0 || echo 1)
issue 40 closed Identity
out="$("$HERE/ship-next.sh")"
check "both closed release #21" $(has "READY 21" && echo 0 || echo 1)
issue 14 open Folders $'## Depends on\n#3 (Range), #1 (host).\n\n## Acceptance\nSee #99.'
issue 3 open Range
out="$("$HERE/issue-deps.sh" 14)"
rc=$?
check "dependency headings include all listed issues only" $([ "$rc" -eq 1 ] && has "#3 open" && has "#1 closed" && lacks "#99" && echo 0 || echo 1)

# A heading that carries its dependency on the same line must not be skipped as a plain heading.
issue 3 open Range
issue 60 open "Open dependency"
issue 15 open Headings $'## Depends on #3\n\n### Depends on: #1, #60 (reuse)\n\n## Notes\nSee #99.'
out="$("$HERE/issue-deps.sh" 15)"
rc=$?
check "a heading with its dependency on the same line still counts" $([ "$rc" -eq 1 ] && has "#3 open" && has "#60 open" && has "#1 closed" && lacks "#99" && echo 0 || echo 1)
cat >"$tmp/queue.md" <<'EOF'
# Queue
## Prerequisites
- #1 First
## Phase 0
- #70 Heading dependency
- #71 Ready
EOF
issue 70 open "Heading dependency" $'## Depends on #60'
issue 71 open "Ready"
out="$("$HERE/ship-next.sh")"
rc=$?
check "ship-next holds back an item whose heading names an open dependency" $([ "$rc" -eq 0 ] && has "READY 71" && lacks "READY 70" && echo 0 || echo 1)

echo "issue-deps.sh: post-pilot work in the shipped queue"
cp "$HERE/../.claude/queue.md" "$tmp/queue.md" || exit 1
for n in 55 56; do
  issue "$n" open "After pilot" "Part of #20 · after pilot"
  issue 54 open "Browser pilot"
  out="$("$HERE/issue-deps.sh" "$n")"
  rc=$?
  check "explicit #$n waits for the pilot" $([ "$rc" -eq 1 ] && has "#54 open" && echo 0 || echo 1)
  rm -f "$FAKE_FX/54.state"
  out="$("$HERE/issue-deps.sh" "$n")"
  rc=$?
  check "explicit #$n blocks on unreadable pilot" $([ "$rc" -eq 1 ] && has "#54 unreadable" && echo 0 || echo 1)
  issue 54 closed "Browser pilot"
  out="$("$HERE/issue-deps.sh" "$n")"
  rc=$?
  check "explicit #$n clears after the pilot" $([ "$rc" -eq 0 ] && has "#54 closed" && echo 0 || echo 1)
done

echo "ship-next.sh: --check"
reset_fx
issue 1 closed "First"
issue 10 open "Ten"
issue 11 open "Eleven" "Depends on #10 and #12."
issue 12 open "Twelve"
cat >"$tmp/queue.md" <<'EOF'
## Prerequisites
- #1 First
## Phase 0
- #10 Ten
- #11 Eleven
- #12 Twelve
EOF
out="$("$HERE/ship-next.sh" --check)"
rc=$?
check "flags a dependency queued after the item" $([ "$rc" -eq 1 ] && has "#11 depends on #12, which is queued after it" && lacks "#11 depends on #10" && echo 0 || echo 1)
cat >"$tmp/queue.md" <<'EOF'
## Prerequisites
- #1 First
## Phase 0
- #10 Ten
- #12 Twelve
- #11 Eleven
EOF
out="$("$HERE/ship-next.sh" --check)"
rc=$?
check "passes when dependencies come first" $([ "$rc" -eq 0 ] && has "queue order OK" && echo 0 || echo 1)
cat >"$tmp/queue.md" <<'EOF'
## Prerequisites
- #1 First
## Phase 0
- #10 Ten
- #11 Eleven
## Deferred: later
- #12 Twelve
EOF
out="$("$HERE/ship-next.sh" --check)"
rc=$?
check "flags a dependency that is deferred" $([ "$rc" -eq 1 ] && has "#12, which is deferred" && echo 0 || echo 1)

echo "ship-next.sh: phase gates and pull request text"
cat >"$tmp/queue.md" <<'EOF'
## Prerequisites
- #1 First
## Phase A
- #20 Foundation one
- #21 Foundation two
## Phase B
Requires: #20 #21
- #30 Gated item
- #31 Gated item with its own dependency
EOF
reset_fx
issue 1 closed "First"
issue 20 open "Foundation one"
issue 21 open "Foundation two"
issue 30 open "Gated item"
issue 31 open "Gated item with its own dependency" "Depends on #20."
out="$("$HERE/ship-next.sh" --list)"
check "an item is blocked while its phase gate is open" $(printf '%s\n' "$out" | grep -E 'blocked +#30' | grep -q 'phase gate waiting on #20 #21' && echo 0 || echo 1)
out="$("$HERE/ship-next.sh")"
check "the foundation items come first" $(has "READY 20 Foundation one" && echo 0 || echo 1)
issue 20 closed "Foundation one"
out="$("$HERE/ship-next.sh" --list)"
check "the gate names only the issues still open" $(printf '%s\n' "$out" | grep -E 'blocked +#30' | grep -q 'waiting on #21' && ! printf '%s\n' "$out" | grep -E 'blocked +#30' | grep -q '#20' && echo 0 || echo 1)
issue 21 closed "Foundation two"
out="$("$HERE/ship-next.sh")"
check "every gate closed releases the section" $(has "READY 30 Gated item" && echo 0 || echo 1)
printf 'fix/host-work\tHost fix\tCloses #30 and more\n' >"$FAKE_FX/pulls.txt"
out="$("$HERE/ship-next.sh")"
check "an open PR that says Closes #n takes the issue out of the queue" $(has "READY 31" && lacks "READY 30" && echo 0 || echo 1)
printf 'fix/other\tOther\tCloses #300\n' >"$FAKE_FX/pulls.txt"
out="$("$HERE/ship-next.sh")"
check "Closes #300 does not match issue #30" $(has "READY 30 Gated item" && echo 0 || echo 1)
: >"$FAKE_FX/pulls.txt"

cat >"$tmp/queue.md" <<'EOF'
## Prerequisites
- #1 First
## Phase A
Requires: #21
- #20 Foundation one
## Phase B
- #21 Foundation two
EOF
reset_fx
issue 1 closed "First"
issue 20 open "Foundation one"
issue 21 open "Foundation two"
out="$("$HERE/ship-next.sh" --check)"
rc=$?
check "--check flags a gate that is queued after the gated section" $([ "$rc" -eq 1 ] && has "#20 is gated on #21" && echo 0 || echo 1)

echo
echo "passed: $pass, failed: $fail"
[ "$fail" -eq 0 ]
