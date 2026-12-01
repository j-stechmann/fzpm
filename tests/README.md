# fzpm test suite

The suite has four layers, each runnable on its own:

| Layer | Command | What it covers |
| --- | --- | --- |
| Unit | `cargo test --lib` | Parsers, cache records, formatting, error/output helpers |
| End-to-end | `cargo test --all-targets` | Every CLI command, backend, picker path and error code, using fake package managers and fake fzf |
| Fuzz regression | `cargo test --test fuzz_regressions` | Deterministic random inputs against every parser (always on) |
| Coverage-guided fuzzing | `tests/fuzz.sh` | libFuzzer targets for every untrusted input format (run in parallel) |
| Distro E2E | `tests/podman/run.sh` | Real pacman, apt (Debian/Ubuntu) and dnf on ephemeral Podman containers (run in parallel) |

## Run everything locally

```sh
FZPM_FUZZ_SECONDS=600 tests/suite.sh
```

`tests/suite.sh` runs the formatting, lint and `cargo test --all-targets`
phases in order, then runs coverage, fuzzing and the Podman matrix
concurrently (each layer already has its own build tree). It prints a summary
and exits non-zero if any layer failed; logs go to `target/suite-logs/`. Use
`FZPM_SUITE_PARALLEL=0` to serialize the layers, or run a single layer:

```sh
tests/coverage.sh
tests/fuzz.sh                  # needs cargo-fuzz on a nightly toolchain
tests/podman/run.sh            # needs podman and network access
```

`tests/fuzz.sh` and `tests/podman/run.sh` never install tools on the host.
The Podman runner builds a statically linked fzpm binary so the same artifact
runs on older glibc distros; package installs happen only inside the disposable
containers. Both runners execute their targets concurrently and accept a jobs
cap (`FZPM_FUZZ_JOBS`, `FZPM_PODMAN_JOBS`).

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

- Put end-to-end scenarios in `tests/e2e.rs` and use the fixtures in
  `tests/common/mod.rs`.
- Add parser cases to `tests/fuzz_regressions.rs` as well as the matching
  libFuzzer target so regressions fail normal CI without requiring nightly.
- Add a distro to `tests/podman/run.sh` with
  `FZPM_PODMAN_DISTROS="..."` and teach `tests/podman/container-test.sh` how
  to detect its package manager and preview stanza.
