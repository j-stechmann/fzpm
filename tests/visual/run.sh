#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Visual UX checks for every supported distro.
#
# The functional Podman matrix in tests/podman/ proves that package-manager
# commands work. This layer proves that the *interactive UI* looks and behaves
# correctly on each distro's real fzf: the picker opens full-screen, the list is
# package names only, the preview sits below the list with the manager's own
# stanza, the key-hint label is visible, FZF_DEFAULT_OPTS colors are inherited,
# selection/search/confirmation/cancellation work, and the layout survives a
# small 80x24 terminal.
#
# Usage:
#   tests/visual/run.sh
#   FZPM_VISUAL_DISTROS="archlinux:latest fedora:latest" tests/visual/run.sh
#   FZPM_VISUAL_JOBS=2 tests/visual/run.sh
#
# Default distros are the supported ones from packaging/README.md:
# Arch Linux, Debian sid, Ubuntu 26.10+ and Fedora. Each container uses the
# distro's own fzf and package manager. Nothing is installed on the host;
# package installs happen only inside the disposable containers.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

# shellcheck source=../lib/matrix.sh
. "$root/tests/lib/matrix.sh"

require_podman

distros="${FZPM_VISUAL_DISTROS:-archlinux:latest debian:sid-slim ubuntu:26.10 fedora:latest}"
if [ -z "${distros//[[:space:]]/}" ]; then
    echo "error: FZPM_VISUAL_DISTROS must name at least one image" >&2
    exit 2
fi
target="${FZPM_VISUAL_TARGET_DIR:-$root/target/visual-build}"
logs="$root/target/visual-logs"
artifacts_root="$root/target/visual-artifacts"
jobs="${FZPM_VISUAL_JOBS:-$(nproc 2>/dev/null || echo 1)}"
require_positive_integer "FZPM_VISUAL_JOBS" "$jobs"
# A completed distro run prints at least this many assertions. The guard keeps
# an early exit from looking green just because it emitted one check first.
min_checks="${FZPM_VISUAL_MIN_CHECKS:-40}"
require_positive_integer "FZPM_VISUAL_MIN_CHECKS" "$min_checks"
mkdir -p "$logs" "$artifacts_root"

init_run_dirs "$logs"

# Start every distro from empty logs and artifacts so a failed or skipped run
# cannot leave stale captures behind for inspection.
clear_logs "$distros" "$logs"
for image in $distros; do
    rm -rf "${artifacts_root:?}/$(slug_for "$image")"
done

build_static_binary "$target" 1
binary="$FZPM_STATIC_BINARY"
runner="$root/tests/visual/container-test.sh"

pull_images "$distros" "$logs" "$pull_dir" "$jobs"

running=0
for image in $distros; do
    slug="$(slug_for "$image")"
    log="$logs/$slug.log"
    artifacts="$artifacts_root/$slug"
    mkdir -p "$artifacts"
    if [ "$(cat "$pull_dir/$slug" 2>/dev/null || echo 1)" -ne 0 ]; then
        echo "==> $image (pull failed, see $log)"
        printf '1\n' >"$status_dir/$slug"
        continue
    fi
    echo "==> $image (log=$log, artifacts=$artifacts)"
    (
        # NO_COLOR is deliberately absent: this layer verifies fzf colors.
        if podman run --rm \
            --security-opt label=disable \
            -e FZPM_VISUAL_DISTRO="$image" \
            -e FZPM_NO_SUDO=1 \
            -e HOME=/root \
            -e TERM=xterm-256color \
            -v "$binary:/usr/local/bin/fzpm:ro" \
            -v "$runner:/usr/local/bin/fzpm-visual-test:ro" \
            -v "$artifacts:/artifacts" \
            "$image" /bin/sh /usr/local/bin/fzpm-visual-test >>"$log" 2>&1; then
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

wait || true
failed=0
summaries=()
for image in $distros; do
    slug="$(slug_for "$image")"
    log="$logs/$slug.log"
    if [ "$(cat "$status_dir/$slug" 2>/dev/null || echo 1)" -eq 0 ]; then
        checks="$(grep -c '^ok ' "$log" || true)"
        if [ "${checks:-0}" -eq 0 ]; then
            # Exiting zero without a single assertion would otherwise look
            # like a green run with no evidence behind it.
            summaries+=("FAIL $image (no checks ran)")
            failed=1
        elif ! grep -q '^PASS ' "$log"; then
            # The container script prints PASS only after every check.
            summaries+=("FAIL $image (no completion marker)")
            failed=1
        elif [ "$checks" -lt "$min_checks" ]; then
            summaries+=("FAIL $image (only $checks checks, expected at least $min_checks)")
            failed=1
        else
            summaries+=("PASS $image ($checks checks)")
        fi
    else
        summaries+=("FAIL $image")
        failed=1
    fi
done

print_summary "visual UX summary" "${summaries[@]}"
if [ "$failed" -ne 0 ]; then
    print_failure_tails "$distros" "$logs" "$status_dir" 60
fi
echo
echo "    screen captures:"
for image in $distros; do
    echo "      $artifacts_root/$(slug_for "$image")/"
done
exit "$failed"
