#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Runs inside an ephemeral distro container. The host runner mounts a static
# fzpm binary at /usr/local/bin/fzpm and this script at
# /usr/local/bin/fzpm-container-test.
set -eu

DISTRO="${FZPM_PODMAN_DISTRO:-unknown}"
LIVE="${FZPM_PODMAN_LIVE:-1}"
CHECKS=0

say() { printf '%s\n' "$*"; }
pass() {
    CHECKS=$((CHECKS + 1))
    say "ok $CHECKS - $*"
}
fail() {
    say "not ok - $*"
    exit 1
}
contains() {
    case "$1" in
        *"$2"*) return 0 ;;
        *) return 1 ;;
    esac
}
json_count() {
    printf '%s' "$1" | grep -o '"name"' | wc -l | tr -d ' '
}
expect_success() {
    if ! "$@"; then
        fail "expected success: $*"
    fi
}
expect_failure() {
    if "$@"; then
        fail "expected failure: $*"
    fi
}
expect_contains() {
    label="$1"
    haystack="$2"
    needle="$3"
    if ! contains "$haystack" "$needle"; then
        say "--- actual output ($label) ---"
        printf '%s\n' "$haystack"
        say "--- expected substring ---"
        printf '%s\n' "$needle"
        fail "$label"
    fi
    pass "$label"
}
check_launcher_arg() {
    launcher_name="$1"
    launcher_expected="$2"
    launcher_log="$3"
    launcher_tries=0
    while [ ! -e "$launcher_log.done" ]; do
        launcher_tries=$((launcher_tries + 1))
        [ "$launcher_tries" -lt 100 ] || fail "terminal launcher did not run $launcher_name"
        sleep 0.1 2>/dev/null || sleep 1
    done
    launcher_actual="$(tr '\n' ' ' <"$launcher_log" | sed 's/ $//')"
    [ "$launcher_actual" = "$launcher_expected" ] ||
        fail "terminal launcher with $launcher_name: expected '$launcher_expected', got '$launcher_actual'"
    pass "terminal launcher runs $launcher_name"
}

say "== fzpm distro test: $DISTRO =="
case "$DISTRO" in
    *archlinux*)
        MANAGER=pacman
        KNOWN=pacman
        INSTALLED=pacman
        LIVE_PKG=which
        PREVIEW_MARKER='Name'
        say "-- refreshing pacman metadata"
        pacman -Sy --noconfirm >/dev/null 2>&1 || fail "pacman -Sy"
        ;;
    *debian*|*ubuntu*)
        MANAGER=apt
        KNOWN=bash
        INSTALLED=bash
        LIVE_PKG=hello
        PREVIEW_MARKER='Package:'
        say "-- refreshing apt metadata"
        apt-get update -qq >/dev/null 2>&1 || fail "apt-get update"
        ;;
    *fedora*)
        MANAGER=dnf
        KNOWN=bash
        INSTALLED=bash
        LIVE_PKG=tree
        PREVIEW_MARKER='Name'
        say "-- refreshing dnf metadata"
        dnf -q makecache --refresh >/dev/null 2>&1 || fail "dnf makecache"
        ;;
    *)
        fail "unsupported distro image: $DISTRO"
        ;;
esac

expect_success fzpm --version
expect_contains "version" "$(fzpm --version)" "fzpm "
expect_success fzpm cache path
expect_contains "cache path" "$(fzpm cache path)" "/"
expect_success fzpm cache clear
expect_contains "cache clear" "$(fzpm cache clear)" "Cache cleared."

say "-- terminal launcher"
launcher_work="${TMPDIR:-/tmp}/fzpm-launcher.$$"
mkdir -p "$launcher_work"
trap 'rm -rf "$launcher_work"' EXIT
fzpm_bin="$(command -v fzpm)"
# Some distros symlink /usr/local/sbin to /usr/local/bin, so `command -v` can
# disagree with the path the launcher reports via current_exe().
fzpm_bin="$(readlink -f "$fzpm_bin" 2>/dev/null || printf '%s' "$fzpm_bin")"
case "$fzpm_bin" in
    /*) ;;
    *) fzpm_bin="$PWD/$fzpm_bin" ;;
esac
# Every supported terminal gets its own PATH containing a fake executable that
# records the argv fzpm passes it, so detection must append the exec argument.
while IFS='|' read -r name args; do
    [ -n "$name" ] || continue
    term_dir="$launcher_work/$name-bin"
    log="$launcher_work/$name.args"
    mkdir -p "$term_dir"
    cat >"$term_dir/$name" <<EOF
#!/bin/sh
printf '%s\n' "\$@" > '$log'
: > '$log.done'
EOF
    chmod +x "$term_dir/$name"
    PATH="$term_dir" FZPM_CACHE_DIR="$launcher_work/cache-$name" \
        "$fzpm_bin" --terminal cache path </dev/null >/dev/null 2>&1 ||
        fail "terminal launcher could not start $name"
    expected="$fzpm_bin --hold --terminal cache path"
    [ -z "$args" ] || expected="$args $expected"
    check_launcher_arg "$name" "$expected" "$log"
done <<'EOF'
ghostty|-e
kitty|
alacritty|-e
foot|
wezterm|start --
konsole|-e
gnome-terminal|--
xfce4-terminal|--execute
terminator|-x
mate-terminal|--
urxvt|-e
xterm|-e
st|-e
EOF

# The resolver must keep the terminal's exec argument even though the launcher
# only asks it to print the command line.
xte_bin="$launcher_work/xte-bin"
xte_log="$launcher_work/xte.args"
mkdir -p "$xte_bin"
cat >"$xte_bin/alacritty" <<EOF
#!/bin/sh
printf '%s\n' "\$@" > '$xte_log'
: > '$xte_log.done'
EOF
chmod +x "$xte_bin/alacritty"
cat >"$xte_bin/xdg-terminal-exec" <<EOF
#!/bin/sh
# --print-cmd
shift
if [ "\$#" -gt 0 ]; then
    printf '%s\n' '$xte_bin/alacritty' '-e'
    printf '%s\n' "\$@"
else
    printf '%s\n' '$xte_bin/alacritty'
fi
EOF
chmod +x "$xte_bin/xdg-terminal-exec"
PATH="$xte_bin" FZPM_CACHE_DIR="$launcher_work/xte-cache" \
    "$fzpm_bin" --terminal cache path </dev/null >/dev/null 2>&1 ||
    fail "terminal launcher could not use xdg-terminal-exec"
check_launcher_arg "xdg-terminal-exec" \
    "-e $fzpm_bin --hold --terminal cache path" "$xte_log"

say "-- available cache via $MANAGER"
out="$(fzpm cache refresh --mode available --json)"
expect_contains "available refresh" "$out" '"total"'
total="$(printf '%s' "$out" | sed -n 's/.*"total":\([0-9][0-9]*\).*/\1/p')"
[ "${total:-0}" -gt 0 ] || fail "available cache is empty"
pass "available cache has $total packages"

out="$(fzpm list --available --json --limit 5)"
expect_contains "available list is json" "$out" '"name"'
count="$(json_count "$out")"
[ "$count" -eq 5 ] || fail "expected 5 available rows, got $count"
pass "available list limit works"

out="$(fzpm search --json "$KNOWN")"
expect_contains "search finds $KNOWN" "$out" "\"name\":\"$KNOWN\""
expect_failure fzpm search --json definitely-not-a-package-zzzz

say "-- installed cache"
out="$(fzpm cache refresh --mode installed --json)"
total="$(printf '%s' "$out" | sed -n 's/.*"total":\([0-9][0-9]*\).*/\1/p')"
[ "${total:-0}" -gt 0 ] || fail "installed cache is empty"
pass "installed cache has $total packages"
out="$(fzpm list --installed --json --limit 3)"
expect_contains "installed list is json" "$out" '"name"'
count="$(json_count "$out")"
[ "$count" -gt 0 ] || fail "installed list is empty"
pass "installed list returned $count rows"

say "-- updates cache"
expect_success fzpm cache refresh --mode updates --json
out="$(fzpm list --updates --json)"
expect_contains "updates list is json" "$out" '['
pass "updates list is valid JSON"

out="$(fzpm cache info --json)"
for mode in available installed updates; do
    expect_contains "cache info has $mode" "$out" "\"mode\":\"$mode\""
done

say "-- non-mutating plans"
out="$(fzpm install --yes --dry-run "$LIVE_PKG")"
expect_contains "install dry run uses $MANAGER" "$out" "$MANAGER"
case "$MANAGER" in
    pacman) expect_contains "install plan" "$out" "pacman -S --needed --noconfirm -- $LIVE_PKG" ;;
    apt) expect_contains "install plan" "$out" "apt-get install -y -- $LIVE_PKG" ;;
    dnf) expect_contains "install plan" "$out" "dnf -y --refresh install -- $LIVE_PKG" ;;
esac
out="$(fzpm update --all --yes --dry-run)"
case "$MANAGER" in
    pacman) expect_contains "update-all plan" "$out" "pacman -Syu --noconfirm" ;;
    apt)
        expect_contains "update-all plan" "$out" "apt-get upgrade -y"
        case "$out" in
            *"apt-get upgrade -y --"*) fail "apt update --all must not pass cached package names" ;;
        esac
        ;;
    dnf) expect_contains "update-all plan" "$out" "dnf -y --refresh upgrade" ;;
esac
out="$(fzpm remove --yes --dry-run "$INSTALLED")"
case "$MANAGER" in
    pacman) expect_contains "remove plan" "$out" "pacman -Rs --noconfirm -- $INSTALLED" ;;
    apt) expect_contains "remove plan" "$out" "apt-get remove --auto-remove -y -- $INSTALLED" ;;
    dnf) expect_contains "remove plan" "$out" "dnf -y remove -- $INSTALLED" ;;
esac

say "-- preview"
key="$(printf '%s' "$(fzpm list --installed --json --limit 1)" |
    sed -n 's/.*"key":"\([^"]*\)".*/\1/p' | head -1)"
[ -n "$key" ] || fail "could not extract a package key"
out="$(fzpm __preview "$key")"
expect_contains "preview uses $MANAGER stanza" "$out" "$PREVIEW_MARKER"

say "-- JSON errors"
set +e
out="$(fzpm --json cache refresh --mode bogus 2>/dev/null)"
code=$?
set -e
[ "$code" -eq 2 ] || fail "unknown cache mode should exit 2, got $code"
expect_contains "json error object" "$out" '"success":false'
expect_contains "json error exit code" "$out" '"exit_code":2'

if [ "$LIVE" = "1" ]; then
    say "-- live install/remove of $LIVE_PKG"
    out="$(fzpm install --yes "$LIVE_PKG")"
    expect_contains "live install" "$out" "Installation complete"
    case "$MANAGER" in
        pacman) expect_success pacman -Q "$LIVE_PKG" >/dev/null ;;
        apt) expect_success dpkg -s "$LIVE_PKG" >/dev/null ;;
        dnf) expect_success rpm -q "$LIVE_PKG" >/dev/null ;;
    esac
    pass "$LIVE_PKG is installed by $MANAGER"
    out="$(fzpm remove --yes "$LIVE_PKG")"
    expect_contains "live remove" "$out" "Removal complete"
    case "$MANAGER" in
        pacman) expect_failure pacman -Q "$LIVE_PKG" >/dev/null 2>&1 ;;
        apt) expect_failure dpkg -s "$LIVE_PKG" >/dev/null 2>&1 ;;
        dnf) expect_failure rpm -q "$LIVE_PKG" >/dev/null 2>&1 ;;
    esac
    pass "$LIVE_PKG is gone from $MANAGER"
else
    say "-- live install/remove skipped (FZPM_PODMAN_LIVE=$LIVE)"
fi

say "PASS $DISTRO ($CHECKS checks)"
