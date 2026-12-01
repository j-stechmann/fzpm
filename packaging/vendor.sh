#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Create a vendored copy of the source tree for offline packaging (Debian,
# Fedora and archive builds). Flatpak uses cargo-sources.json instead.
#
# The archive contains a top-level fzpm-<version> directory, matching the
# layout both dpkg-source and rpmbuild expect.
#
# Usage: packaging/vendor.sh [OUTPUT_TARBALL]
# Default: target/vendor/fzpm-<version>.tar.gz

set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n 1)"
if [ -z "$version" ]; then
    echo "could not read the version from Cargo.toml" >&2
    exit 1
fi
out="${1:-$root/target/vendor/fzpm-$version.tar.gz}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

dest="$work/fzpm-$version"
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
tar -C "$work" -czf "$out" "fzpm-$version"
printf 'wrote %s\n' "$out"
