#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# End-to-end tests against real package managers in ephemeral Podman
# containers. The same statically linked fzpm binary is run on every distro.
#
# Usage:
#   tests/podman/run.sh
#   FZPM_PODMAN_DISTROS="archlinux:latest debian:stable-slim" tests/podman/run.sh
#   FZPM_PODMAN_LIVE=0 tests/podman/run.sh   # plans only, no real installs
#   FZPM_PODMAN_JOBS=2 tests/podman/run.sh   # cap concurrent distros
#
# Requires: cargo, podman, and network access for the distro metadata and for
# pulling images that are not already present. Nothing is installed on the
# host; package installs happen only inside the disposable containers.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

if ! command -v podman >/dev/null 2>&1; then
    echo "error: podman is required" >&2
    exit 2
fi

distros="${FZPM_PODMAN_DISTROS:-archlinux:latest debian:stable-slim ubuntu:24.04 fedora:latest}"
live="${FZPM_PODMAN_LIVE:-1}"
target="${FZPM_PODMAN_TARGET_DIR:-$root/target/podman-build}"
logs="$root/target/podman-logs"
jobs="${FZPM_PODMAN_JOBS:-$(nproc 2>/dev/null || echo 1)}"
if ! [[ "$jobs" =~ ^[1-9][0-9]*$ ]]; then
    echo "error: FZPM_PODMAN_JOBS must be a positive integer (got '$jobs')" >&2
    exit 2
fi
mkdir -p "$logs"

slug_for() {
    printf '%s' "$1" | tr '/:' '__'
}

status_dir="$logs/.status.$$"
pull_dir="$logs/.pull-status.$$"
mkdir -p "$status_dir" "$pull_dir"
cleanup() {
    rm -rf "$status_dir" "$pull_dir"
}
trap cleanup EXIT

# Start every distro from an empty log; pulls and runs append to it.
for image in $distros; do
    : >"$logs/$(slug_for "$image").log"
done

echo "==> building a static fzpm binary (works on older glibc distros)"
CARGO_TARGET_DIR="$target" \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS='-C target-feature=+crt-static' \
    cargo build --release --target x86_64-unknown-linux-gnu

binary="$target/x86_64-unknown-linux-gnu/release/fzpm"
[ -x "$binary" ] || {
    echo "error: static binary not found at $binary" >&2
    exit 1
}
runner="$root/tests/podman/container-test.sh"

# Pull missing images first. Concurrent pulls are safe for different images;
# Podman serializes its own storage locks where needed.
echo "==> preparing images"
pull_running=0
for image in $distros; do
    slug="$(slug_for "$image")"
    if podman image exists "$image"; then
        printf '0\n' >"$pull_dir/$slug"
        continue
    fi
    echo "    pulling $image"
    (
        if podman pull "$image" >>"$logs/$slug.log" 2>&1; then
            printf '0\n' >"$pull_dir/$slug"
        else
            printf '1\n' >"$pull_dir/$slug"
        fi
    ) &
    pull_running=$((pull_running + 1))
    if [ "$pull_running" -ge "$jobs" ]; then
        wait -n || true
        pull_running=$((pull_running - 1))
    fi
done
wait || true

# Run the containers concurrently. Each distro is independent: it mounts the
# same read-only binary and writes only to its own log file.
running=0
for image in $distros; do
    slug="$(slug_for "$image")"
    log="$logs/$slug.log"
    if [ "$(cat "$pull_dir/$slug" 2>/dev/null || echo 1)" -ne 0 ]; then
        echo "==> $image (pull failed, see $log)"
        printf '1\n' >"$status_dir/$slug"
        continue
    fi
    echo "==> $image (live=$live, log=$log)"
    (
        if podman run --rm \
            --security-opt label=disable \
            -e FZPM_PODMAN_DISTRO="$image" \
            -e FZPM_PODMAN_LIVE="$live" \
            -e FZPM_NO_SUDO=1 \
            -e HOME=/root \
            -e NO_COLOR=1 \
            -v "$binary:/usr/local/bin/fzpm:ro" \
            -v "$runner:/usr/local/bin/fzpm-container-test:ro" \
            "$image" /bin/sh /usr/local/bin/fzpm-container-test >>"$log" 2>&1; then
            printf '0\n' >"$status_dir/$slug"
        else
            printf '1\n' >"$status_dir/$slug"
        fi
    ) &
    running=$((running + 1))
    if [ "$running" -ge "$jobs" ]; then
        wait -n || true
        running=$((running - 1))
    fi
done

# Collect whatever is left. Per-distro status files decide the final exit code.
wait || true
failed=0
summaries=()
for image in $distros; do
    slug="$(slug_for "$image")"
    log="$logs/$slug.log"
    if [ "$(cat "$status_dir/$slug" 2>/dev/null || echo 1)" -eq 0 ]; then
        checks="$(grep -c '^ok ' "$log" || true)"
        summaries+=("PASS $image ($checks checks)")
    else
        summaries+=("FAIL $image")
        failed=1
    fi
done

echo
echo "==> podman distro test summary"
for summary in "${summaries[@]}"; do
    echo "    $summary"
done
if [ "$failed" -ne 0 ]; then
    for image in $distros; do
        slug="$(slug_for "$image")"
        if [ "$(cat "$status_dir/$slug" 2>/dev/null || echo 1)" -ne 0 ]; then
            echo
            echo "    --- $image log tail ($logs/$slug.log) ---"
            tail -n 40 "$logs/$slug.log" | sed 's/^/    /' || true
        fi
    done
fi
exit "$failed"
