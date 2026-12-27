#!/usr/bin/env bash
# One-screen status of a pull request for the review handoff: head commit, CI on that commit, Codex's
# review state for that commit, unresolved review threads, and the next action. Read-only.
#
#   scripts/pr-status.sh <pr-number>
#
# Uses only `gh api` (REST), so it works where `gh pr` does not (GraphQL is refused in Claude Code
# cloud sessions). Review threads come from the cloud-only /ccr/ route; elsewhere they show as
# "unknown" and the script never reports a PR as clear because of a missing answer.
#
# Codex state is read from the summary comment Codex keeps on the PR (the hidden
# "codex-review-state:v1" marker). That format is observed, not documented: if it cannot be read,
# the Codex line says "unknown" and the next action is to ask for a review. Only a comment from the
# Codex connector counts: the exact login in DROP_DEN_CODEX_LOGIN (default
# chatgpt-codex-connector[bot]) and an account of type Bot. A look-alike login is ignored.
#
# A review request ("@codex review") only counts for the head when the comment names the head's
# full 40-character commit SHA. A commit's date says nothing about when it became the head, so
# dates are not used. Post requests with the SHA in them.
#
# CI: the four GitHub Actions jobs in ci.yml are mandatory even if listed as optional.
# For additional checks only a conclusion of "success" counts as passed. "skipped" and "neutral" block, because a job
# that did not run verified nothing. List checks that are allowed to be skipped, by exact name and
# comma-separated, in DROP_DEN_OPTIONAL_CHECKS.
#
# Exit 0: CI green, Codex completed a review of the CURRENT head with no unresolved findings, and
#         no review thread is open. This is "no blockers", not approval to merge.
# Exit 1: anything else (the last line names the next action). Exit 2: bad usage.
# DROP_DEN_REPO=owner/name overrides the repository taken from the git remote.
set -uo pipefail

case "${1:-}" in
  '' | *[!0-9]*)
    echo "usage: scripts/pr-status.sh <pr-number>" >&2
    exit 2
    ;;
esac
pr="$1"

repo_path="repos/{owner}/{repo}"
if [ -n "${DROP_DEN_REPO:-}" ]; then
  repo_path="repos/$DROP_DEN_REPO"
fi

api() { gh api "$@" 2>/dev/null; }

# joined "a" "b": a; b
joined() {
  local out="" x
  for x in "$@"; do out="${out:+$out; }$x"; done
  printf '%s' "$out"
}

codex_login="${DROP_DEN_CODEX_LOGIN:-chatgpt-codex-connector[bot]}"
case "$codex_login" in
  *[!A-Za-z0-9._\[\]-]* | '')
    echo "DROP_DEN_CODEX_LOGIN has characters a GitHub login cannot have" >&2
    exit 2
    ;;
esac
optional_checks=",${DROP_DEN_OPTIONAL_CHECKS:-},"

head_info="$(api "$repo_path/pulls/$pr" --jq '[.head.sha, .state, (.draft|tostring), .mergeable_state] | @tsv')"
if [ -z "$head_info" ]; then
  echo "pr #$pr: could not read the pull request (check gh auth status and the number)"
  exit 1
fi
IFS=$'\t' read -r head state draft mergeable <<<"$head_info"
echo "PR #$pr  state=$state draft=$draft mergeable=$mergeable"
echo "head   $head"
if [ "$state" != open ]; then
  echo "next   the pull request is $state; nothing to do"
  exit 1
fi

blockers=()
waiting=()

# CI on the head commit.
required_jobs=(backend frontend android tauri)
runs="$(api "$repo_path/commits/$head/check-runs?per_page=100" --paginate --jq '.check_runs[] | [.name, .status, (.conclusion // "-"), (.app.slug // "-")] | @tsv')" || {
  echo "ci     could not read check runs on $head"
  echo "next   wait: check GitHub access and retry"
  exit 1
}
reported=" "
ci_ok=0 ci_bad=0 ci_wait=0
bad_names=""
while IFS=$'\t' read -r name status conclusion app; do
  [ -z "$name" ] && continue
  required=0
  for job in "${required_jobs[@]}"; do
    if [ "$name" = "$job" ]; then
      required=1
      if [ "$app" = github-actions ]; then reported+="$job "; fi
    fi
  done
  if [ "$status" != completed ]; then
    ci_wait=$((ci_wait + 1))
  elif [ "$conclusion" = success ]; then
    ci_ok=$((ci_ok + 1))
  elif [ "$required" -eq 0 ] && { [ "$conclusion" = skipped ] || [ "$conclusion" = neutral ]; } && [[ "$optional_checks" == *",$name,"* ]]; then
    ci_ok=$((ci_ok + 1))
  else
    ci_bad=$((ci_bad + 1))
    bad_names="$bad_names $name($conclusion)"
  fi
done <<<"$runs"
if [ -z "$runs" ]; then
  echo "ci     no check runs reported on the head commit"
  waiting+=("CI has not reported on $head")
else
  missing=""
  for job in "${required_jobs[@]}"; do
    [[ "$reported" == *" $job "* ]] || missing+=" $job"
  done
  [ -z "$missing" ] || waiting+=("missing required GitHub Actions jobs:$missing")
  echo "ci     $ci_ok passed, $ci_bad not passed, $ci_wait running${bad_names:+  (not passed:$bad_names)}"
  [ "$ci_bad" -gt 0 ] && blockers+=("CI did not pass:$bad_names (a skipped check is not a pass)")
  [ "$ci_wait" -gt 0 ] && waiting+=("CI is still running")
fi

# Codex's state, from its summary comment.
codex_json="$(api "$repo_path/issues/$pr/comments?per_page=100" --jq '
  [ .[] | select(.user.login == "'"$codex_login"'" and .user.type == "Bot" and (.body | contains("codex-review-state:v1"))) ]
  | last | .body // empty
  | capture("codex-review-state:v1 (?<j>\\{.*\\}) -->") | .j')"
code_sha="" code_status="" code_unresolved=""
if [ -n "$codex_json" ]; then
  # Pull three fields out of the one-line JSON with sed, so jq is not needed.
  code_sha="$(printf '%s' "$codex_json" | sed -n 's/.*"code_review":{[^}]*"commit_sha":"\([0-9a-f]*\)".*/\1/p')"
  code_status="$(printf '%s' "$codex_json" | sed -n 's/.*"code_review":{[^}]*"status":"\([a-z_]*\)".*/\1/p')"
  code_unresolved="$(printf '%s' "$codex_json" | sed -n 's/.*"code_review":{[^}]*"has_unresolved_findings":\([a-z]*\).*/\1/p')"
fi

# Was a review requested for THIS head and not yet answered? Codex reviews when a PR is opened or
# marked ready, not on every push, so a push needs a "@codex review" comment. A request counts only
# if it names the head's full SHA.
case "$head" in
  [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]) head_for_jq="$head" ;;
  *) head_for_jq="no-such-commit" ;;
esac
request_after_head="$(api "$repo_path/issues/$pr/comments?per_page=100" --jq "
  [ .[] | select(.user.login != \"$codex_login\"
                 and (.body | test(\"@codex review\"))
                 and (.body | contains(\"$head_for_jq\"))) ] | length")"

if [ -z "$code_sha" ]; then
  codex_state=unknown
elif [ "$code_sha" != "$head" ]; then
  codex_state=older
elif [ "$code_status" = completed ]; then
  codex_state=current
else
  codex_state=running
fi

case "$codex_state" in
  current)
    if [ "$code_unresolved" = false ]; then
      echo "codex  reviewed the current head, no unresolved findings"
    else
      echo "codex  reviewed the current head; unresolved findings: ${code_unresolved:-unknown}"
      blockers+=("Codex reported findings on the current head")
    fi
    ;;
  running)
    echo "codex  review of the current head is running (status: ${code_status:-unknown})"
    waiting+=("Codex review is running")
    ;;
  older)
    if [ "${request_after_head:-0}" -gt 0 ]; then
      echo "codex  last reviewed ${code_sha:0:7}, not the head; a review was requested for the head"
      waiting+=("Codex review was requested; do not ask again")
    else
      echo "codex  last reviewed ${code_sha:0:7}, not the head; no review requested for the head"
      blockers+=("Codex has not reviewed the head: comment '@codex review' naming ${head}")
    fi
    ;;
  *)
    if [ "${request_after_head:-0}" -gt 0 ]; then
      echo "codex  no readable review state; a review was requested for the head"
      waiting+=("Codex review was requested; do not ask again")
    else
      echo "codex  no readable review state, and none requested for the head"
      blockers+=("Codex has not reviewed the head: comment '@codex review' naming ${head}")
    fi
    ;;
esac

# Review threads (cloud route; unavailable elsewhere).
threads="$(api "$repo_path/pulls/$pr/ccr/review_threads" --jq '[.[] | select(.resolved | not)] | length')"
if [ -z "$threads" ]; then
  echo "threads unknown (the review-thread route is not available here); check the PR page"
  waiting+=("review threads could not be read")
elif [ "$threads" -gt 0 ]; then
  echo "threads $threads unresolved"
  blockers+=("$threads unresolved review thread(s)")
else
  echo "threads none unresolved"
fi

if [ "${#blockers[@]}" -eq 0 ] && [ "${#waiting[@]}" -eq 0 ]; then
  echo "next   no blockers on $head. This is not approval to merge: a person merges."
  exit 0
fi
if [ "${#blockers[@]}" -gt 0 ]; then
  echo "next   act: $(joined "${blockers[@]}")"
  [ "${#waiting[@]}" -gt 0 ] && echo "       then wait: $(joined "${waiting[@]}")"
else
  echo "next   wait: $(joined "${waiting[@]}"). Do not poll; the next event or check-in brings you back."
fi
exit 1
