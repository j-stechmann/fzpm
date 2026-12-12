#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Publish the release source to crates.io. The script is a no-op when
# CARGO_REGISTRY_TOKEN is not configured, so releases stay green until the
# secret is added.
#
# Required:
#   CARGO_REGISTRY_TOKEN  crates.io API token that may publish fzpm
#   RELEASE_TAG          The published tag (for example v0.1.0)
#
# Run it from the release tag. A version that is already on crates.io is
# left alone, so a repeated release run stays green.

set -eu

if [ -z "${CARGO_REGISTRY_TOKEN:-}" ]; then
    echo "CARGO_REGISTRY_TOKEN is not set; skipping crates.io publish."
    exit 0
fi

tag="${RELEASE_TAG:?RELEASE_TAG is required}"
version="${tag#v}"

cargo_version="$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml | head -n 1)"
if [ "$cargo_version" != "$version" ]; then
    echo "Cargo.toml has version $cargo_version, which does not match release $tag" >&2
    exit 1
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo is required for the crates.io publish" >&2
    exit 1
fi

# A published crate version cannot be replaced or removed, only yanked, so a
# rerun must not try to upload a version that is already there.
if curl --retry 3 -fsS -o /dev/null \
    -A "fzpm-packaging (https://github.com/j-stechmann/fzpm)" \
    "https://crates.io/api/v1/crates/fzpm/$version"; then
    echo "fzpm $version is already on crates.io."
    exit 0
fi

cargo publish --locked
echo "Published fzpm $version to crates.io."
