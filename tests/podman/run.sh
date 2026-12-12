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

# shellcheck source=../lib/matrix.sh
. "$root/tests/lib/matrix.sh"

require_podman

distros="${FZPM_PODMAN_DISTROS:-archlinux:latest debian:stable-slim ubuntu:24.04 fedora:latest}"
live="${FZPM_PODMAN_LIVE:-1}"
target="${FZPM_PODMAN_TARGET_DIR:-$root/target/podman-build}"
logs="$root/target/podman-logs"
jobs="${FZPM_PODMAN_JOBS:-$(nproc 2>/dev/null || echo 1)}"
require_positive_integer "FZPM_PODMAN_JOBS" "$jobs"
mkdir -p "$logs"

init_run_dirs "$logs"

# Start every distro from an empty log; pulls and runs append to it.
clear_logs "$distros" "$logs"

build_static_binary "$target" 0
binary="$FZPM_STATIC_BINARY"
runner="$root/tests/podman/container-test.sh"

pull_images "$distros" "$logs" "$pull_dir" "$jobs"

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

print_summary "podman distro test summary" "${summaries[@]}"
if [ "$failed" -ne 0 ]; then
    print_failure_tails "$distros" "$logs" "$status_dir" 40
fi
exit "$failed"
