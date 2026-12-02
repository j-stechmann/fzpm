#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Run the complete pre-commit gate.
#
# The formatting, lint and unit/integration phases share the default target
# directory, so they run in order first. The five heavy layers that follow
# use separate build trees and run concurrently by default:
#
#   fmt -> clippy -> cargo test
#   coverage  (target/coverage/build)
#   fuzz      (fuzz/target)
#   podman    (target/podman-build)
#   visual    (target/visual-build)
#   packaging (target/packaging-cache)
#
# Usage:
#   tests/suite.sh
#   FZPM_SUITE_PARALLEL=0 tests/suite.sh   # run every layer one after another
#   FZPM_SUITE_JOBS=2 tests/suite.sh       # cap concurrent heavy layers
#   FZPM_FUZZ_SECONDS=600 tests/suite.sh   # the required pre-commit fuzz run
#
# Each runner keeps its own default parallelism (fuzzing one target per CPU,
# Podman one distro per CPU, visual one distro per CPU, packaging one target
# per CPU). Set FZPM_FUZZ_JOBS, FZPM_PODMAN_JOBS, FZPM_VISUAL_JOBS or
# FZPM_PACKAGING_JOBS to cap them when the suite is sharing the machine with
# other work. Set FZPM_PACKAGING_FLATPAK=0 to skip the large Flatpak build.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

cpus="$(nproc 2>/dev/null || echo 1)"
jobs="${FZPM_SUITE_JOBS:-$cpus}"
parallel="${FZPM_SUITE_PARALLEL:-1}"
if ! [[ "$jobs" =~ ^[1-9][0-9]*$ ]]; then
    echo "error: FZPM_SUITE_JOBS must be a positive integer (got '$jobs')" >&2
    exit 2
fi
case "$parallel" in
    0|1) ;;
    *)
        echo "error: FZPM_SUITE_PARALLEL must be 0 or 1 (got '$parallel')" >&2
        exit 2
        ;;
esac

log_root="${FZPM_SUITE_LOG_DIR:-$root/target/suite-logs}"
mkdir -p "$log_root"
status_dir="$log_root/.status.$$"
mkdir -p "$status_dir"

cleanup() {
    rm -rf "$status_dir"
}
on_signal() {
    trap - INT TERM
    echo "==> interrupted; stopping running layers" >&2
    local children
    children="$(jobs -p 2>/dev/null || true)"
    if [ -n "$children" ]; then
        # shellcheck disable=SC2086
        kill $children 2>/dev/null || true
    fi
    wait || true
    exit 130
}
trap cleanup EXIT
trap on_signal INT TERM

layer_command() {
    case "$1" in
        coverage) printf '%s\n' tests/coverage.sh ;;
        fuzz) printf '%s\n' tests/fuzz.sh ;;
        podman) printf '%s\n' tests/podman/run.sh ;;
        visual) printf '%s\n' tests/visual/run.sh ;;
        packaging) printf '%s\n' tests/packaging.sh ;;
    esac
}

layers=(coverage fuzz podman visual packaging)

echo "==> cargo fmt"
cargo fmt --all -- --check

echo "==> cargo clippy"
cargo clippy --locked --all-targets -- -D warnings

echo "==> cargo test"
cargo test --locked --all-targets

if [ "$parallel" = "0" ]; then
    for layer in "${layers[@]}"; do
        echo
        echo "==> $layer"
        "$(layer_command "$layer")"
    done
    echo
    echo "==> suite summary"
    for layer in "${layers[@]}"; do
        echo "    PASS $layer"
    done
    exit 0
fi

echo
echo "==> running coverage, fuzz, podman, visual and packaging concurrently (FZPM_SUITE_JOBS=$jobs)"
running=0
for layer in "${layers[@]}"; do
    log="$log_root/$layer.log"
    echo "==> $layer (log: $log)"
    (
        if "$(layer_command "$layer")" >"$log" 2>&1; then
            printf '0\n' >"$status_dir/$layer"
        else
            printf '1\n' >"$status_dir/$layer"
        fi
    ) &
    running=$((running + 1))
    if [ "$running" -ge "$jobs" ]; then
        wait -n || true
        running=$((running - 1))
    fi
done

# Collect whatever is left. Per-layer status files decide the final exit code.
wait || true
failed=0
summaries=()
for layer in "${layers[@]}"; do
    if [ "$(cat "$status_dir/$layer" 2>/dev/null || echo 1)" -eq 0 ]; then
        summaries+=("PASS $layer")
    else
        summaries+=("FAIL $layer")
        failed=1
    fi
done

echo
echo "==> suite summary"
for summary in "${summaries[@]}"; do
    echo "    $summary"
done
if [ "$failed" -ne 0 ]; then
    for layer in "${layers[@]}"; do
        if [ "$(cat "$status_dir/$layer" 2>/dev/null || echo 1)" -ne 0 ]; then
            echo
            echo "    --- $layer log tail ($log_root/$layer.log) ---"
            tail -n 40 "$log_root/$layer.log" | sed 's/^/    /' || true
        fi
    done
fi
exit "$failed"
