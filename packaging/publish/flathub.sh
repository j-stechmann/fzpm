#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Open or update the Flathub manifest PR for the release. This is a no-op when
# FLATHUB_TOKEN is not configured, or when the Flathub app repository does not
# exist yet.
#
# Required:
#   FLATHUB_TOKEN  GitHub token that can fork the Flathub app repository and
#                  open a pull request
#   RELEASE_TAG    The published tag (for example v0.1.0)
# Optional:
#   FLATHUB_REPO   Defaults to flathub/io.github.jstechmann.fzpm

set -eu

if [ -z "${FLATHUB_TOKEN:-}" ]; then
    echo "FLATHUB_TOKEN is not set; skipping Flathub update."
    exit 0
fi

tag="${RELEASE_TAG:?RELEASE_TAG is required}"
repo="${FLATHUB_REPO:-flathub/io.github.jstechmann.fzpm}"
root="${GITHUB_WORKSPACE:-$(pwd)}"

if ! command -v gh >/dev/null 2>&1; then
    echo "gh is required for the Flathub update" >&2
    exit 1
fi

export GH_TOKEN="$FLATHUB_TOKEN"
gh auth setup-git

if ! gh api user >/dev/null 2>&1; then
    echo "FLATHUB_TOKEN is not valid" >&2
    exit 1
fi

if ! gh repo view "$repo" >/dev/null 2>&1; then
    echo "$repo does not exist; skipping Flathub update."
    exit 0
fi

login="$(gh api user --jq .login)"
branch="update-$tag"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

gh repo fork "$repo" --clone=false >/dev/null 2>&1 || true
gh repo clone "$login/${repo##*/}" "$tmp/flathub" -- --depth=1
cd "$tmp/flathub"

manifest="$(ls *.yml *.yaml 2>/dev/null | head -n 1 || true)"
if [ -z "$manifest" ]; then
    echo "$repo does not contain a YAML manifest; skipping Flathub update."
    exit 0
fi

cp "$root/packaging/flatpak/io.github.jstechmann.fzpm.yml" "$manifest"
cp "$root/packaging/flatpak/cargo-sources.json" .
git checkout -B "$branch"
git add "$manifest" cargo-sources.json
if git diff --cached --quiet; then
    echo "Flathub manifest is already up to date."
    exit 0
fi
git -c user.name="fzpm release bot" \
    -c user.email="fzpm@users.noreply.github.com" \
    commit -m "Update to $tag"
git push origin "$branch"

head="$login:$branch"
if gh pr list --repo "$repo" --head "$head" --json number --jq '.[0].number' | grep -q .; then
    echo "A Flathub PR for $branch already exists."
    exit 0
fi
gh pr create --repo "$repo" --head "$head" \
    --title "Update to $tag" \
    --body "Automated update from the fzpm $tag release."
echo "Opened the Flathub update PR for $tag."
