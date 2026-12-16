# Contributing to fzpm

Thanks for improving fzpm. These guidelines are mandatory for every change:
they keep the history reviewable, the test suite trustworthy, and the CLI
predictable for users and scripts.

## Before you start

You need:

- a Rust toolchain (1.88 or newer);
- `podman` and network access for the distro matrix and live installs;
- `cargo-fuzz` on a nightly toolchain for coverage-guided fuzzing;
- `llvm-tools` (`llvm-profdata` and `llvm-cov`) for the coverage report.

If a prerequisite is missing, set it up first. Skipping a test layer is not an
acceptable shortcut.

New files that contain code or shell scripts start with an
`SPDX-License-Identifier: GPL-2.0-only` header, matching the rest of the
repository.

## Git flow

This repository follows the classic Git flow model:

| Branch | Purpose |
| --- | --- |
| `master` | Production branch. Always release-ready; versions are published as GitHub Releases. |
| `develop` | Integration branch. All finished work lands here first. |
| `feature/<slug>` | A single feature or refactor, branched from `develop`. |
| `release/<version>` | Release stabilization, branched from `develop`. |
| `hotfix/<version>` | Urgent production fix, branched from `master`. |

> `master` is this repository's production branch, equivalent to `main` in the
> canonical model. Do not rename it without coordinating with maintainers.

The flow:

1. Branch a feature from `develop`:
   ```sh
   git switch develop
   git pull --ff-only
   git switch -c feature/short-description
   ```
2. Keep the branch focused. Rebase on `develop` and clean up your own commits
   before review; never force-push a shared branch.
3. Open a pull request into `develop`. Wait for an independent review (see
   below) and for the full suite and CI to pass.
4. Merge with `--no-ff` so the branch remains visible in history, then delete
   the feature branch.
5. For a release, branch `release/<version>` from `develop`, finish testing and
   version bumps there, merge into `master`, create the annotated `v<version>`
   tag there, publish the GitHub Release, and merge the release branch back into
   `develop`.
6. For a hotfix, branch `hotfix/<version>` from `master`, bump the patch version
   there, merge into `master`, publish a GitHub Release, and merge it back into
   `develop`.

Publishing the GitHub Release triggers the packaging workflow, which builds
the release tag and attaches the package artifacts to the release. Publishing
never happens from a branch or pull request. External crates.io, AUR, Copr and
PPA publishing runs only when the matching repository secrets are
configured; missing secrets skip those steps without failing the release.

Commit messages use a short imperative subject line, followed by a body that
explains **why** the change is needed. Reference the issue or pull request when
one exists.

## Versioning and releases

A version exists only when it is published as a GitHub Release. The release
carries the annotated `v<version>` tag and the notes users read; pushing a tag
by itself is not a release and must not be treated as one.

- Keep `Cargo.toml` and the release tag in agreement: version `0.1.0` is
  released as `v0.1.0`.
- Create the tag on the merge commit on `master`, then publish the GitHub
  Release from that tag.
- Record every notable change in `CHANGELOG.md` following
  [Keep a Changelog](https://keepachangelog.com/en/2.0.0/). Keep the newest
  entries under `Unreleased`; at release time move them into the version
  section with that release's date, leave a fresh `Unreleased` section, add the
  new version's reference link, and point `[Unreleased]` at `HEAD`.
- Write the release notes from the version's `CHANGELOG.md` section, around
  user-visible changes, breaking changes and anything users must do to upgrade.
- Never move or delete a published release tag. Publish a new patch release
  instead.

## Run the whole suite before every commit

Every commit must be made with the complete suite passing on your machine.
Do not rely on CI to discover failures first. Run:

```sh
FZPM_FUZZ_SECONDS=600 tests/suite.sh
```

`tests/suite.sh` runs `cargo fmt --check`, `cargo clippy --locked` and
`cargo test --locked --all-targets` first, then runs coverage, fuzzing, the
Podman matrix, the visual UX matrix and the packaging builds concurrently
because each uses its own build tree. A failing layer does not stop the
others; the summary and the exit code appear once all layers have finished,
with per-layer logs in `target/suite-logs/`. Set `FZPM_SUITE_PARALLEL=0` to run
the layers one after another, or `FZPM_SUITE_JOBS` to cap concurrency. The
individual commands still work when you only need one layer.

CI runs formatting, clippy, tests, the declared 1.88 MSRV, the Podman distro
matrix and the visual UX matrix on pull requests and branch pushes targeting
`develop`, `master`, `release/**` or `hotfix/**`. The packaging workflow also
builds every package for changes under `packaging/`, `debian/`, `assets/`,
`Cargo.toml`, `Cargo.lock`, `LICENSE`, `CHANGELOG.md`, `tests/packaging.sh`,
`tests/packaging/` or the workflow itself, and attaches the built packages to
a published GitHub Release. It never publishes from a branch or pull request.
Coverage needs LLVM tools and fuzzing needs `cargo-fuzz` on nightly; those two
layers stay local, so the suite evidence in the pull request is how reviewers
verify them. The Podman and visual matrices need containers and network
access; CI installs Podman, runs both matrices, and uploads their logs and
screen captures. The visual runner builds its static binary with the
`x86_64-unknown-linux-gnu` target, which CI installs for that job. The Rust
toolchain and cargo-cache setup is shared through
`.github/actions/rust-setup`; keep the toolchain refs and cache behavior there.
Third-party actions are pinned to full commit hashes there and in the
workflows, with the version in a comment after the hash. To update one, pin
the new commit and update that comment.

Notes on the maximum-effort configuration:

- **Podman:** leave `FZPM_PODMAN_DISTROS` unset so all four images run (Arch
  Linux, Debian, Ubuntu and Fedora), and keep `FZPM_PODMAN_LIVE=1` (the
  default) so real install/remove checks execute inside the containers.
  Distros run concurrently; set `FZPM_PODMAN_JOBS` to cap that. Per-distro
  logs are written to `target/podman-logs/`.
- **Visual UX:** leave `FZPM_VISUAL_DISTROS` unset so the supported Arch,
  Debian sid, Ubuntu 26.10 and Fedora images run, each with its own `fzf` and
  package manager. Screen captures are written to
  `target/visual-artifacts/<slug>/` (for example `archlinux_latest/`);
  per-distro logs go to `target/visual-logs/<slug>.log`. Set
  `FZPM_VISUAL_JOBS` to cap concurrency.
- **Packaging:** `tests/packaging.sh` builds and installs the native Arch, AUR
  `fzpm-git`, Debian/Ubuntu and Fedora packages and the crate package. Logs
  are written to `target/packaging-logs/`.
- **Fuzzing:** `FZPM_FUZZ_SECONDS=600` runs each libFuzzer target for ten
  minutes. Every target runs in its own process, all at once (one per CPU by
  default, capped by the number of targets); set `FZPM_FUZZ_JOBS` to reduce
  that parallelism. This is the required pre-commit run; a shorter smoke run
  does not satisfy the gate.
- **Coverage:** `tests/coverage.sh` must complete without errors. Investigate
  any unexplained drop in coverage rather than lowering expectations.

Include the command summary and any relevant log paths in the pull request.
`tests/README.md`, `tests/podman/README.md` and `tests/visual/README.md`
describe the layers and their prerequisites.

## Tests must be updated or extended with every change

A change is not complete without tests that would fail without it:

- New or changed behavior: add or extend coverage in `tests/cli.rs` or the
  matching `tests/e2e/` module (`cli`, `cache`, `backends`, `picker`, `preview`
  or `signals`). JSON shapes, exit codes and record/index formats belong in
  `tests/contract.rs`.
- Parser or untrusted-input changes: add a fixture, a deterministic case in
  `tests/fuzz_regressions.rs`, and the matching libFuzzer target plus a seed in
  `fuzz/corpus/`.
- Bug fixes: add a regression test that fails before the fix.
- Backend or distro behavior: extend `tests/podman/container-test.sh` and, when
  needed, the matrix in `tests/podman/run.sh`; update the visual matrix in
  `tests/visual/container-test.sh` and `tests/visual/run.sh` when the
  interactive UI or a supported distro image changes. Cross-runner
  scaffolding belongs in `tests/lib/matrix.sh`, not a fourth copy.
- Packaging changes: extend `tests/packaging.sh` and the matrix in
  `packaging/README.md`; a native package must build and install in its native
  container and the crate package must build and install with cargo.
- User-visible behavior, flags, environment variables, or output: update the
  relevant section of `README.md`.

Do not submit a change that only adjusts tests to match a bug.

## Backends and packaging are one change

fzpm promises that it can drive every package manager it is packaged for, and
that users of every manager it drives can install it with that manager. Treat
a backend and its packaging as a single unit:

- **Adding a backend** (a package manager fzpm can drive) also means adding
  packaging under `packaging/` (or `debian/`), installing the binary and the
  desktop assets, and adding the matching package-build test. Name the
  package manager in the table in `packaging/README.md`.
- **Adding packaging** (a manager fzpm can be installed with) also means
  adding the matching backend, so a packaged fzpm can always drive the
  manager it was installed with.
- If a manager genuinely cannot be packaged for, or the package cannot drive
  the manager, document the limitation in `packaging/README.md` and in the
  backend table in `README.md` instead of adding a partial package. The
  flatpak backend and the crate package are the documented exceptions: the
  flatpak backend has no package because a sandbox could not drive the host's
  pacman, apt or dnf, and the crate installs the binary without a cargo
  backend. The native packages cover pacman, apt, dnf and the flatpak backend.

Reviewers must reject a backend without packaging, or packaging without a
backend or a documented limitation. Update `README.md`,
`packaging/README.md` and `tests/README.md` in the same pull request.

## Clarity is paramount

Clarity applies to both the code and the user experience:

- Prefer descriptive names, small focused functions, and comments that explain
  *why* rather than restating the code.
- Error messages must say what failed and what the user can do next.
- Keep flags, human output, JSON output, and exit codes consistent across
  commands. Automation depends on them.
- Preview, confirmation and destructive operation behavior must stay
  predictable; never add a surprise prompt or silent action.
- Update the relevant sections of `README.md`, `tests/README.md`,
  `tests/podman/README.md`, `tests/visual/README.md`,
  `docs/architecture.md` and `packaging/README.md` whenever commands,
  prerequisites, module boundaries or behavior change.

If a reviewer has to ask what a name, message or test means, the change is not
ready.

## Every change needs independent review

Every change must be reviewed and approved by someone other than its author:
a human or an AI agent. Self-review does not count.

Record the reviewer and a link to the review in the pull request. Reviewers
check that:

- the change has tests, and the tests exercise the new behavior;
- the full-suite evidence above is present and green;
- names, messages and UX are clear and consistent;
- documentation is updated where needed;
- unrelated changes are not mixed in;
- sudo, destructive and package-manager paths are safe.

Merge only after the review is recorded and the suite passes.
