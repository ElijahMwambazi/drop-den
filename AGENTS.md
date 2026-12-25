# Instructions for review agents (Codex and others)

Drop Den is a LAN file and message hub: a Rust (Axum + SQLite) backend in `backend/`, a React + Vite frontend in `frontend/`, a Tauri desktop wrapper in `src-tauri/`, an Android wrapper in `android-wrapper/`. Read `CLAUDE.md` for the project rules and `docs/ARCHITECTURE.md` and `docs/SECURITY.md` before judging auth, transfers or downloads. `docs/AI_WORKFLOW.md` explains how pull requests here are produced and reviewed.

You are the independent reviewer. The author is another agent. Review the **latest commit** of the pull request, say which commit that was, and check it against the linked issue's acceptance criteria. A review of an older commit says nothing about a newer one.

## Review guidelines

Treat each of these as P1 or higher:

- **Verification.** A change with no evidence that `scripts/verify.sh` passes (the pull request body or CI), or a check that was skipped, disabled or weakened to pass.
- **Security-sensitive code** (host role, join PIN, sessions, downloads, file paths, WebSocket events): any path that fails open; trust in a client-supplied header, path or filename; a lock guard held across hashing, disk or network work; in-memory state changed before the database write; a new rule with no test.
- **Public-repository hygiene.** A company name, tenant or group ID, internal address, key, token, certificate, real person's data, or real document in the diff, a test fixture or the docs.
- **Storage.** Anything committed under `storage/` other than `.gitkeep`, any `*.sqlite`, or a test that uses the repository's own storage instead of a temporary directory.
- **Limits and data.** The per-file transfer limit changed from 1 GiB without an issue that says so; an existing migration edited instead of a new numbered file appended.
- **Scope.** Changes the issue did not ask for, or an issue's acceptance criterion with no code and no test behind it.
- **Workflow files** (`.claude/`, `scripts/`, `AGENTS.md`, `CLAUDE.md`): an approval or push that is not tied to the exact commit that was verified; a dependency list read as only its first issue; a queue that starts work while its prerequisites or phase gate are open.

Lower severities (style, naming, docs wording) are welcome but not blocking.

## Reporting

Say what you reviewed (the commit), what you checked, and which findings are blocking. If you found nothing, say so explicitly for that commit. Do not approve on the strength of an earlier review.
