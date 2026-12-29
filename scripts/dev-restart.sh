#!/usr/bin/env bash
# The one command to install or update trm on this machine: pulls it, builds it and opens it.
set -euo pipefail

usage() {
    cat <<'HELP'
Usage: dev-restart.sh [--release] [--ui] [--reset-db] [--no-pull]

Pulls the current branch, builds trm-daemon, trm and trm-ui, and restarts them.
ENDS THE OPEN SHELLS. Stops before doing anything if there are uncommitted changes.

  --release   Optimized build, for daily use.
  --ui        Only trm-ui: the daemon and its shells keep running.
  --reset-db  Start with an empty workspace.
  --no-pull   Build the working tree as it is, uncommitted changes included.
HELP
}

PROFILE="debug"
BUILD_FLAGS=()
UI_ONLY=0
RESET_DB=0
PULL=1
for arg in "$@"; do
    case "$arg" in
        --release)
            PROFILE="release"
            BUILD_FLAGS=(--release)
            ;;
        --ui) UI_ONLY=1 ;;
        --reset-db) RESET_DB=1 ;;
        --no-pull) PULL=0 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            usage >&2
            exit 2
            ;;
    esac
done
if [[ "${UI_ONLY}" -eq 1 && "${RESET_DB}" -eq 1 ]]; then
    echo "--reset-db restarts the daemon, so it cannot be used with --ui" >&2
    exit 2
fi

cd "$(dirname "${BASH_SOURCE[0]}")/.."

if [[ "${PULL}" -eq 1 ]]; then
    CHANGES="$(git status --porcelain)"
    if [[ -n "${CHANGES}" ]]; then
        echo "Uncommitted changes: commit them first, or use --no-pull to build them." >&2
        echo "${CHANGES}" >&2
        exit 1
    fi
    echo "==> Pulling the current branch..."
    git pull --ff-only
    # The pull may have changed this script, so the rest runs from the new version.
    exec ./scripts/dev-restart.sh --no-pull "$@"
fi

STATE_DIR="${HOME}/.local/state/trm"
UI_EXE="/mnt/c/cargo-target/trm/${PROFILE}/trm-ui.exe"
CARGO_EXES=(/mnt/c/Users/*/.cargo/bin/cargo.exe)
CARGO_EXE="$(command -v cargo.exe || echo "${CARGO_EXES[0]}")"

if [[ "${UI_ONLY}" -eq 0 ]]; then
    # Built before anything stops: a build error leaves the running trm as it was.
    echo "==> Installing trm-daemon and trm..."
    cargo install --locked --path crates/trm-daemon --force
    cargo install --locked --path crates/trm-ctl --force
fi

# Windows cannot overwrite a running executable, so the UI stops before its build.
echo "==> Stopping trm-ui.exe..."
/mnt/c/Windows/System32/taskkill.exe /F /IM trm-ui.exe </dev/null >/dev/null 2>&1 || true

echo "==> Building trm-ui (${PROFILE})..."
STATUS=0
"${CARGO_EXE}" build --locked -p trm-ui "${BUILD_FLAGS[@]}" --target-dir 'C:\cargo-target\trm' </dev/null || STATUS=$?
if [[ "${STATUS}" -ne 0 ]]; then
    echo "Build failed: opening the previous trm-ui.exe, if any. The daemon was not restarted." >&2
    [[ -f "${UI_EXE}" ]] || exit "${STATUS}"
elif [[ "${UI_ONLY}" -eq 0 ]]; then
    echo "==> Stopping trm-daemon; trm-ui starts the new one..."
    if [[ -n "${TRM_PANE_ID:-}" ]]; then
        # This terminal belongs to that daemon and ends with it, but trm-ui must still open.
        trap '' HUP
        exec >/dev/null 2>&1
    fi
    pkill -f "[t]rm-daemon serve" >/dev/null 2>&1 || true
    rm -f "${STATE_DIR}/daemon.sock" "${STATE_DIR}/dev.sock"
    if [[ "${RESET_DB}" -eq 1 ]]; then
        echo "==> Resetting workspace database and cron run workspaces..."
        rm -rf "${STATE_DIR}/workspace.db" "${STATE_DIR}/workspace.db-wal" "${STATE_DIR}/workspace.db-shm" "${STATE_DIR}/cron-runs"
    fi
fi

echo "==> Opening trm-ui.exe (${PROFILE})..."
nohup "${UI_EXE}" </dev/null >/dev/null 2>&1 &
disown || true
[[ "${STATUS}" -ne 0 ]] || echo "Done."
exit "${STATUS}"
