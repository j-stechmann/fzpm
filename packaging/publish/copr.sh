#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Submit the release source RPM to Copr. The script is a no-op when
# COPR_CONFIG/COPR_CONFIG_FILE or COPR_PROJECT is not configured.
#
# Required:
#   COPR_CONFIG        Contents of ~/.config/copr
#   COPR_CONFIG_FILE   Path to a file with the same contents; preferred so the
#                      secret never appears on a command line
#   COPR_PROJECT       Copr project, for example fzpm or owner/fzpm
#
# The workflow downloads the Fedora artifacts to dist/fedora before calling
# this script.

set -eu

if [ -n "${COPR_CONFIG_FILE:-}" ]; then
    [ -r "$COPR_CONFIG_FILE" ] || {
        echo "COPR_CONFIG_FILE is not readable: $COPR_CONFIG_FILE" >&2
        exit 1
    }
    COPR_CONFIG="$(cat "$COPR_CONFIG_FILE")"
fi

if [ -z "${COPR_CONFIG:-}" ] || [ -z "${COPR_PROJECT:-}" ]; then
    echo "COPR_CONFIG/COPR_CONFIG_FILE and COPR_PROJECT are not set; skipping Copr publish."
    exit 0
fi

if ! command -v podman >/dev/null 2>&1; then
    echo "podman is required for the Copr publish" >&2
    exit 1
fi

srpm="$(find dist/fedora -name '*.src.rpm' -print -quit 2>/dev/null || true)"
[ -n "$srpm" ] || {
    echo "no source RPM found under dist/fedora" >&2
    exit 1
}

umask 077
config_dir="$(mktemp -d)"
cleanup() {
    rm -rf "$config_dir"
}
trap cleanup EXIT
printf '%s\n' "$COPR_CONFIG" >"$config_dir/copr"

podman run --rm \
    -e "COPR_PROJECT=$COPR_PROJECT" \
    -v "$PWD/dist:/dist:ro" \
    -v "$config_dir:/root/.config:ro" \
    fedora:latest /bin/sh -c '
        dnf install -y -q copr-cli >/dev/null
        copr-cli build "$COPR_PROJECT" /dist/fedora/*.src.rpm
    '
echo "Submitted the source RPM to Copr project $COPR_PROJECT."
