#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Publish the stable fzpm package to the AUR. The script is a no-op when
# AUR_SSH_PRIVATE_KEY is not configured, so releases stay green until the
# secret is added.
#
# Required:
#   AUR_SSH_PRIVATE_KEY  OpenSSH private key that may push fzpm on
#                        aur.archlinux.org
#   RELEASE_TAG          The published tag (for example v0.1.0)
# Optional:
#   GITHUB_REPOSITORY, GITHUB_SERVER_URL

set -eu

if [ -z "${AUR_SSH_PRIVATE_KEY:-}" ]; then
    echo "AUR_SSH_PRIVATE_KEY is not set; skipping AUR publish."
    exit 0
fi

tag="${RELEASE_TAG:?RELEASE_TAG is required}"
version="${tag#v}"
repo="${GITHUB_REPOSITORY:-j-stechmann/fzpm}"
server="${GITHUB_SERVER_URL:-https://github.com}"
pkgdir="packaging/arch"
tmp="$(mktemp -d)"
cleanup() {
    rm -rf "$tmp"
}
trap cleanup EXIT

[ -f "$pkgdir/PKGBUILD" ] || {
    echo "missing $pkgdir/PKGBUILD" >&2
    exit 1
}

pkgver="$(sed -n 's/^pkgver=//p' "$pkgdir/PKGBUILD" | tr -d "'\"")"
if [ "$pkgver" != "$version" ]; then
    echo "PKGBUILD pkgver $pkgver does not match release $tag" >&2
    exit 1
fi

# AUR users fetch the source archive anonymously, so a private repository
# would publish a recipe that nobody can build.
if ! curl --retry 3 -fsS -o /dev/null "$server/$repo"; then
    echo "$server/$repo is not publicly reachable; AUR users cannot fetch its source archives" >&2
    exit 1
fi

umask 077
key="$tmp/aur-key"
archive="$tmp/aur-fzpm-$version.tar.gz"
clone="$tmp/aur-fzpm"

curl --retry 3 -fsSL -o "$archive" \
    "$server/$repo/archive/refs/tags/$tag.tar.gz" || {
    echo "could not download the $tag archive" >&2
    exit 1
}
tar -tzf "$archive" >/dev/null || {
    echo "the $tag archive is not a valid tarball" >&2
    exit 1
}
tar -tzf "$archive" | grep -q "^fzpm-$version/" || {
    echo "the $tag archive does not contain fzpm-$version/" >&2
    exit 1
}
sum="$(sha256sum "$archive" | awk '{print $1}')"
[ -n "$sum" ] || {
    echo "could not checksum the $tag archive" >&2
    exit 1
}

sed -i "s/^sha256sums=.*/sha256sums=('$sum')/" "$pkgdir/PKGBUILD"
sed -i "s/^[[:space:]]*sha256sums = .*/\tsha256sums = $sum/" "$pkgdir/.SRCINFO"

printf '%s\n' "$AUR_SSH_PRIVATE_KEY" >"$key"
chmod 600 "$key"

rm -rf "$clone"
GIT_SSH_COMMAND="ssh -i $key -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=accept-new" \
    git clone ssh://aur@aur.archlinux.org/fzpm.git "$clone"

cp "$pkgdir/PKGBUILD" "$pkgdir/.SRCINFO" "$clone/"
cd "$clone"
git config user.name "fzpm release bot"
git config user.email "fzpm@users.noreply.github.com"
git add PKGBUILD .SRCINFO
if git diff --cached --quiet; then
    echo "AUR fzpm is already up to date."
    exit 0
fi
git commit -m "Update to $tag"
GIT_SSH_COMMAND="ssh -i $key -o IdentitiesOnly=yes -o BatchMode=yes" git push
echo "Published $tag to the AUR fzpm package."
