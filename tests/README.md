# fzpm test suite

The suite has nine layers, each runnable on its own:

| Layer | Command | What it covers |
| --- | --- | --- |
| Unit | `cargo test --locked --lib` | Parsers, cache records, formatting, error/output helpers |
| End-to-end | `cargo test --locked --all-targets` | Every CLI command, backend, picker path and error code, using fake package managers and fake fzf |
| Contract | `cargo test --locked --test contract` | JSON action/error/cache shapes, record/index round-trips and the exit-code matrix |
| Fuzz regression | `cargo test --locked --test fuzz_regressions` | Deterministic random inputs against every parser (always on) |
| Coverage | `tests/coverage.sh` | LLVM line/region coverage summary (run in parallel) |
| Coverage-guided fuzzing | `tests/fuzz.sh` | libFuzzer targets for every untrusted input format (run in parallel) |
| Distro E2E | `tests/podman/run.sh` | Real pacman, apt (Debian/Ubuntu) and dnf on ephemeral Podman containers, plus the in-binary terminal launcher for every supported terminal (run in parallel) |
| Visual UX | `tests/visual/run.sh` | Drives the real picker on Arch, Debian sid, Ubuntu 26.10 and Fedora; captures layout, preview, colors, search, confirmation and cancellation (run in parallel) |
| Packaging | `tests/packaging.sh` | Builds and installs the native Arch, AUR `fzpm-git`, Debian/Ubuntu and Fedora packages in containers, installs the crate package with cargo, and builds and runs the Flatpak in its sandbox |

## Run everything locally

```sh
FZPM_FUZZ_SECONDS=600 tests/suite.sh
```

`tests/suite.sh` runs the formatting, lint and
`cargo test --locked --all-targets` phases in order, then runs coverage,
fuzzing, the Podman matrix, the visual UX matrix and the packaging builds
concurrently (each layer already has its own build tree). It prints a summary
and exits non-zero if any layer failed; logs go to
`target/suite-logs/`. Use `FZPM_SUITE_PARALLEL=0` to serialize the layers, or
run a single layer:

```sh
tests/coverage.sh
tests/fuzz.sh                  # needs cargo-fuzz on a nightly toolchain
tests/podman/run.sh            # needs podman and network access
tests/visual/run.sh            # needs cargo + the x86_64-unknown-linux-gnu target, podman and network access
tests/packaging.sh             # needs podman and network access
```

`tests/fuzz.sh`, `tests/podman/run.sh`, `tests/visual/run.sh` and
`tests/packaging.sh` share their scaffolding through `tests/lib/matrix.sh`
(slugging, image pulls, static builds, summaries and failure tails) and never
install tools on the host. The Podman and visual
runners build a statically linked fzpm binary so the same artifact runs on
older glibc distros; package installs happen only inside the disposable
containers. The runners execute their targets concurrently and accept a jobs
cap (`FZPM_FUZZ_JOBS`, `FZPM_PODMAN_JOBS`, `FZPM_VISUAL_JOBS`,
`FZPM_PACKAGING_JOBS`).

`.github/workflows/ci.yml` runs the Podman and visual matrices on the same
pull requests and branch pushes as the Rust checks, installs Podman on the
runner, and uploads `target/podman-logs/` and the visual logs and captures as
workflow artifacts. The Rust toolchain and cargo cache come from the
`.github/actions/rust-setup` composite action, so the fmt/clippy/test/MSRV jobs
share one setup definition. Coverage and fuzzing remain local-only because
they need LLVM tooling and nightly `cargo-fuzz`.

## Fuzzing

`fuzz/fuzz_targets` contains libFuzzer harnesses for:

- pacman `desc` files, `-Qu`/`checkupdates` output, and gzip/zstd/plain-tar
  sync databases;
- apt control-file stanzas, candidate lists and upgradable rows;
- dnf repoquery and check-update output (including dnf5's tab rules);
- AUR helper lists/updates and Flatpak list/remote-ls output;
- cache records, index lines and metadata JSON;
- the clap command line and the small formatting/quoting helpers.

Committed seeds live in `fuzz/corpus/<target>/`; generated inputs and crash
artifacts stay under `target/` and `fuzz/artifacts/` (git-ignored).

Run one target longer:

```sh
FZPM_FUZZ_SECONDS=300 FZPM_FUZZ_TARGETS=fuzz_pacman_db tests/fuzz.sh
```

Targets run concurrently, one per CPU by default. Set `FZPM_FUZZ_JOBS` to cap
the number of simultaneous fuzzers, for example `FZPM_FUZZ_JOBS=4`. Each
target's output goes to `target/fuzz-logs/<target>.log`, and a failure makes
the script exit non-zero after all running targets finish.

## Coverage

`tests/coverage.sh` instruments the whole test suite with LLVM coverage and
prints a per-file summary. Set `FZPM_COVERAGE_SHOW=1` to also write an
annotated report to `target/coverage/annotated.txt`.

The suite intentionally exercises both success and failure paths. Some code
(such as the unreachable "no matching packages" branch after explicit-name
synthesis) is defensive and not covered by design.

## Adding tests

- Put end-to-end scenarios in the matching module under `tests/e2e/` (`cli`,
  `cache`, `backends`, `picker`, `preview` or `signals`); shared fixtures live
  in `tests/e2e/main.rs` and `tests/common/mod.rs`.
- Put JSON, exit-code or on-disk record contracts in `tests/contract.rs`.
- Add parser cases to `tests/fuzz_regressions.rs` as well as the matching
  libFuzzer target so regressions fail normal CI without requiring nightly.
- Add a distro to `tests/podman/run.sh` with
  `FZPM_PODMAN_DISTROS="..."` and teach `tests/podman/container-test.sh` how
  to detect its package manager and preview stanza.
- Add the same distro to the visual matrix by adding it to the default
  `distros` list in `tests/visual/run.sh` (`FZPM_VISUAL_DISTROS` is only a
  one-off override), teach `tests/visual/container-test.sh` how to install its
  `fzf`/`tmux` and set its `MANAGER`, `KNOWN`, `PREVIEW_RE`, `ALL_PRESENT` and
  `ALL_ABSENT` case variables, and keep the matrix in
  `tests/visual/README.md` in sync.
- Add a packaging target to `tests/packaging.sh` with
  `FZPM_PACKAGING_TARGETS="..."` and teach the target script how to build and
  install that ecosystem's package. Every new backend and every new package
  must keep this matrix in sync with `packaging/README.md`.

## Visual UX

`tests/visual/run.sh` runs the same static binary on Arch Linux, Debian sid,
Ubuntu 26.10 and Fedora, installs each distro's own `fzf` and `tmux`, and drives
the real picker through a pty. It checks the full-screen layout, name-only
list, below-the-list preview with the manager's stanza, bottom key-hint label,
inherited `FZF_DEFAULT_OPTS` foreground color, search and no-match states, `alt-p`
preview toggling, the confirmation table, cancellation exit codes, the update
`ALL` card, and an 80x24 terminal. Plain-text and ANSI screen captures are
written to `target/visual-artifacts/<slug>/` (for example
`target/visual-artifacts/archlinux_latest/`); see `tests/visual/README.md` for
the matrix and the slug rule. The update view is synthesized from the
available view only when a fresh container has no real updates and none of the
three refreshes reported a backend error or a rootless metadata fallback, so
the `ALL` layout is always exercised without masking a failure.

## Packaging

`tests/packaging.sh` first runs `packaging/check-versions.sh`, then builds each
package from the working tree in its native Podman image. The native packages
are installed and the layer checks that `fzpm --version`, the desktop
launchers, the icon, the README and the license are present (in the package or
the installed tree; the Arch and Debian container images exclude
`/usr/share/doc`), that each package declares its runtime dependencies
(including `fzf >= 0.71` and the hicolor icon theme), that the distro's fzf
meets that minimum, and that
each Arch recipe's committed `.SRCINFO` matches `makepkg --printsrcinfo`. The
Arch build runs `makepkg` as an unprivileged builder; the AUR target builds the
`fzpm-git` recipe from a temporary local Git repository; Debian and Fedora
build with `dpkg-buildpackage` and `rpmbuild`, with the Fedora source RPM
carrying vendored crates for offline Copr builds. The Flatpak target uses
`flatpak-builder`, runs the sandboxed binary and the bundled fzf, exercises the
host wrappers, and checks the wrappers, licenses and metadata. Because the
Flatpak only drives the host Flatpak installation, it is not installed and is
not asked to plan a host-manager action. The `crates` target packages the
crate with `cargo package`, checks that it contains the sources, manifests,
README and license and none of the test, fuzzing, packaging or workflow
directories, and installs the packaged sources with `cargo install`. Package
recipes run their own test phase by default; this layer disables it with
`--nocheck`/`nocheck` because the unit and end-to-end layers already exercise
the same tests.

The matrix is `arch aur crates debian fedora flatpak` by default. The `debian`
target uses Debian sid; the Launchpad PPA job builds the same `debian/`
packaging against the configured Ubuntu series (26.10+). Select a subset with
`FZPM_PACKAGING_TARGETS`, and cap concurrency with `FZPM_PACKAGING_JOBS`. The
Flatpak SDK is cached under `target/packaging-cache/` so repeated runs do not
download it again. Set `FZPM_PACKAGING_FLATPAK=0` to skip the Flatpak target
when no Flathub access is available. The Flatpak target runs
`flatpak-builder` in a disposable privileged container because building a
Flatpak needs a nested sandbox.

`.github/workflows/packaging.yml` runs this layer for changes under
`packaging/`, `debian/`, `assets/`, `Cargo.toml`, `Cargo.lock`, `LICENSE`,
`README.md`, `src/`, `tests/packaging.sh`, `tests/packaging/` or the workflow
itself, and attaches the built packages to a published GitHub Release. It never
publishes from a branch or pull request. Set `FZPM_PACKAGING_ARTIFACTS=DIR` to
write the artifacts to `DIR/<target>/` locally.
