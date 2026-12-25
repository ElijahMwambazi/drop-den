#!/usr/bin/env bash
# Tests scripts/pr-status.sh against a fake `gh` that serves JSON fixtures, so no network access or
# GitHub login is needed. Needs jq (the fake applies each --jq expression with it).
#
#   scripts/test-pr-status.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if ! command -v jq >/dev/null 2>&1; then
  echo "jq is not installed; cannot run these tests"
  exit 2
fi
tmp="$(mktemp -d)"
trap 'rm -r "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/fx"

# Fake `gh api <path> --jq <expr>`: serves $FAKE_FX/<path with / as _ and no query>.json.
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
path="$2"
expr="."
while [ $# -gt 0 ]; do
  [ "$1" = --jq ] && expr="$2"
  shift
done
path="${path%%\?*}"
path="${path#repos/o/r/}"
file="$FAKE_FX/$(printf '%s' "$path" | tr '/' '_').json"
[ -f "$file" ] || exit 1
jq -r "$expr" "$file"
EOF
chmod +x "$tmp/bin/gh"

export PATH="$tmp/bin:$PATH"
export FAKE_FX="$tmp/fx"
export DROP_DEN_REPO="o/r"

HEAD=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
OLD=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb

fx() { printf '%s\n' "$2" >"$FAKE_FX/$1.json"; }

# base [ci_conclusion] [ci_status]: an open PR whose head is $HEAD, CI as given, no threads, no comments.
base() {
  rm -f "$FAKE_FX"/*
  fx pulls_58 "{\"head\":{\"sha\":\"$HEAD\"},\"state\":\"open\",\"draft\":false,\"mergeable_state\":\"clean\"}"
  jq -n --arg status "${2:-completed}" --arg result "${1:-success}" '
    {check_runs: [("backend","frontend","android","tauri") |
      {name: ., app: {slug: "github-actions"}, status: "completed", conclusion: "success"}]}
    | .check_runs[0] += {status: $status, conclusion: $result}' >"$FAKE_FX/commits_${HEAD}_check-runs.json"
  fx pulls_58_ccr_review_threads '[{"resolved":true,"outdated":true}]'
  fx issues_58_comments '[]'
}

# codex <sha> <status> <unresolved> [one more comment as JSON]: Codex's summary comment (built with jq so the
# JSON inside the comment body is escaped properly).
codex() {
  local body
  body="$(printf '<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {"code_review":{"commit_sha":"%s","has_any_findings":true,"has_unresolved_findings":%s,"status":"%s"},"security_review":{"commit_sha":null,"has_any_findings":null,"has_unresolved_findings":null,"status":null}} -->\n\nCodex Review Summary' "$1" "$3" "$2")"
  jq -n --arg b "$body" --argjson more "[${4:-}]" \
    '[{user: {login: "chatgpt-codex-connector[bot]", type: "Bot"}, body: $b, created_at: "2026-12-25T10:05:00Z"}] + $more' \
    >"$FAKE_FX/issues_58_comments.json"
}
request() { # a person's "@codex review" comment; $1 = text that goes after it (a SHA, or nothing)
  printf '{"user":{"login":"someone","type":"User"},"body":"@codex review\\n%s","created_at":"2026-12-25T10:30:00Z"}' "$1"
}
# spoof <login> <type>: a comment that copies Codex's marker for the current head, saying clean, from <login>.
spoof() {
  local body
  body="$(printf '<!-- codex-review-state:v1 {"code_review":{"commit_sha":"%s","has_any_findings":false,"has_unresolved_findings":false,"status":"completed"}} -->' "$HEAD")"
  jq -n --arg b "$body" --arg l "$1" --arg t "$2" \
    '[{user: {login: $l, type: $t}, body: $b, created_at: "2026-12-25T10:05:00Z"}]' >"$FAKE_FX/issues_58_comments.json"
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
    printf '%s\n' "$out" | sed 's/^/        | /'
  fi
}
has() { printf '%s\n' "$out" | grep -qF -- "$1"; }
run() {
  out="$("$HERE/pr-status.sh" 58 2>&1)"
  rc=$?
}

echo "pr-status.sh: Codex state"
base
codex "$OLD" completed true
run
check "an earlier review is not a review of the head" $([ "$rc" -eq 1 ] && has "last reviewed bbbbbbb, not the head" && has "comment '@codex review' naming" && echo 0 || echo 1)

base
codex "$OLD" completed true "$(request "commit $HEAD")"
run
check "a review requested for the head means wait, do not ask again" $([ "$rc" -eq 1 ] && has "do not ask again" && ! has "act:" && echo 0 || echo 1)

base
codex "$OLD" completed true "$(request "commit $OLD")"
run
check "a request that names an older commit does not count for the head" $([ "$rc" -eq 1 ] && has "act:" && has "naming $HEAD" && echo 0 || echo 1)

base
codex "$OLD" completed true "$(request "")"
run
check "a request that names no commit does not count" $([ "$rc" -eq 1 ] && has "act:" && echo 0 || echo 1)

base
codex "$HEAD" in_progress null
run
check "a running review of the head means wait" $([ "$rc" -eq 1 ] && has "is running" && ! has "act:" && echo 0 || echo 1)

base
codex "$HEAD" completed true
run
check "findings on the head block" $([ "$rc" -eq 1 ] && has "Codex reported findings on the current head" && echo 0 || echo 1)

base
codex "$HEAD" completed false
run
check "a completed clean review of the head, green CI and no threads is clear" $([ "$rc" -eq 0 ] && has "reviewed the current head, no unresolved findings" && echo 0 || echo 1)
check "clear is not approval to merge" $(has "not approval to merge" && echo 0 || echo 1)

base
run
check "no Codex comment at all is never clear" $([ "$rc" -eq 1 ] && has "no readable review state" && has "comment '@codex review' naming" && echo 0 || echo 1)

base
fx issues_58_comments '[{"user":{"login":"chatgpt-codex-connector[bot]","type":"Bot"},"body":"Codex Review: Didn'"'"'t find any major issues","created_at":"2026-12-25T10:05:00Z"}]'
run
check "a Codex comment without the state marker is not trusted" $([ "$rc" -eq 1 ] && has "no readable review state" && echo 0 || echo 1)

echo "pr-status.sh: who counts as Codex"
base
spoof "not-the-codex-bot" Bot
run
check "a look-alike login that copies a clean marker is ignored" $([ "$rc" -eq 1 ] && has "no readable review state" && ! has "reviewed the current head" && echo 0 || echo 1)
base
spoof "codex-fan" User
run
check "a user whose login contains codex is ignored" $([ "$rc" -eq 1 ] && has "no readable review state" && echo 0 || echo 1)
base
spoof "chatgpt-codex-connector[bot]" User
run
check "the right login with a non-bot account type is ignored" $([ "$rc" -eq 1 ] && has "no readable review state" && echo 0 || echo 1)
base
spoof "chatgpt-codex-connector[bot]" Bot
run
check "the real connector identity is trusted" $([ "$rc" -eq 0 ] && has "reviewed the current head, no unresolved findings" && echo 0 || echo 1)
base
spoof "my-review-bot[bot]" Bot
out="$(DROP_DEN_CODEX_LOGIN='my-review-bot[bot]' "$HERE/pr-status.sh" 58 2>&1)"
rc=$?
check "the trusted login can be overridden" $([ "$rc" -eq 0 ] && echo 0 || echo 1)
out="$(DROP_DEN_CODEX_LOGIN='bad login";' "$HERE/pr-status.sh" 58 2>&1)"
rc=$?
check "an invalid override is rejected" $([ "$rc" -eq 2 ] && echo 0 || echo 1)

echo "pr-status.sh: CI and threads"
for job in backend frontend android tauri; do
  base
  codex "$HEAD" completed false
  file="$FAKE_FX/commits_${HEAD}_check-runs.json"
  jq --arg job "$job" '(.check_runs[] | select(.name == $job)).name = "unrelated"' "$file" >"$file.tmp"
  mv "$file.tmp" "$file"
  run
  check "a missing $job job blocks despite four successes" $([ "$rc" -eq 1 ] && has "missing" && has "$job" && echo 0 || echo 1)
done
base
codex "$HEAD" completed false
file="$FAKE_FX/commits_${HEAD}_check-runs.json"
jq '.check_runs[0].app.slug = "other"' "$file" >"$file.tmp"
mv "$file.tmp" "$file"
run
check "a same-name check from another app cannot replace backend" $([ "$rc" -eq 1 ] && has "missing" && has "backend" && echo 0 || echo 1)
base failure
codex "$HEAD" completed false
run
check "failed CI blocks even with a clean Codex review" $([ "$rc" -eq 1 ] && has "CI did not pass: backend(failure)" && echo 0 || echo 1)

base - in_progress
codex "$OLD" completed true "$(request "commit $HEAD")"
run
check "wait items are separated" $(has "CI is still running; Codex review was requested" && echo 0 || echo 1)

base - in_progress
codex "$HEAD" completed false
run
check "running CI means wait" $([ "$rc" -eq 1 ] && has "CI is still running" && echo 0 || echo 1)

base skipped
codex "$HEAD" completed false
run
check "a skipped check is not a pass, even with a clean Codex review" $([ "$rc" -eq 1 ] && has "backend(skipped)" && has "a skipped check is not a pass" && echo 0 || echo 1)
base neutral
codex "$HEAD" completed false
run
check "a neutral check is not a pass" $([ "$rc" -eq 1 ] && has "backend(neutral)" && echo 0 || echo 1)
base skipped
codex "$HEAD" completed false
out="$(DROP_DEN_OPTIONAL_CHECKS='docs,backend' "$HERE/pr-status.sh" 58 2>&1)"
rc=$?
check "a required job cannot be made optional" $([ "$rc" -eq 1 ] && has "backend(skipped)" && echo 0 || echo 1)
base
codex "$HEAD" completed false
file="$FAKE_FX/commits_${HEAD}_check-runs.json"
jq '.check_runs += [{name:"docs", status:"completed", conclusion:"skipped"}]' "$file" >"$file.tmp"
mv "$file.tmp" "$file"
out="$(DROP_DEN_OPTIONAL_CHECKS='docs' "$HERE/pr-status.sh" 58 2>&1)"
rc=$?
check "a skipped check listed as optional is tolerated" $([ "$rc" -eq 0 ] && echo 0 || echo 1)
base failure
codex "$HEAD" completed false
out="$(DROP_DEN_OPTIONAL_CHECKS='backend' "$HERE/pr-status.sh" 58 2>&1)"
rc=$?
check "listing a check as optional never excuses a failure" $([ "$rc" -eq 1 ] && has "backend(failure)" && echo 0 || echo 1)
base skipped
codex "$HEAD" completed false
out="$(DROP_DEN_OPTIONAL_CHECKS='back' "$HERE/pr-status.sh" 58 2>&1)"
rc=$?
check "optional names match exactly, not by prefix" $([ "$rc" -eq 1 ] && has "backend(skipped)" && echo 0 || echo 1)

base
codex "$HEAD" completed false
fx pulls_58_ccr_review_threads '[{"resolved":false,"outdated":false},{"resolved":true,"outdated":true}]'
run
check "an unresolved thread blocks" $([ "$rc" -eq 1 ] && has "1 unresolved review thread" && echo 0 || echo 1)

base
codex "$HEAD" completed false
rm -f "$FAKE_FX/pulls_58_ccr_review_threads.json"
run
check "unreadable threads are never treated as clear" $([ "$rc" -eq 1 ] && has "threads unknown" && echo 0 || echo 1)

base
codex "$HEAD" completed false
fx "commits_${HEAD}_check-runs" '{"check_runs":[]}'
run
check "no CI report is never clear" $([ "$rc" -eq 1 ] && has "no check runs" && echo 0 || echo 1)

echo "pr-status.sh: other"
base
fx pulls_58 "{\"head\":{\"sha\":\"$HEAD\"},\"state\":\"closed\",\"draft\":false,\"mergeable_state\":\"clean\"}"
run
check "a closed PR stops" $([ "$rc" -eq 1 ] && has "is closed" && echo 0 || echo 1)
rm -f "$FAKE_FX/pulls_58.json"
run
check "an unreadable PR stops" $([ "$rc" -eq 1 ] && has "could not read" && echo 0 || echo 1)
out="$("$HERE/pr-status.sh" abc 2>&1)"
rc=$?
check "a bad number is a usage error" $([ "$rc" -eq 2 ] && echo 0 || echo 1)

echo
echo "passed: $pass, failed: $fail"
[ "$fail" -eq 0 ]
