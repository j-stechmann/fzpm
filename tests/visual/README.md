# Visual UX distro tests

`run.sh` builds the same statically linked `fzpm` binary and drives the real
interactive picker inside four ephemeral Podman containers. Shared scaffolding
(slugging, image pulls, static build, summaries, failure tails) lives in
`tests/lib/matrix.sh`; this runner keeps its own container invocation,
assertions and capture handling.

| Image | Package manager | fzf |
| --- | --- | --- |
| `archlinux:latest` | pacman | distro package |
| `debian:sid-slim` | apt | distro package |
| `ubuntu:26.10` | apt | distro package |
| `fedora:latest` | dnf5 | distro package |

These are the supported native distro targets from `packaging/README.md`.
The containers use their own `fzf` and package manager; the host only supplies
the static binary and the mounted test script. The Arch container also installs
`pacman-contrib` and `fakeroot` so `checkupdates` can produce real update
metadata instead of falling back to local data. The container script pins
`FZPM_BACKENDS` to each image's package manager so the per-distro absence
checks stay deterministic; backend auto-detection is covered by the Rust e2e
tests. Most image tags are intentionally floating (`latest`/`sid`), while
`ubuntu:26.10` names a specific release; use `FZPM_VISUAL_DISTROS` with pinned
tags or digests when reproducing an old run.

## Requirements

- A Rust toolchain with the `x86_64-unknown-linux-gnu` target (install it with
  `rustup target add x86_64-unknown-linux-gnu` if needed).
- Podman.
- Network access for pulling images and refreshing package metadata.

Nothing else is installed on the host.

## Usage

```sh
tests/visual/run.sh

# a subset
FZPM_VISUAL_DISTROS="archlinux:latest fedora:latest" tests/visual/run.sh

# cap concurrency
FZPM_VISUAL_JOBS=2 tests/visual/run.sh

# keep the build tree somewhere else
FZPM_VISUAL_TARGET_DIR=/tmp/fzpm-visual-build tests/visual/run.sh
```

A distro run passes only when the container script printed its final `PASS`
marker and ran at least `FZPM_VISUAL_MIN_CHECKS` assertions (default 40), so an
early exit cannot look green just because it emitted one check first.

## Continuous integration

`.github/workflows/ci.yml` runs this matrix on pull requests and branch pushes
targeting `develop`, `master`, `release/**` or `hotfix/**`. The job installs
Rust through `.github/actions/rust-setup` (including the
`x86_64-unknown-linux-gnu` target), installs Podman, runs the runner through
`sudo` so Podman uses rootful storage, and uploads `target/visual-logs/` and
`target/visual-artifacts/` as workflow artifacts.

Per-distro logs go to `target/visual-logs/<slug>.log`; screen captures go to
`target/visual-artifacts/<slug>/` as both plain text (`*.txt`) and ANSI
(`*.ansi`) files. The slug replaces `/` and `:` with `_`, so the default
matrix writes `archlinux_latest/`, `debian_sid-slim/`, `ubuntu_26.10/` and
`fedora_latest/`. Each selected distro's log and capture directory is cleared
at the start of every run, so a failed or skipped distro cannot leave stale
evidence behind. Nothing is installed on the host.

## What is checked

Each container builds real available and installed caches plus an update cache
(real, or synthesized from the available cache when the fresh image has no
updates), then drives `fzpm` through tmux and captures the rendered pane:

- the picker is full-screen (`--with-nth=1`, no `--height`, no `--color`) and
  the list shows package names only, not the hidden keys;
- the preview sits below the list, shows the manager's own stanza
  (`pacman -Sii`, `apt show`, `dnf info`) and keeps the key-hint label on the
  bottom border;
- the inherited `FZF_DEFAULT_OPTS` foreground color is applied, the result
  count is present, and search filters by name while a no-match query shows
  `0/<total>` without a stale row;
- `alt-p` hides and restores the preview;
- `TAB` + `ENTER` opens the compact one-row-per-package confirmation summary
  with both selected package names; declining prints the decline message and
  exits 0;
- `ESC` cancels install, update and remove with exit 130 and the correct
  message;
- the update picker shows `ALL`, lists its cached packages, explains the
  action, and its complete command set matches `update --all --dry-run`
  (including an extra command, which would fail the comparison);
- the remove picker lists installed packages and shows the manager's stanza
  (on pacman the test requires the installed stanza's `Install Date` field and
  rejects the sync-only `Repository` field);
- at 80x24 a package row, the preview and the key-hint label are still visible.

The picker runs with `--no-refresh` so captures are deterministic; the live
refresh and reload paths are covered by the Rust picker tests. The update view
is synthesized from the available cache only when a fresh container genuinely
has no updates; this keeps the `ALL` row and update preview layout testable. A
backend error, rootless metadata fallback, or `metadata_stale` marker in any of
the three caches fails the run instead of being hidden behind synthesized rows. The copied snapshot keeps the available-mode names,
statuses, counts and backend statistics, so this layer checks layout, not
version arrows. `update-source.txt` in the artifact directory records whether
the run used real or synthetic update rows.

## Relationship to the other layers

`tests/podman/run.sh` proves the package-manager commands work.
This layer proves the interactive UI is usable and visually consistent on each
supported distro. `tests/packaging.sh` separately builds and installs the
native packages and the crate for the supported package managers.
