#!/usr/bin/env bash
# Rebuilds and relaunches only trm-ui. The daemon and its shells keep running.
set -euo pipefail

PROFILE="debug"
BUILD_FLAGS=()
for arg in "$@"; do
    case "$arg" in
        --release)
            PROFILE="release"
            BUILD_FLAGS=(--release)
            ;;
        -h|--help)
            echo "Usage: $0 [--release]"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            echo "Usage: $0 [--release]" >&2
            exit 2
            ;;
    esac
done

cd "$(dirname "${BASH_SOURCE[0]}")/.."
UI_EXE="/mnt/c/cargo-target/trm/${PROFILE}/trm-ui.exe"

# Windows cannot overwrite a running executable, so the UI stops before the build.
echo "==> Stopping trm-ui.exe (trm-daemon keeps running)..."
/mnt/c/Windows/System32/taskkill.exe /F /IM trm-ui.exe </dev/null >/dev/null 2>&1 || true

echo "==> Building trm-ui (${PROFILE})..."
STATUS=0
/mnt/c/Users/scontreras/.cargo/bin/cargo.exe build -p trm-ui "${BUILD_FLAGS[@]}" --target-dir 'C:\cargo-target\trm' </dev/null || STATUS=$?
if [[ "${STATUS}" -ne 0 ]]; then
    echo "Build failed: relaunching the previous trm-ui.exe, if any." >&2
    [[ -f "${UI_EXE}" ]] || exit "${STATUS}"
fi

echo "==> Launching trm-ui.exe (${PROFILE})..."
nohup "${UI_EXE}" </dev/null >/dev/null 2>&1 &
disown || true
[[ "${STATUS}" -eq 0 ]] && echo "Done."
exit "${STATUS}"
