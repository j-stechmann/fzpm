#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Keep the package recipes and the Flatpak release metadata on the version in
# Cargo.toml. The packaging test runs this without an argument, and the release
# workflow passes the published tag so that a release cannot attach packages
# built from a different version.
#
# Usage: packaging/check-versions.sh [TAG]
#        packaging/check-versions.sh v0.1.0

set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
expected_tag="${1:-}"

fail() {
    printf 'packaging version check: %s\n' "$*" >&2
    exit 1
}

read_cargo_version() {
    sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml | head -n 1
}

read_lock_version() {
    awk '
        /^\[\[package\]\]$/ { in_fzpm = 0 }
        /^name = "fzpm"$/ { in_fzpm = 1 }
        in_fzpm && /^version = / {
            sub(/^version = "/, "")
            sub(/"$/, "")
            print
            exit
        }
    ' Cargo.lock
}

version="$(read_cargo_version)"
[ -n "$version" ] || fail "could not read the version from Cargo.toml"

lock_version="$(read_lock_version)"
[ "$lock_version" = "$version" ] ||
    fail "Cargo.lock has fzpm $lock_version, Cargo.toml has $version"

arch_pkgver="$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD | tr -d "'\"" | head -n 1)"
[ "$arch_pkgver" = "$version" ] ||
    fail "packaging/arch/PKGBUILD has pkgver $arch_pkgver, expected $version"

arch_srcinfo="$(sed -n 's/^[[:space:]]*pkgver = //p' packaging/arch/.SRCINFO | head -n 1)"
[ "$arch_srcinfo" = "$version" ] ||
    fail "packaging/arch/.SRCINFO has pkgver $arch_srcinfo, expected $version"

arch_source="$(sed -n 's/^[[:space:]]*source = //p' packaging/arch/.SRCINFO | head -n 1)"
case "$arch_source" in
*"v$version.tar.gz"*) ;;
*) fail "packaging/arch/.SRCINFO does not source v$version.tar.gz" ;;
esac

aur_pkgver="$(sed -n 's/^pkgver=//p' packaging/aur/fzpm-git/PKGBUILD | tr -d "'\"" | head -n 1)"
[ "$aur_pkgver" = "$version" ] ||
    fail "packaging/aur/fzpm-git/PKGBUILD has pkgver $aur_pkgver, expected $version"

aur_srcinfo="$(sed -n 's/^[[:space:]]*pkgver = //p' packaging/aur/fzpm-git/.SRCINFO | head -n 1)"
[ "$aur_srcinfo" = "$version" ] ||
    fail "packaging/aur/fzpm-git/.SRCINFO has pkgver $aur_srcinfo, expected $version"

fedora_version="$(sed -n 's/^Version:[[:space:]]*//p' packaging/fedora/fzpm.spec | head -n 1)"
[ "$fedora_version" = "$version" ] ||
    fail "packaging/fedora/fzpm.spec has Version $fedora_version, expected $version"

fedora_changelog="$(awk '
    /^%changelog/ { in_changelog = 1; next }
    in_changelog && NF { print; exit }
' packaging/fedora/fzpm.spec)"
case "$fedora_changelog" in
*" - $version-"*) ;;
*) fail "packaging/fedora/fzpm.spec's latest %changelog entry is '$fedora_changelog', expected version $version" ;;
esac

debian_version="$(sed -n '1s/^fzpm (\([^)]*\)).*/\1/p' debian/changelog |
    sed 's/-[^-]*$//')"
[ "$debian_version" = "$version" ] ||
    fail "debian/changelog has version $debian_version, expected $version"

flatpak_tag="$(awk '
    /url: https:\/\/github\.com\/j-stechmann\/fzpm\.git/ { in_fzpm = 1; next }
    in_fzpm && /^[[:space:]]*tag:/ {
        sub(/^[[:space:]]*tag:[[:space:]]*/, "")
        print
        exit
    }
' packaging/flatpak/io.github.j_stechmann.fzpm.yml)"
[ "$flatpak_tag" = "v$version" ] ||
    fail "the Flatpak manifest targets $flatpak_tag, expected v$version"

metainfo_version="$(sed -n 's/.*<release version="\([^"]*\)".*/\1/p' \
    packaging/flatpak/io.github.j_stechmann.fzpm.metainfo.xml | head -n 1)"
[ "$metainfo_version" = "$version" ] ||
    fail "the Flatpak metainfo release is $metainfo_version, expected $version"

# The Flatpak builds fzf from a pinned tag and stamps the same version into the
# binary. Keep those two copies from drifting when fzf is bumped.
fzf_tag="$(awk '
    /url: https:\/\/github\.com\/junegunn\/fzf\.git/ { in_fzf = 1; next }
    in_fzf && /^[[:space:]]*tag:/ {
        sub(/^[[:space:]]*tag:[[:space:]]*/, "")
        print
        exit
    }
' packaging/flatpak/io.github.j_stechmann.fzpm.yml)"
[ -n "$fzf_tag" ] || fail "could not read the bundled fzf tag from the Flatpak manifest"

fzf_build_version="$(sed -n \
    's/.*-X main\.version=\([^"[:space:]]*\).*/\1/p' \
    packaging/flatpak/io.github.j_stechmann.fzpm.yml | head -n 1)"
[ "$fzf_build_version" = "${fzf_tag#v}" ] ||
    fail "the Flatpak builds fzf $fzf_build_version, but its source tag is $fzf_tag"

if [ -n "$expected_tag" ]; then
    [ "$expected_tag" = "v$version" ] ||
        fail "release tag $expected_tag does not match Cargo.toml v$version"
fi

printf 'packaging versions match fzpm %s\n' "$version"
