#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Build and upload a Debian source package to a Launchpad PPA. The script is a
# no-op when the PPA secrets are not configured.
#
# Required:
#   PPA_GPG_PRIVATE_KEY       ASCII-armored private key registered with
#                             Launchpad. Use a passphrase-less key: the build
#                             cannot prompt.
#   PPA_GPG_PRIVATE_KEY_FILE  Path to a file with that key; preferred so the
#                             secret never appears on a command line
#   PPA_GPG_KEY_ID            Key ID or fingerprint of that key
#   PPA_TARGET                dput target, for example ppa:user/fzpm
#   PPA_SERIES                Ubuntu series for the changelog, for example
#                             stonking (26.10; 26.04 ships fzf 0.67)
#
# The PPA and the signing key must already exist in Launchpad.

set -eu

if [ -n "${PPA_GPG_PRIVATE_KEY_FILE:-}" ]; then
    [ -r "$PPA_GPG_PRIVATE_KEY_FILE" ] || {
        echo "PPA_GPG_PRIVATE_KEY_FILE is not readable: $PPA_GPG_PRIVATE_KEY_FILE" >&2
        exit 1
    }
    PPA_GPG_PRIVATE_KEY="$(cat "$PPA_GPG_PRIVATE_KEY_FILE")"
fi

if [ -z "${PPA_GPG_PRIVATE_KEY:-}" ] || [ -z "${PPA_GPG_KEY_ID:-}" ] \
    || [ -z "${PPA_TARGET:-}" ] || [ -z "${PPA_SERIES:-}" ]; then
    echo "PPA_GPG_PRIVATE_KEY/PPA_GPG_PRIVATE_KEY_FILE, PPA_GPG_KEY_ID, PPA_TARGET or PPA_SERIES is not set; skipping PPA publish."
    exit 0
fi

if ! command -v podman >/dev/null 2>&1; then
    echo "podman is required for the PPA publish" >&2
    exit 1
fi

version="$(sed -n '1s/^fzpm (\([^)]*\)).*/\1/p' debian/changelog |
    sed 's/-[^-]*$//')"
[ -n "$version" ] || {
    echo "could not read the upstream version from debian/changelog" >&2
    exit 1
}

umask 077
keyfile="$(mktemp "${RUNNER_TEMP:-/tmp}/ppa-gpg.key.XXXXXX")"
cleanup() {
    rm -f "$keyfile"
}
trap cleanup EXIT
printf '%s\n' "$PPA_GPG_PRIVATE_KEY" >"$keyfile"

podman run --rm \
    -e "PPA_GPG_KEY_ID=$PPA_GPG_KEY_ID" \
    -e "PPA_TARGET=$PPA_TARGET" \
    -e "PPA_SERIES=$PPA_SERIES" \
    -e "FZPM_VERSION=$version" \
    -v "$PWD:/src:ro" \
    -v "$keyfile:/run/secrets/ppa-gpg.key:ro" \
    debian:sid-slim /bin/sh -c '
        set -eu
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq
        apt-get install -y --no-install-recommends \
            build-essential ca-certificates cargo debhelper dpkg-dev \
            dput-ng fakeroot gnupg rustc >/dev/null

        export GNUPGHOME=/root/.gnupg
        mkdir -p "$GNUPGHOME"
        chmod 700 "$GNUPGHOME"
        gpg --batch --import /run/secrets/ppa-gpg.key

        src="/work/fzpm-$FZPM_VERSION"
        rm -rf /work && mkdir -p "$src"
        tar -C /src --exclude=target --exclude=.git \
            --exclude=fuzz/target --exclude=fuzz/artifacts \
            -cf - . | tar -C "$src" -xf -
        rm -rf "$src/target" "$src/fuzz/target" "$src/fuzz/artifacts"

        # Launchpad builds without network access, so vendor the locked crates
        # into the source package. cargo reads .cargo/config.toml automatically.
        cd "$src"
        mkdir -p .cargo
        cargo vendor --locked vendor >.cargo/config.toml

        # Launchpad PPAs are Ubuntu-only; target the configured series.
        sed -i "1s/) [^;]*;/) $PPA_SERIES;/" "$src/debian/changelog"

        # The 3.0 (quilt) orig tarball must not contain debian/.
        tar -C /work --exclude="fzpm-$FZPM_VERSION/debian" \
            -czf "/work/fzpm_$FZPM_VERSION.orig.tar.gz" "fzpm-$FZPM_VERSION"

        dpkg-buildpackage -S -sa -k"$PPA_GPG_KEY_ID"
        cd /work
        dput "$PPA_TARGET" fzpm_*_source.changes
    '
echo "Submitted $version to $PPA_TARGET."
