#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Runs inside an ephemeral distro container. The host runner mounts a static
# fzpm binary at /usr/local/bin/fzpm, this script at
# /usr/local/bin/fzpm-visual-test and an artifact directory at /artifacts.
#
# Every check is a visual/interaction check against a real fzf and a real
# package manager, not a fake executable.
set -eu

DISTRO="${FZPM_VISUAL_DISTRO:-unknown}"
ART=/artifacts
CACHE="${FZPM_CACHE_DIR:-/tmp/fzpm-visual-cache}"
COLS=120
ROWS=40
CHECKS=0
SESS=
TMUX_CONF=/tmp/fzpm-visual-tmux.conf

say() { printf '%s\n' "$*"; }
pass() {
    CHECKS=$((CHECKS + 1))
    say "ok $CHECKS - $*"
}
fail() {
    say "not ok - $*"
    exit 1
}

# ---------------------------------------------------------------------------
# Distro setup: use the distro's own package manager, fzf and tmux.
# ---------------------------------------------------------------------------
say "== fzpm visual UX test: $DISTRO =="
case "$DISTRO" in
    *archlinux*)
        MANAGER=pacman
        KNOWN=which
        PREVIEW_RE='Name *:'
        ALL_PRESENT='pacman -Syu --noconfirm'
        ALL_ABSENT='apt-get dnf flatpak paru yay'
        say "-- upgrading pacman and installing fzf, tmux, pacman-contrib and fakeroot"
        # Upgrade before installing tools: installing from a refreshed sync
        # database without upgrading the rest of a rolling release is not
        # supported and can produce binaries newer than the container libc.
        # checkupdates needs fakeroot; without it the update cache silently
        # falls back to local metadata and this layer must not synthesise over
        # that failure.
        pacman -Syu --noconfirm --needed fzf tmux pacman-contrib fakeroot >/dev/null 2>&1 ||
            fail "pacman could not upgrade and install fzf, tmux, pacman-contrib and fakeroot"
        ;;
    *debian*|*ubuntu*)
        MANAGER=apt
        KNOWN=bash
        PREVIEW_RE='Package:'
        ALL_PRESENT='apt-get upgrade -y'
        ALL_ABSENT='pacman paru flatpak dnf'
        say "-- installing fzf and tmux with apt"
        apt-get update -qq >/dev/null 2>&1 || fail "apt-get update"
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq fzf tmux >/dev/null 2>&1 ||
            fail "apt-get could not install fzf and tmux"
        ;;
    *fedora*)
        MANAGER=dnf
        KNOWN=bash
        PREVIEW_RE='Name *:'
        ALL_PRESENT='dnf -y --refresh upgrade'
        ALL_ABSENT='pacman paru flatpak apt-get'
        say "-- installing fzf and tmux with dnf"
        dnf -q -y install fzf tmux >/dev/null 2>&1 ||
            fail "dnf could not install fzf and tmux"
        dnf -q makecache --refresh >/dev/null 2>&1 || fail "dnf makecache"
        ;;
    *)
        fail "unsupported distro image: $DISTRO"
        ;;
esac

# Pin the backend so the per-distro ALL-card absence checks cannot change
# meaning when an image starts bundling another manager. Auto-detection itself
# is covered by the Rust e2e tests and the distro matrix.
export FZPM_BACKENDS="$MANAGER"

command -v fzf >/dev/null 2>&1 || fail "fzf is not installed"
fzf_version="$(fzf --version)" || fail "could not read the fzf version"
fzf_version="${fzf_version%% *}"
lowest="$(printf '%s\n%s\n' 0.71 "$fzf_version" | sort -V | head -n 1)"
[ "$lowest" = "0.71" ] || fail "distro fzf $fzf_version is older than the 0.71 minimum"
pass "distro fzf $fzf_version satisfies the 0.71 minimum"

mkdir -p "$ART"
export HOME=/root
export FZPM_CACHE_DIR="$CACHE"
export FZPM_NO_SUDO=1
# The visual flow exercises the opt-in confirmation prompt explicitly.
export FZPM_CONFIRM=1
export TERM=xterm-256color

# ---------------------------------------------------------------------------
# Cache and tmux helpers.
# ---------------------------------------------------------------------------
mode_dir="$(fzpm cache path)" ||
    fail "could not resolve the fzpm cache root"
first_name() {
    head -n 1 "$mode_dir/$1/index.tsv" | cut -f 1
}
second_name() {
    sed -n '2p' "$mode_dir/$1/index.tsv" | cut -f 1
}
first_key() {
    head -n 1 "$mode_dir/$1/index.tsv" | cut -f 2
}
mode_count() {
    if [ -f "$mode_dir/$1/index.tsv" ]; then
        wc -l <"$mode_dir/$1/index.tsv" | tr -d ' '
    else
        printf '0'
    fi
}

capture() {
    name="$1"
    tmux capture-pane -t "$SESS" -p >"$ART/$name.txt" 2>/dev/null || true
    tmux capture-pane -t "$SESS" -e -p >"$ART/$name.ansi" 2>/dev/null || true
    cp "$ART/$name.txt" /tmp/fzpm-visual-screen.txt
}

wait_for() {
    pattern="$1"
    tries="${2:-200}"
    i=0
    while [ "$i" -lt "$tries" ]; do
        tmux capture-pane -t "$SESS" -p >/tmp/fzpm-visual-wait.txt 2>/dev/null || true
        if grep -Fq -- "$pattern" /tmp/fzpm-visual-wait.txt 2>/dev/null; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    return 1
}

wait_for_regex() {
    pattern="$1"
    tries="${2:-200}"
    i=0
    while [ "$i" -lt "$tries" ]; do
        tmux capture-pane -t "$SESS" -p >/tmp/fzpm-visual-wait.txt 2>/dev/null || true
        if grep -Eq "$pattern" /tmp/fzpm-visual-wait.txt 2>/dev/null; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    return 1
}

wait_for_done() {
    tries="${1:-300}"
    i=0
    while [ "$i" -lt "$tries" ]; do
        if [ -f "$ART/code" ] &&
            tmux capture-pane -t "$SESS" -p 2>/dev/null | grep -Fq "__FZPM_DONE__"; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    return 1
}

wait_for_absence() {
    pattern="$1"
    tries="${2:-100}"
    i=0
    while [ "$i" -lt "$tries" ]; do
        tmux capture-pane -t "$SESS" -p >/tmp/fzpm-visual-wait.txt 2>/dev/null || true
        if ! grep -Fq -- "$pattern" /tmp/fzpm-visual-wait.txt 2>/dev/null; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    return 1
}

wait_for_partial_result() {
    total="$1"
    tries="${2:-150}"
    i=0
    while [ "$i" -lt "$tries" ]; do
        tmux capture-pane -t "$SESS" -p >/tmp/fzpm-visual-wait.txt 2>/dev/null || true
        count="$(sed -n 's/^ *\([0-9][0-9]*\)\/\([0-9][0-9]*\).*/\1/p' /tmp/fzpm-visual-wait.txt | tail -n 1)"
        if [ -n "$count" ] && [ "$count" -gt 0 ] && [ "$count" -lt "$total" ]; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    return 1
}

start_picker() {
    action="$1"
    width="${2:-$COLS}"
    height="${3:-$ROWS}"
    SESS="fzpm-visual-$$"
    rm -f "$ART/code"
    tmux kill-server >/dev/null 2>&1 || true
    cat >"$TMUX_CONF" <<'EOF'
set -g status off
set -g default-terminal "xterm-256color"
set -g escape-time 0
EOF
    cat >/tmp/fzpm-visual-picker.sh <<'EOF'
#!/bin/sh
FZF_DEFAULT_OPTS='--color=fg:#12ab34,bg:#000000,hl:#00ff00' \
    fzpm --no-refresh "$@"
code=$?
printf '%s\n' "$code" >"$FZPM_VISUAL_ARTIFACT_DIR/code"
printf '\n__FZPM_DONE__ code=%s\n' "$code"
exec sleep 600
EOF
    chmod +x /tmp/fzpm-visual-picker.sh
    FZPM_VISUAL_ARTIFACT_DIR="$ART" tmux -f "$TMUX_CONF" \
        new-session -d -s "$SESS" -x "$width" -y "$height" \
        "/tmp/fzpm-visual-picker.sh $action"
}

check_contains() {
    label="$1"
    file="$2"
    needle="$3"
    if ! grep -Fq -- "$needle" "$file"; then
        say "--- screen ($label) ---"
        cat "$file"
        say "--- expected ---"
        printf '%s\n' "$needle"
        fail "$label"
    fi
    pass "$label"
}

check_matches() {
    label="$1"
    file="$2"
    pattern="$3"
    if ! grep -Eq "$pattern" "$file"; then
        say "--- screen ($label) ---"
        cat "$file"
        say "--- expected pattern ---"
        printf '%s\n' "$pattern"
        fail "$label"
    fi
    pass "$label"
}

check_not_contains() {
    label="$1"
    file="$2"
    needle="$3"
    if grep -Fq -- "$needle" "$file"; then
        say "--- screen ($label) ---"
        cat "$file"
        say "--- unexpected ---"
        printf '%s\n' "$needle"
        fail "$label"
    fi
    pass "$label"
}

confirmation_has_package() {
    file="$1"
    backend="$2"
    name="$3"
    awk -v backend="$backend" -v name="$name" '
        $1 == backend && $2 == name { found = 1 }
        END { exit(found ? 0 : 1) }
    ' "$file"
}

check_confirmation_package() {
    label="$1"
    file="$2"
    backend="$3"
    name="$4"
    if ! confirmation_has_package "$file" "$backend" "$name"; then
        say "--- confirmation ($label) ---"
        cat "$file"
        say "--- expected row ---"
        printf '%s %s\n' "$backend" "$name"
        fail "$label"
    fi
    pass "$label"
}

line_of() {
    pattern="$1"
    file="$2"
    grep -n "$pattern" "$file" | head -n 1 | cut -d: -f1
}

contains_list_row() {
    file="$1"
    name="$2"
    awk -v name="$name" '
        {
            # Preview stanzas carry a colon (Name :, Package:); list rows do
            # not. Ignore preview/prompt lines when proving a row is visible.
            if (index($0, ":") > 0) next
            for (i = 1; i <= NF; i++) if ($i == name) found = 1
        }
        END { exit(found ? 0 : 1) }
    ' "$file"
}

check_list_row() {
    label="$1"
    file="$2"
    name="$3"
    if ! contains_list_row "$file" "$name"; then
        say "--- screen ($label) ---"
        cat "$file"
        say "--- expected list row ---"
        printf '%s\n' "$name"
        fail "$label"
    fi
    pass "$label"
}

fzf_args() {
    for proc in /proc/[0-9]*/cmdline; do
        [ -r "$proc" ] || continue
        cmd="$(tr '\0' ' ' <"$proc" 2>/dev/null || true)"
        case "$cmd" in
            fzf\ --multi*) printf '%s\n' "$cmd"; return 0 ;;
        esac
    done
    return 1
}

# ---------------------------------------------------------------------------
# Build the real caches first. The update view is synthesized from the
# available view only when the distro genuinely has no updates, so the ALL
# row and update confirmation layout can still be inspected on a fresh image.
# ---------------------------------------------------------------------------
say "-- clearing the cache"
fzpm cache clear >/dev/null 2>&1 || true
say "-- building available cache with $MANAGER"
fzpm cache refresh --mode available --json >"$ART/cache-available.json" 2>"$ART/cache-available.err" ||
    fail "available cache refresh failed (see $ART/cache-available.err)"
say "-- building installed cache with $MANAGER"
fzpm cache refresh --mode installed --json >"$ART/cache-installed.json" 2>"$ART/cache-installed.err" ||
    fail "installed cache refresh failed (see $ART/cache-installed.err)"
say "-- building update cache with $MANAGER"
fzpm cache refresh --mode updates --json >"$ART/cache-updates.json" 2>"$ART/cache-updates.err" ||
    fail "update cache refresh failed (see $ART/cache-updates.err)"

total="$(mode_count available)"
[ "${total:-0}" -gt 0 ] || fail "available cache is empty"
installed_total="$(mode_count installed)"
[ "${installed_total:-0}" -gt 0 ] || fail "installed cache is empty"
updates_total="$(mode_count updates)"
pass "caches built: $total available, $installed_total installed, $updates_total updates"

cache_reports_backend_error() {
    [ -f "$mode_dir/$1/meta.json" ] &&
        grep -Eq '"error"[[:space:]]*:[[:space:]]*"' "$mode_dir/$1/meta.json"
}

# A rootless metadata refresh that failed (for example a broken checkupdates)
# leaves no error field but records a fallback note. The visual layer must not
# treat those rows as a current listing or synthesize updates from them. A
# privileged-refresh skip under FZPM_NO_SUDO is intentionally not matched here:
# the distro setup above already refreshed apt/dnf metadata as root, and the
# run fails if that setup fails.
cache_reports_metadata_fallback() {
    [ -f "$mode_dir/$1/meta.json" ] &&
        grep -Eq '"note"[[:space:]]*:[[:space:]]*"(checkupdates failed|checkupdates could not start|checkupdates produced no sync databases|checkupdates \(pacman-contrib\) is not installed|cannot create|cannot lock|cannot open|timed out waiting for another fzpm checkupdates|scratch database was busy|scratch marker could not be written|cannot withdraw the scratch marker|using the cached paru package list)' \
            "$mode_dir/$1/meta.json"
}

# An empty updates cache can mean either "nothing to upgrade" or "a backend
# failed to refresh". Only the former may be replaced with synthesized rows;
# otherwise a broken manager would still produce a green visual run.
if cache_reports_backend_error updates; then
    fail "the update cache refresh reported a backend error; not synthesizing update rows"
fi
if cache_reports_backend_error available; then
    fail "the available cache refresh reported a backend error"
fi
if cache_reports_backend_error installed; then
    fail "the installed cache refresh reported a backend error"
fi
if cache_reports_metadata_fallback updates; then
    fail "the update cache fell back to local metadata; its rows are not a current update list"
fi
if cache_reports_metadata_fallback available; then
    fail "the available cache fell back to local metadata; its rows are not a current listing"
fi
if cache_reports_metadata_fallback installed; then
    fail "the installed cache fell back to local metadata; its rows are not a current listing"
fi

# A skipped or failed privileged refresh leaves error=null but marks the
# metadata stale. Do not synthesize or inspect rows as if they were current.
for mode in available installed updates; do
    if [ -f "$mode_dir/$mode/meta.json" ] &&
        grep -Eq '"metadata_stale"[[:space:]]*:[[:space:]]*true' "$mode_dir/$mode/meta.json"; then
        fail "the $mode cache has stale metadata; refusing to treat it as a current listing"
    fi
done

first="$(first_name available)"
second="$(second_name available)"
installed_first="$(first_name installed)"
available_key="$(first_key available)"
installed_key="$(first_key installed)"
say "-- first available row: $first ($available_key); first installed row: $installed_first ($installed_key)"

if [ "$updates_total" -eq 0 ]; then
    # A fresh container often has nothing to upgrade. Copy the real available
    # snapshot into the update mode so the ALL row, update preview and
    # update cancellation can still be checked visually. Both caches were
    # already checked for backend errors and rootless metadata fallbacks above.
    rm -rf "$mode_dir/updates"
    cp -a "$mode_dir/available" "$mode_dir/updates"
    sed -i 's/"mode"[[:space:]]*:[[:space:]]*"available"/"mode": "updates"/' \
        "$mode_dir/updates/meta.json"
    grep -Eq '"mode"[[:space:]]*:[[:space:]]*"updates"' "$mode_dir/updates/meta.json" ||
        fail "synthetic update cache metadata still describes the available mode"
    updates_total="$total"
    update_source=synthetic
else
    update_source=real
fi
update_first="$(first_name updates)"
update_key="$(first_key updates)"
printf 'update source: %s (%s rows)\n' "$update_source" "$updates_total" >"$ART/update-source.txt"
pass "update view source is $update_source with $updates_total rows"

# ---------------------------------------------------------------------------
# Install picker: initial visual state.
# ---------------------------------------------------------------------------
say "-- install picker: layout, list, preview and colors"
start_picker install
if ! wait_for "$total/$total" 240; then
    capture install-timeout
    fail "install picker did not show $total/$total within 24s"
fi
if ! wait_for "alt-p: toggle preview" 100; then
    capture install-no-label
    fail "install picker did not show the preview key-hint label"
fi
if ! wait_for_regex "$PREVIEW_RE" 200; then
    capture install-no-preview
    fail "install picker did not load the manager's preview stanza"
fi
sleep 0.5
capture install-initial

check_list_row "picker lists cached packages" /tmp/fzpm-visual-screen.txt "$first"
check_not_contains "picker hides the first internal package key" /tmp/fzpm-visual-screen.txt "$available_key"
check_not_contains "picker hides backend key prefixes" /tmp/fzpm-visual-screen.txt "$MANAGER:"
check_contains "picker shows the key-hint label at the bottom" /tmp/fzpm-visual-screen.txt \
    "alt-p: toggle preview, alt-j/k/u/d: scroll, tab: multi-select"
check_matches "picker preview shows the manager's own stanza" /tmp/fzpm-visual-screen.txt "$PREVIEW_RE"

preview_line="$(line_of "$PREVIEW_RE" /tmp/fzpm-visual-screen.txt)"
label_line="$(line_of "alt-p: toggle preview" /tmp/fzpm-visual-screen.txt)"
count_line="$(line_of "$total/$total" /tmp/fzpm-visual-screen.txt)"
screen_rows="$(wc -l </tmp/fzpm-visual-screen.txt | tr -d ' ')"
[ -n "$preview_line" ] || fail "could not locate the preview stanza"
[ -n "$label_line" ] || fail "could not locate the preview label"
[ -n "$count_line" ] || fail "could not locate the result count line"
[ "$count_line" -lt "$preview_line" ] ||
    fail "preview is not below the list (count line $count_line, preview line $preview_line)"
[ "$preview_line" -gt $((screen_rows / 2)) ] ||
    fail "preview does not occupy the lower half (preview line $preview_line of $screen_rows)"
[ "$label_line" -ge $((screen_rows - 2)) ] ||
    fail "preview label is not on the bottom border (line $label_line of $screen_rows)"
pass "preview is below the list and the key hints sit on the bottom border"

esc="$(printf '\033')"
# The inherited option is a distinctive fg:#12ab34. fzf emits configured hex
# colors as 24-bit SGR on these distros; accepting an unrelated default
# red/cyan would let this check pass even if FZF_DEFAULT_OPTS was ignored.
if ! grep -Eq "${esc}\\[([0-9;]*;)?38;2;18;171;52(;[0-9;]*)?m" "$ART/install-initial.ansi" 2>/dev/null; then
    fail "the picker did not apply the inherited FZF_DEFAULT_OPTS foreground"
fi
pass "picker inherits FZF_DEFAULT_OPTS colors (distinctive foreground applied)"

args="$(fzf_args || true)"
[ -n "$args" ] || fail "could not read the running fzf command line"
printf '%s\n' "$args" >"$ART/fzf-args.txt"
for expected in \
    "--multi" \
    "--with-nth=1" \
    "--nth=1" \
    "--tiebreak=begin,index" \
    "--preview-window=down:50%:wrap" \
    "--preview-label=alt-p: toggle preview" \
    "--preview-label-pos=bottom" \
    "--listen="; do
    case "$args" in
        *"$expected"*) ;;
        *) fail "fzf was not launched with $expected" ;;
    esac
done
case "$args" in
    *"--color"*) fail "fzf was launched with an explicit --color override" ;;
esac
case "$args" in
    *"--height"*) fail "fzf was launched with --height instead of full-screen" ;;
esac
case "$args" in
    *"--layout"*) fail "fzf was launched with an explicit layout" ;;
esac
pass "fzf invocation is full-screen, name-only and preview-below with no --color"

# ---------------------------------------------------------------------------
# Search: name-only matching and zero-result state.
# ---------------------------------------------------------------------------
say "-- install picker: search filters by package name"
tmux send-keys -t "$SESS" -l "$KNOWN"
if ! wait_for_partial_result "$total" 200; then
    capture install-search-timeout
    fail "searching for $KNOWN did not reduce the result count in time"
fi
capture install-search
# The query itself is echoed in the prompt, so ignore prompt lines when
# proving that a matching row is actually visible.
if ! sed '/^>/d' "$ART/install-search.txt" | grep -Fq -- "$KNOWN"; then
    fail "searching for $KNOWN did not leave a matching package visible"
fi
checked="$(sed -n 's/^ *\([0-9][0-9]*\)\/\([0-9][0-9]*\).*/\1/p' "$ART/install-search.txt" | tail -n 1)"
[ -n "$checked" ] || fail "could not read the filtered result count"
[ "$checked" -gt 0 ] || fail "search for $KNOWN returned no results"
[ "$checked" -lt "$total" ] || fail "search for $KNOWN did not reduce the result count"
pass "search for $KNOWN shows $checked/$total matches"

tmux send-keys -t "$SESS" C-u
if ! wait_for "$total/$total" 100; then
    capture install-search-reset-timeout
    fail "clearing the search did not restore the full result count"
fi
tmux send-keys -t "$SESS" -l "zzzz-not-a-package-zzzz"
if ! wait_for "0/$total" 150; then
    capture install-no-match-timeout
    fail "a no-match query did not show 0/$total in time"
fi
capture install-no-match
if ! grep -Fq "0/$total" "$ART/install-no-match.txt"; then
    fail "a no-match query did not show 0/$total"
fi
if contains_list_row "$ART/install-no-match.txt" "$first"; then
    fail "a no-match query left $first visible as a stale row"
fi
check_not_contains "a no-match query does not leak the hidden key" \
    "$ART/install-no-match.txt" "$MANAGER:"
pass "a no-match query shows 0/$total without stale rows"
tmux send-keys -t "$SESS" C-u
sleep 0.4

# ---------------------------------------------------------------------------
# ALT-P hides and restores the preview.
# ---------------------------------------------------------------------------
say "-- install picker: alt-p toggles the preview"
tmux send-keys -t "$SESS" M-p
if ! wait_for_absence "alt-p: toggle preview" 150; then
    capture install-preview-hide-timeout
    fail "alt-p did not hide the preview in time"
fi
capture install-preview-hidden
if grep -Fq "alt-p: toggle preview" "$ART/install-preview-hidden.txt"; then
    fail "alt-p did not hide the preview"
fi
pass "alt-p hides the preview and its label"
tmux send-keys -t "$SESS" M-p
if ! wait_for_regex "$PREVIEW_RE" 150; then
    capture install-preview-restore-timeout
    fail "alt-p did not restore the preview in time"
fi
sleep 0.2
capture install-preview-restored
check_matches "alt-p restores the preview" "$ART/install-preview-restored.txt" "$PREVIEW_RE"

# ---------------------------------------------------------------------------
# Selection and confirmation table.
# ---------------------------------------------------------------------------
say "-- install picker: multi-select and confirmation table"
# fzf's default layout puts the first input row at the bottom. TAB selects
# that row and moves down (a no-op at the edge), so Up then TAB selects the
# next row above it and the confirmation table gets two packages.
tmux send-keys -t "$SESS" Tab
sleep 0.3
tmux send-keys -t "$SESS" Up
sleep 0.3
tmux send-keys -t "$SESS" Tab
sleep 0.3
tmux send-keys -t "$SESS" Enter
if ! wait_for "Proceed with installation? [y/N]" 200; then
    capture install-confirm-timeout
    fail "the install confirmation prompt did not appear"
fi
capture install-confirm

check_contains "confirmation shows the table header" "$ART/install-confirm.txt" "BACKEND"
check_contains "confirmation shows the package column" "$ART/install-confirm.txt" "PACKAGE"
check_contains "confirmation shows the version column" "$ART/install-confirm.txt" "VERSION"
check_contains "confirmation shows the source column" "$ART/install-confirm.txt" "SOURCE"
check_contains "confirmation uses the manager's backend name" "$ART/install-confirm.txt" "$MANAGER"
check_contains "confirmation includes both selected packages" "$ART/install-confirm.txt" \
    "The following 2 packages will be installed:"
check_confirmation_package "confirmation includes the first selected package" \
    "$ART/install-confirm.txt" "$MANAGER" "$first"
check_confirmation_package "confirmation includes the second selected package" \
    "$ART/install-confirm.txt" "$MANAGER" "$second"
check_contains "confirmation asks before changing the system" "$ART/install-confirm.txt" \
    "Proceed with installation? [y/N]"
if ! grep -Eq "${esc}\\[[0-9;]*m" "$ART/install-confirm.ansi" 2>/dev/null; then
    fail "the confirmation table did not emit ANSI styling"
fi
pass "confirmation table carries ANSI styling"

# The header and both selected rows must start at the same two-space indent, so
# the package names sit under PACKAGE rather than shifting the columns.
header_line="$(line_of "BACKEND" "$ART/install-confirm.txt")"
header="$(sed -n "${header_line}p" "$ART/install-confirm.txt")"
case "$header" in
    "  BACKEND"*) ;;
    *) fail "confirmation header is not indented consistently: $header" ;;
esac
for offset in 1 2; do
    row_line=$((header_line + offset))
    row="$(sed -n "${row_line}p" "$ART/install-confirm.txt")"
    case "$row" in
        "  "*) ;;
        *) fail "confirmation row $offset is not indented consistently: $row" ;;
    esac
done
pass "confirmation header and both selected rows share the same left gutter"

tmux send-keys -t "$SESS" n
tmux send-keys -t "$SESS" Enter
if ! wait_for_done; then
    capture install-decline-timeout
    fail "install flow did not exit after declining"
fi
capture install-declined
code="$(cat "$ART/code")"
[ "$code" = "0" ] || fail "declining install should exit 0, got $code"
check_contains "declining install prints the decline message" "$ART/install-declined.txt" \
    "Installation declined. Nothing was installed."
tmux kill-server >/dev/null 2>&1 || true

# ---------------------------------------------------------------------------
# Cancellation.
# ---------------------------------------------------------------------------
say "-- install picker: ESC cancels"
start_picker install
if ! wait_for "$total/$total" 240; then
    capture cancel-timeout
    fail "install picker did not reopen for the cancellation check"
fi
sleep 0.4
tmux send-keys -t "$SESS" Escape
if ! wait_for_done; then
    capture cancel-exit-timeout
    fail "install picker did not exit after ESC"
fi
capture install-cancelled
code="$(cat "$ART/code")"
[ "$code" = "130" ] || fail "ESC should exit 130, got $code"
check_contains "ESC prints the cancellation message" "$ART/install-cancelled.txt" \
    "Installation cancelled. Nothing was installed."
tmux kill-server >/dev/null 2>&1 || true

# ---------------------------------------------------------------------------
# Update picker: ALL row, update stanza, cancellation.
# ---------------------------------------------------------------------------
say "-- update picker: ALL row, preview and cancellation ($update_source updates)"
# The ALL marker is one more row than the cached update records.
update_rows=$((updates_total + 1))
start_picker update
if ! wait_for "$update_rows/$update_rows" 240; then
    capture update-timeout
    fail "update picker did not show $update_rows/$update_rows"
fi
if ! wait_for "ALL — update everything" 240; then
    capture update-no-all
    fail "update picker did not render the ALL card"
fi
if ! wait_for "$ALL_PRESENT" 200; then
    capture update-no-command
    fail "update picker did not render the planned command"
fi
sleep 0.2
capture update-initial
check_contains "update picker offers the ALL entry" "$ART/update-initial.txt" "ALL"
check_list_row "update picker shows update rows" "$ART/update-initial.txt" "$update_first"
check_not_contains "update picker hides the first internal package key" "$ART/update-initial.txt" "$update_key"
check_not_contains "update picker hides backend key prefixes" "$ART/update-initial.txt" "$MANAGER:"
check_contains "update picker explains the ALL action" "$ART/update-initial.txt" "ALL — update everything"
check_contains "update picker explains the full upgrade" "$ART/update-initial.txt" \
    "Covers each enabled and available backend's full upgrade."
# Inspect only the preview card: package rows are not backend commands and a
# package name must not make an absence check fail by accident.
sed -n '/ALL — update everything/,$p' "$ART/update-initial.txt" >/tmp/fzpm-visual-all-card.txt
check_contains "ALL preview lists the planned manager command" /tmp/fzpm-visual-all-card.txt "$ALL_PRESENT"
for absent in $ALL_ABSENT; do
    check_not_contains "ALL preview omits disabled backend $absent" /tmp/fzpm-visual-all-card.txt "$absent"
done

# Tie the captured card to the command the action plans for this same cache
# instead of trusting the per-distro expectation alone. Compare the complete
# command sets, not just one direction, so an extra card command fails too.
# This container pins FZPM_NO_SUDO=1, so the wrapper is normally absent;
# normalize it anyway to keep the comparison independent of the outer uid.
# The wrapper itself is covered by the Rust preview regressions.
normalize_command() {
    sed -E 's/^sudo (--preserve-env=[^ ]+ )?-- //'
}
dry="$(fzpm update --all --yes --dry-run 2>&1)" ||
    fail "could not dry-run the ALL action"
expected_commands="$(printf '%s\n' "$dry" |
    sed -n 's/^\$ //p' |
    normalize_command |
    sort)"
card_commands="$(sed -n '/The following non-interactive commands/,/The package list refreshes/p' \
    /tmp/fzpm-visual-all-card.txt |
    sed -n 's/^.*│  \{2,\}\(.*[^ ]\) *│$/\1/p' |
    normalize_command |
    sort)"
[ -n "$expected_commands" ] || fail "the ALL dry run did not print any commands"
if [ "$card_commands" != "$expected_commands" ]; then
    say "--- expected commands ---"
    printf '%s\n' "$expected_commands"
    say "--- captured card commands ---"
    printf '%s\n' "$card_commands"
    fail "the ALL preview command set differs from the dry run"
fi
pass "ALL preview command set matches the dry run"

# The ALL marker is the first input and therefore sits at the bottom of
# fzf's default layout; Up moves to the first package row above it.
tmux send-keys -t "$SESS" Up
if ! wait_for_regex "$PREVIEW_RE" 150; then
    capture update-no-preview
    fail "update picker did not show a package's update stanza"
fi
sleep 0.3
capture update-preview
check_matches "update preview shows the manager's update stanza" "$ART/update-preview.txt" "$PREVIEW_RE"
tmux send-keys -t "$SESS" Escape
if ! wait_for_done; then
    capture update-cancel-timeout
    fail "update picker did not exit after ESC"
fi
capture update-cancelled
code="$(cat "$ART/code")"
[ "$code" = "130" ] || fail "ESC on update should exit 130, got $code"
check_contains "ESC prints the update cancellation message" "$ART/update-cancelled.txt" \
    "Update cancelled. Nothing was changed."
tmux kill-server >/dev/null 2>&1 || true

# ---------------------------------------------------------------------------
# Remove picker: installed rows, manager stanza, cancellation.
# ---------------------------------------------------------------------------
say "-- remove picker: installed rows, preview and cancellation"
start_picker remove
if ! wait_for "$installed_total/$installed_total" 240; then
    capture remove-timeout
    fail "remove picker did not show $installed_total/$installed_total"
fi
if ! wait_for_regex "$PREVIEW_RE" 150; then
    capture remove-no-preview
    fail "remove picker did not show the manager stanza"
fi
sleep 0.4
capture remove-initial
check_list_row "remove picker lists installed packages" "$ART/remove-initial.txt" "$installed_first"
check_matches "remove preview shows the manager stanza" "$ART/remove-initial.txt" "$PREVIEW_RE"
check_not_contains "remove picker hides the first internal package key" "$ART/remove-initial.txt" "$installed_key"
check_not_contains "remove picker hides backend key prefixes" "$ART/remove-initial.txt" "$MANAGER:"
if [ "$MANAGER" = pacman ]; then
    # -Qi is the installed stanza; Repository only appears in the sync -Sii view.
    check_contains "remove preview uses the installed pacman stanza" "$ART/remove-initial.txt" "Install Date"
    check_not_contains "remove preview is not the sync pacman stanza" "$ART/remove-initial.txt" "Repository"
fi
tmux send-keys -t "$SESS" Escape
if ! wait_for_done; then
    capture remove-cancel-timeout
    fail "remove picker did not exit after ESC"
fi
capture remove-cancelled
code="$(cat "$ART/code")"
[ "$code" = "130" ] || fail "ESC on remove should exit 130, got $code"
check_contains "ESC prints the removal cancellation message" "$ART/remove-cancelled.txt" \
    "Removal cancelled. Nothing was removed."
tmux kill-server >/dev/null 2>&1 || true

# ---------------------------------------------------------------------------
# Small terminal: 80x24.
# ---------------------------------------------------------------------------
say "-- install picker: 80x24 layout"
start_picker install 80 24
if ! wait_for "$total/$total" 240; then
    capture small-timeout
    fail "install picker did not show $total/$total at 80x24"
fi
if ! wait_for "alt-p: toggle preview" 100; then
    capture small-no-label
    fail "the key-hint label disappeared at 80x24"
fi
if ! wait_for_regex "$PREVIEW_RE" 150; then
    capture small-no-preview
    fail "the preview stanza did not load at 80x24"
fi
sleep 0.4
capture install-80x24
check_list_row "80x24 keeps a package row visible" "$ART/install-80x24.txt" "$first"
preview_line="$(line_of "$PREVIEW_RE" "$ART/install-80x24.txt")"
label_line="$(line_of "alt-p: toggle preview" "$ART/install-80x24.txt")"
screen_rows="$(wc -l <"$ART/install-80x24.txt" | tr -d ' ')"
[ -n "$preview_line" ] || fail "the preview stanza disappeared at 80x24"
[ "$preview_line" -gt $((screen_rows / 2)) ] ||
    fail "the preview is not below the list at 80x24 (line $preview_line of $screen_rows)"
[ -n "$label_line" ] || fail "the key-hint label disappeared at 80x24"
pass "80x24 keeps the list, preview and key-hint label visible"
tmux send-keys -t "$SESS" Escape
if ! wait_for_done; then
    capture small-cancel-timeout
    fail "80x24 picker did not exit after ESC"
fi
tmux kill-server >/dev/null 2>&1 || true

say "PASS $DISTRO ($CHECKS checks)"
