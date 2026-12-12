# Packaging fzpm

fzpm is packaged for the package managers it drives. The two sides are
reviewed together: a backend without a package leaves users of that manager
unable to install fzpm, and a package without a backend ships a frontend that
cannot drive the manager it was installed with.

| Manager | Ecosystem | Packaging | Baseline |
| --- | --- | --- | --- |
| pacman | Arch Linux | `packaging/arch/PKGBUILD` | Rolling release, rustc >= 1.88, fzf >= 0.71 |
| AUR | Arch Linux | `packaging/arch/PKGBUILD` (stable), `packaging/aur/fzpm-git/PKGBUILD` (VCS) | Rolling release; paru or yay |
| apt | Debian, Ubuntu | `debian/` at the repository root | Debian unstable/sid, Ubuntu 26.10+ |
| dnf | Fedora | `packaging/fedora/fzpm.spec` | Fedora 43+ |
| flatpak | Flathub-compatible remotes | `packaging/flatpak/` | Freedesktop 25.08 + rust-stable, bundled fzf 0.75 |
| cargo | crates.io | `Cargo.toml` (crate package) | rustc >= 1.88; fzf >= 0.71 installed separately |

The release workflow builds the stable native packages from the `v<version>`
source tag with the distribution's Rust toolchain; `fzpm-git` is a VCS package
that tracks the repository and is built as a test, not attached to the
release. The packages require rustc 1.88+ and fzf 0.71+; Debian trixie and
Ubuntu 24.04 ship an older rustc and fzf, and Ubuntu 26.04 ships fzf 0.67, so
they are intentionally not listed as supported apt targets. Use Debian
unstable/sid or Ubuntu 26.10+ (or provide a newer fzf);
`debian/control` encodes both requirements as `rustc (>= 1.88)` and
`fzf (>= 0.71)`. `packaging/check-versions.sh` keeps the Arch and AUR
PKGBUILDs/`.SRCINFO`, the Fedora spec, the Debian changelog and the Flatpak
tag/metainfo release in step with `Cargo.toml`, and checks that the Flatpak's
bundled fzf tag matches the version it builds; the packaging test runs it, and
the release workflow runs it with the release tag.

## Assets installed by the native packages

- `fzpm` in `/usr/bin`
- `fzpm-install.desktop`, `fzpm-update.desktop`, `fzpm-remove.desktop`
- the `fzpm` icon under `hicolor/512x512/apps`
- the license and the README

`fzf` 0.71+ and the hicolor icon theme are hard runtime dependencies.
`xdg-terminal-exec` 0.13+ is an optional dependency used by the desktop
launchers to open the session's configured terminal; without it fzpm falls
back to common terminals. `pacman-contrib` (rootless update
checks), `paru`/`yay` (AUR) and `flatpak` are optional where they apply. The
apt and dnf backends are relevant on the distributions that ship those managers.

## Building each package

### Arch / AUR

```sh
cd packaging/arch
makepkg -si
```

The `fzpm-git` VCS package builds the same way from
`packaging/aur/fzpm-git`; it provides and conflicts with the stable package.

Copy `packaging/arch/PKGBUILD` and `.SRCINFO` into the AUR `fzpm` repository
after a release, or let the optional AUR publish job do it.
`packaging/aur/fzpm-git/` contains the `fzpm-git` AUR package and its generated
`.SRCINFO`.

The repository PKGBUILD keeps `sha256sums=('SKIP')` as a placeholder because
the release archive may not be public when the packaging merge lands. Once the
`v<version>` tag is reachable, run `packaging/update-checksums.sh`; it runs
`updpkgsums` (from `pacman-contrib`) and regenerates `.SRCINFO`. The AUR publish
job computes the checksum itself before pushing the stable package. The
packaging test builds the stable package from a local tree and passes
`--skipinteg`, so it does not depend on the archive URL; it also builds the
`fzpm-git` recipe from a temporary local Git repository so the VCS package is
exercised without touching the public repository. Before building either
recipe it compares the committed `.SRCINFO` with `makepkg --printsrcinfo`, so
the generated metadata cannot drift from the `PKGBUILD`.

### Debian / Ubuntu

```sh
dpkg-buildpackage -b -us -uc
sudo apt install ../fzpm_<version>-1_<arch>.deb
```

A local build with network access lets cargo fetch the locked dependencies.
Launchpad builders have no network access, so `packaging/publish/ppa.sh`
vendors the crates into the source package before uploading it. For a manual
offline build, generate the same tree with `packaging/vendor.sh` and build in
it; Debian archive inclusion additionally needs the usual `dh-cargo`/vendored
crate work.

### Fedora

```sh
spectool -g -R packaging/fedora/fzpm.spec   # needs rpmdevtools
rpmbuild -ba packaging/fedora/fzpm.spec
```

`spectool` downloads the release archive into `~/rpmbuild/SOURCES` under the
name the spec expects. The spec builds with cargo from the distribution and
runs the test suite. A manual build fetches the locked crates from crates.io;
the packaging workflow instead vendors them into the source RPM so the Copr
job can build offline. A Fedora/EPEL submission should use the
`rust2rpm`/vendored-crate workflow all the same.

### Flatpak

```sh
flatpak-builder --user --install --force-clean \
    --install-deps-from=flathub build-dir \
    packaging/flatpak/io.github.j_stechmann.fzpm.yml
```

`packaging/flatpak/cargo-sources.json` is generated from `Cargo.lock` with
`flatpak-cargo-generator` from
[flatpak-builder-tools](https://github.com/flatpak/flatpak-builder-tools) and
committed. Regenerate it whenever the lock file changes:

```sh
python3 flatpak-cargo-generator.py Cargo.lock \
    -o packaging/flatpak/cargo-sources.json
```

The generator writes the Cargo source-replacement file as `cargo/config`. The
committed list uses `cargo/config.toml`, which newer Cargo prefers; rename the
inline entry after regenerating if your generator still emits the legacy name.

`packaging/flatpak/fzf-sources.json` and `modules.txt` vendor fzf's Go modules
the same way, using `flatpak-go-mod` from the same tools repository. They are
checked in so the module build needs no network access and does not ship a
prebuilt fzf binary. Regenerate both when bumping fzf:

```sh
flatpak-go-mod ./fzf
# copy the generated source list to packaging/flatpak/fzf-sources.json and
# modules.txt next to it
```

The Flatpak is a documented exception to the backend/packaging rule. A
sandbox cannot run the host's pacman, apt or dnf, or read their databases
without fragile host-spawn wrappers, so the manifest sets
`FZPM_BACKENDS=flatpak` and reaches the host's Flatpak installation through
`flatpak-spawn --host flatpak` (or the host `sudo` for system actions). It
also bundles fzf so the picker and its preview stay inside the sandbox. For
full multi-manager support, use the native package; run the Flatpak from a
terminal:

```sh
flatpak run io.github.j_stechmann.fzpm install
flatpak run io.github.j_stechmann.fzpm update
flatpak run io.github.j_stechmann.fzpm remove
```

The app ID is `io.github.j_stechmann.fzpm`. Flathub's code-hosting convention
maps the underscore back to the hyphen in the `j-stechmann` GitHub account, so
the linter computes `https://github.com/j-stechmann/fzpm`. The repository must
be public before Flathub can verify the ID; the Flathub publish script refuses
to run while it is private.

System-scope Flatpak actions go through the host `sudo`, which the wrapper in
the manifest invokes.

### crates.io

The crate is published to crates.io as `fzpm`, so it can be installed with:

```sh
cargo install --locked fzpm
```

`cargo install` builds and installs only the `fzpm` binary into Cargo's bin
directory. fzf 0.71 or newer must already be installed, and the desktop
launchers and the icon are not installed. `cargo install --locked --path .`
builds the same binary from a checkout.

`Cargo.toml` lists the directories that stay out of the crate package. The
package carries `src/`, the manifests, the README and the license; the release
archive and the native packages use the full tree.

crates.io is the second documented exception to the backend/packaging rule.
fzpm has no cargo backend because cargo keeps no local database of available
packages and updates for a backend to list and plan against. The crate is a
way to install fzpm, not a manager it can drive.

The crates.io publish job runs `cargo publish --locked` from the release tag
when `CARGO_REGISTRY_TOKEN` is set. Without the secret, publish the tagged
commit by hand:

```sh
git checkout v<version>
cargo publish --locked
```

## CI and releases

`.github/workflows/packaging.yml` runs `tests/packaging.sh` for changes under
`packaging/`, `debian/`, `assets/`, `Cargo.toml`, `Cargo.lock`, `LICENSE`,
`README.md`, `src/`, `tests/packaging.sh`, `tests/packaging/` or the workflow
itself. On a published GitHub Release it builds every target from the release
tag and attaches the built `.pkg.tar.zst`, `.crate`, `.deb` (with
`.changes`/`.buildinfo`), `.rpm` (with `.src.rpm`) and `.flatpak` artifacts to
the release. The `fzpm-git` VCS package is built as a test but is not a release
artifact; on a release its failure remains visible without blocking the other
packages from being attached. The `publish` job is gated on
`release: published`; branches, pull requests and manual runs never publish.

The local `tests/packaging.sh` accepts `FZPM_PACKAGING_ARTIFACTS=DIR` to write
each target's artifacts to `DIR/<target>/`, including the `fzpm-git` package
for local inspection. The workflow sets this automatically and uploads only
the release packages.

The workflow also has optional jobs for crates.io, the AUR, Copr, a Launchpad
PPA and a Flathub PR. Each publish step is skipped when its secrets are absent,
so a release stays green before those accounts are configured; the GitHub
Release assets are always attached. Until the external repositories are
configured, use the release assets or build from the recipes above.

## Publishing secrets

External publishing is optional and secret-gated. Never commit these values;
add them under **Settings → Secrets and variables → Actions**.

| Secret | Used by | Value |
| --- | --- | --- |
| `AUR_SSH_PRIVATE_KEY` | AUR | OpenSSH private key that may push the `fzpm` package on `aur.archlinux.org` |
| `COPR_CONFIG` | Copr | Contents of `~/.config/copr` (username, login, token, Copr URL) |
| `COPR_PROJECT` | Copr | Copr project name, for example `fzpm` or `owner/fzpm` |
| `PPA_GPG_PRIVATE_KEY` | Launchpad PPA | ASCII-armored, passphrase-less private key registered with Launchpad |
| `PPA_GPG_KEY_ID` | Launchpad PPA | Key ID or fingerprint of the signing key |
| `PPA_TARGET` | Launchpad PPA | `dput` target, for example `ppa:user/fzpm` |
| `PPA_SERIES` | Launchpad PPA | Ubuntu series for the changelog, for example `stonking` (26.10) |
| `FLATHUB_TOKEN` | Flathub | GitHub token that can fork the Flathub app repository and open a pull request |
| `FLATHUB_REPO` | Flathub | Optional; defaults to `flathub/io.github.j_stechmann.fzpm` |
| `CARGO_REGISTRY_TOKEN` | crates.io | crates.io API token that may publish the `fzpm` crate |

Prerequisites and behavior:

- The source repository must be publicly reachable. AUR downloads the
  `v<version>` archive and Flathub fetches the git source anonymously, so a
  private repository cannot serve those source packages; the AUR and Flathub
  jobs fail early with an explanatory message instead of publishing a recipe
  that cannot be built.
- The AUR `fzpm` package must already exist. The job computes the checksum of
  the `v<version>` archive, updates `PKGBUILD`/`.SRCINFO`, and pushes only when
  the contents changed.
- The Copr project must already exist. The job downloads the Fedora source RPM
  from the release build and submits it with `copr-cli` in a disposable Fedora
  container.
- The Launchpad PPA and the signing key must already exist. The job builds a
  signed source package from the tag and uploads it with `dput`. A
  passphrase-less key is required because the build cannot prompt. Set
  `PPA_SERIES` to an Ubuntu series whose rustc meets the 1.88 MSRV and whose
  fzf meets the 0.71 minimum (26.10 / `stonking` or newer; 26.04 ships fzf
  0.67).
- The Flathub app repository must already exist and use a YAML manifest. The
  job forks it, pins the release tag and commit in the manifest, updates the
  Cargo and fzf source lists and the metainfo, and opens or updates a pull
  request. It never pushes directly to Flathub.
- A crates.io version cannot be replaced or removed once it is published; it
  can only be yanked. The job publishes from the release tag with
  `cargo publish --locked` and skips a version that is already on crates.io,
  so a repeated release run does not fail.
- Missing secrets skip the corresponding publish steps; the release and its
  GitHub assets still succeed. The Flathub step also skips when the app
  repository does not exist yet; the AUR package, Copr project and PPA are
  expected to exist once their secrets are configured.

## Adding a backend or a package

Backends and packaging are added together:

- **New backend** (a package manager fzpm can drive): add packaging under
  `packaging/` or `debian/` for that manager's ecosystem, install the same
  binary and desktop assets, and add the matching package-build test.
- **New packaging** (a manager fzpm can be installed with): add the matching
  backend, or document why the package cannot drive that manager. The Flatpak
  sandbox and the crates.io crate are the documented exceptions.

A pull request that adds only one half is incomplete. Update the table above,
the backend table in `README.md`, `CONTRIBUTING.md`, and the packaging layer
in `tests/README.md` in the same change.

## Release checklist

1. Bump the version in `Cargo.toml` and `Cargo.lock`; update `pkgver` in
   `packaging/arch/PKGBUILD` and `packaging/aur/fzpm-git/PKGBUILD`, then
   regenerate both `.SRCINFO` files with `makepkg --printsrcinfo`. Bump
   `Version` in `packaging/fedora/fzpm.spec` and add a matching `%changelog`
   entry; add a `debian/changelog` entry. Update the `tag` in the Flatpak
   manifest and the `<releases>` entry in its metainfo, and regenerate
   `cargo-sources.json` if the lock file changed.
2. Run `packaging/check-versions.sh` and `tests/packaging.sh` (or the full
   `tests/suite.sh`) and attach the evidence to the pull request.
3. Merge the release branch into `master`, create the annotated `v<version>`
   tag there, and publish the GitHub Release from that tag as described in
   `CONTRIBUTING.md`. The packaging workflow builds the release and attaches
   the package artifacts; the Flathub publish job adds the release commit to
   the manifest it opens.
4. Once the tag is reachable, optionally run
   `packaging/update-checksums.sh` to refresh the committed Arch checksum and
   both `.SRCINFO` files (`packaging/arch/.SRCINFO` and
   `packaging/aur/fzpm-git/.SRCINFO`). The stable recipe may keep
   `sha256sums=('SKIP')` in the main repository; the AUR publish job computes
   and writes the archive checksum before pushing the stable package when it is
   configured. The `fzpm-git` `pkgver()` derives the built version from
   `Cargo.toml` and the git history; its `pkgver` variable and `.SRCINFO`
   still carry the release version so `check-versions.sh` keeps them in step.
5. Optional: configure the publishing secrets below. Without them the
   crates.io, AUR, Copr, PPA and Flathub publish steps skip and the release
   still succeeds; publish the crate by hand as described above so that
   `cargo install fzpm` installs the released version.
