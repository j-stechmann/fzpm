#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Open or update the Flathub manifest PR for the release. This is a no-op when
# FLATHUB_TOKEN is not configured, or when the Flathub app repository does not
# exist yet.
#
# Required:
#   FLATHUB_TOKEN   GitHub token that can fork the Flathub app repository and
#                   open a pull request
#   RELEASE_TAG     The published tag (for example v0.1.0)
#   RELEASE_COMMIT  The commit the release tag points at
# Optional:
#   FLATHUB_REPO    Defaults to flathub/io.github.j_stechmann.fzpm

set -eu

if [ -z "${FLATHUB_TOKEN:-}" ]; then
    echo "FLATHUB_TOKEN is not set; skipping Flathub update."
    exit 0
fi

tag="${RELEASE_TAG:?RELEASE_TAG is required}"
commit="${RELEASE_COMMIT:?RELEASE_COMMIT is required}"
case "$commit" in
*[!0-9a-f]* | "")
    echo "RELEASE_COMMIT is not a full hexadecimal commit hash: $commit" >&2
    exit 1
    ;;
esac
[ "${#commit}" -eq 40 ] || {
    echo "RELEASE_COMMIT is not a full commit hash: $commit" >&2
    exit 1
}
repo="${FLATHUB_REPO:-flathub/io.github.j_stechmann.fzpm}"
source_repo="${GITHUB_REPOSITORY:-j-stechmann/fzpm}"
root="${GITHUB_WORKSPACE:-$(pwd)}"

# Flathub fetches the release source anonymously; fail before opening a PR
# that its builders cannot reproduce.
if ! curl --retry 3 -fsS -o /dev/null "https://github.com/$source_repo"; then
    echo "$source_repo is not publicly reachable; Flathub cannot fetch its source archives" >&2
    exit 1
fi

if git -C "$root" rev-parse -q --verify "$tag^{}" >/dev/null 2>&1; then
    tag_commit="$(git -C "$root" rev-parse "$tag^{}")"
    [ "$tag_commit" = "$commit" ] || {
        echo "RELEASE_COMMIT $commit does not match $tag ($tag_commit)" >&2
        exit 1
    }
fi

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
[ -n "$login" ] || {
    echo "could not determine the FLATHUB_TOKEN user" >&2
    exit 1
}
upstream_owner="${repo%%/*}"
if [ "$login" = "$upstream_owner" ]; then
    echo "FLATHUB_TOKEN belongs to $upstream_owner; use a token for a separate fork account so this job cannot push to $repo directly." >&2
    exit 1
fi

branch="update-$tag"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

gh repo fork "$repo" --clone=false >/dev/null 2>&1 || true
gh repo clone "$login/${repo##*/}" "$tmp/flathub" -- --depth=1
cd "$tmp/flathub"

manifest=""
for candidate in ./*.yml ./*.yaml; do
    if [ -f "$candidate" ]; then
        manifest="${candidate#./}"
        break
    fi
done
if [ -z "$manifest" ]; then
    echo "$repo does not contain a YAML manifest; skipping Flathub update."
    exit 0
fi

metainfo="io.github.j_stechmann.fzpm.metainfo.xml"
generated="$tmp/io.github.j_stechmann.fzpm.yml"
cp "$root/packaging/flatpak/io.github.j_stechmann.fzpm.yml" "$generated"
python3 - "$generated" "$tag" "$commit" <<'PY'
import re
import sys

path, tag, commit = sys.argv[1:]
text = open(path, encoding="utf-8").read()
pattern = re.compile(
    r"(?ms)(^      - type: git\n"
    r"        url: https://github\.com/j-stechmann/fzpm\.git\n)"
    r"(.*?)"
    r"(?=^      - )"
)

def update(match):
    head, body = match.group(1), match.group(2)
    lines = body.splitlines()
    tag_index = None
    has_commit = False
    for index, line in enumerate(lines):
        if line.startswith("        tag: "):
            lines[index] = f"        tag: {tag}"
            tag_index = index
        elif line.startswith("        commit: "):
            lines[index] = f"        commit: {commit}"
            has_commit = True
    if tag_index is None:
        raise SystemExit("the fzpm source has no tag")
    if not has_commit:
        # The repository manifest tracks the tag; Flathub pins the commit.
        lines.insert(tag_index + 1, f"        commit: {commit}")
    return head + "\n".join(lines) + "\n"

text, replaced = pattern.subn(update, text)
if replaced != 1:
    raise SystemExit("the fzpm git source block was not found in the manifest")
open(path, "w", encoding="utf-8").write(text)
PY
cp "$generated" "$manifest"
cp "$root/packaging/flatpak/cargo-sources.json" .
cp "$root/packaging/flatpak/fzf-sources.json" .
cp "$root/packaging/flatpak/modules.txt" .
cp "$root/packaging/flatpak/$metainfo" .
git checkout -B "$branch"
git add "$manifest" cargo-sources.json fzf-sources.json modules.txt "$metainfo"
if git diff --cached --quiet; then
    echo "Flathub manifest is already up to date."
    exit 0
fi
git -c user.name="fzpm release bot" \
    -c user.email="fzpm@users.noreply.github.com" \
    commit -m "Update to $tag"
# The branch is named for the release tag, so force-updating it is safe when
# a previous run of the same release has to be retried.
git push --force origin "$branch"

head="$login:$branch"
existing="$(gh pr list --repo "$repo" --head "$head" --json number --jq '.[].number')" || {
    echo "could not list Flathub pull requests for $branch" >&2
    exit 1
}
if [ -n "$existing" ]; then
    echo "A Flathub PR for $branch already exists."
    exit 0
fi
gh pr create --repo "$repo" --head "$head" \
    --title "Update to $tag" \
    --body "Automated update from the fzpm $tag release."
echo "Opened the Flathub update PR for $tag."
