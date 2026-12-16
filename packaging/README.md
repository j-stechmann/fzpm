# Packaging fzpm

fzpm is packaged for the package managers it drives. The two sides are
reviewed together: a backend without a package leaves users of that manager
unable to install fzpm, and a package without a backend ships a frontend that
cannot drive the manager it was installed with. The flatpak backend and the
crate package are the documented exceptions; they are explained under
"Adding a backend or a package" below.

| Manager | Ecosystem | Packaging | Baseline |
| --- | --- | --- | --- |
| pacman | Arch Linux | `packaging/arch/PKGBUILD` | Rolling release, rustc >= 1.88, fzf >= 0.71 |
| AUR | Arch Linux | `packaging/arch/PKGBUILD` (stable), `packaging/aur/fzpm-git/PKGBUILD` (VCS) | Rolling release; paru or yay |
| apt | Debian, Ubuntu | `debian/` at the repository root | Debian unstable/sid, Ubuntu 26.10+ |
| dnf | Fedora | `packaging/fedora/fzpm.spec` | Fedora 43+ |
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
PKGBUILDs/`.SRCINFO`, the Fedora spec and the Debian changelog in step with
`Cargo.toml`; the packaging test runs it, and the release workflow runs it
with the release tag.

## Assets installed by the native packages

- `fzpm` in `/usr/bin`
- `fzpm-install.desktop`, `fzpm-update.desktop`, `fzpm-remove.desktop`
- the `fzpm` icon under `hicolor/512x512/apps`
- the license, the README and `CHANGELOG.md`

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

The repository PKGBUILD carries the SHA-256 checksum of the release archive.
The checksum can only be recorded once the `v<version>` tag is public, so a
version bump puts the `sha256sums=('SKIP')` placeholder back and
`packaging/update-checksums.sh` replaces it after the tag exists; it runs
`updpkgsums` (from `pacman-contrib`) and regenerates `.SRCINFO`. The AUR publish
job computes the checksum itself before pushing the stable package. The
packaging test builds the stable package from a local tree and passes
`--skipinteg`, so the build does not depend on the archive URL. When a checksum
is recorded, the test downloads the release archive and checks that the
recorded checksum matches it. The test also builds the `fzpm-git` recipe from a
temporary local Git repository so the VCS package is exercised without touching
the public repository. Before building either recipe it compares the committed
`.SRCINFO` with `makepkg --printsrcinfo`, so the generated metadata cannot
drift from the `PKGBUILD`.

### Debian / Ubuntu

```sh
dpkg-buildpackage -b -us -uc
sudo apt install ../fzpm_<version>-1_<arch>.deb
```

The Debian package installs the upstream changelog as
`/usr/share/doc/fzpm/changelog.gz`, as Debian policy expects, alongside
`changelog.Debian.gz` for `debian/changelog`.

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
package carries `src/`, the manifests, the license and the top-level
documentation files such as the README and `CHANGELOG.md`; the release archive
and the native packages use the full tree.

The crate is a documented exception to the backend/packaging rule. fzpm has
no cargo backend because cargo keeps no local database of available packages
and updates for a backend to list and plan against. The crate is a way to
install fzpm, not a manager it can drive.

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
`CHANGELOG.md`, `tests/packaging.sh`, `tests/packaging/` or the workflow
itself. On a published GitHub Release it builds every target from the release
tag and attaches the built `.pkg.tar.zst`, `.crate`, `.deb` (with
`.changes`/`.buildinfo`) and `.rpm` (with `.src.rpm`) artifacts to
the release. The `fzpm-git` VCS package is built as a test but is not a release
artifact; on a release its failure remains visible without blocking the other
packages from being attached. The `publish` job is gated on
`release: published`; branches, pull requests and manual runs never publish.

The local `tests/packaging.sh` accepts `FZPM_PACKAGING_ARTIFACTS=DIR` to write
each target's artifacts to `DIR/<target>/`, including the `fzpm-git` package
for local inspection. The workflow sets this automatically and uploads only
the release packages.

The workflow also has optional jobs for crates.io, the AUR, Copr and a
Launchpad PPA. Each publish step is skipped when its secrets are absent,
so a release stays green before those accounts are configured; the GitHub
Release assets are always attached. Until the external repositories are
configured, use the release assets or build from the recipes above.

## Publishing secrets

External publishing is optional and secret-gated. Never commit these values;
add them under **Settings → Secrets and variables → Actions**.

Each secret is handed only to the step that uses it, and every third-party
action is pinned to a full commit hash, so no other step or action in a job is
given a secret. Pull request runs do not receive secrets either: GitHub
withholds them from a workflow that a pull request from a fork triggers, and
the jobs that read a secret run only for a published release, so a pull
request from a branch of this repository reaches none of them.

| Secret | Used by | Value |
| --- | --- | --- |
| `AUR_SSH_PRIVATE_KEY` | AUR | OpenSSH private key that may push the `fzpm` package on `aur.archlinux.org` |
| `COPR_CONFIG` | Copr | Contents of `~/.config/copr` (username, login, token, Copr URL) |
| `COPR_PROJECT` | Copr | Copr project name, for example `fzpm` or `owner/fzpm` |
| `PPA_GPG_PRIVATE_KEY` | Launchpad PPA | ASCII-armored, passphrase-less private key registered with Launchpad |
| `PPA_GPG_KEY_ID` | Launchpad PPA | Key ID or fingerprint of the signing key |
| `PPA_TARGET` | Launchpad PPA | `dput` target, for example `ppa:user/fzpm` |
| `PPA_SERIES` | Launchpad PPA | Ubuntu series for the changelog, for example `stonking` (26.10) |
| `CARGO_REGISTRY_TOKEN` | crates.io | crates.io API token that may publish the `fzpm` crate |

Prerequisites and behavior:

- The source repository must be publicly reachable. The AUR job downloads
  the `v<version>` archive anonymously, so a private repository cannot serve
  that source package; the job fails early with an explanatory message instead
  of publishing a recipe that cannot be built.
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
- A crates.io version cannot be replaced or removed once it is published; it
  can only be yanked. The job publishes from the release tag with
  `cargo publish --locked` and skips a version that is already on crates.io,
  so a repeated release run does not fail.
- Missing secrets skip the corresponding publish steps; the release and its
  GitHub assets still succeed. The AUR package, Copr project and PPA are
  expected to exist once their secrets are configured.

## Adding a backend or a package

Backends and packaging are added together:

- **New backend** (a package manager fzpm can drive): add packaging under
  `packaging/` or `debian/` for that manager's ecosystem, install the same
  binary and desktop assets, and add the matching package-build test.
- **New packaging** (a manager fzpm can be installed with): add the matching
  backend, or document why the package cannot drive that manager.

Two exceptions are documented instead of being filled in:

- The flatpak backend has no package. A sandboxed fzpm could not drive the
  host's pacman, apt or dnf; it could only reach the host's Flatpak
  installation through host-spawn wrappers. The native packages and the crate
  install the backend instead.
- The crate package has no cargo backend, for the reason given under
  crates.io above.

A pull request that adds only one half is incomplete. Update the table above,
the backend table in `README.md`, `CONTRIBUTING.md`, and the packaging layer
in `tests/README.md` in the same change.

## Release checklist

1. Bump the version in `Cargo.toml` and `Cargo.lock`; update `pkgver` in
   `packaging/arch/PKGBUILD` and `packaging/aur/fzpm-git/PKGBUILD`, put the
   `sha256sums=('SKIP')` placeholder back in `packaging/arch/PKGBUILD`, then
   regenerate both `.SRCINFO` files with `makepkg --printsrcinfo`. Bump
   `Version` in `packaging/fedora/fzpm.spec` and add a matching `%changelog`
   entry; add a `debian/changelog` entry. In `CHANGELOG.md`, move the
   `Unreleased` entries into a new `## [<version>] - <YYYY-MM-DD>` section,
   leave a fresh empty `Unreleased` section, add the new version's reference
   link, and point `[Unreleased]` at `HEAD`.
2. Run `packaging/check-versions.sh` and `tests/packaging.sh` (or the full
   `tests/suite.sh`) and attach the evidence to the pull request.
3. Merge the release branch into `master`, create the annotated `v<version>`
   tag there, and publish the GitHub Release from that tag as described in
   `CONTRIBUTING.md`, using the version's `CHANGELOG.md` section as the source
   of the release notes. The packaging workflow builds the release and attaches
   the package artifacts.
4. Once the tag is reachable, run `packaging/update-checksums.sh` to record
   the checksum of the release archive in `packaging/arch/PKGBUILD`, and
   merge that change into `develop`. The script also regenerates both
   `.SRCINFO` files: `packaging/arch/.SRCINFO` carries the checksum, and
   `packaging/aur/fzpm-git/.SRCINFO` keeps `SKIP` because it is a VCS recipe.
   The AUR publish job computes and writes the archive checksum before pushing
   the stable package when it is configured. The `fzpm-git` `pkgver()` derives
   the built version from `Cargo.toml` and the git history; its `pkgver`
   variable and `.SRCINFO` still carry the release version so
   `check-versions.sh` keeps them in step.
5. Optional: configure the publishing secrets below. Without them the
   crates.io, AUR, Copr and PPA publish steps skip and the release still
   succeeds; publish the crate by hand as described above so that
   `cargo install fzpm` installs the released version.
