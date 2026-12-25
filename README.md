<p align="center">
  <img src="assets/fzpm-prompt-padded.png" alt="fzpm" width="407">
</p>

# fzpm

**fzpm** is an instant, automation-friendly [fzf](https://github.com/junegunn/fzf)
frontend for package managers. It is written in Rust and is designed to be a
frontend *to* package managers rather than a replacement for them.

```
$ fzpm install          # pick packages in fzf and install them
$ fzpm update           # pick from packages that actually have updates
$ fzpm remove           # pick installed packages and remove them
```

## Design goals

1. **Instant responsiveness.** fzf is launched immediately from a pre-built
   cache. Package-manager backends are queried in parallel in the background;
   their results are streamed into the running picker as they arrive, and the
   cache is rewritten for the next launch. If the fresh snapshot no longer
   contains an entry that was streamed from the cache (for example a package
   that was just updated), fzf is told to reload the authoritative snapshot so
   stale rows disappear.
2. **A frontend to any package manager.** Backends implement a small trait
   (`list` + `plans`, with optional metadata-refresh hooks). pacman/AUR,
   flatpak, apt and dnf are included.
3. **Automation first.** Explicit package names skip the picker, actions run
   without a confirmation prompt (`FZPM_CONFIRM` restores it), `--json`
   produces machine-readable output, and every command
   has a stable exit code. `--dry-run` shows the planned commands without
   executing a package action, a cache refresh or a cache deletion.
4. **Cache the managers' answers, refreshed by the managers.** Backends ask the
   package manager for its package names and updates (`pacman -Slq`/`-Qu` and
   `checkupdates`, `paru -Sl`/`-Qua`, flatpak app IDs from
   `remote-ls`/`--updates`, `apt list`, `dnf repoquery
   --latest-limit=1`/`check-update`). Rootless sources refresh automatically:
   pacman uses `checkupdates`, AUR helpers and flatpak query their servers.
   apt and dnf need root to refresh, so fzpm uses their existing metadata
   automatically, explains and asks for sudo on an explicit refresh, and
   refreshes as part of an install/update that proceeds. The cache stores one row
   per package identity per manager; exact duplicate identities are collapsed,
   but fzpm does not merge different backends/repositories, choose a
   repository/remote, or compare versions itself. Most previews run the
   manager's own info command (`pacman -Sii`, `<helper> -Siia`,
   `flatpak search`, `apt show`, `dnf info`), so the manager decides what is
   shown; the installed picker and the update view use a cached ref summary
   for Flatpak, while the available view always runs `flatpak search`. The
   install command lets the manager resolve. Different package managers remain
   separate.

## Requirements

- Rust 1.88+ (edition 2024; this project was built with rustc 1.102 nightly)
- `fzf` 0.71+ (tested with 0.75; the live picker uses `--listen`,
  `reload-sync` and `--id-nth`)
- At least one supported package manager

## Releases

Official versions are published as
[GitHub Releases](https://github.com/j-stechmann/fzpm/releases). Each release
carries an annotated `v<version>` tag and human-readable release notes; a bare
Git tag is not a released version. Build from the tag that matches the version
in `Cargo.toml`, and bump the packaging versions in the same release (see
`packaging/README.md`). The full record of notable changes is in
[CHANGELOG.md](CHANGELOG.md).

## Build

```sh
cargo build --release --locked
install -Dm755 target/release/fzpm ~/.local/bin/fzpm
```

### Desktop entries

`assets/desktop` contains three `.desktop` launchers (install, update and
remove) plus an icon. Install them after building:

```sh
install -Dm644 assets/desktop/fzpm-install.desktop ~/.local/share/applications/fzpm-install.desktop
install -Dm644 assets/desktop/fzpm-update.desktop ~/.local/share/applications/fzpm-update.desktop
install -Dm644 assets/desktop/fzpm-remove.desktop ~/.local/share/applications/fzpm-remove.desktop
install -Dm644 assets/desktop/fzpm.png ~/.local/share/icons/hicolor/512x512/apps/fzpm.png
update-desktop-database ~/.local/share/applications
```

The launchers run the normal interactive flows (`fzpm install`, `fzpm update`,
`fzpm remove`) in a terminal. The desktop entries pass `--terminal`: when fzpm
has no terminal it opens one itself, using `FZPM_TERMINAL` or `$TERMINAL` (the
terminal's exec argument is appended, so a bare name like `alacritty` works),
then `xdg-terminal-exec` 0.13+ if installed, then common terminals (ghostty,
kitty, alacritty, foot, wezterm, konsole, …). The resolved
terminal is cached under `$XDG_CACHE_HOME/fzpm`; desktop launches refresh that
cache and notify you if the configured terminal changed, while `$TERMINAL` and
`FZPM_TERMINAL` bypass it. Desktop launches add `--hold`, so the window stays
open until a key is pressed and the picker result and manager output stay
readable; pass `--hold` yourself when running an interactive flow directly in a
terminal. Keys typed while the package manager runs are discarded before the
prompt, so a key pressed during a long upgrade cannot close the window before
you have read the result. Keep `~/.local/bin` on your session `PATH`, or use an
absolute path in the `Exec=` lines. Most desktops pick up the icon immediately;
run `gtk-update-icon-cache ~/.local/share/icons/hicolor` if yours caches icons
and the theme has an `index.theme` there.

Migrating from `fzpm-launch`: the script and the `FZPM_BIN`,
`FZPM_LAUNCH_NO_PAUSE` and `FZPM_LAUNCH_INNER` variables are gone. Desktop
entries use `Exec=fzpm --terminal <action>`; the launcher adds `--hold`
automatically, and you can set `FZPM_TERMINAL` to choose the terminal command
line (it takes precedence over `$TERMINAL`).

To remove the entries:

```sh
rm -f ~/.local/share/applications/fzpm-install.desktop \
      ~/.local/share/applications/fzpm-update.desktop \
      ~/.local/share/applications/fzpm-remove.desktop \
      ~/.local/share/icons/hicolor/512x512/apps/fzpm.png
update-desktop-database ~/.local/share/applications
```

## Packaging

fzpm ships source packaging for the package managers it drives, so a package
can be built and installed with the same manager fzpm uses:

| Manager | Ecosystem | Files |
| --- | --- | --- |
| pacman / AUR | Arch Linux | `packaging/arch/PKGBUILD`, `packaging/aur/fzpm-git/PKGBUILD` |
| apt | Debian, Ubuntu | `debian/` |
| dnf | Fedora | `packaging/fedora/fzpm.spec` |
| cargo | crates.io | `Cargo.toml` (crate package) |

The stable native packages build from the `v<version>` tag with the
distribution's Rust toolchain; the `fzpm-git` VCS package tracks the
repository. They require rustc 1.88 or newer and fzf 0.71 or newer. Debian
trixie and Ubuntu 24.04 ship an older rustc and fzf, and Ubuntu 26.04 ships
fzf 0.67, so use Debian unstable/sid or Ubuntu 26.10+ (or provide a newer
fzf). There is no Flatpak of fzpm: a sandbox could not drive the host's
pacman, apt or dnf and would reach only the host's Flatpak installation
through host-spawn wrappers, so the native packages and the crate carry the
flatpak backend instead. crates.io is the other documented exception:
`cargo install --locked fzpm` builds and installs only the `fzpm` binary (fzf
0.71 or newer must already be installed), and fzpm has no cargo backend,
because cargo keeps no local database of available packages and updates to
list and plan against.

Build one package directly:

```sh
(cd packaging/arch && makepkg -si)                 # Arch (stable)
(cd packaging/aur/fzpm-git && makepkg -si)         # Arch (VCS)
dpkg-buildpackage -b -us -uc                       # Debian/Ubuntu
spectool -g -R packaging/fedora/fzpm.spec && \
    rpmbuild -ba packaging/fedora/fzpm.spec        # Fedora (needs rpmdevtools)
cargo install --locked --path .                    # crate package
```

`packaging/README.md` has the per-manager details and the release checklist.
`tests/packaging.sh` builds each package in its native container and installs
the native ones and the crate package with cargo.

Publishing a GitHub Release triggers `.github/workflows/packaging.yml`, which
builds the release packages from the release tag and attaches the
`.pkg.tar.zst`, `.crate`, `.deb` and `.rpm` artifacts to the release. When
the corresponding repository secrets are configured, the same workflow also
publishes to crates.io, the AUR, Copr and a Launchpad PPA; without them
those publish steps skip and the GitHub Release assets are still attached.
The workflow never publishes from a branch or pull request.

Adding a backend and adding packaging are one change: a new backend must also
ship packaging for that manager's ecosystem, and new packaging must also add
the matching backend. The documented exceptions are the crate package, which
has no cargo backend, and the flatpak backend, which has no package of its
own. See `CONTRIBUTING.md` and `packaging/README.md`.

## Commands

```
fzpm install [PACKAGE...]         install packages (picker when no names given)
fzpm update [--all] [PACKAGE...]  update packages ("all" is also accepted)
fzpm remove [--no-autoremove] [PACKAGE...]
                                  remove installed packages (and unneeded dependencies)
fzpm list [--available|--installed|--updates] [--refresh] [--limit N]
fzpm search <QUERY> [--installed|--updates] [--refresh] [--limit N]
fzpm cache refresh [--mode available,installed,updates,all]
fzpm cache info | clear | path
```

Global options: `-y/--yes`, `--dry-run`, `--json`, `-q/--quiet`,
`--no-refresh`, `--refresh-timeout SECS`, `--backend BACKEND`, `--terminal`,
`--hold`.

`--backend` can be repeated or comma separated (`--backend pacman,aur`) and
accepts the same aliases as `FZPM_BACKENDS`, case-insensitively (`arch`,
`paru`/`yay`, `debian`/`apt-get`, `fedora`/`rpm`). It limits the picker list,
`list`/`search` output, the full-upgrade summary and the `ALL` preview card to
the selected backends. An explicit name that the cache identifies as belonging
only to a disabled backend, or that is pinned to a backend that is not
available, is rejected with an explanation instead of being handed to a
different manager. A name the cache has never seen is still passed to the
remaining manager for installs. For unpinned update/remove, when current
installed evidence exists and does not contain the name, fzpm refuses instead
of assuming the package is installed. A canonical backend prefix (`apt:name`)
is an explicit pass-through override for that check. The AUR helper's
full sysupgrade always includes repository packages, so an AUR-filtered
`update --all` still updates both, as the `ALL` card's planned command shows.
Package names may be prefixed with a backend to disambiguate duplicates:
`fzpm install aur:yay-bin`, `fzpm remove flatpak:org.example.App`. Apt
installed rows are keyed by the dpkg package name; multiarch stanzas that
differ only by `Architecture` are not represented as separate installed rows.
Package
prefixes use the canonical names (`pacman`, `aur`, `flatpak`, `apt`, `dnf`);
the aliases above are only for `--backend` and `FZPM_BACKENDS`. This keeps apt
architecture qualifiers such as `rpm:amd64` from being mistaken for a dnf pin.
To pass an arch-qualified name whose first component is itself a canonical
backend name, repeat the canonical prefix: `fzpm install apt:flatpak:amd64`
pins apt and passes `flatpak:amd64` as the package name.

## User flows

### Install

1. Launch `fzpm install`.
2. The fzf picker opens instantly with everything already in the cache; new
   results (for example a slow AUR index) stream in while you type.
3. Select one or more packages with `TAB`, confirm with `ENTER`.
4. By default it proceeds immediately without a prompt or selection summary.
   With `FZPM_CONFIRM=1`, fzpm prints the selected packages one per row with
   their version and source, then asks `Proceed with installation? [y/N]`.
5. If proceeding, it authenticates with sudo **only if** a selected backend needs
   root, then runs each backend without asking again. When root is already
   needed, fzpm first refreshes that manager's metadata if the manager does not
   do it itself (`pacman -Sy` then `-S --needed --noconfirm`, `apt-get update`,
   `dnf --refresh`, `flatpak` resolving against the remote). The
   package-manager output is shown live.
6. When `FZPM_CONFIRM=1` and the prompt is declined, it prints
   `Installation declined. Nothing was installed.` and exits without touching
   the system.

### Update

1. Launch `fzpm update`.
2. Only packages that actually have updates are listed. pacman is asked via
   `checkupdates` (a rootless scratch database), AUR via `paru -Qua`, flatpak
   via `remote-ls --updates`, apt via `apt list --upgradable`, and dnf via
   `check-update`. If `checkupdates` is unavailable or fails, fzpm falls back
   to `pacman -Qu`. When there is at least one update, the first entry, `ALL`,
   updates every backend (including a full `paru -Syu` when an AUR helper is
   available).
3. Select updates (or `ALL`); with `FZPM_CONFIRM=1`, confirm. The confirmation
   summary lists the selected packages one per row with the old/new versions
   and source already recorded from the manager's update query; fzpm does not
   run `pacman -Si` once per update.
4. As with install, sudo is requested once after acceptance and every backend is
   run non-interactively. Selective pacman updates refresh the real database
   first (`pacman -Sy`), so they are still a partial upgrade; `ALL` uses the
   manager's full sysupgrade and does not rebuild the update cache first,
   because the sysupgrade refreshes metadata itself. Output is shown.
5. Without cached update data for the enabled backends, fzpm explains that
   apt/dnf need administrator privileges to refresh and asks for sudo once
   (when run interactively). An empty update view is reported as
   `No updates available.` only when every enabled backend has a current
   statistic; if a backend failed, a required privileged metadata refresh was
   skipped or failed, or the empty snapshot is stale and `--no-refresh` was
   given, fzpm reports the incomplete cache and exits non-zero instead.
6. When `FZPM_CONFIRM=1`, declining prints
   `Update declined. Nothing was changed.`

### Remove

1. Launch `fzpm remove` (use `fzpm remove --no-autoremove` to remove only the
   selected packages).
2. Installed packages from every backend are listed (pacman, flatpak, …).
3. Select packages; with `FZPM_CONFIRM=1`, confirm. By default fzpm also
   removes dependencies that are no longer needed: pacman and the AUR helper
   use `-Rs`, apt uses `--auto-remove`, Flatpak runs `uninstall --unused` after
   the selected apps, and dnf follows its `clean_requirements_on_remove`
   configuration (enabled
   upstream by default). With `--no-autoremove`, pacman and the AUR keep `-R`,
   apt uses `--no-auto-remove`, Flatpak skips the unused-runtime pass, and dnf
   is told to disable its dependency cleanup for the command.
4. sudo is requested once if needed, then removals run non-interactively.
5. When `FZPM_CONFIRM=1`, declining prints
   `Removal declined. Nothing was removed.`

Pressing `ESC` or `Ctrl+C` cancels the picker and prints the corresponding
`... cancelled.` message. Ctrl+C also stops in-flight refresh commands and
removes the picker's temporary session and snapshot files before exiting 130.
Ctrl+C is only handled while the picker is open or fzpm is waiting for the
background refresh to stop; pressing it there cancels the pending action.
After that wait, `Ctrl+C` returns to its normal terminal behavior, so a
package-manager action keeps receiving it.

## How the picker works

- Each cache line is `name<TAB>key`. The picker list shows **only the package
  name**; versions, repositories, descriptions and dependency data are in the
  preview, which shows the package manager's own stanza. fzf is launched with
  `--with-nth=1` and `--nth=1`, so the displayed name is also the only search
  field.
  `--tiebreak=begin,index` prefers prefix matches and then the alphabetical
  input order; it deliberately avoids `length`, which would rank by the whole
  line and push exact names down. The key stays hidden in the second field and
  resolves the package identity. The cache holds one row per package name (or
  flatpak app ID for the available view; installed and update Flatpak views
  keep one row per installed ref so distinct branches remain update/removal
  targets). Entries from different package managers remain separate.
- Matching is **package-name only** in both the picker and `fzpm search`.
  `neo` finds names containing it; fzf users can still type `^neo` for a prefix
  match, `'neovim` for an exact name or `neovim$` for a suffix.
- The picker follows the omarchy picker layout: it uses fzf's full-screen
  default (no `--height`), the preview sits **below** the list
  (`--preview-window=down:50%:wrap`) with a bottom key-hint label, and fzf
  receives **no `--color` option**, so pointer, marker, prompt and list colors
  come from `FZF_DEFAULT_OPTS`/`fzf` config and the terminal theme.
- The preview is `fzpm __preview <key>` (field 2). For a package it runs the
  backend's info command and prints the output verbatim: `pacman -Sii <name>`
  for pacman, `<helper> -Siia <name>` for the AUR, `flatpak search <app>`,
  `apt show <name>` and `dnf info <name>`. The remove picker uses the installed
  stanza instead (`pacman -Qi` / `<helper> -Qi`). Flatpak rows in the installed
  picker and the update view are the exception: their preview is a cache summary of
  the application ID, version, origin, installation, branch and full ref,
  because that is what distinguishes two installed branches/installations. The
  available view always runs `flatpak search`, even when the app is already
  installed. The synthetic `ALL` entry is instead a short card built on demand
  from the same plans the action runs, including the sudo wrapper when one is
  needed; when commands are planned it also lists the cached packages currently
  recorded as upgradable. fzpm does not colorize either view.
- Cached lines are written to fzf before the network/backends are touched. New
  packages found by the refresh are appended to the same fzf input stream as
  they arrive, so the picker updates without a disruptive reload. The final
  merged snapshot is written atomically to the cache.
- The cache is a copy of the backends' package identities. Exact duplicate
  identities are collapsed, but fzpm does not merge different
  backends/repositories or resolve repository/version itself. Backends store
  `pacman -Slq` names, `paru -Sl` names, flatpak app IDs, `apt list` candidates
  and dnf's latest rows. Most previews ask the manager for its own details;
  the installed picker and update view show a cached Flatpak ref summary, while
  the available view always runs `flatpak search`.

Key bindings in fzf: `TAB` select, `ENTER` confirm, `ESC`/`Ctrl+C` cancel,
`ALT-P` toggle the preview, `ALT-K`/`ALT-J` scroll the preview,
`ALT-U`/`ALT-D` scroll the preview by half a page.

## Backends

| Backend | Data source | Non-interactive action |
| --- | --- | --- |
| pacman | `checkupdates` (rootless scratch DB) for updates, `pacman -Slq` package names, `pacman -Qu` fallback; `pacman -Sii` for the preview stanza | `pacman -Sy` then `-S --needed --noconfirm`, `-Syu --noconfirm`, `-Rs --noconfirm` (`-R` with `--no-autoremove`) |
| AUR (paru/yay) | `<helper> -Sl aur` and `<helper> -Qua`, used as given | `<helper> -S --refresh --sudoloop --aur --needed --noconfirm`, `-Syu --noconfirm`, `-Rs` (`-R` with `--no-autoremove`) |
| flatpak | app IDs from `flatpak list`/`remote-ls`/`remote-ls --updates`; `flatpak search` for available previews and a cached ref summary for installed/update rows | `flatpak install -y --noninteractive [--system|--user|--installation=<id>]`, `update`, `uninstall` followed by `uninstall --unused` (skipped with `--no-autoremove`) |
| apt | `apt list` (native candidate), `/var/lib/apt/lists/*_Packages[.gz]`, `/var/lib/dpkg/status`, `apt list --upgradable` | `apt-get update` then `apt-get install/upgrade -y`, `apt-get remove --auto-remove -y` (`--no-auto-remove` with `--no-autoremove`), with `DEBIAN_FRONTEND=noninteractive` |
| dnf | `dnf repoquery --latest-limit=1`, authoritative `dnf check-update` | `dnf --refresh install/upgrade -y`, `dnf remove -y` (follows `clean_requirements_on_remove`; `--no-autoremove` passes `--setopt=clean_requirements_on_remove=False`) |

Backends are detected automatically; `--backend` limits the set. pacman,
AUR/paru and flatpak are exercised on Arch Linux. apt is covered by end-to-end
tests using real `Packages` and `dpkg status` fixture files. dnf is covered by
fixture tests with a fake `dnf` executable; its real CLI/`check-update` behavior
is delegated to dnf when present. On Arch/CachyOS, install pacman-contrib for
rootless update checks; without `checkupdates`, fzpm falls back to `pacman -Qu`
and only refreshes the real database with sudo on an explicit refresh.

Backend details that matter for correctness:

- pacman is asked for its package names (`pacman -Slq`) and its update set. The
  update check runs `checkupdates` (pacman-contrib) with a scratch database
  under fzpm's cache (`CHECKUPDATES_DB`), exactly like CachyOS's package
  installer: exit 0 means updates were listed, exit 2 means the fresh database
  is up to date, and any other status falls back to the local `pacman -Qu`
  view. If `checkupdates` is installed but fails, the empty-view error names
  the failure and recommends fixing `checkupdates` or running the equivalent
  privileged `pacman -Sy`; repeating `cache refresh` alone is not presented as
  a guaranteed recovery. If `checkupdates` is not installed, fzpm uses
  `pacman -Qu` and, on an explicit refresh, offers to run `pacman -Sy` with
  sudo instead.
  `pacman -Slq`, `-Qu`, `-Si`, and `-Sii` are pointed at the same scratch
  database with `--dbpath`, so the list, confirmation summary and preview agree.
  Update rows take their repository from the sync databases while refreshing,
  so the summary does not need a `pacman -Si` per package. Installs resolve their
  selected names with one batched `pacman -Si` call per 50 names instead of one
  process per package. The cache holds one row per name; fzpm does not apply
  repository precedence, repository-row deduplication, or version comparison.
- apt and dnf need root to download fresh metadata, so automatic cache
  rebuilds use the metadata the system already has. `fzpm cache refresh`,
  `list --refresh`, `search --refresh`, and an empty/missing update cache
  explain which backends need sudo and ask once. After acceptance, installs
  and updates prepend `apt-get update` / `dnf --refresh` because sudo is
  already being used for the action.
- Selective pacman installs and updates run `pacman -Sy` first, because the
  real sync database may lag the fresh scratch one. That remains a partial
  upgrade on a rolling-release system; `ALL` uses the manager's full
  sysupgrade.
- AUR helpers must run as the user (they invoke sudo for the install phase), so
  fzpm never wraps `paru`/`yay` in sudo. It primes sudo once and passes
  `--sudoloop` so long builds do not prompt again.
- The AUR list is paru's list, used as given. A name can therefore appear from
  both pacman and the AUR; the preview shows the source. `fzpm install
  aur:<name>` forces the AUR build with `--aur`. Selected AUR installs and
  updates pass `--refresh` so paru's repository databases are current too.
- Flatpak's selective update view lists application updates only; runtime
  updates are applied by `update --all` (or `flatpak update`). When the
  selective view is empty while Flatpak is enabled, fzpm says so instead of
  implying that no Flatpak updates exist.
- Flatpak's available view stores one row per app ID. The installed view stores
  one row per installed ref (origin, installation, branch and arch), and the
  update view pairs each remote update ref with the installed branch/arch it
  belongs to, so two installed branches remain distinct update and removal
  targets. Selective update and removal pass the full `app/arch/branch` ref;
  install lets Flatpak resolve a bare app ID. A bare app ID that matches more
  than one cached ref is rejected with guidance to pass the full ref, and an
  unknown full ref is rejected instead of defaulting to an unknown system
  scope. Flatpak does not choose a remote; an update ref must belong to the
  installed origin.
  The available preview
  uses `flatpak search <app>` to show flatpak's own app/version/remote row, and
  `flatpak install <app>` lets flatpak resolve. System, user and named system
  installations remain distinct; a named installation is addressed with
  `--installation=<id>` using the id from Flatpak's `system (<id>)` display
  string, not the display string itself. A full upgrade enumerates every
  installation, including runtime-only and named ones; if the installed
  Flatpak ignores `--columns=installation` and its JSON listing cannot identify
  the installation, fzpm refuses to build a narrowed plan instead of guessing
  from `--user`/`--system` alone.
- apt uses `apt list` to obtain the candidate version, so pinning and suite
  priorities are left to apt; the package metadata comes from the parsed
  `Packages` files. Its preview is `apt show <name>`. dnf uses
  `repoquery --latest-limit=1` and the authoritative `dnf check-update` output;
  its preview is `dnf info <name>`. Neither backend performs a local version
  comparison. dnf/Copr repository selection stays with dnf. Both managers
  refresh their metadata as part of the action, because the action already needs
  root.
- The AUR `-Qua` command exits with status 1 and no stdout when there are no
  AUR updates. Warnings on stderr are tolerated; an explicit `error:` line (or
  any other non-zero status) is a failure even when stdout is empty. The same
  warning-vs-error rule applies to `pacman -Qu`. If the helper cannot list the
  AUR live and fzpm falls back to paru's local name cache, that fallback is
  recorded as stale metadata rather than presented as a current
  listing.
- Flatpak system installations need root; user installations do not, so sudo is
  requested only when a selected plan actually needs it. A named non-default
  installation (`--installation=NAME`) is system-wide and therefore needs root
  too.
- Removal uses `pacman -Rs` by default so dependencies that are no longer
  needed are cleaned up with the selected packages. It deliberately does not
  use `-Rns` (which would also delete configuration files) or `-c` (which would
  remove reverse dependencies). Pass `--no-autoremove` to use plain `pacman -R`
  and remove only the selected packages. Use pacman directly for cascading
  removals.

## Cache

```
$XDG_CACHE_HOME/fzpm/v11/
  available/index.tsv        # name<TAB>key lines fed to fzf
  available/records/NNN.tsv  # full records, 128 shards
  available/meta.json        # timestamp, counts, per-backend stats + notes
  installed/…                # same layout, installed-only view
  updates/…                  # same layout, updatable-only view
  pacman-sync/               # checkupdates scratch DB + `fresh` marker + lock
  session-<pid>.tsv          # live entries for previews during a run
  snapshot-<pid>.tsv         # authoritative list for fzf's reload action
  generation                 # action boundary token, bumped before and after a command attempt
```

- Index and record files are written atomically (temp file + rename), a
  persistent per-mode `.lock` file serializes readers and writers, and
  `meta.json` records the shard manifest plus index/record digests. Locking a
  dedicated file rather than the replaced data files keeps the lock inode
  stable. A reader therefore either sees a coherent snapshot or rejects it as
  stale instead of returning a mixed or silently empty list. `checkupdates`
  runs are serialized with the same kind of lock, and transient failures are
  retried briefly, so instances do not fight over the scratch database.
- On launch: read the index (milliseconds), start fzf, write the cached
  snapshot, then refresh all backends in parallel. Results are streamed and the
  cache is rewritten when every backend has finished.
- The background refresh is cancellable. When the picker is cancelled (including
  with `Ctrl+C`), or the refresh misses `--refresh-timeout` after the user
  accepts, fzpm kills the refresh's package-manager process groups before
  continuing. A metadata sync never keeps downloading after the picker closes
  or runs alongside an update. On Linux, cancellable refresh commands also ask
  the kernel to `SIGKILL` them when their spawning parent thread dies, as a
  backstop for a hard fzpm death. That backstop covers the command fzpm spawns
  directly; if the helper forks rather than `exec`s, its grandchildren are not
  covered (the normal cancellation path kills the whole process group).
- If the fresh snapshot differs from what has already been streamed into fzf
  (entries disappeared), the writer replaces fzf's list with the snapshot using
  `--listen` + `reload-sync`. An unchanged list is not reloaded, so the query
  and selections are left alone in the common case.
- The reload snapshot and fzf's `--listen` socket are removed when the picker
  exits. Leftover snapshot/session/temp files older than an hour are pruned on
  a later picker launch (there is no background service).
- Rootless sources refresh on every rebuild. Root-requiring sources (apt, dnf,
  and pacman when `checkupdates` is unavailable) are left on the system's
  existing metadata; the cache records
  `metadata not refreshed (needs sudo or failed)` in that backend's note. A
  rootless refresh that fails and falls back to local metadata (for example a
  failed `checkupdates` or the AUR name-cache fallback) is recorded as stale
  too. An empty update result is not reported as current when a metadata
  refresh was skipped or failed, because the listing may simply have missed
  updates.
- If a backend fails during a refresh, its previous records are preserved
  instead of being dropped, except when the update snapshot predates a
  action that attempted a command (a generation change): those outdated update rows are
  dropped rather than presented as current. An incomplete view caused only by
  a preserved backend is not a generation change and does not discard the
  failed backend's rows. The failed backend keeps its error and leaves the
  cache stale; `cache refresh` warns about it and its JSON summary includes
  per-mode `stale` (view-aware), `metadata_stale` and `refreshed` maps, while
  later `list`/`search`/picker runs retry the backend. `modes` and `total` are
  cache-wide; a filtered refresh does not claim that preserved backends are
  current. A filtered refresh only rebuilds the selected backends; rows from
  the others are kept and only the refreshed backends get refreshed
  statistics. Preserved rows have their own statistic marked `preserved`, so
  the mode's package count still equals the sum of its backend counts, and a
  preserved statistic keeps the previous error so the reason is not lost.
  Re-enabling one of the preserved backends makes the cache stale, so its old
  rows are rebuilt before they are trusted again. A full-upgrade summary still
  shows known rows from backends that refreshed successfully and warns when
  the list is incomplete or was invalidated by a later action.
- A cache whose index, metadata and record shards do not agree (for example
  after a crash or a deleted shard) is treated as stale and rebuilt. Writers
  serialize through a per-mode lock and `meta.json` records the shard
  manifest, so a partial snapshot is never presented as a complete or
  genuinely empty result. Picker startup validates the index digest and shard
  manifest without reading every record; each record shard is hash-checked
  when a preview or explicit name reads it, and list/search and refreshes
  perform the full check. A same-size record edit can therefore show cached
  names briefly, but lookups/actions fail closed and the next deep read or
  refresh rebuilds the snapshot.
- If no cache exists yet, fzpm builds it once synchronously (including the
  rootless metadata refresh) and then opens the picker.
- An install/update/remove that attempts at least one command bumps the cache generation before and after execution, even if the command fails; an in-progress marker keeps snapshots written during the action stale. Existing
  snapshots stay on disk so the next picker still opens instantly; they are
  marked stale (`cache info` shows `[stale]`) and are rebuilt by the background
  refresh, then replaced in the picker if the list changed. Non-interactive
  `list`/`search` and explicit package names rebuild a stale cache before
  answering. `--no-refresh` keeps the stale data and does not rebuild the
  cache. An empty interactive picker view is only a genuine empty
  result when the cache statistics are current: a stale empty update view, or
  an empty install/remove view kept stale by `--no-refresh`, reports the stale
  cache and exits non-zero instead of claiming there is nothing to do.
- `--no-refresh` never rebuilds the cache. `fzpm cache refresh` builds it
  explicitly and is the place where fzpm will explain and ask for sudo for
  root-requiring backends; it rejects `--no-refresh` because an explicit
  rebuild cannot honour "do not rebuild". `list --refresh` and `search
  --refresh` do the same, and all explicit refreshes reject `--dry-run`
  instead of writing a cache during a dry run.
- Per-backend freshness is recorded as a note in `meta.json`; `cache info`
  adds `metadata_stale`, `coherent` and `missing` fields (and a
  `[stale metadata]`, `[incoherent]` or `[missing]` marker) so a non-empty
  view built from stale metadata is distinguishable from a current one. The
  interactive update picker and explicit refreshes ask for sudo when the
  update view is empty or missing; automatic `list`/`search` refreshes only
  warn.
- `cache clear` removes fzpm's version directories, including older formats,
  but only when they carry fzpm's marker or recognizable cache contents. It
  never deletes unrelated files or arbitrary `vN` directories in a shared
  `FZPM_CACHE_DIR`. An explicit `--no-refresh` selective update/remove refuses
  to act on a generation-stale action cache (exit 2); `update --all` refreshes
  metadata itself instead. A real clear reports `cleared`/`removed` in JSON (human
  output is `Cache cleared.` on full success). A partial clear reports the
  removed count and failing paths, exits non-zero, and includes an `error`
  field in JSON; the dry-run object includes `error: null`. A partial clear
  records the remaining version-directory names and their device/inode
  fingerprints in `<cache>/.clear-pending`; the next clear retries only entries
  that still match, and recognizes legacy name-only entries by their contents. `--dry-run cache clear` reports that it
  would clear the cache without deleting anything; it does not enumerate old
  version directories. A real or dry-run clear fails with an
  in-use error instead of waiting when another fzpm process is refreshing or
  acting on the same cache. Dry-run validates the root type and lock state; it
  does not preflight every version directory's removal permissions.
- Cache version is part of the path (`v11`), so format changes never read
  incompatible files. `meta.json` also records its version and is rejected if
  it does not match.

## Automation

```sh
# Install with no picker and no prompt, machine-readable result
fzpm --yes --json install neovim ripgrep

# Update everything, no prompt
fzpm --yes --json update --all

# Update only packages that have updates, but show the commands first
fzpm --yes --dry-run update --all

# Remove a package and parse the result
fzpm --yes --json remove foo | jq '.success'

# Query the cache from scripts (search matches package names only)
fzpm search --json --installed neovim | jq -r '.[] | "\(.backend)\t\(.name)\t\(.version)"'
fzpm list --updates --json
fzpm cache info --json
```

Available rows may have an empty `version` because the cache stores the
manager's package list, not a resolved candidate for every name; installed and
update rows carry the version the manager reported.

- With `FZPM_CONFIRM=1`, a non-interactive session without `--yes` refuses
  to make changes and exits with code 2 instead of hanging on a prompt.
  Actions do not prompt by default.
- `--json` writes exactly one JSON object (or array for `list`/`search`/
  `cache info`) to stdout; all human output, including package-manager output,
  goes to stderr.
  `--help` remains human text; `--version --json` emits `{"version": ...}`.
  A `--json` token after the `--` separator is a positional argument, not the
  flag. Clap-level errors emit one clean JSON object without the usage dump or
  the hidden preview command.
- `--dry-run` never prompts, never authenticates with sudo, never executes an
  install/update/remove command, never runs a cache refresh, and never deletes
  a cache. `cache clear` reports that nothing was deleted, and explicit
  refreshes reject the contradictory combination rather than printing
  privileged commands they will not run. Planned commands in a dry-run JSON
  result carry `planned: true` and `success: false`.
- Exit codes: `0` success (also a declined prompt, a genuinely empty fresh
  view, or nothing to do), `1` a backend command failed during an action, a
  `cache refresh` where every enabled backend failed, or `search` found
  nothing, `2` usage error or a required confirmation without a terminal, `130`
  the picker was cancelled. An empty stale/incomplete view exits 1 normally,
  or 2 when `--no-refresh` leaves no usable cache. A `cache refresh` that
  writes a partial cache (at least one backend succeeded) exits 0; its warning
  and JSON `stale`/`metadata_stale` maps identify the modes that need a retry
  (per-backend reasons appear in `cache info`). A declined action is
  `success: true` with `accepted: false` in JSON.

Example JSON result:

```json
{
  "command": "install",
  "accepted": true,
  "success": true,
  "dry_run": false,
  "all": false,
  "packages": [
    {
      "name": "neovim",
      "version": "0.12.6-1",
      "backend": "pacman",
      "repo": "extra",
      "scope": "",
      "status": "available",
      "installed_version": null,
      "key": "pacman:::neovim"
    }
  ],
  "commands": [
    {
      "backend": "pacman",
      "label": "pacman — refresh package databases",
      "command": "sudo -- pacman -Sy",
      "success": true,
      "planned": false,
      "exit_code": 0,
      "stdout": "",
      "stderr": ""
    },
    {
      "backend": "pacman",
      "label": "pacman — install 1 package",
      "command": "sudo -- pacman -S --needed --noconfirm -- neovim",
      "success": true,
      "planned": false,
      "exit_code": 0,
      "stdout": "",
      "stderr": ""
    }
  ],
  "message": null,
  "exit_code": 0
}
```

Executed command objects carry `stdout`/`stderr` (empty when the manager was
silent). Planned dry-run command objects have `planned: true`,
`success: false`, and omit those output fields.

## sudo

sudo is handled explicitly and once:

1. After acceptance, fzpm checks `sudo -n true`.
2. If credentials are not cached and stdin is a terminal, it runs `sudo -v`
   (one password prompt).
3. Root-owned commands are then executed as `sudo -- <backend …>`.
4. AUR helpers are **not** wrapped in sudo; they run as your user and use the
   primed sudo credentials themselves (`--sudoloop`).
5. Flatpak user installations, `--dry-run`, and commands that need no root never
   trigger a sudo prompt.
6. On an explicit cache refresh, fzpm first reports which backends need root,
   explains why, and asks once before refreshing them. In a non-interactive
   session it tries `sudo -n` and skips those backends with a warning instead
   of hanging.
7. In a non-interactive session with no cached sudo credentials, an action that
   needs root exits with a clear error instead of hanging.

For testing or unusual setups, `FZPM_NO_SUDO=1` disables both the pre-auth check
and the sudo prefix.

## Environment variables

| Variable | Purpose |
| --- | --- |
| `FZPM_CACHE_DIR` | Override the cache directory (default `$XDG_CACHE_HOME/fzpm` or `~/.cache/fzpm`) |
| `FZPM_BACKENDS` | Comma-separated backends to enable (`pacman,aur,flatpak,apt,dnf`); unknown names are a usage error, like `--backend` |
| `FZPM_PACMAN_CONF` | pacman configuration used for the default `DBPath` when `FZPM_DB_PATH` is unset (default `/etc/pacman.conf`) |
| `FZPM_DB_PATH` | pacman database root (default `DBPath` from the active `pacman.conf`, else `/var/lib/pacman`) |
| `FZPM_PACMAN_CMD` | pacman executable (default `pacman`) |
| `FZPM_CHECKUPDATES_CMD` | checkupdates executable (default `checkupdates`; from pacman-contrib) |
| `FZPM_AUR_HELPER` | AUR helper executable (default: `paru`, then `yay`) |
| `FZPM_FLATPAK_CMD` | flatpak executable (default `flatpak`) |
| `FZPM_APT_GET` / `FZPM_APT_LIST` | apt executables (defaults `apt-get` / `apt`) |
| `FZPM_APT_LISTS` | apt package-list directory (default `/var/lib/apt/lists`) |
| `FZPM_DPKG_STATUS` | dpkg status file (default `/var/lib/dpkg/status`) |
| `FZPM_DNF_CMD` | dnf executable (default `dnf`) |
| `FZPM_FZF_CMD` | fzf executable (default `fzf`; also used by tests) |
| `FZPM_TERMINAL` | Terminal command line for `--terminal` desktop launches; takes precedence over `$TERMINAL` (the exec argument such as `-e` is appended when missing) |
| `FZPM_NO_SUDO` | Set to `1` to disable sudo handling |
| `FZPM_CONFIRM` | Set to `1` to ask for confirmation before install/update/remove (`0` or unset runs without a prompt; `--yes` still skips it) |
| `FZPM_SESSION_INDEX` | Internal: live session records used by the preview process |
| `FZPM_PICKER_MODE` | Internal: which cache mode the picker is showing (used for previews) |
| `FZPM_RELOAD_FILE` | Internal: snapshot path passed to fzf's `reload-sync` command |
| `FZPM_TERMINAL_CHILD` | Internal: marks the fzpm process started by the terminal launcher |

fzpm does not download package databases or metadata itself. It runs the
package managers' own refresh tools: `checkupdates` (which drives pacman against
a scratch database), `paru`/`yay`, `flatpak`, `apt-get update`, and
`dnf makecache --refresh`. Rootless refreshes happen automatically; root-requiring
ones are surfaced on explicit refresh and included in actions that proceed.
Previews and actions likewise run the manager's own commands, so repository
syncs, AUR lookups, and Flatpak remote access are always done by that manager.

## Source layout

```
assets/
  desktop/       .desktop launchers and icon
debian/          Debian/Ubuntu source packaging
packaging/
  arch/          PKGBUILD and .SRCINFO for Arch Linux and the AUR
  aur/           AUR VCS package
  fedora/        RPM spec
  publish/       optional crates.io, AUR, Copr and PPA publishing
  check-versions.sh   checks the recipes against Cargo.toml
  update-checksums.sh refreshes the Arch checksum and AUR .SRCINFO files
  vendor.sh      creates an offline source tree for Debian, Fedora and archives
  README.md      packaging matrix, build commands and release checklist
src/
  main.rs        clap entry point, command dispatch, exit codes
  lib.rs         library entry point shared by the binary, tests and fuzzers
  cli.rs         command-line interface definitions
  key.rs         cache-key syntax (generic and Flatpak refs)
  stat.rs        CacheHealth, staleness rules and refresh-stat builder
  updates.rs     cached update view shared by the summary and ALL card
  flow.rs        install/update/remove orchestration and picker cache prep
  flow/
    action.rs    ActionRunner, confirmation, execution and JSON action results
    resolve.rs   explicit-name resolution orchestration and fallback
    resolve/
      request.rs  name parsing and static validation
      evidence.rs cache evidence, owner scans, refresh readiness
      matching.rs key/name matching, Flatpak refs, candidate choice
      owner.rs    backend ownership, pinned records, installed state, updates
    commands.rs  shared list/search/cache-readiness helpers
    commands/
      list.rs search.rs cache_cmd.rs
    refresh.rs   cache rebuild and root-refresh policy
    report.rs    JSON action result objects
  picker.rs      picker orchestration and selection list
  picker/
    fzf.rs       FzfProcess, command line and selection reading
    reload.rs    ReloadController and the --listen socket
    session.rs   PickerSession temporary-file cleanup
    signals.rs   SIGINT guards and fzf signal forwarding
    writer.rs    RefreshWriter live cache stream
  preview.rs     backend-owned preview dispatch and update ALL card
  terminal.rs    desktop launcher: terminal detection, cache and detached spawn
  cache.rs       cache module root and public re-exports
  cache/
    action.rs    action markers and generation tokens
    clear.rs     cache clear and pending-directory handling
    lock.rs      RootLock and ModeLock
    meta.rs      CacheMeta/ShardInfo and metadata reads
    paths.rs     cache paths and shard selection
    read.rs      Snapshot, IndexEntry, lookups
    session.rs   session/snapshot/prune files
    validate.rs  hashes, manifests and coherence rules
    write.rs     atomic snapshot writes and refresh merge
  model.rs       Package identity, constructors and metadata accessors
  model/
    backend.rs   BackendId, Status, BackendStat and metadata constants
    format.rs    display, fzf index and TSV record formatting

  backend/
    mod.rs       module root and public re-export surface
    api.rs       Backend trait
    manager.rs   Manager, refresh orchestration, preview/details dispatch
    types.rs     Action, Plan, Preview, BackendError, RefreshRequest
    config.rs    GlobalConfig and per-backend config structs
    util.rs      plan labels, unique names, command capture helpers
    pacman.rs    Pacman backend and plans
    pacman/
      scratch.rs scratch sync, locking and fallback
      db.rs      desc/sync database parsing
      installed.rs local database reads
      updates.rs -Qu and -Si parsing
    aur.rs       paru/yay listing and AUR plans
    flatpak.rs   Flatpak backend and preview helpers
    flatpak/
      parse.rs   list/remote-ls text and JSON parsing
      plan.rs    scope grouping and install/update/remove plans
    apt.rs       apt backend, listing and plans
    apt/
      parse.rs   Packages/dpkg/apt list parsing
    dnf.rs       repoquery-based dnf backend
  util.rs        paths, sizes, timestamps, shell quoting, safe stdout
  output.rs      human/JSON output routing
  error.rs       AppError with exit codes
tests/
  common/mod.rs  temporary pacman DBs, fake package managers, fake fzf
  cli.rs         end-to-end CLI and timing tests
  e2e/main.rs    shared e2e fixtures and module roots
  e2e/           cli, cache, backends, picker, preview and signals scenarios
  lib/matrix.sh  shared podman/visual/packaging runner scaffolding
  fuzz_regressions.rs  deterministic random-input regressions (always on)
  fuzz.sh        libFuzzer runner for every untrusted parser
  coverage.sh    LLVM line/region coverage report
  suite.sh       runs the whole pre-commit gate (heavy layers in parallel)
  packaging.sh   builds and installs each package in its native container
  packaging/     per-target container build script
  podman/        real Arch, Debian, Ubuntu and Fedora container tests
  visual/        interactive picker layout/UX tests in distro containers
fuzz/
  fuzz_targets/  one libFuzzer harness per input format
  corpus/        committed seed corpus
  dict/          libFuzzer dictionaries (pacman DB magic, sections)
```

Adding a backend means implementing `Backend` (`id`, `is_available`,
`list_available`/`list_installed`/`list_updates`, `plans`, and optional
`preview`/`resolve_install_details`/`root_refresh` hooks), adding its config
struct and `Config::from_env` fields, adding one row to the `BACKENDS` registry
in `backend/mod.rs`, and adding packaging for that manager's ecosystem under
`packaging/` or `debian/` (and the reverse: new packaging must add the matching
backend, or document why it cannot). See `packaging/README.md` and the rule in
`CONTRIBUTING.md`. The flow, cache, picker and output layers stay
backend-agnostic; each backend owns its own command lines and preview.

## Testing

```sh
tests/suite.sh                 # fmt + clippy + tests, then coverage/fuzz/podman/visual/packaging in parallel
cargo test --locked --all-targets # unit + end-to-end + fuzz regressions
tests/coverage.sh              # LLVM coverage summary
tests/fuzz.sh                  # coverage-guided fuzzing (needs cargo-fuzz)
tests/podman/run.sh            # real distro matrix (needs podman + network)
tests/visual/run.sh            # visual UX matrix (needs cargo + x86_64-unknown-linux-gnu target + podman + network)
tests/packaging.sh             # build and install the native packages and the crate (needs podman + network)
scripts/arch-metrics.sh        # read-only largest-file/function and duplication metrics
```

`tests/suite.sh` runs the heavy layers concurrently because coverage, fuzzing,
the Podman matrix, the visual UX matrix and packaging use separate build trees;
it prints a per-layer summary and logs to `target/suite-logs/`. Set
`FZPM_SUITE_PARALLEL=0` to serialize them. `tests/fuzz.sh`,
`tests/podman/run.sh`, `tests/visual/run.sh` and `tests/packaging.sh` also run
their targets concurrently and accept `FZPM_FUZZ_JOBS` / `FZPM_PODMAN_JOBS` /
`FZPM_VISUAL_JOBS` / `FZPM_PACKAGING_JOBS` caps.

See `tests/README.md` for the full matrix and prerequisites. End-to-end
scenarios live under `tests/e2e/`; the Podman, visual and packaging runners
share `tests/lib/matrix.sh`. The fixture-based suite uses temporary pacman
databases (gzip, zstd and plain tar archives), fake
`pacman`/`paru`/`apt`/`dnf`/`flatpak`/`sudo`/`fzf` executables, and a real pty
via `script` for the confirmation flows.

The complete suite also includes:

- deterministic randomized inputs for every parser, so fuzz-found regressions
  fail a normal `cargo test` without requiring nightly;
- libFuzzer targets for pacman desc/sync databases and `-Qu` output, apt
  control files and lists, dnf/AUR/Flatpak output, cache records/index/meta,
  the clap command line, and the formatting/quoting helpers;
- a Podman matrix that runs the same statically linked binary on Arch Linux
  (pacman), Debian and Ubuntu (apt), and Fedora (dnf5), including real install
  and removal followed by `pacman -Q` / `dpkg -s` / `rpm -q` checks;
- a visual UX matrix that drives the real picker through tmux on Arch, Debian
  sid, Ubuntu 26.10 and Fedora and captures the layout, preview, inherited
  colors, search, confirmation, cancellation and `ALL` card;
- a packaging layer that builds and installs the native Arch, AUR `fzpm-git`,
  Debian/Ubuntu and Fedora packages in containers, and installs the crate
  package with cargo;
- JSON usage-error objects, cancellation/failure picker paths, backend
  fallbacks, stale-generation handling and preview failure paths.

Covered end to end:

- pacman names come from `pacman -Slq`; one row per name, and the preview shows
  the manager's own `pacman -Sii` stanza (`-Qi` for remove);
- pacman updates come from `checkupdates` when available (exit 0 updates, exit
  2 none, other statuses fall back to `pacman -Qu`); the list, confirmation and
  preview use the scratch database via `--dbpath`; the manager's answer still
  wins over the local sync DBs;
- automatic refreshes never ask for sudo; explicit refreshes explain which
  backends need it and ask once (or skip with a warning when non-interactive);
- installs and selective updates refresh metadata first (`pacman -Sy`,
  `apt-get update`, `dnf --refresh`), while `update --all` runs the full
  manager sysupgrade even when the cache is empty and does not pre-refresh the
  update cache;
- an action that attempts at least one command marks the cache stale before and after execution; `list`/`search` rebuild stale
  caches, `--no-refresh` keeps them, and `cache info` reports `stale`;
- the picker asks fzf to reload only when the fresh snapshot drops entries
  (`--listen` + `reload-sync`); an unchanged list is not reloaded;
- the picker removes its reload snapshot and `--listen` socket on exit, and
  orphaned snapshot/temp files are pruned on the next launch;
- cancelling the picker, or timing out its refresh, kills the backend
  process groups; a test checks that a slow helper is gone after the picker
  returns, so metadata downloads cannot overlap the action;
- concurrent refreshes serialize `checkupdates` through a lock file;
- update summaries use cached old/new versions and the sync database's repository,
  with no per-update `pacman -Si`; installs batch their detail lookup;
- the AUR list is used as given, `aur:<name>` forces the AUR build, and the
  preview runs the helper's `-Siia` stanza;
- the apt and dnf backends use their native candidate/update queries;
- install dry-run does not execute the install, refresh the cache, or delete
  the cache; read-only manager detail queries and picker scratch files may
  still run;
- install executes `pacman -Sy` and then
  `pacman -S --needed --noconfirm -- <pkg>`;
- accepting with `y` in a pty runs the install when `FZPM_CONFIRM=1`;
- declining with `n` in a pty prints the decline message and invokes nothing;
- by default actions proceed without a confirmation prompt or selection
  summary;
- with `FZPM_CONFIRM=1`, the compact one-row-per-package selection summary is
  printed with version and source, and a non-interactive session without
  `--yes` exits with code 2;
- remove executes `pacman -Rs --noconfirm -- <pkg>` by default and
  `pacman -R` with `--no-autoremove`; Flatpak schedules `uninstall --unused`
  by default and skips it with `--no-autoremove`;
- only updatable packages are listed; specific and `--all` updates use the
  expected commands;
- the picker's `ALL` entry updates everything and its card lists the planned
  commands and cached package updates only when a command will run;
- sudo is primed once and wraps root backends, but never wraps paru;
- backend output is shown live and captured in `--json`;
- fzf matching is name-only: `extra` matches only package names containing
  "extra" (such as `extra-cmake-modules`), not every package in the extra
  repository; description-only text such as "Fork of Vim" returns nothing.
  `fzpm search` applies the same field rule;
- the picker uses the omarchy layout (preview below at 50%, bottom key-hint
  label) and passes no `--color`, so it inherits the fzf/terminal theme;
- exact names rank first: with `--tiebreak=begin,index`, `discord` is the first
  result ahead of `discord-account-manager-git` and other fuzzy matches (a
  regression test covers this);
- the picker shows a cached entry after **1–2 ms** while a simulated 1-second AUR
  backend streams its entry after **1002 ms**, and that streamed entry is
  persisted to the cache;
- with the real full cache (147,412 entries: 127,404 AUR + 16,549 pacman +
  3,459 flatpak), the first picker line appears after about **30 ms**;

Measured on the development machine with a release build:

```
$ time fzpm list --available --limit 1
real    0m0.21s         # loads and parses 147,412 full records
$ fzpm cache refresh --mode available
Cached 147412 packages in 2134ms (available).   # pacman + AUR + flatpak, parallel
```

## Limitations and notes

- The interactive UI requires a terminal. Without one, pass package names
  (or use `list`/`search`/`cache` which are fully non-interactive). If
  `FZPM_CONFIRM=1`, also pass `--yes`.
- fzpm is not a dependency solver: it delegates to the package managers.
  Selecting a single pacman update runs `pacman -Sy` first so the selected
  version is installable, but that is still a partial upgrade and pacman's
  output may warn about it. fzpm prints a warning too. Use `fzpm update --all`
  for a full upgrade.
- Removal cleans up dependencies that are no longer needed by default, but
  fzpm does not run a separate orphan sweep. pacman only removes dependencies of
  the selected targets; apt and dnf's removal-time cleanup can also remove other
  automatically installed packages that are already unneeded, and Flatpak
  `--unused` can remove any unused runtimes in the affected installation.
  `--no-autoremove` keeps all dependencies.
- AUR packages have no local version/description index; the preview runs the
  AUR helper's `-Siia` (and therefore needs the network the helper needs).
  Without a helper or network access it prints the AUR package URL instead.
- apt and dnf are covered by fixture-based tests and by real Debian, Ubuntu
  and Fedora containers (`tests/podman/run.sh`); real package-manager behavior
  is always delegated to those managers. Flatpak system operations need root.
- Within one package manager there is one row per package identity. A name can
  still appear from two different managers (pacman and the AUR, for example);
  the preview identifies the manager. `aur:<name>` forces the AUR build when a
  name also exists in a repository.
- fzpm respects `DBPath` from `/etc/pacman.conf` but does not evaluate `Include`
  directives; use `FZPM_DB_PATH` if your configuration is unusual.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for the Git flow, the mandatory
pre-commit test suite, testing expectations, clarity standards and the
independent review requirement. Security reports follow the process in
[SECURITY.md](SECURITY.md).

## License

fzpm is licensed under the **GNU General Public License, version 2 only**
(SPDX: `GPL-2.0-only`).

```
Copyright (C) 2026 fzpm contributors

This program is free software; you can redistribute it and/or modify
it under the terms of the GNU General Public License as published by
the Free Software Foundation; version 2 of the License.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with this program; if not, write to the Free Software
Foundation, Inc., 51 Franklin Street, Fifth Floor, Boston, MA 02110-1301, USA.
```

See [LICENSE](LICENSE) for the full text.

The 0rwx AI:X EXECUTE label assets under `assets/0rwx-ai-x-*.svg` are
dedicated to the public domain under CC0-1.0 by Namtao Productions; see
<https://0rwx.com/>.

<!-- 0rwx AI:X EXECUTE label, CC0: https://0rwx.com/.
     The #gh-*-mode-only fragments follow GitHub's selected theme. -->
<p align="right">
  <a href="https://0rwx.com#gh-light-mode-only">
    <img src="assets/0rwx-ai-x-light.svg" alt="AI:X EXECUTE" height="48">
  </a>
  <a href="https://0rwx.com#gh-dark-mode-only">
    <img src="assets/0rwx-ai-x-dark.svg" alt="AI:X EXECUTE" height="48">
  </a>
</p>
