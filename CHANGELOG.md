# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/2.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.4] - 2026-12-25

This release simplifies the update picker's `ALL` card and the pre-action
selection summary. The command line, JSON output, exit codes, cache format,
backends and package-manager commands are unchanged.

### Changed

- The update picker's `ALL` card now lists the cached packages and the commands
  that will run instead of explaining backend and runtime behavior. The
  pre-action selection summary uses the same one-package-per-row format and is
  only printed when confirmation is enabled.

## [0.6.3] - 2026-12-16

This release adds the project changelog and tightens the release packaging
checks. The command line, JSON output, exit codes, cache format, backends and
package-manager commands are unchanged.

### Added

- A `CHANGELOG.md` recording notable changes from 0.1.0 onward, following
  [Keep a Changelog](https://keepachangelog.com/en/2.0.0/). The native packages
  and the crate now ship it.
- The packaging test downloads the release archive when the Arch recipe records
  a checksum and fails when the checksum does not match, so a checksum left
  over from an earlier version cannot go unnoticed.

### Changed

- The release process records the release archive checksum in the Arch recipe
  once the tag is public; a version bump restores the `SKIP` placeholder until
  then.

## [0.6.2] - 2026-12-16

### Fixed

- The `--hold` prompt ignores keys typed while the action was running, so a
  long upgrade can no longer close the window the instant it finishes. Only a
  key pressed after the prompt appears closes it.

## [0.6.1] - 2026-12-12

fzpm itself is unchanged: the command line, JSON output, exit codes, cache
format, backends and package-manager commands are the same as in 0.6.0. This
release changes how fzpm is distributed.

### Added

- The crate is published to crates.io, so `cargo install --locked fzpm` builds
  and installs the binary. Each release also attaches the `.crate` file.
- A security policy explains how to report a problem privately and which
  reports belong to fzpm rather than to the package managers, fzf or sudo.

### Changed

- `serde` is updated to 1.0.230; 1.0.229 is yanked on crates.io.

### Removed

- The Flatpak package and its release bundle are removed. Flathub does not
  accept console tools or system utilities that depend on host components. The
  flatpak backend is unchanged and stays with the native packages.

## [0.6.0] - 2026-12-12

The codebase is split into focused modules. The command line, JSON output,
exit codes, cache format and package-manager commands are unchanged apart from
the locking and cache fixes below.

### Changed

- The cache, picker, flow, backend and model files are module trees, with the
  large backends split into parse, plan and per-manager helpers. Every `src/`
  function is at most 99 lines and every `src/` file at most 595 lines.
- The test suite is split into `tests/e2e/` modules with shared fixtures, and
  the Podman, visual and packaging runners share `tests/lib/matrix.sh`.

### Fixed

- A persistent `ENOLCK` from `flock` is now a hard failure. A brief retry still
  absorbs transient kernel-lock exhaustion, but an operation that keeps failing
  reports the error instead of running without cross-process locking. Mounts
  without working locking, such as NFS without `lockd` or `rpc.statd`, now fail
  loudly; provide working file locking or use a filesystem with advisory locks.
  `cache clear` still proceeds unlocked on filesystems without advisory locking,
  keeping its warning, so the command stays usable on those mounts.
- `cache info` keeps a backend's metadata note when its listing failed, so the
  human-readable note appears next to the error as it does in the picker.
- Picker and cache robustness fixes: fzf is reaped when picker setup fails, the
  SIGINT target is disarmed before reaping, invalidation errors are retained,
  and the cache generation is read after the snapshot.

## [0.5.0] - 2026-12-07

### Changed

- `fzpm remove` cleans up unneeded dependencies by default: pacman and the AUR
  helper use `-Rs`, apt uses `--auto-remove`, Flatpak runs `uninstall --unused`
  after the selected apps, and dnf uses `clean_requirements_on_remove`. Pass
  `--no-autoremove` to remove only the selected packages.
- Install, update and remove run without a confirmation prompt by default. Set
  `FZPM_CONFIRM=1` to restore the `Proceed with ...? [y/N]` prompt; `--yes`
  still skips confirmation. A non-interactive session needs `--yes` only when
  confirmation is enabled.

### Fixed

- Flatpak defers the `uninstall --unused` pass until every selected removal has
  run, so a cleanup failure cannot leave another selected app installed.

## [0.4.1] - 2026-12-06

### Fixed

- Ctrl+C in the picker cancels the active refresh, removes the picker's
  temporary session, snapshot and socket files, and exits 130 instead of
  leaving package-manager processes and cache files behind.
- SIGINT sent directly to fzpm is forwarded to fzf, so wrappers and supervisors
  that signal only fzpm still close the picker.
- Temporary files are removed before the normal SIGINT disposition is restored,
  and the fzf forwarding target is disarmed before its pid is reaped, closing
  double-Ctrl+C and pid-reuse races.

## [0.4.0] - 2026-12-06

### Added

- The desktop launchers use the binary's `--terminal <action>` mode instead of
  a shell wrapper. When no TTY is attached, fzpm opens the terminal itself,
  spawns it detached, refreshes the cached terminal while the window opens, and
  exits.
- `FZPM_TERMINAL` takes precedence over `$TERMINAL`. Both are command lines and
  the terminal's exec argument (`-e`, `--`, ...) is appended when missing.
- The launcher uses `xdg-terminal-exec` 0.13+ when its `--print-cmd` option is
  available, then falls back to common terminals such as ghostty, kitty,
  alacritty, foot, wezterm and konsole.
- Interactive launcher windows close on any key instead of Enter; `--hold`
  keeps a window open.
- `--terminal` is listed in `--help`.

### Changed

- The resolved terminal is cached under `$XDG_CACHE_HOME/fzpm`, and desktop
  launches refresh that cache while the window opens and notify you if the
  configured terminal changed.

### Removed

- The `fzpm-launch` wrapper and the `FZPM_BIN`, `FZPM_LAUNCH_NO_PAUSE` and
  `FZPM_LAUNCH_INNER` variables are removed. Use the `fzpm` binary on `PATH`
  and set `FZPM_TERMINAL` to choose the terminal; remove a manually installed
  `~/.local/bin/fzpm-launch`.

### Fixed

- Terminal detection and backend availability resolve only executable commands,
  so a non-executable file on `PATH` is skipped instead of being selected and
  failing at spawn.

## [0.3.0] - 2026-12-04

### Added

- A visual UX test matrix drives the real picker on Arch Linux, Debian sid,
  Ubuntu 26.10 and Fedora, and runs in CI beside the Podman distro matrix.
- `--json` covers no-op results, picker cancellation, `cache path`, `cache
  clear` and clap usage errors.

### Changed

- The cache format moved to v11 and validates the index, record shards and
  snapshot manifest. It fails closed on stale, incomplete or corrupt data, and
  the first command after upgrading rebuilds the cache.
- Empty list, search, install, update and remove views explain which backend
  failed or skipped a privileged metadata refresh instead of claiming there is
  nothing to do.
- Root and per-mode locks serialize refreshes, actions, previews and `cache
  clear`. `cache clear` refuses to run while another fzpm process uses the
  cache and only removes recognizable fzpm version directories.
- Refresh summaries and JSON distinguish refreshed, preserved, stale and
  metadata-stale backends.
- `--backend` and `FZPM_BACKENDS` consistently hide rows from disabled or
  unavailable backends and reject explicit names owned only by such a backend.
  Filtered refreshes preserve rows from backends they did not visit, and
  unknown values in `FZPM_BACKENDS` are rejected.
- Apt arch-qualified names are recognized as apt qualifiers, not backend pins,
  and are never planned from a base row's identity.
- Flatpak full upgrades enumerate every installation scope, including
  runtime-only and named installations. Selective updates and removes use the
  installed ref, and previews distinguish installed from available versions.
- `list` and `search --refresh` reject `--no-refresh` and `--dry-run`, and
  `cache refresh` rejects both.
- Dry-run command objects carry `planned: true` and `success: false`.
- Exit codes are consistent for usage errors, stale/no-refresh cases,
  cancellation and partial failures.

## [0.2.0] - 2026-12-02

fzpm 0.2.0 adds source packaging for the package managers fzpm drives. The
command line is unchanged from 0.1.0.

### Added

- Arch Linux and AUR packaging: a stable `fzpm` PKGBUILD and the `fzpm-git`
  VCS package.
- Debian and Ubuntu source packaging with the binary, launchers, icon, license
  and documentation.
- Fedora packaging, with vendored crates in the source RPM for offline Copr
  builds.
- A Flatpak manifest, AppStream metadata, a bundled `fzf`, and host Flatpak
  integration through `flatpak-spawn`.
- A packaging test layer that builds and installs every native package and
  builds and runs the Flatpak in its sandbox.
- Publishing a GitHub Release builds the packages from the tag and attaches
  them to the release. Optional AUR, Copr, PPA and Flathub publishing is
  secret-gated and skips cleanly when unconfigured.

## [0.1.0] - 2026-12-01

The first published version.

### Added

- Interactive `install`, `update` and `remove` flows backed by a pre-built
  cache, with fresh backend results streamed into the running picker.
- Backends for pacman/AUR, Flatpak, apt and dnf. The package managers stay the
  source of truth for package names, versions, previews and actions.
- An automation-friendly CLI: explicit package names skip the picker, and
  `--yes`, `--dry-run`, `--json`, `--backend`, stable exit codes and cache
  commands support scripts.
- Parallel backend parsing, cache shards, metadata refreshes and cancellation
  that stops background work.
- Desktop launchers for install, update and remove.
- Test coverage across CLI and end-to-end flows, fuzz regressions, libFuzzer
  targets, LLVM coverage and a Podman distro matrix.

[Unreleased]: https://github.com/j-stechmann/fzpm/compare/v0.6.4...HEAD
[0.6.4]: https://github.com/j-stechmann/fzpm/compare/v0.6.3...v0.6.4
[0.6.3]: https://github.com/j-stechmann/fzpm/compare/v0.6.2...v0.6.3
[0.6.2]: https://github.com/j-stechmann/fzpm/compare/v0.6.1...v0.6.2
[0.6.1]: https://github.com/j-stechmann/fzpm/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/j-stechmann/fzpm/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/j-stechmann/fzpm/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/j-stechmann/fzpm/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/j-stechmann/fzpm/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/j-stechmann/fzpm/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/j-stechmann/fzpm/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/j-stechmann/fzpm/releases/tag/v0.1.0
