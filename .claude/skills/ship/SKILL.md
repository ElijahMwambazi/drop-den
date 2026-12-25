---
name: ship
description: Implement a GitHub issue end to end with an implementer subagent and an independent reviewer subagent, push, open a draft pull request, then hand it to Codex for independent review on GitHub and work through its findings. Run only when the user types /ship.
argument-hint: "<issue-number | next> [--no-pr]"
disable-model-invocation: true
---

You are the orchestrator for one issue. Arguments: `$ARGUMENTS`

You coordinate; the `implementer` and `reviewer` subagents do the work. Do not write the code yourself. Keep your own context small: pass the subagents what they need and read back only their reports.

Run each shell command on its own. Do not chain commands with `&&`, `;` or pipes, because permission rules match one command at a time and a chained command is refused if any part is not allowed.

## Where you are running

This works on a local terminal and in Claude Code on the web (cloud). Do not assume local features exist in the cloud:

- **GitHub:** use `gh api` (REST) only. `gh issue`, `gh pr` and other porcelain use GraphQL, which cloud sessions refuse. `{owner}` and `{repo}` in a path are filled in from the git remote.
- **Branch:** a cloud session is given a branch named `claude/<name>` and may push only to it. If the current branch starts with `claude/`, use it and do not create `ai/issue-*`. Locally, create `ai/issue-<n>-<slug>`.
- **Review threads:** the cloud has routes to resolve threads (`.../pulls/<pr>/ccr/...`). Locally there is no REST way to resolve one, so reply and tell the user which threads are left to resolve.
- **Watching a PR:** the cloud can subscribe a session to PR events (`subscribe_pr_activity`). Locally nothing wakes you: write a checkpoint and stop, and the user re-runs `scripts/pr-status.sh <pr>` or `/ship` later.
- **Physical checks** (a phone, the desktop window, systemd, Android) need a person with the device in either place. They go in the pull request as "Needs your testing".

Never claim that monitoring, watching or auto-fix is running unless you set it up and saw it confirmed.

## 0. Pick the issue and check it is ready

**`next`:** run `scripts/ship-next.sh` and obey the first word of its output.

- `STOP`: stop. Show the user the script's output unchanged, then one line on what they need to do. Do not choose an issue yourself and do not look for a way around it. While prerequisites #1 and #5 (listed under Prerequisites in `.claude/queue.md`) are open, this is what happens: nothing in the queue starts until both are closed.
- `READY <n> <title>`: ship issue `<n>`.

The script decides readiness, not you. It checks the prerequisites first, never picks deferred items, skips issues that already have an open pull request or an `ai/issue-<n>-*` branch, holds back sections whose phase gate (`Requires:` in the queue) is open, and requires **every** issue in an issue's `Depends on` list to be closed.

**A number:** run `scripts/issue-deps.sh <n>`. If it exits non-zero, stop and show its output; every dependency from the issue and its queue entry must be closed. An explicit number skips the queue's prerequisite and phase-gate checks on purpose, because it is how someone ships one issue by hand, but it still honours the issue's own dependencies.

Then, for either form:

- Read the issue: `gh api repos/{owner}/{repo}/issues/<n> --jq '{number,title,state,labels:[.labels[].name],body}'`. If it is closed, stop.
- Check nobody else has it: the script does this for `next`; for a number, look at `gh api repos/{owner}/{repo}/pulls?state=open --paginate --jq '.[] | [.head.ref,.title,.body] | @tsv'` and `git ls-remote --heads origin 'ai/issue-<n>-*'`. If either lookup fails, stop. If a pull request or branch exists for it, stop and say whose.
- Confirm the acceptance criteria can be met. If one cannot (it needs a device, an unanswered question, or something outside the repository), say which and stop or ask.
- The working tree must be clean (`git status --porcelain` is empty). If not, stop and say so.
- `git fetch origin main`.
  - Local: `git switch -c ai/issue-<n>-<short-slug> origin/main`. If the branch exists, stop and ask.
  - Cloud (`claude/*` branch): stay on it. If it lacks the latest `main` (`git merge-base --is-ancestor origin/main HEAD` fails), `git merge --no-edit origin/main`. Never rebase.

## 1. Decisions

If the issue has a "Decision to make" section, take the option marked **Recommended** and remember it for the pull request. If a question has no recommended option, stop and ask the user that one question; do not guess. Significant architectural changes, security-policy changes, new dependencies and anything touching production go to the user, not to you.

## 2. Implement

Spawn the `implementer` subagent. Give it: the issue number, the full issue text, the branch name, and any decision from step 1. It returns a report and commits its work.

## 3. Verify

Run `scripts/verify.sh` yourself; do not rely on the report. If it fails, spawn the `implementer` again with the failure output and ask it to fix the cause. At most 3 attempts, then stop and report. Failed verification is never approvable: do not go on to review while it fails.

## 4. Review loop (at most 3 rounds)

Review one exact commit.

1. `git status --porcelain` must be empty. Run `git rev-parse HEAD` and call the result `reviewed_sha`. `scripts/verify.sh` must have passed at `reviewed_sha` (step 3).
2. Spawn a fresh `reviewer` with the issue number, the branch, and `reviewed_sha`. It returns `APPROVE` or `CHANGES_REQUESTED`.
3. Accept an `APPROVE` only if **all** of these hold:
   - the reviewer's `Verify:` line says `PASS`. An `APPROVE` whose verify result is `FAIL`, missing or "not run" is invalid: do not act on it; spawn a fresh reviewer.
   - its `Reviewed commit:` equals `reviewed_sha`;
   - `git rev-parse HEAD` still equals `reviewed_sha` now;
   - your own `scripts/verify.sh` run passed at `reviewed_sha`.
   The accepted `reviewed_sha` is the **approved SHA**.
4. On `CHANGES_REQUESTED`, send the blocker and major findings to the `implementer`, then go back to step 3 and review again with a new `reviewer`. Nits and minors are optional; apply only the trivially correct ones. If a finding is wrong, say why in the report instead of applying it.
5. Any commit made after a review voids it, including a fix for a finding. Verify and review the new commit.
6. After 3 rounds without an accepted `APPROVE`, stop. Do not push. Report the open findings.

## 5. Push and open a draft pull request

- `git rev-parse HEAD` must equal the approved SHA and `git status --porcelain` must be empty. If not, go back to step 3.
- `git push -u origin <branch>` (never force). If it is rejected because the remote has commits you lack, `git fetch origin <branch>` and `git merge --no-edit FETCH_HEAD`, then go back to step 3: the merge is a new commit.
- `git ls-remote --heads origin <branch>`: the commit it prints must equal the approved SHA. If it does not, stop and report the mismatch.
- Unless `--no-pr` was given, write the body to a file in `.claude/out/` and open the pull request as a draft: `gh api repos/{owner}/{repo}/pulls -f title=<issue title> -f head=<branch> -f base=main -F draft=true -F body=@<file>`. If a pull request for this branch already exists, push to it instead of opening another.
- The body follows `.github/pull_request_template.md`: `Closes #<n>`, summary, acceptance criteria coverage, tests and results (the final `scripts/verify.sh` output and "Reviewed and verified at `<approved SHA>`"), decisions, migrations, rollback, physical testing, known limitations and outstanding concerns. Add any attribution line the environment requires.
- Do not mark it ready, do not merge, do not comment on the issue.

## 6. Independent review by Codex, on GitHub

Codex is the independent reviewer; the `reviewer` subagent is only a first check. Codex reviews a pull request when it is opened for review or a draft is marked ready, and when asked with a comment. It does **not** review every push.

1. Run `scripts/pr-status.sh <pr>` and read its last line. It reports the head commit, CI on that commit (require `success` from backend, frontend, android and tauri), whether the Codex connector reviewed **that** commit, and open review threads.
2. If it says Codex has not reviewed the head, post one comment asking for it: `gh api repos/{owner}/{repo}/issues/<pr>/comments -F body=@<file>`. The file holds `@codex review`, one line naming the issue and the head's **full 40-character SHA**, then the Claude Code footer. `scripts/pr-status.sh` counts a request only if it names the head's SHA, so a request without it is treated as not made. Whether Codex answers on a draft is unverified; if it does not, say so in the report and leave marking the PR ready to the user.
3. Do not ask again while `pr-status.sh` says a review was requested or is running. Do not poll and do not sleep. In the cloud, subscribe to the pull request (`subscribe_pr_activity`) and end your turn; events bring you back. Locally, write the checkpoint (below) and stop.
4. Silence, a missing review, a timeout, or a review of an older commit is **never** approval. Only a Codex review of the current head with no unresolved findings, green CI and no open threads is "no blockers", and even that is not permission to merge. A person merges.
5. For each Codex finding:
   - verify it against the actual code first; do not accept a suggestion blindly;
   - if it is right: find the root cause, make the smallest correct fix, add regression coverage where it applies, run focused tests, then take the change through steps 3 to 5 (verify, reviewer, push, same gates);
   - reply on the thread with the commit and the evidence, with the text in a file: `gh api repos/{owner}/{repo}/pulls/<pr>/comments/<comment-id>/replies -F body=@<file>` (end with the Claude Code footer; keep the text in the file, because the deny rules refuse a `gh api` command line that contains the word merge); in the cloud resolve it: `gh api -X POST repos/{owner}/{repo}/pulls/<pr>/ccr/comments/<comment-id>/resolve`;
   - if it is wrong: reply with the evidence, change nothing, and leave the thread open for the user.
   Then ask Codex to review the new head, once.
6. At most 3 substantive remediation rounds per issue. After that, or on a disagreement about architecture, stop and escalate to the user with the evidence.
7. Never weaken a test or an acceptance criterion to get a review to pass.

**Checkpoint** (when you cannot keep watching): current issue, branch, latest commit SHA, pull request URL, verification results, open review findings, and the next authorised action.

## 7. Final report to the user

This is the only thing the user reads, so keep it short:

- **#<n> <title>:** done, or blocked and why.
- **What changed:** three bullets at most.
- **Review:** rounds, what the reviewer caught, the approved SHA, and Codex's state on the head (from `scripts/pr-status.sh`).
- **Your tests:** only what automation cannot cover (a phone, the desktop window, systemd, Android). Numbered, each with the expected result.
- **Link:** the pull request, or the branch.
- **Unsure:** anything doubtful.

## Hard rules

- Never push a commit that did not both pass `scripts/verify.sh` and receive `APPROVE` from the reviewer at that exact commit.
- Never push to `main`, never force-push, never rewrite history, never merge, never use `--no-verify`, never mark a pull request ready.
- Do not edit `.claude/`, `CLAUDE.md`, `AGENTS.md`, `scripts/verify.sh` or `.github/workflows/` as part of an issue unless the issue is about them.
- If a command is denied or something needs access you do not have, stop and report it. Do not look for a way around it.
- Keep company names, tenant or group IDs, internal addresses, keys and real data out of everything you write. Use fictional data and neutral branding.
