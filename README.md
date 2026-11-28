# fzpm

**fzpm** is an instant, automation-friendly [fzf](https://github.com/junegunn/fzf)
frontend for package managers. It is written in Rust and is designed to be a
frontend *to* package managers rather than a replacement for them.

```
$ fzpm install          # pick packages in fzf, confirm, install
$ fzpm update           # pick from packages that actually have updates
$ fzpm remove           # pick installed packages, confirm, remove
```

## Design goals

1. **Instant responsiveness.** fzf is launched immediately from a pre-built
   cache. Package-manager backends are queried in parallel in the background;
   their results are streamed into the running picker as they arrive, and the
   cache is rewritten for the next launch.
2. **A frontend to any package manager.** Backends implement a small trait
   (`list` + `plans`). pacman/AUR, flatpak, apt and dnf are included.
3. **Automation first.** Explicit package names skip the picker, `--yes` skips
   confirmation, `--json` produces machine-readable output, and every command
   has a stable exit code. `--dry-run` shows exactly what would run.
4. **Cache the managers' answers.** Backends ask the package manager for its
   package names and updates (`pacman -Slq`/`-Qu`, `paru -Sl`/`-Qua`, flatpak
   app IDs from `remote-ls`/`--updates`, `apt list`, `dnf repoquery
   --latest-limit=1`/`check-update`). The cache stores one row per package
   identity per manager; fzpm does not deduplicate, choose a repository/remote,
   or compare versions itself. The preview runs the manager's own info command
   (`pacman -Sii`, `<helper> -Siia`, `flatpak search`, `apt show`, `dnf info`),
   so the manager decides what is shown, and the install command lets the
   manager resolve. Different package managers remain separate.

## Requirements

- Rust 1.88+ (edition 2024; this project was built with rustc 1.102 nightly)
- `fzf` (tested with 0.75)
- At least one supported package manager

## Build

```sh
cargo build --release
install -Dm755 target/release/fzpm ~/.local/bin/fzpm
```

## Commands

```
fzpm install [PACKAGE...]         install packages (picker when no names given)
fzpm update [--all] [PACKAGE...]  update packages ("all" is also accepted)
fzpm remove [PACKAGE...]          remove installed packages
fzpm list [--available|--installed|--updates] [--refresh] [--limit N]
fzpm search <QUERY> [--installed|--updates] [--refresh] [--limit N]
fzpm cache refresh [--mode available,installed,updates,all]
fzpm cache info | clear | path
```

Global options: `-y/--yes`, `--dry-run`, `--json`, `-q/--quiet`,
`--no-refresh`, `--refresh-timeout SECS`, `--backend BACKEND`.

`--backend` can be repeated or comma separated (`--backend pacman,aur`).
Package names may be prefixed with a backend to disambiguate duplicates:
`fzpm install aur:yay-bin`, `fzpm remove flatpak:org.example.App`.

## User flows

### Install

1. Launch `fzpm install`.
2. The fzf picker opens instantly with everything already in the cache; new
   results (for example a slow AUR index) stream in while you type.
3. Select one or more packages with `TAB`, confirm with `ENTER`.
4. fzpm prints the selected packages with backend, version and source.
5. It asks `Proceed with installation? [y/N]`.
6. If accepted, it authenticates with sudo **only if** a selected backend needs
   root, then runs each backend without asking again
   (`pacman -S --needed --noconfirm`, `paru -S --sudoloop --noconfirm`,
   `flatpak install -y --noninteractive`, …). The package-manager output is
   shown live.
7. If declined, it prints `Installation declined. Nothing was installed.` and
   exits without touching the system.

### Update

1. Launch `fzpm update`.
2. Only packages that actually have updates are listed, taken directly from the
   package managers (`pacman -Qu`, `paru -Qua`, `flatpak remote-ls --updates`,
   `apt list --upgradable`, `dnf check-update`). The first entry, `ALL`, updates
   every backend (including a full `paru -Syu` when an AUR helper is
   available).
3. Select updates (or `ALL`), confirm.
4. As with install, sudo is requested once after acceptance and every backend is
   run non-interactively. Output is shown.
5. Declining prints `Update aborted. Nothing was changed.`

### Remove

1. Launch `fzpm remove`.
2. Installed packages from every backend are listed (pacman, flatpak, …).
3. Select packages, confirm.
4. sudo is requested once if needed, then removals run non-interactively.
5. Declining prints `Removal aborted. Nothing was removed.`

Pressing `ESC` cancels the picker and prints the corresponding
`... cancelled.` message.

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
  flatpak app ID). Entries from different package managers remain separate.
- Matching is **package-name only** in both the picker and `fzpm search`.
  `neo` finds names containing it; fzf users can still type `^neo` for a prefix
  match, `'neovim` for an exact name or `neovim$` for a suffix.
- The picker follows the omarchy picker layout: it uses fzf's full-screen
  default (no `--height`), the preview sits **below** the list
  (`--preview-window=down:50%:wrap`) with a bottom key-hint label, and fzf
  receives **no `--color` option**, so pointer, marker, prompt and list colors
  come from `FZF_DEFAULT_OPTS`/`fzf` config and the terminal theme.
- The preview is `fzpm __preview <key>` (field 2). It runs the backend's info
  command and prints the output verbatim: `pacman -Sii <name>` for pacman,
  `<helper> -Siia <name>` for the AUR, `flatpak search <app>`, `apt show <name>`
  and `dnf info <name>`. The remove picker uses the installed stanza instead
  (`pacman -Qi` / `<helper> -Qi`). fzpm does not build or colorize the card.
- Cached lines are written to fzf before the network/backends are touched. New
  packages found by the refresh are appended to the same fzf input stream as
  they arrive, so the picker updates without a disruptive reload. The final
  merged snapshot is written atomically to the cache.
- The cache is a copy of the backends' package identities and applies no
  deduplication or repository/version resolution itself. Backends store
  `pacman -Slq` names, `paru -Sl` names, flatpak app IDs, `apt list` candidates
  and dnf's latest rows. The preview asks the manager for its own details.

Key bindings in fzf: `TAB` select, `ENTER` confirm, `ESC` cancel,
`ALT-P` toggle the preview, `ALT-K`/`ALT-J` scroll the preview,
`ALT-U`/`ALT-D` scroll the preview by half a page.

## Backends

| Backend | Data source | Non-interactive action |
| --- | --- | --- |
| pacman | `pacman -Slq` package names and `pacman -Qu` updates; `pacman -Sii` for the preview stanza | `pacman -S --needed --noconfirm`, `-Syu --noconfirm`, `-R --noconfirm` |
| AUR (paru/yay) | `<helper> -Sl aur` and `<helper> -Qua`, used as given | `<helper> -S --sudoloop --aur --needed --noconfirm`, `-Syu --noconfirm` |
| flatpak | app IDs from `flatpak list`/`remote-ls`/`remote-ls --updates`; `flatpak search` for the preview | `flatpak install -y --noninteractive [--system|--user]`, `update`, `uninstall` |
| apt | `apt list` (native candidate), `/var/lib/apt/lists/*_Packages[.gz]`, `/var/lib/dpkg/status`, `apt list --upgradable` | `apt-get install/remove -y`, `apt-get upgrade -y` with `DEBIAN_FRONTEND=noninteractive` |
| dnf | `dnf repoquery --latest-limit=1`, authoritative `dnf check-update` | `dnf install/remove/upgrade -y` |

Backends are detected automatically; `--backend` limits the set. pacman,
AUR/paru and flatpak are exercised on Arch Linux. apt is covered by end-to-end
tests using real `Packages` and `dpkg status` fixture files. dnf is covered by
fixture tests with a fake `dnf` executable; its real CLI/`check-update` behavior
is delegated to dnf when present.

Backend details that matter for correctness:

- pacman is asked for its package names (`pacman -Slq`) and its update set
  (`pacman -Qu`). The cache holds one row per name; fzpm does not apply
  repository precedence, repository-row deduplication, or version comparison.
  The confirmation table uses `pacman -Sp <name>` to show what pacman would
  install, while the preview shows pacman's own `pacman -Sii <name>` stanza.
  `pacman -S <name>` performs the same resolution at install time.
- AUR helpers must run as the user (they invoke sudo for the install phase), so
  fzpm never wraps `paru`/`yay` in sudo. It primes sudo once and passes
  `--sudoloop` so long builds do not prompt again.
- The AUR list is paru's list, used as given. A name can therefore appear from
  both pacman and the AUR; the preview shows the source. `fzpm install
  aur:<name>` forces the AUR build with `--aur`.
- Flatpak stores one row per app ID; it does not choose a remote. The preview
  uses `flatpak search <app>` to show flatpak's own app/version/remote row, and
  `flatpak install <app>` lets flatpak resolve. System and user installations
  remain distinct for removal.
- apt uses `apt list` to obtain the candidate version, so pinning and suite
  priorities are left to apt; the package metadata comes from the parsed
  `Packages` files. Its preview is `apt show <name>`. dnf uses
  `repoquery --latest-limit=1` and the authoritative `dnf check-update` output;
  its preview is `dnf info <name>`. Neither backend performs a local version
  comparison. dnf/Copr repository selection stays with dnf.
- The AUR `-Qua` command exits with status 1 when there are no AUR updates; that
  is treated as "no updates", not as an error.
- Flatpak system installations need root; user installations do not, so sudo is
  requested only when a selected plan actually needs it.
- Removal uses `pacman -R` (not `-Rns`) so fzpm never removes more than the
  packages you selected. Use pacman directly for cascading removals.

## Cache

```
$XDG_CACHE_HOME/fzpm/v8/
  available/index.tsv        # name<TAB>key lines fed to fzf
  available/records/NNN.tsv  # full records, 128 shards
  available/meta.json        # timestamp, counts, per-backend stats
  installed/…                # same layout, installed-only view
  updates/…                  # same layout, updatable-only view
  session-<pid>.tsv          # live entries for previews during a run
```

- Index and record files are written atomically (temp file + rename), so a crash
  never leaves a half-written file behind. Concurrent instances may race on the
  final snapshot, but each individual file is always complete.
- On launch: read the index (milliseconds), start fzf, write the cached
  snapshot, then refresh all backends in parallel. Results are streamed and the
  cache is rewritten when every backend has finished.
- If a backend fails, its previous records are preserved instead of being
  dropped.
- If no cache exists yet, fzpm builds it once synchronously (a few seconds on
  Arch for ~147k packages) and then opens the picker.
- `--no-refresh` uses the cache only. `fzpm cache refresh` builds it explicitly.
- Cache version is part of the path (`v8`), so format changes never read
  incompatible files.

## Automation

```sh
# Install with no picker and no prompt, machine-readable result
fzpm --yes --json install neovim ripgrep

# Update everything, no prompt
fzpm --yes --json update --all

# Update only packages that have updates, but show the commands first
fzpm --yes --dry-run update

# Remove a package and parse the result
fzpm --yes --json remove foo | jq '.success'

# Query the cache from scripts (search matches package names only)
fzpm search --json neovim | jq -r '.[] | "\(.backend)\t\(.name)\t\(.version)"'
fzpm list --updates --json
fzpm cache info --json
```

- Without `--yes`, a non-interactive session refuses to make changes and exits
  with code 2 instead of hanging on a prompt.
- `--json` writes exactly one JSON object (or array for `list`/`search`) to
  stdout; all human output, including package-manager output, goes to stderr.
- `--dry-run` never prompts, never authenticates with sudo, and never executes a
  backend command.
- Exit codes: `0` success (also a declined prompt or nothing to do), `1` a
  backend command failed or `search` found nothing, `2` usage error or
  confirmation required without a terminal, `130` the picker was cancelled.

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
      "key": "pacman:extra::neovim"
    }
  ],
  "commands": [
    {
      "backend": "pacman",
      "label": "pacman — install 1 package",
      "command": "sudo -- pacman -S --needed --noconfirm -- neovim",
      "success": true,
      "exit_code": 0
    }
  ],
  "message": null,
  "exit_code": 0
}
```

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
6. In a non-interactive session with no cached sudo credentials, fzpm exits with
   a clear error instead of hanging.

For testing or unusual setups, `FZPM_NO_SUDO=1` disables both the pre-auth check
and the sudo prefix.

## Environment variables

| Variable | Purpose |
| --- | --- |
| `FZPM_CACHE_DIR` | Override the cache directory (default `$XDG_CACHE_HOME/fzpm` or `~/.cache/fzpm`) |
| `FZPM_BACKENDS` | Comma-separated backends to enable (`pacman,aur,flatpak,apt,dnf`) |
| `FZPM_PACMAN_CONF` | pacman configuration used for the default `DBPath` when `FZPM_DB_PATH` is unset (default `/etc/pacman.conf`) |
| `FZPM_DB_PATH` | pacman database root (default `DBPath` from the active `pacman.conf`, else `/var/lib/pacman`) |
| `FZPM_PACMAN_CMD` | pacman executable (default `pacman`) |
| `FZPM_AUR_HELPER` | AUR helper executable (default: `paru`, then `yay`) |
| `FZPM_FLATPAK_CMD` | flatpak executable (default `flatpak`) |
| `FZPM_APT_GET` / `FZPM_APT_LIST` | apt executables (defaults `apt-get` / `apt`) |
| `FZPM_APT_LISTS` | apt package-list directory (default `/var/lib/apt/lists`) |
| `FZPM_DPKG_STATUS` | dpkg status file (default `/var/lib/dpkg/status`) |
| `FZPM_DNF_CMD` | dnf executable (default `dnf`) |
| `FZPM_FZF_CMD` | fzf executable (default `fzf`; also used by tests) |
| `FZPM_NO_SUDO` | Set to `1` to disable sudo handling |
| `FZPM_SESSION_INDEX` | Internal: live session records used by the preview process |
| `FZPM_PICKER_MODE` | Internal: which cache mode the picker is showing (used for previews) |

fzpm performs no network operations itself. Previews and actions run the
package manager's own commands, so any network access (repository syncs, AUR
lookups, Flatpak remotes) is done by that manager.

## Source layout

```
src/
  main.rs        clap entry point, command dispatch, exit codes
  cli.rs         command-line interface definitions
  flow.rs        install/update/remove orchestration, confirmation, sudo, execution
  picker.rs      fzf launch, live streaming writer, selection table
  preview.rs     raw package-manager stanza preview
  cache.rs       atomic cache index/record store, session index, lookups
  model.rs       Package/BackendId/Status, display and TSV record format
  backend/
    mod.rs       Backend trait, Manager, parallel refresh, Plan/action model
    pacman.rs    sync/local DB parsing (gzip/zstd/tar), updates, pacman plans
    aur.rs       paru/yay listing and AUR plans
    flatpak.rs   remote-ls/list/updates and scoped flatpak plans
    apt.rs       Packages/dpkg parsing and apt plans
    dnf.rs       repoquery-based dnf backend
  util.rs        paths, sizes, timestamps, shell quoting, safe stdout
  output.rs      human/JSON output routing
  error.rs       AppError with exit codes
tests/
  common/mod.rs  temporary pacman DBs, fake package managers, fake fzf
  cli.rs         end-to-end CLI and timing tests
```

Adding a backend means implementing `Backend` (`id`, `is_available`, `list`,
`plans`) and registering it in `Manager::detect`. Everything else — the picker,
cache format, preview, confirmation, sudo, JSON output — is backend-agnostic.

## Testing

```sh
cargo test
```

The test suite uses temporary pacman databases (gzip and zstd tar archives),
fake `pacman`/`paru`/`sudo`/`fzf` executables, and a real pty via `script` for
the confirmation flows.

Covered end to end:

- pacman names come from `pacman -Slq`; one row per name, and the preview shows
  the manager's own `pacman -Sii` stanza (`-Qi` for remove);
- pacman updates come from `pacman -Qu`; the manager's answer wins over the
  local sync DBs;
- the AUR list is used as given, `aur:<name>` forces the AUR build, and the
  preview runs the helper's `-Siia` stanza;
- the apt and dnf backends use their native candidate/update queries;
- install dry-run does not execute anything;
- install executes `pacman -S --needed --noconfirm -- <pkg>`;
- accepting with `y` in a pty runs the install;
- declining with `n` in a pty prints the decline message and invokes nothing;
- a non-interactive session without `--yes` exits with code 2;
- remove executes `pacman -R --noconfirm -- <pkg>`;
- only updatable packages are listed; specific and `--all` updates use the
  expected commands;
- the picker's `ALL` entry updates everything;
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

- The interactive UI requires a terminal. Without one, pass package names and
  use `--yes` (or use `list`/`search`/`cache` which are fully non-interactive).
- fzpm is not a dependency solver: it delegates to the package managers.
  Selecting a single pacman update is still a partial upgrade, and pacman's
  output may warn about it. Use `fzpm update --all` for a full upgrade.
- `pacman -R` removes only the selected packages, not orphaned dependencies.
- AUR packages have no local version/description index; the preview runs the
  AUR helper's `-Siia` (and therefore needs the network the helper needs).
  Without a helper or network access it prints the AUR package URL instead.
- apt and dnf are covered by fixture-based tests; real apt/dnf behavior is
  delegated to those managers. Flatpak system operations need root.
- Within one package manager there is one row per package identity. A name can
  still appear from two different managers (pacman and the AUR, for example);
  the preview identifies the manager. `aur:<name>` forces the AUR build when a
  name also exists in a repository.
- fzpm respects `DBPath` from `/etc/pacman.conf` but does not evaluate `Include`
  directives; use `FZPM_DB_PATH` if your configuration is unusual.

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
