# Visual UX distro tests

`run.sh` builds the same statically linked `fzpm` binary and drives the real
interactive picker inside four ephemeral Podman containers:

| Image | Package manager | fzf |
| --- | --- | --- |
| `archlinux:latest` | pacman | distro package |
| `debian:sid-slim` | apt | distro package |
| `ubuntu:26.10` | apt | distro package |
| `fedora:latest` | dnf5 | distro package |

These are the supported native distro targets from `packaging/README.md`.
The containers use their own `fzf` and package manager; the host only supplies
the static binary and the mounted test script.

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
```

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
- `FZF_DEFAULT_OPTS` colors are inherited, the result count is present, and
  search filters by name while a no-match query shows `0/<total>`;
- `alt-p` hides and restores the preview;
- `TAB` + `ENTER` opens the BACKEND/PACKAGE/VERSION/SOURCE confirmation table;
  declining prints the decline message and exits 0;
- `ESC` cancels install, update and remove with exit 130 and the correct
  message;
- the update picker shows `ALL`, explains the action, and lists only the
  upgrade commands that will actually run on that distro;
- the remove picker lists installed packages and shows the manager's stanza
  (pacman/AUR use their installed `-Qi` form);
- at 80x24 the list, preview and key-hint label are still visible.

The update view is synthesized from the available cache only when a fresh
container genuinely has no updates; this keeps the `ALL` row and update preview
layout testable. A backend error in the update refresh fails the run instead of
being hidden behind synthesized rows. `update-source.txt` in the artifact
directory records whether the run used real or synthetic update rows.

## Relationship to the other layers

`tests/podman/run.sh` proves the package-manager commands work.
This layer proves the interactive UI is usable and visually consistent on each
supported distro. `tests/packaging.sh` separately builds and runs the Flatpak,
which bundles fzf 0.75 and is not a distro target of this matrix.
