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
mkdir -p "$logs"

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

failed=0
summaries=()
for image in $distros; do
    slug="$(printf '%s' "$image" | tr '/:' '__')"
    log="$logs/$slug.log"
    echo
    echo "==> $image (live=$live, log=$log)"
    if ! podman image exists "$image"; then
        echo "    pulling $image"
        podman pull "$image" >/dev/null
    fi
    if podman run --rm \
        --security-opt label=disable \
        -e FZPM_PODMAN_DISTRO="$image" \
        -e FZPM_PODMAN_LIVE="$live" \
        -e FZPM_NO_SUDO=1 \
        -e HOME=/root \
        -e NO_COLOR=1 \
        -v "$binary:/usr/local/bin/fzpm:ro" \
        -v "$runner:/usr/local/bin/fzpm-container-test:ro" \
        "$image" /bin/sh /usr/local/bin/fzpm-container-test >"$log" 2>&1; then
        summaries+=("PASS $image ($(grep -c '^ok ' "$log") checks)")
        echo "    PASS ($(grep -c '^ok ' "$log") checks)"
    else
        summaries+=("FAIL $image")
        echo "    FAIL"
        echo "    --- last 40 log lines ---"
        tail -n 40 "$log" | sed 's/^/    /'
        failed=1
    fi
done

echo
echo "==> podman distro test summary"
for summary in "${summaries[@]}"; do
    echo "    $summary"
done
exit "$failed"
