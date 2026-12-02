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
the static binary.

## Usage

```sh
tests/visual/run.sh

# a subset
FZPM_VISUAL_DISTROS="archlinux:latest fedora:latest" tests/visual/run.sh

# cap concurrency
FZPM_VISUAL_JOBS=2 tests/visual/run.sh
```

Per-distro logs go to `target/visual-logs/`; screen captures go to
`target/visual-artifacts/<distro>/` as both plain text (`*.txt`) and ANSI
(`*.ansi`) files. Nothing is installed on the host.

## What is checked

Each container builds real available/installed/updates caches and then drives
`fzpm` through tmux, capturing the rendered pane:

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
  manager commands present on that distro;
- the remove picker lists installed packages with the installed stanza;
- at 80x24 the list, preview and key-hint label are still visible.

The update view is synthesized from the available cache only when a fresh
container genuinely has no updates; this keeps the `ALL` row and update
confirmation layout testable. `update-source.txt` in the artifact directory
records whether the run used real or synthetic update rows.

## Relationship to the other layers

`tests/podman/run.sh` proves the package-manager commands work.
This layer proves the interactive UI is usable and visually consistent on each
supported distro. `tests/packaging.sh` separately builds and runs the Flatpak,
which bundles fzf 0.75 and is not a distro target of this matrix.
