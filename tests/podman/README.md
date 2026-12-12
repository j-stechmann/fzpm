# Podman distro tests

`run.sh` builds a statically linked `fzpm` and runs the same end-to-end checks
against real package managers in four ephemeral containers. Its shared
scaffolding (slugging, image pulls, static build, summaries, failure tails)
comes from `tests/lib/matrix.sh`; `run.sh` keeps the Podman invocation and the
status/exit logic.

| Image | Package manager | Preview command |
| --- | --- | --- |
| `archlinux:latest` | pacman | `pacman -Qi/-Sii` |
| `debian:stable-slim` | apt | `apt show` |
| `ubuntu:24.04` | apt | `apt show` |
| `fedora:latest` | dnf5 | `dnf info` |

## Usage

```sh
# default: pull missing images, refresh metadata, run plans and live
# install/remove of a small package inside each disposable container
tests/podman/run.sh

# only verify metadata, listings, previews and dry-run plans
FZPM_PODMAN_LIVE=0 tests/podman/run.sh

# a subset
FZPM_PODMAN_DISTROS="archlinux:latest fedora:latest" tests/podman/run.sh

# cap how many distros run at once (default: one per CPU)
FZPM_PODMAN_JOBS=2 tests/podman/run.sh
```

Distros run concurrently: missing images are pulled with the same bounded
concurrency, then the containers run in parallel. Per-distro logs are written
to `target/podman-logs/`, and the summary appears once every distro has
finished. A failed distro does not stop the others; the runner exits non-zero
after all of them complete and prints the log tail for each failure.

## Continuous integration

`.github/workflows/ci.yml` runs this matrix on pull requests and branch pushes
targeting `develop`, `master`, `release/**` or `hotfix/**`. The job installs
Rust through `.github/actions/rust-setup` (including the
`x86_64-unknown-linux-gnu` target), installs Podman, runs the runner through
`sudo` so Podman uses rootful storage, and uploads `target/podman-logs/` as a
workflow artifact.

## What is checked

Each container verifies:

- `--version`, `cache path`, `cache clear`;
- a real available-cache refresh with a non-zero package count;
- `list --available --limit`, `search`, and JSON well-formedness;
- installed and updates cache refreshes;
- `cache info --json` for all three modes;
- install/update-all/remove dry-run plans with the manager's native argv;
- the preview stanza from the manager itself;
- the JSON error object and usage exit code;
- the in-binary terminal launcher for every supported terminal (ghostty,
  kitty, alacritty, foot, wezterm, konsole, gnome-terminal, xfce4-terminal,
  terminator, mate-terminal, urxvt, xterm, st) and the `xdg-terminal-exec`
  resolver, using fake terminal executables so no display or terminal package
  is needed;
- in live mode, a real install and removal followed by a manager-specific
  `pacman -Q` / `dpkg -s` / `rpm -q` existence check.

## Why a static binary?

The host build links the host glibc (for example 2.44), which is newer than
Debian 13 (2.41) and Ubuntu 24.04 (2.39). The runner therefore builds with:

```sh
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS='-C target-feature=+crt-static' \
cargo build --release --target x86_64-unknown-linux-gnu
```

No Rust toolchain or fzf is needed inside the containers; only the distro's
real package manager is used.

## Requirements

- `podman`
- network access for image pulls, distro metadata and live package installs
- a Rust toolchain on the host

Nothing is installed on the host. Live package installs happen only inside the
`--rm` containers.
