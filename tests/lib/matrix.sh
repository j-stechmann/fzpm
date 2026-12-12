#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Shared helpers for the Podman-backed test matrices (podman, visual and
# packaging). Sourced by the runners; it deliberately leaves `set -euo
# pipefail` and the caller's traps alone.

slug_for() {
    printf '%s' "$1" | tr '/:' '__'
}

require_podman() {
    if ! command -v podman >/dev/null 2>&1; then
        echo "error: podman is required" >&2
        exit 2
    fi
}

require_positive_integer() {
    local name="$1" value="$2"
    if ! [[ "$value" =~ ^[1-9][0-9]*$ ]]; then
        echo "error: $name must be a positive integer (got '$value')" >&2
        exit 2
    fi
}

# Set up the per-run status/pull directories and remove them on exit.
init_run_dirs() {
    local logs="$1"
    status_dir="$logs/.status.$$"
    pull_dir="$logs/.pull-status.$$"
    mkdir -p "$status_dir" "$pull_dir"
    trap 'rm -rf "$status_dir" "$pull_dir"' EXIT
}

clear_logs() {
    local images="$1" logs="$2"
    for image in $images; do
        : >"$logs/$(slug_for "$image").log"
    done
}

# Build the statically linked binary the container matrices mount. The result
# is left in FZPM_STATIC_BINARY so callers can use it without capturing stdout.
FZPM_STATIC_BINARY=""
build_static_binary() {
    local target="$1" locked="${2:-1}"
    echo "==> building a static fzpm binary (works on older glibc distros)"
    local args=(build --release --target x86_64-unknown-linux-gnu)
    if [ "$locked" = "1" ]; then
        args=(build --release --locked --target x86_64-unknown-linux-gnu)
    fi
    CARGO_TARGET_DIR="$target" \
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS='-C target-feature=+crt-static' \
        cargo "${args[@]}"
    FZPM_STATIC_BINARY="$target/x86_64-unknown-linux-gnu/release/fzpm"
    if [ ! -x "$FZPM_STATIC_BINARY" ]; then
        echo "error: static binary not found at $FZPM_STATIC_BINARY" >&2
        exit 1
    fi
}

# Pull the images that are not present yet, capped at `jobs` concurrent pulls.
pull_images() {
    local images="$1" logs="$2" pull_dir="$3" jobs="$4"
    echo "==> preparing images"
    local pull_running=0
    for image in $images; do
        local slug
        slug="$(slug_for "$image")"
        if podman image exists "$image"; then
            printf '0\n' >"$pull_dir/$slug"
            continue
        fi
        echo "    pulling $image"
        (
            if podman pull "$image" >>"$logs/$slug.log" 2>&1; then
                printf '0\n' >"$pull_dir/$slug"
            else
                printf '1\n' >"$pull_dir/$slug"
            fi
        ) &
        pull_running=$((pull_running + 1))
        if [ "$pull_running" -ge "$jobs" ]; then
            wait -n || true
            pull_running=$((pull_running - 1))
        fi
    done
    wait || true
}

print_summary() {
    local title="$1"
    shift
    echo
    echo "==> $title"
    local summary
    for summary in "$@"; do
        echo "    $summary"
    done
}

# Print the tail of every failed log. `lines` matches the old per-runner tail.
print_failure_tails() {
    local images="$1" logs="$2" status_dir="$3" lines="$4"
    for image in $images; do
        local slug
        slug="$(slug_for "$image")"
        if [ "$(cat "$status_dir/$slug" 2>/dev/null || echo 1)" -ne 0 ]; then
            echo
            echo "    --- $image log tail ($logs/$slug.log) ---"
            tail -n "$lines" "$logs/$slug.log" | sed 's/^/    /' || true
        fi
    done
}
