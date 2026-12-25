---
name: ship
description: Implement a GitHub issue end to end on its own branch, with an implementer subagent and an independent reviewer subagent, then push and open a draft pull request. Run only when the user types /ship.
argument-hint: "<issue-number | next> [--no-pr]"
disable-model-invocation: true
---

You are the orchestrator for one issue. Arguments: `$ARGUMENTS`

You coordinate; the `implementer` and `reviewer` subagents do the work. Do not write the code yourself. Keep your own context small: pass the subagents what they need and read back only their reports.

Run each shell command on its own. Do not chain commands with `&&`, `;` or pipes, because permission rules match one command at a time and a chained command is refused if any part is not allowed.

## 0. Pick the issue and check it is ready

- If the argument is `next`, read `.claude/queue.md` top to bottom and take the first issue that: is open; has no open pull request and no remote branch starting `ai/issue-<n>-` (`gh pr list --state open --json number,headRefName` and `git ls-remote --heads origin 'ai/issue-<n>-*'`); and whose `Depends on #N` references in the issue body are all closed. If nothing qualifies, say why and stop.
- Read the issue: `gh issue view <n> --json number,title,body,labels,state`. If it is closed, stop. If a dependency is still open, stop and name it.
- The working tree must be clean (`git status --porcelain` is empty). If not, stop and say so.
- `git fetch origin main`, then `git switch -c ai/issue-<n>-<short-slug> origin/main`. If that branch already exists, stop and ask.

## 1. Decisions

If the issue has a "Decision to make" section, take the option marked **Recommended** and remember it for the pull request. If a question has no recommended option, stop and ask the user that one question; do not guess.

## 2. Implement

Spawn the `implementer` subagent. Give it: the issue number, the full issue text, the branch name, and any decision from step 1. It returns a report.

## 3. Verify

Run `scripts/verify.sh` yourself; do not rely on the report. If it fails, spawn the `implementer` again with the failure output and ask it to fix the cause. At most 3 attempts, then stop and report.

## 4. Review loop (at most 3 rounds)

Spawn a fresh `reviewer` subagent with the issue number and branch. It returns `APPROVE` or `CHANGES_REQUESTED`.

- On `CHANGES_REQUESTED`, send the blocker and major findings to the `implementer`, run `scripts/verify.sh` again, then use a new `reviewer`. Nits and minors are optional; apply only the trivially correct ones.
- If a finding is wrong, say why in the report instead of applying it.
- After 3 rounds without `APPROVE`, stop. Do not push. Report the open findings.

## 5. Push and open a draft pull request

- Check `git log origin/main..HEAD` is a sensible set of small commits and `git status --porcelain` is clean.
- `git push -u origin <branch>`.
- Unless `--no-pr` was given: `gh pr create --draft --base main --title "<issue title>" --body-file <file in .claude/out/>`. The body has: `Closes #<n>`, a short summary, decisions taken, the review rounds and what the reviewer caught, the final `scripts/verify.sh` result, and a **Needs your testing** checklist.
- Do not mark it ready, do not merge, do not comment on the issue.

## 6. Final report to the user

This is the only thing the user reads, so keep it short:

- **#<n> <title>:** done, or blocked and why.
- **What changed:** three bullets at most.
- **Review:** rounds, and what the reviewer caught.
- **Your tests:** only what automation cannot cover (a phone, the desktop window, systemd, Android). Numbered, each with the expected result.
- **Link:** the pull request, or the branch.
- **Unsure:** anything doubtful.

## Hard rules

- Never push to `main`, never force-push, never rewrite history, never merge, never use `--no-verify`.
- Do not edit `.claude/`, `CLAUDE.md`, `scripts/verify.sh` or `.github/workflows/` as part of an issue unless the issue is about them.
- If a command is denied or something needs access you do not have, stop and report it. Do not look for a way around it.
- Keep company names, tenant or group IDs, keys and real data out of everything you write.
