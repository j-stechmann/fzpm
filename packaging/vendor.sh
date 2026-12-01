#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Create a vendored copy of the source tree for offline packaging (Debian,
# Fedora and archive builds). Flatpak uses cargo-sources.json instead.
#
# Usage: packaging/vendor.sh [OUTPUT_TARBALL]
# Default: target/vendor/fzpm.tar.gz

set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
out="${1:-$root/target/vendor/fzpm.tar.gz}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

dest="$work/fzpm"
mkdir -p "$dest"
tar -C "$root" \
    --exclude=.git \
    --exclude=.cargo \
    --exclude=target \
    --exclude=fuzz/target \
    --exclude=fuzz/artifacts \
    -cf - . | tar -C "$dest" -xf -

mkdir -p "$dest/.cargo"
(
    cd "$dest"
    cargo vendor --locked vendor >.cargo/config.toml
)

mkdir -p "$(dirname "$out")"
tar -C "$work" -czf "$out" fzpm
printf 'wrote %s\n' "$out"
