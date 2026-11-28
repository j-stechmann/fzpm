#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Coverage-guided fuzzing for every parser the binary relies on.
#
# Requires `cargo-fuzz` and a nightly toolchain (cargo-fuzz supplies the
# libFuzzer and sanitizer flags). It does not install anything.
#
# Usage:
#   tests/fuzz.sh                    # 20 seconds per target
#   FZPM_FUZZ_SECONDS=60 tests/fuzz.sh
#   FZPM_FUZZ_TARGETS="fuzz_dnf" tests/fuzz.sh
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# `cargo fuzz` finds the subcommand even when ~/.cargo/bin is not on PATH,
# which is how many rustup setups work. Check the command we actually run
# instead of requiring `cargo-fuzz` itself on PATH.
if ! cargo fuzz --version >/dev/null 2>&1; then
  echo "error: cargo-fuzz is required; install it with 'cargo install cargo-fuzz'" >&2
  echo "       (or run this script inside the fuzz container described in tests/podman/README.md)" >&2
  exit 2
fi

seconds="${FZPM_FUZZ_SECONDS:-20}"
max_len="${FZPM_FUZZ_MAX_LEN:-16384}"
targets="${FZPM_FUZZ_TARGETS:-}"
if [ -z "$targets" ]; then
  targets="$(find fuzz/fuzz_targets -maxdepth 1 -name 'fuzz_*.rs' -printf '%f\n' |
    sed 's/\.rs$//' | sort)"
fi

echo "==> building fuzz targets"
cargo fuzz build

corpus_root="${FZPM_FUZZ_CORPUS_DIR:-$root/target/fuzz-corpus}"
status=0
for target in $targets; do
  # Keep the committed seed corpus pristine; the fuzzer grows a working copy
  # under target/ instead of writing thousands of generated inputs into git.
  corpus="$corpus_root/$target"
  mkdir -p "$corpus"
  if [ -d "fuzz/corpus/$target" ]; then
    cp -n "fuzz/corpus/$target"/* "$corpus"/ 2>/dev/null || true
  fi
  args=("-max_total_time=$seconds" "-max_len=$max_len" "-timeout=10" "-rss_limit_mb=4096" "-verbosity=0")
  if [ -f "fuzz/dict/$target.dict" ]; then
    args+=("-dict=fuzz/dict/$target.dict")
  fi
  echo "==> fuzzing $target for ${seconds}s"
  if ! cargo fuzz run "$target" "$corpus" -- "${args[@]}"; then
    echo "error: $target found a crash or timeout" >&2
    echo "artifacts: fuzz/artifacts/$target" >&2
    status=1
  fi
done

exit "$status"
