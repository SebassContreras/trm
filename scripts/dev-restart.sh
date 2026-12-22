#!/usr/bin/env bash
set -euo pipefail

PROFILE="debug"
BUILD_FLAGS=()
if [[ "${1:-}" == "--release" ]]; then
    PROFILE="release"
    BUILD_FLAGS=(--release)
fi

echo "==> Stopping previous trm-ui.exe and trm-daemon..."
/mnt/c/Windows/System32/taskkill.exe /F /IM trm-ui.exe </dev/null >/dev/null 2>&1 || true
pkill -f "[t]rm-daemon serve" >/dev/null 2>&1 || true
rm -f "${HOME}/.local/state/trm/daemon.sock" "${HOME}/.local/state/trm/dev.sock"

echo "==> Installing trm-daemon and trm-ctl..."
cargo install --path crates/trm-daemon --force
cargo install --path crates/trm-ctl --force

echo "==> Building trm-ui (${PROFILE})..."
/mnt/c/Users/scontreras/.cargo/bin/cargo.exe build -p trm-ui "${BUILD_FLAGS[@]}" --target-dir 'C:\cargo-target\trm' </dev/null

echo "==> Launching trm-ui.exe (${PROFILE})..."
nohup "/mnt/c/cargo-target/trm/${PROFILE}/trm-ui.exe" </dev/null >/dev/null 2>&1 &
disown || true
echo "Done."
