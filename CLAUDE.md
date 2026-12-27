# Drop Den: guide for Claude Code

A LAN file and message hub. Rust (Axum + SQLite) backend in `backend/`, React + Vite + Tailwind 4 frontend in `frontend/`, Tauri desktop wrapper in `src-tauri/`, Android WebView wrapper in `android-wrapper/`. Docs are in `docs/`; read `ARCHITECTURE.md` and `SECURITY.md` before touching auth, transfers or downloads.

## Verify before you say "done"

Run `scripts/verify.sh`. It mirrors CI: `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-features`, and `yarn build` (which type-checks). Add `--all` for the desktop wrapper check. Never report a check as passing unless you ran it and saw it pass.

## Run it

- Backend: `cd backend && cargo run` (development mode, port 8080).
- Frontend: `cd frontend && yarn dev` (port 5173, proxies `/api` and `/ws` to the backend).
- Desktop: `yarn desktop:dev:fast` from `frontend/` rebuilds the sidecar; `yarn desktop:dev` does not.
- CI uses Node 22 and Yarn 1.22. If `src-tauri` fails with stale absolute paths, run `cargo clean` there.

## Rules

- **Public repo.** Never commit company names, tenant or group IDs, keys, tokens, or real data. Organisation-specific values are runtime config. Pilots use fictional files only.
- The per-file transfer limit stays at 1 GiB unless an issue says otherwise.
- Never commit anything under `storage/` except `.gitkeep`, and never commit `*.sqlite`. Tests must use temporary directories, never the repository's own storage.
- Work on a branch, never on `main`. No force-push, no history rewriting, no merging pull requests.
- Do what the issue asks and no more. Write unrelated findings in your report instead of fixing them.
- Security-sensitive code (host role, join PIN, sessions, downloads, file paths, WebSocket events): fail closed, never trust client-supplied headers or paths, never hold a lock guard across slow work (hashing, disk, network), persist to the database before changing in-memory state, and add a test for each new rule.
- Migrations are append-only: add a new numbered file, never edit an existing one.
- A new dependency needs a one-line reason in the pull request.
- Do not edit `.claude/`, `CLAUDE.md`, `scripts/verify.sh` or `.github/workflows/` unless the issue is about them.

## Workflow

`/ship <issue-number | next>` implements an issue with an implementer agent and an independent reviewer agent. See `docs/AI_WORKFLOW.md`. Codex reviews pull requests on GitHub using the guidelines in `AGENTS.md`; run `scripts/pr-status.sh <pr>` to see whether it has reviewed the latest commit.
