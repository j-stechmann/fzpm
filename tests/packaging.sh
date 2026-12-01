#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Build fzpm's packaging in each supported ecosystem and install the native
# packages.
#
# The repository is mounted read-only into a native container; the container
# copies it, builds the package, installs native packages and checks the
# installed binary and assets. The Flatpak is built and run in its sandbox.
# Nothing is installed on the host.
#
# Usage:
#   tests/packaging.sh
#   FZPM_PACKAGING_TARGETS="arch debian" tests/packaging.sh
#   FZPM_PACKAGING_FLATPAK=0 tests/packaging.sh   # skip the large Flatpak build
#   FZPM_PACKAGING_JOBS=2 tests/packaging.sh
#
# Targets: arch (stable), aur (fzpm-git), debian, fedora and flatpak.
#
# Requires: podman and network access for distro metadata, crates.io and, for
# the Flatpak target, the Freedesktop SDK/runtime.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

if ! command -v podman >/dev/null 2>&1; then
    echo "error: podman is required" >&2
    exit 2
fi

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
if [ -z "$version" ]; then
    echo "error: could not read the version from Cargo.toml" >&2
    exit 2
fi

packaging/check-versions.sh

default_targets="arch aur debian fedora flatpak"
if [ "${FZPM_PACKAGING_FLATPAK:-1}" = "0" ]; then
    default_targets="arch aur debian fedora"
fi
targets="${FZPM_PACKAGING_TARGETS:-$default_targets}"
jobs="${FZPM_PACKAGING_JOBS:-$(nproc 2>/dev/null || echo 1)}"
if ! [[ "$jobs" =~ ^[1-9][0-9]*$ ]]; then
    echo "error: FZPM_PACKAGING_JOBS must be a positive integer (got '$jobs')" >&2
    exit 2
fi

logs="$root/target/packaging-logs"
cache="$root/target/packaging-cache"
artifacts="${FZPM_PACKAGING_ARTIFACTS:-}"
mkdir -p "$logs" "$cache"
if [ -n "$artifacts" ]; then
    mkdir -p "$artifacts"
    artifacts="$(cd "$artifacts" && pwd)"
fi

slug_for() {
    printf '%s' "$1" | tr '/:' '__'
}

image_for() {
    case "$1" in
    arch | aur) printf '%s\n' "archlinux:latest" ;;
    debian) printf '%s\n' "debian:sid-slim" ;;
    fedora) printf '%s\n' "fedora:latest" ;;
    flatpak) printf '%s\n' "archlinux:latest" ;;
    *)
        echo "error: unknown packaging target: $1" >&2
        exit 2
        ;;
    esac
}

runner="$root/tests/packaging/container-test.sh"
status_dir="$logs/.status.$$"
pull_dir="$logs/.pull-status.$$"
mkdir -p "$status_dir" "$pull_dir"
cleanup() {
    rm -rf "$status_dir" "$pull_dir"
}
trap cleanup EXIT

for target in $targets; do
    image="$(image_for "$target")"
    slug="$(slug_for "$target")"
    mkdir -p "$cache/$target"
    : >"$logs/$target.log"
    printf '0\n' >"$pull_dir/$slug"
    if ! podman image exists "$image"; then
        echo "==> pulling $image"
        if ! podman pull "$image" >>"$logs/$target.log" 2>&1; then
            printf '1\n' >"$pull_dir/$slug"
        fi
    fi
done

echo "==> building and installing packages (version $version, jobs=$jobs)"
running=0
for target in $targets; do
    slug="$(slug_for "$target")"
    image="$(image_for "$target")"
    log="$logs/$target.log"
    if [ "$(cat "$pull_dir/$slug" 2>/dev/null || echo 1)" -ne 0 ]; then
        printf '1\n' >"$status_dir/$target"
        continue
    fi
    args=(
        run --rm
        --security-opt label=disable
        -e "FZPM_PACKAGING_TARGET=$target"
        -e "FZPM_PACKAGING_VERSION=$version"
        -e HOME=/root
        -v "$root:/src:ro"
        -v "$runner:/usr/local/bin/fzpm-packaging-test:ro"
        -v "$cache/$target:/work/cache"
    )
    if [ -n "$artifacts" ]; then
        mkdir -p "$artifacts/$target"
        args+=(-v "$artifacts/$target:/artifacts")
    fi
    if [ "$target" = "flatpak" ]; then
        # flatpak-builder runs a nested bubblewrap sandbox; it needs the
        # privileges that a disposable container can safely provide.
        args+=(--privileged)
        mkdir -p "$cache/flatpak-system"
        args+=(-v "$cache/flatpak-system:/var/lib/flatpak")
    fi
    (
        if podman "${args[@]}" "$image" /bin/sh /usr/local/bin/fzpm-packaging-test \
            >>"$log" 2>&1; then
            printf '0\n' >"$status_dir/$target"
        else
            printf '1\n' >"$status_dir/$target"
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
for target in $targets; do
    if [ "$(cat "$status_dir/$target" 2>/dev/null || echo 1)" -eq 0 ]; then
        summaries+=("PASS $target")
    else
        summaries+=("FAIL $target")
        failed=1
    fi
done

echo
echo "==> packaging summary"
for summary in "${summaries[@]}"; do
    echo "    $summary"
done
if [ "$failed" -ne 0 ]; then
    for target in $targets; do
        if [ "$(cat "$status_dir/$target" 2>/dev/null || echo 1)" -ne 0 ]; then
            echo
            echo "    --- $target log tail ($logs/$target.log) ---"
            tail -n 60 "$logs/$target.log" | sed 's/^/    /' || true
        fi
    done
fi
exit "$failed"
