# Working with Claude Code locally

One Claude Code session runs the whole loop for an issue. The session itself only coordinates. An **implementer** subagent writes the code and tests; a separate **reviewer** subagent, with a fresh context and no write access, checks the result against the issue. You get a draft pull request and a short list of things only a person can test. Then **Codex** reviews the pull request on GitHub as the independent reviewer, and the session works through its findings.

## First time only

1. Pull the branch that contains these files and merge it to `main` (or work from it).
2. Run `claude` once in the repository root and accept the "trust this folder" prompt. Until you do, the allow rules in `.claude/settings.json` are ignored and every command asks for approval.
3. `gh auth status` must show you are logged in, because `/ship` reads issues and opens pull requests with `gh`.
4. In GitHub, turn on branch protection for `main` (require a pull request and passing CI).

## Use it

From the repository root, start Claude Code in the terminal and type:

```
/ship next          take the next ready issue from .claude/queue.md
/ship 2             a specific issue, by hand
/ship next --no-pr  push the branch but do not open a pull request
```

You do not need to answer anything while it runs unless it hits a decision the issue does not settle. When it finishes you get:

1. what changed, in three bullets,
2. what the reviewer caught, and the approved commit,
3. **your tests**: only what automation cannot cover (a phone, the desktop window, systemd, Android), each with the expected result,
4. the draft pull request link.

Run your physical tests, then merge the pull request. Merging closes the issue, and `/ship next` moves on.

## The queue

`.claude/queue.md` follows epic #20. `/ship next` runs `scripts/ship-next.sh`, which decides what is ready; the model does not guess.

- **Prerequisites come first.** Issues #1 and #5 (the host-claim fix on `fix/host-claim-loopback`) are listed under Prerequisites. While either is open, `/ship next` stops, names the open ones, and starts nothing. PR #59 closed both issues.
- **Dependencies are all required.** An issue's `Depends on` sentence can list several issues, for example `Depends on #22, #23, #25, #29 and #43.` Every issue in every such sentence or a `## Depends on` section must be closed. Multiple sentences on one line count. Long lists can wrap after a comma or `and`. When an issue describes a prerequisite in prose, add an indented `  Depends on: #39 #40` line directly under its queue item, as for #21. Both numbered runs and `next` check these dependencies. `Part of`, `Refines` and other mentions are not dependencies.
- **Skipped, not stopped.** An item is skipped when it is closed, already has an open pull request (on an `ai/issue-<n>-*` branch, or saying `Closes #<n>`) or an `ai/issue-<n>-*` branch, is behind an open phase gate, or is waiting on an open dependency. The next ready item in file order is taken. If the pull request or remote branch lookup fails, selection stops to avoid duplicate work.
- **Phase gates.** A `Requires: #a #b` line under a queue heading holds back that whole section until every issue named is closed. These are the architectural prerequisites (Home stability before Office, then isolation and identity contracts, then the transfer model, then the screens and deployment). Each gate follows the phase order in epic #20; edit `.claude/queue.md` when the epic changes, and run `scripts/ship-next.sh --check`.
- **Deferred work is never taken by `next`.** It sits under `Deferred` headings: the human-led pilot (#54), the separate releases (#55, #56, #57), and the larger Home features (#13 to #16, #18, #19). Ship one deliberately with `/ship <number>`. Issues #55 and #56 still require a closed pilot issue (#54).
- **Explicit numbers.** `/ship <number>` skips the Prerequisites gate on purpose, so you can work by hand, but it still stops if the issue's own dependencies are open.

Useful commands:

```
scripts/ship-next.sh --list     status of every queued and deferred item
scripts/ship-next.sh --check    check the queue order against each issue's Depends on list
scripts/issue-deps.sh 24        what issue 24 depends on, and which are still open
scripts/pr-status.sh 58         head commit, CI, whether Codex reviewed that commit, open threads, next action
scripts/test-ship-next.sh       tests for the queue scripts, using a fake gh (no network)
scripts/test-pr-status.sh       tests for pr-status.sh (needs jq)
```

The backend CI job runs both script test suites. Run `--check` after editing the queue. If an issue's dependencies change on GitHub, `/ship next` still reads them live, so a stale order only means an item is skipped until its dependencies close.

## Approval gates

- **Failed verification is never approvable.** The orchestrator runs `scripts/verify.sh` itself and does not start a review while it fails. A reviewer must answer `CHANGES_REQUESTED` if verify fails or was not run; an `APPROVE` that carries a failed, missing or "not run" verify result is discarded.
- **One commit, end to end.** The reviewer states the full commit SHA it reviewed. The orchestrator accepts an approval only if that SHA matches `HEAD`, the working tree is clean, and its own `scripts/verify.sh` run passed at that SHA. Any later commit, including a fix for a finding, voids the approval and the work is verified and reviewed again.
- **The pushed commit is the approved commit.** Before pushing, `HEAD` must equal the approved SHA. After pushing, `git ls-remote` must show the same SHA. The pull request body records "Reviewed and verified at `<sha>`".
- `scripts/verify.sh` prints the commit it checked on its first and last lines and says whether the tree was clean.

## Review by Codex

Codex is the independent reviewer; the `reviewer` subagent is a first check before anything is pushed. GitHub is the channel between them, so nobody has to relay prompts.

- **When Codex reviews.** Codex reviews a pull request when it is opened for review or a draft is marked ready, and when asked with a comment (`@codex review`). It does not review every push. Its summary comment on the pull request records which commit it last reviewed.
- **One check, `scripts/pr-status.sh <pr>`.** It prints the head commit, CI on that commit, whether Codex reviewed that exact commit, unresolved review threads, and the next action. An earlier review never counts for a newer commit.
  - Only the Codex connector counts as Codex: the login `chatgpt-codex-connector[bot]` on an account of type Bot (override with `DROP_DEN_CODEX_LOGIN`). A look-alike login that copies the state marker is ignored.
  - All four GitHub Actions jobs in `ci.yml` must report `success` on the head commit. These are `backend`, `frontend`, `android` and `tauri`. Keep `required_jobs` in the script aligned with the workflow. A skipped or neutral check blocks, because a job that did not run verified nothing. Only additional checks may be skipped by listing their exact names in `DROP_DEN_OPTIONAL_CHECKS` (comma-separated). A failure always blocks.
  - A `@codex review` request counts only if the comment names the head's full SHA. Commit dates say nothing about when a commit became the head, so they are not used. A request without the SHA is treated as not made.
- **Asking for a review.** After a push, the session posts one `@codex review` comment that names the new head's full SHA, and does not repeat it while the script says a review was requested or is running. If a request goes unanswered for a long time, the session tells you instead of asking again.
- **No polling.** The session subscribes to the pull request (cloud) or stops with a checkpoint (local). Silence, a missing review or a timeout is never read as approval.
- **Findings.** Each one is checked against the code first. A correct finding gets the smallest fix, a regression test, a full `scripts/verify.sh`, the reviewer check, a push, a reply on the thread with the commit and the evidence, and one fresh review request. An incorrect finding gets a reply with the evidence and no code change. Tests and acceptance criteria are never weakened to pass.
- **Limit.** Three substantive remediation rounds per issue, then the session stops and escalates to you.
- **Merging is yours.** A clear `pr-status.sh` means "no blockers on this commit", not permission to merge.
- **Codex reads `AGENTS.md`.** Its "Review guidelines" turn the project rules into review criteria. The pull request template (`.github/pull_request_template.md`) lists what every pull request must contain.

## Local and cloud sessions

The same files work in a local terminal and in Claude Code on the web, but the two places differ. Checked in a cloud session on 2026-12-25:

| | Cloud (web) | Local terminal |
|---|---|---|
| `gh` for GitHub | `gh api` (REST) only; `gh issue` and `gh pr` fail because GraphQL is refused. All workflow scripts use `gh api`. | Both work; the workflow still uses `gh api` so there is one path. |
| Branch | Pushes only to the session's assigned `claude/...` branch, so one issue per session. `/ship` uses it instead of `ai/issue-*`. | `/ship` creates `ai/issue-<n>-<slug>` from `origin/main`. |
| Resolving review threads | Yes, through the `ccr` routes. | No REST way; replies only, threads are left for you. |
| Watching a pull request | `subscribe_pr_activity` wakes the session on CI, reviews and comments. | Nothing wakes the session. It stops with a checkpoint; run `scripts/pr-status.sh <pr>` later. |
| Subagents | The `implementer` and `reviewer` agents load from `.claude/agents/` and can be spawned. | Same. |
| Toolchain | `cargo`, `yarn`, Node 22, `jq`, `systemd-analyze` present; `shellcheck` and `adb` absent. | Whatever you have installed. |
| Typing `/ship` | Not confirmed in the web app. If it is not offered, tell the session: "follow `.claude/skills/ship/SKILL.md` for issue N". | Works. |
| `allow` rules in `.claude/settings.json` | Not confirmed to apply; the cloud has its own permission mode. | Apply after you trust the folder. |
| `scripts/verify.sh --all` (desktop wrapper) | Not confirmed; needs the Tauri system libraries. | Run it where those are installed. |

Needs a local environment (or a person with the device), in either case:

- Physical tests: a phone on the same network, the desktop window (`yarn desktop:dev`), the Android wrapper, a real systemd install.
- Resolving review threads, and anything that wakes a session on its own.
- Anything on your own machine, such as the work-in-progress on your local clone of `fix/host-claim-loopback`.

A session never claims that watching, auto-fix or autonomous running is active unless it set it up and saw it confirmed.

## What each piece does

| File | Purpose |
|---|---|
| `CLAUDE.md` | Project rules every session reads: commands, public-repo hygiene, security habits. |
| `.claude/skills/ship/SKILL.md` | The `/ship` procedure: pick issue, branch, implement, verify, review loop, push, report. |
| `.claude/agents/implementer.md` | Writes code and tests, runs the checks, makes small commits. Never pushes. |
| `.claude/agents/reviewer.md` | Read-only. Reads the diff and the code around it, runs the checks itself, returns `APPROVE` or `CHANGES_REQUESTED`. |
| `.claude/queue.md` | The order issues are taken in, the prerequisites, and what is deferred. |
| `.claude/settings.json` | Commands the agents may run without asking, and commands that are refused. |
| `scripts/verify.sh` | The same checks CI runs. Used by the implementer, the reviewer and the orchestrator. |
| `scripts/ship-next.sh` | Picks the next ready issue, enforces the prerequisite gate, and checks the queue order. |
| `scripts/issue-deps.sh` | Reads an issue's `Depends on` list and reports which dependencies are still open. |
| `scripts/pr-status.sh` | Head commit, CI, whether Codex reviewed that commit, open threads, and the next action for a pull request. |
| `scripts/test-ship-next.sh`, `scripts/test-pr-status.sh` | Tests for the workflow scripts, using a fake `gh`. Run them after changing those scripts. |
| `AGENTS.md` | Review guidelines for Codex and other review agents. |
| `.github/pull_request_template.md` | What every pull request must contain. |

## Limits worth knowing

- The loop stops after 3 failed verifications or 3 review rounds and reports instead of pushing broken work.
- Branches are named `ai/issue-<n>-<slug>` and start from `origin/main`. Agents cannot push to `main`, force-push, or merge.
- The `allow` rules in `.claude/settings.json` only apply after you trust the folder in Claude Code. The `deny` rules always apply.
- The project default permission mode is `acceptEdits`: file edits inside the repository go through without asking, and shell commands are limited to the allow list. Remove `defaultMode` from `.claude/settings.json` if you would rather approve edits.
- GitHub branch protection on `main` (require a pull request and passing CI) is the real guard. The deny rules are a second layer.
- Passing checks and a clean review are not a substitute for testing on real devices. The "Your tests" list exists for that.
- Phase 5 issues (#47 to #53) depend on answers from the company's IT and Compliance teams. `/ship` stops on an unanswered question rather than guessing, so check the epic before running them.
- Not yet wired into CI: the script tests are not run by GitHub Actions. Add them to a workflow if you want that; `.github/workflows/` was left alone.
- Agent teams (an experimental Claude Code feature) are not used. Subagents are simpler and also work in non-interactive runs.
