#!/usr/bin/env bash
# Local equivalent of CI (.github/workflows/ci.yml).
#
#   scripts/verify.sh              backend + frontend
#   scripts/verify.sh --backend    backend only
#   scripts/verify.sh --frontend   frontend only
#   scripts/verify.sh --all        backend + frontend + desktop wrapper (needs Tauri system libraries)
#
# Prints one line per step. A failing step also prints the tail of its log; full
# logs are in .claude/out/verify/. Exits non-zero if any step fails, or if the run
# deleted a tracked file (tests must never touch the repository's own storage).
# The first and last lines name the exact commit checked and whether the tree was clean,
# so a PASS can be matched to the commit that gets reviewed and pushed.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOG_DIR="$ROOT/.claude/out/verify"
mkdir -p "$LOG_DIR"
rm -f "$LOG_DIR"/*.log

want_backend=0
want_frontend=0
want_tauri=0
for arg in "$@"; do
  case "$arg" in
    --backend) want_backend=1 ;;
    --frontend) want_frontend=1 ;;
    --all) want_backend=1; want_frontend=1; want_tauri=1 ;;
    -h | --help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "unknown option: $arg (try --help)" >&2; exit 2 ;;
  esac
done
if [ $((want_backend + want_frontend + want_tauri)) -eq 0 ]; then
  want_backend=1
  want_frontend=1
fi

failed=()

step() { # step <name> <dir relative to repo root> <command...>
  local name="$1" dir="$2"
  shift 2
  local log="$LOG_DIR/${name// /_}.log"
  local start=$SECONDS
  if (cd "$ROOT/$dir" && "$@") >"$log" 2>&1; then
    printf '  PASS  %-26s %4ss\n' "$name" $((SECONDS - start))
  else
    printf '  FAIL  %-26s %4ss   log: %s\n' "$name" $((SECONDS - start)) "${log#"$ROOT"/}"
    tail -n 60 "$log" | sed 's/^/        | /'
    failed+=("$name")
  fi
}

deleted_before="$(cd "$ROOT" && git ls-files --deleted | sort)"

commit="$(cd "$ROOT" && git rev-parse HEAD)"
if [ -n "$(cd "$ROOT" && git status --porcelain)" ]; then
  tree="uncommitted changes"
else
  tree="clean tree"
fi
echo "verify: $(cd "$ROOT" && git rev-parse --abbrev-ref HEAD) @ $commit ($tree)"

if [ "$want_backend" -eq 1 ]; then
  step "backend fmt" backend cargo fmt --check
  step "backend clippy" backend cargo clippy --all-targets --all-features -- -D warnings
  step "backend tests" backend cargo test --all-features
fi

if [ "$want_frontend" -eq 1 ]; then
  # Always sync with the lockfile, as CI does. It is fast when nothing changed, and
  # skipping it would build against stale dependencies after package.json or yarn.lock change.
  step "frontend install" frontend yarn install --frozen-lockfile
  step "frontend build" frontend yarn build
fi

if [ "$want_tauri" -eq 1 ]; then
  step "tauri sidecar" . bash scripts/prepare-tauri-sidecar-dev.sh
  step "tauri check" src-tauri cargo check --locked
fi

deleted_after="$(cd "$ROOT" && git ls-files --deleted | sort)"
newly_deleted="$(comm -13 <(printf '%s\n' "$deleted_before") <(printf '%s\n' "$deleted_after") | sed '/^$/d')"
if [ -n "$newly_deleted" ]; then
  echo "  FAIL  tracked files deleted during verify:"
  printf '%s\n' "$newly_deleted" | sed 's/^/        | /'
  failed+=("tracked files deleted")
fi

echo
if [ "${#failed[@]}" -eq 0 ]; then
  echo "verify: PASS @ $commit"
else
  echo "verify: FAIL (${failed[*]}) @ $commit"
  exit 1
fi
