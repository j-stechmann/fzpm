#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Refresh the Arch/AUR source checksum and .SRCINFO after a release tag is
# public. Run this from a machine with makepkg and network access.
#
# Usage: packaging/update-checksums.sh

set -eu

arch="$(cd "$(dirname "$0")/arch" && pwd)"
git_dir="$(cd "$(dirname "$0")/aur/fzpm-git" && pwd)"

cd "$arch"
updpkgsums
makepkg --printsrcinfo >.SRCINFO

(
    cd "$git_dir"
    makepkg --printsrcinfo >.SRCINFO
)

printf 'updated %s and the AUR .SRCINFO files\n' "$arch/PKGBUILD"
