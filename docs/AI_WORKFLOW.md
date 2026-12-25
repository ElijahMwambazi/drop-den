# Working with Claude Code locally

One Claude Code session runs the whole loop for an issue. The session itself only coordinates. An **implementer** subagent writes the code and tests; a separate **reviewer** subagent, with a fresh context and no write access, checks the result against the issue. You get a draft pull request and a short list of things only a person can test.

## First time only

1. Pull the branch that contains these files and merge it to `main` (or work from it).
2. Run `claude` once in the repository root and accept the "trust this folder" prompt. Until you do, the allow rules in `.claude/settings.json` are ignored and every command asks for approval.
3. `gh auth status` must show you are logged in, because `/ship` reads issues and opens pull requests with `gh`.
4. In GitHub, turn on branch protection for `main` (require a pull request and passing CI).

## Use it

From the repository root, start Claude Code in the terminal and type:

```
/ship next          take the next ready issue from .claude/queue.md
/ship 2             a specific issue
/ship next --no-pr  push the branch but do not open a pull request
```

You do not need to answer anything while it runs unless it hits a decision the issue does not settle. When it finishes you get:

1. what changed, in three bullets,
2. what the reviewer caught,
3. **your tests**: only what automation cannot cover (a phone, the desktop window, systemd, Android), each with the expected result,
4. the draft pull request link.

Run your physical tests, then merge the pull request. Merging closes the issue, and `/ship next` moves on.

## What each piece does

| File | Purpose |
|---|---|
| `CLAUDE.md` | Project rules every session reads: commands, public-repo hygiene, security habits. |
| `.claude/skills/ship/SKILL.md` | The `/ship` procedure: pick issue, branch, implement, verify, review loop, push, report. |
| `.claude/agents/implementer.md` | Writes code and tests, runs the checks, makes small commits. Never pushes. |
| `.claude/agents/reviewer.md` | Read-only. Reads the diff and the code around it, runs the checks itself, returns `APPROVE` or `CHANGES_REQUESTED`. |
| `.claude/queue.md` | The order issues are taken in. |
| `.claude/settings.json` | Commands the agents may run without asking, and commands that are refused. |
| `scripts/verify.sh` | The same checks CI runs. Used by the implementer, the reviewer and the orchestrator. |

## Limits worth knowing

- The loop stops after 3 failed verifications or 3 review rounds and reports instead of pushing broken work.
- Branches are named `ai/issue-<n>-<slug>` and start from `origin/main`. Agents cannot push to `main`, force-push, or merge.
- The `allow` rules in `.claude/settings.json` only apply after you trust the folder in Claude Code. The `deny` rules always apply.
- The project default permission mode is `acceptEdits`: file edits inside the repository go through without asking, and shell commands are limited to the allow list. Remove `defaultMode` from `.claude/settings.json` if you would rather approve edits.
- GitHub branch protection on `main` (require a pull request and passing CI) is the real guard. The deny rules are a second layer.
- Passing checks and a clean review are not a substitute for testing on real devices. The "Your tests" list exists for that.
- Agent teams (an experimental Claude Code feature) are not used. Subagents are simpler and also work in non-interactive runs.
