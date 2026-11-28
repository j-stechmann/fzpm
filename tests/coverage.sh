#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Line/region coverage for the unit, integration and fuzz-regression suites.
# Requires a Rust toolchain plus `llvm-profdata` and `llvm-cov` (the
# `llvm-tools` component). It does not install anything.
#
# Usage:
#   tests/coverage.sh                 # run and print the summary
#   FZPM_COVERAGE_SHOW=1 tests/coverage.sh
#                                     # also print an annotated source report
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

if ! command -v llvm-profdata >/dev/null 2>&1 || ! command -v llvm-cov >/dev/null 2>&1; then
  # rustup installs llvm-tools under the sysroot instead of putting them on
  # PATH. Fall back to that location, which is what CI uses.
  sysroot="$(rustc --print sysroot)"
  host="$(rustc -vV | sed -n 's/^host: //p')"
  llvm_bin="$sysroot/lib/rustlib/$host/bin"
  if [ -x "$llvm_bin/llvm-profdata" ] && [ -x "$llvm_bin/llvm-cov" ]; then
    PATH="$llvm_bin:$PATH"
    export PATH
  fi
fi

for tool in cargo llvm-profdata llvm-cov; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: $tool is required (install the Rust llvm-tools component)" >&2
    exit 2
  fi
done

out="${FZPM_COVERAGE_DIR:-$root/target/coverage}"
build="$out/build"
rm -rf "$out"
mkdir -p "$out"

export CARGO_TARGET_DIR="$build"
export RUSTFLAGS="${RUSTFLAGS:-} -C instrument-coverage"
export LLVM_PROFILE_FILE="$out/%p-%m.profraw"

echo "==> running the complete test suite with coverage instrumentation"
cargo test --all-targets

echo "==> merging profiles"
llvm-profdata merge -sparse "$out"/*.profraw -o "$out/fzpm.profdata"

objects=()
while IFS= read -r binary; do
  objects+=("-object" "$binary")
done < <(
  find "$build/debug" -maxdepth 2 -type f -perm -u+x \
    ! -name '*.so' ! -name '*.rlib' ! -name '*.d' -print 2>/dev/null |
    while IFS= read -r candidate; do
      if file "$candidate" | grep -q 'ELF .*executable'; then
        printf '%s\n' "$candidate"
      fi
    done | sort -u
)

if [ "${#objects[@]}" -eq 0 ]; then
  echo "error: no instrumented test binaries were found under $build/debug" >&2
  exit 1
fi

echo "==> coverage summary"
llvm-cov report \
  --instr-profile "$out/fzpm.profdata" \
  "${objects[@]}" \
  --ignore-filename-regex='/(registry|rustc|target)/' \
  | tee "$out/summary.txt"

if [ "${FZPM_COVERAGE_SHOW:-0}" = "1" ]; then
  echo "==> annotated source report"
  llvm-cov show \
    --instr-profile "$out/fzpm.profdata" \
    "${objects[@]}" \
    --ignore-filename-regex='/(registry|rustc|target)/' \
    --show-line-counts-or-regions \
    >"$out/annotated.txt"
  echo "wrote $out/annotated.txt"
fi
