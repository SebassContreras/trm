#!/usr/bin/env bash
set -euo pipefail

PROFILE="debug"
BUILD_FLAGS=()
RESET_DB=0
for arg in "$@"; do
    case "$arg" in
        --release)
            PROFILE="release"
            BUILD_FLAGS=(--release)
            ;;
        --reset-db)
            RESET_DB=1
            ;;
        -h|--help)
            echo "Usage: $0 [--release] [--reset-db]"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            echo "Usage: $0 [--release] [--reset-db]" >&2
            exit 2
            ;;
    esac
done

STATE_DIR="${HOME}/.local/state/trm"

echo "==> Stopping previous trm-ui.exe and trm-daemon..."
/mnt/c/Windows/System32/taskkill.exe /F /IM trm-ui.exe </dev/null >/dev/null 2>&1 || true
pkill -f "[t]rm-daemon serve" >/dev/null 2>&1 || true
rm -f "${STATE_DIR}/daemon.sock" "${STATE_DIR}/dev.sock"

if [[ "${RESET_DB}" -eq 1 ]]; then
    echo "==> Resetting workspace database and cron run workspaces..."
    rm -rf "${STATE_DIR}/workspace.db" "${STATE_DIR}/workspace.db-wal" "${STATE_DIR}/workspace.db-shm" "${STATE_DIR}/cron-runs"
fi

echo "==> Installing trm-daemon and trm-ctl..."
cargo install --path crates/trm-daemon --force
cargo install --path crates/trm-ctl --force

echo "==> Building trm-ui (${PROFILE})..."
/mnt/c/Users/scontreras/.cargo/bin/cargo.exe build -p trm-ui "${BUILD_FLAGS[@]}" --target-dir 'C:\cargo-target\trm' </dev/null

echo "==> Launching trm-ui.exe (${PROFILE})..."
nohup "/mnt/c/cargo-target/trm/${PROFILE}/trm-ui.exe" </dev/null >/dev/null 2>&1 &
disown || true
echo "Done."
