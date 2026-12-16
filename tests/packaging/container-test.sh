#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Runs inside an ephemeral distro container. The host runner mounts the
# repository read-only at /src and this script at
# /usr/local/bin/fzpm-packaging-test. The container copies the tree, builds
# the package for FZPM_PACKAGING_TARGET, installs it and verifies the result.
set -eu

target="${FZPM_PACKAGING_TARGET:?FZPM_PACKAGING_TARGET is required}"
version="${FZPM_PACKAGING_VERSION:?FZPM_PACKAGING_VERSION is required}"
work=/work
src=/src
tree="$work/fzpm"
source_tarball="$work/fzpm-$version.tar.gz"
artifacts=/artifacts
pkgname=fzpm
checks=0

mkdir -p "$artifacts"

say() { printf '%s\n' "$*"; }
pass() {
    checks=$((checks + 1))
    say "ok $checks - $*"
}
fail() {
    say "not ok - $*"
    exit 1
}

check_rust() {
    rustc --version >/dev/null 2>&1 || fail "rustc is not installed"
    actual="$(rustc --version | awk '{print $2}')"
    lowest="$(printf '%s\n%s\n' 1.88 "$actual" | sort -V | head -n 1)"
    [ "$lowest" = "1.88" ] || fail "rustc $actual is older than the 1.88 MSRV"
    pass "rustc $actual satisfies the 1.88 MSRV"
}

check_fzf() {
    fzf --version >/dev/null 2>&1 || fail "fzf is not installed"
    actual="$(fzf --version | awk '{print $1}')"
    lowest="$(printf '%s\n%s\n' 0.71 "$actual" | sort -V | head -n 1)"
    [ "$lowest" = "0.71" ] || fail "fzf $actual is older than the 0.71 minimum"
    pass "fzf $actual satisfies the 0.71 minimum"
}

check_runtime_dependencies() {
    package="$1"
    case "$target" in
    arch | aur)
        metadata="$(pacman -Qip "$package")" ||
            fail "pacman could not read $package"
        for dependency in sh fzf\>=0.71 glibc libgcc hicolor-icon-theme; do
            case "$metadata" in
            *"$dependency"*) ;;
            *) fail "$pkgname does not declare the $dependency dependency" ;;
            esac
        done
        pass "$pkgname declares its runtime dependencies"
        ;;
    debian)
        metadata="$(dpkg-deb -f "$package" Depends)" ||
            fail "dpkg could not read $package"
        for dependency in "fzf (>= 0.71)" hicolor-icon-theme; do
            case "$metadata" in
            *"$dependency"*) ;;
            *) fail "the Debian package does not declare the $dependency dependency" ;;
            esac
        done
        pass "the Debian package declares its runtime dependencies"
        ;;
    fedora)
        metadata="$(rpm -qp --requires "$package")" ||
            fail "rpm could not read $package"
        for dependency in "fzf >= 0.71" hicolor-icon-theme; do
            case "$metadata" in
            *"$dependency"*) ;;
            *) fail "the RPM does not declare the $dependency dependency" ;;
            esac
        done
        pass "the RPM declares its runtime dependencies"
        ;;
    esac
}

check_srcinfo() {
    recipe="$1"
    expected="$work/$(basename "$recipe").srcinfo"
    su - builder -c "cd '$recipe' && makepkg --printsrcinfo" >"$expected" ||
        fail "makepkg --printsrcinfo failed for $recipe"
    if ! diff -u "$recipe/.SRCINFO" "$expected"; then
        fail "$recipe/.SRCINFO is not in sync with its PKGBUILD"
    fi
    pass "$(basename "$recipe")/.SRCINFO matches makepkg --printsrcinfo"
}

check_binary() {
    [ -x /usr/bin/fzpm ] || fail "/usr/bin/fzpm is missing"
    if [ -e /usr/bin/fzpm-launch ]; then
        fail "/usr/bin/fzpm-launch should not be installed"
    fi
    out="$(fzpm --version)"
    case "$out" in
    "fzpm $version"*) pass "installed fzpm reports $out" ;;
    *) fail "unexpected fzpm --version: $out" ;;
    esac
    fzpm --help >/dev/null
    pass "fzpm --help works"
}

check_desktop() {
    for action in install update remove; do
        [ -f "/usr/share/applications/fzpm-$action.desktop" ] ||
            fail "fzpm-$action.desktop is missing"
        grep -q "^Exec=fzpm --terminal $action$" \
            "/usr/share/applications/fzpm-$action.desktop" ||
            fail "fzpm-$action.desktop does not use the in-binary launcher"
    done
    [ -f /usr/share/icons/hicolor/512x512/apps/fzpm.png ] ||
        fail "the fzpm icon is missing"
    pass "desktop launchers and icon are installed"
}

check_doc() {
    [ -f "/usr/share/doc/$pkgname/README.md" ] ||
        [ -f "/usr/share/doc/$pkgname/README.md.gz" ] ||
        fail "README.md is missing"
    [ -f "/usr/share/doc/$pkgname/CHANGELOG.md" ] ||
        [ -f "/usr/share/doc/$pkgname/CHANGELOG.md.gz" ] ||
        fail "CHANGELOG.md is missing"
    pass "README and changelog are installed"
}

check_license() {
    [ -f "/usr/share/licenses/$pkgname/LICENSE" ] ||
        fail "the license is missing"
    pass "the license is installed"
}

check_backend() {
    case "$target" in
    arch | aur) manager=pacman; plan="pacman -S --needed --noconfirm -- fzf" ;;
    debian) manager=apt; plan="apt-get install -y -- fzf" ;;
    fedora) manager=dnf; plan="dnf -y --refresh install -- fzf" ;;
    *) return 0 ;;
    esac
    out="$(fzpm install --yes --dry-run --no-refresh fzf 2>&1)" ||
        fail "installed fzpm could not plan a $manager install"
    case "$out" in
    *"$plan"*) pass "installed fzpm drives $manager" ;;
    *)
        say "--- fzpm install --dry-run output ---"
        printf '%s\n' "$out"
        fail "installed fzpm did not use $manager"
        ;;
    esac
}

say "== fzpm packaging test: $target =="
mkdir -p "$tree"
say "-- copying the working tree"
tar -C "$src" --exclude=target --exclude=.git \
    --exclude=fuzz/artifacts -cf - . | tar -C "$tree" -xf -
rm -rf "$tree/target" "$tree/fuzz/target" "$tree/fuzz/artifacts"

say "-- creating fzpm-$version.tar.gz"
tar -C "$work" --transform "s,^fzpm,fzpm-$version," \
    -czf "$source_tarball" fzpm
mkdir -p "$work/cache/cargo"

case "$target" in
arch | aur)
    say "-- installing Arch build dependencies"
    pacman -Syu --noconfirm --needed \
        base-devel rust curl git fzf hicolor-icon-theme >/dev/null
    check_rust
    check_fzf

    id builder >/dev/null 2>&1 || useradd -m builder
    if [ "$target" = "aur" ]; then
        pkgname=fzpm-git
        pkgdir="$tree/packaging/aur/fzpm-git"
        package_pattern="fzpm-git-*.pkg.tar.*"
        # Do not clone over the source tree itself; keep VCS sources apart.
        srcdest="$work/aur-sources"
        mkdir -p "$srcdest"
        say "-- preparing a local git source for fzpm-git"
        # A rootful container can see the checkout as another user's files;
        # normalize ownership before creating the local Git repository.
        chown -R 0:0 "$tree"
        git init -q "$tree"
        git -C "$tree" config user.name "fzpm packaging test"
        git -C "$tree" config user.email "fzpm@example.invalid"
        git -C "$tree" add -A
        git -C "$tree" commit -qm "packaging test"
    else
        pkgdir="$tree/packaging/arch"
        package_pattern="fzpm-$version-*.pkg.tar.*"
        srcdest="$work"

        # makepkg also looks for sources in the recipe directory. Remove a
        # downloaded release archive so the build always uses the tree that
        # this test just copied.
        rm -f "$pkgdir/$pkgname-$version.tar.gz"

        # A recorded checksum must belong to the archive that the recipe
        # names. The version bump puts the SKIP placeholder back, so a
        # download only happens once the release archive exists.
        recorded="$(sed -n "s/^sha256sums=('\([^']*\)')$/\1/p" \
            "$pkgdir/PKGBUILD" | head -n 1)"
        [ -n "$recorded" ] ||
            fail "could not read the source checksum from the PKGBUILD"
        if [ "$recorded" != "SKIP" ]; then
            project_url="$(sed -n "s/^url='\([^']*\)'$/\1/p" "$pkgdir/PKGBUILD" \
                | head -n 1)"
            [ -n "$project_url" ] ||
                fail "could not read the project address from the PKGBUILD"
            archive="$project_url/archive/refs/tags/v$version.tar.gz"
            curl --retry 3 -fsSL -o "$work/release-source.tar.gz" "$archive" ||
                fail "could not download the release archive $archive"
            actual="$(sha256sum "$work/release-source.tar.gz" | awk '{print $1}')"
            [ "$actual" = "$recorded" ] ||
                fail "the recorded source checksum does not match $archive"
            pass "the recorded source checksum matches the release archive"
        fi
    fi
    chown -R builder:builder "$work"

    say "-- checking the committed .SRCINFO"
    check_srcinfo "$pkgdir"
    if [ "$target" = "aur" ]; then
        # Build the VCS recipe from this checkout instead of the public remote.
        # The committed .SRCINFO was checked before this local-only rewrite.
        sed -i "s#^source=.*#source=(\"git+file://$tree\")#" \
            "$pkgdir/PKGBUILD"
    fi

    say "-- makepkg ($target)"
    su - builder -c "
        cd '$pkgdir' &&
        CARGO_HOME='$work/cache/cargo' SRCDEST='$srcdest' \
            makepkg -f --nocheck --skipinteg
    " || fail "makepkg failed"
    package="$(find "$pkgdir" -maxdepth 1 \
        -name "$package_pattern" ! -name "*-debug-*" | head -n 1)"
    [ -n "$package" ] || fail "makepkg produced no package"
    check_runtime_dependencies "$package"
    contents="$(pacman -Qlp "$package")"
    case "$contents" in
    *"usr/share/doc/$pkgname/README.md"*) pass "README is packaged" ;;
    *) fail "README is missing from the package" ;;
    esac
    case "$contents" in
    *"usr/share/doc/$pkgname/CHANGELOG.md"*) pass "changelog is packaged" ;;
    *) fail "CHANGELOG.md is missing from the package" ;;
    esac
    pacman -U --noconfirm "$package" >/dev/null
    pass "pacman installed $(basename "$package")"
    cp "$package" "$artifacts/"
    ;;
crates)
    say "-- installing the Rust toolchain"
    pacman -Syu --noconfirm --needed base-devel rust >/dev/null
    check_rust

    say "-- cargo package"
    (
        cd "$tree" &&
            CARGO_HOME="$work/cache/cargo" cargo package --locked
    ) || fail "cargo package failed"
    crate="$(find "$tree/target/package" -maxdepth 1 \
        -name "fzpm-$version.crate" | head -n 1)"
    [ -n "$crate" ] || fail "cargo package produced no .crate file"
    contents="$(tar -tf "$crate")"
    for file in src/main.rs Cargo.toml Cargo.lock LICENSE README.md CHANGELOG.md; do
        case "$contents" in
        *"fzpm-$version/$file"*) ;;
        *) fail "the crate does not contain $file" ;;
        esac
    done
    pass "the crate carries the sources, manifests, README, changelog and license"
    # `cargo install` builds only the binary, so the directories that only the
    # repository needs stay out of the package that users download.
    for directory in .github assets debian docs fuzz packaging scripts tests; do
        case "$contents" in
        *"fzpm-$version/$directory/"*)
            fail "the crate contains $directory/, which cargo install does not build"
            ;;
        esac
    done
    pass "the crate leaves the repository-only directories out"

    say "-- cargo install from the packaged sources"
    CARGO_HOME="$work/cache/cargo" cargo install --locked --root /usr \
        --path "$tree/target/package/fzpm-$version" >/dev/null ||
        fail "cargo install failed"
    check_binary
    cp "$crate" "$artifacts/"
    pass "crate written"
    say "PASS crates ($checks checks)"
    exit 0
    ;;
debian)
    say "-- installing Debian build dependencies"
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y --no-install-recommends \
        build-essential ca-certificates debhelper cargo rustc fakeroot fzf \
        hicolor-icon-theme >/dev/null
    check_rust
    check_fzf

    id builder >/dev/null 2>&1 || useradd -m builder
    chown -R builder:builder "$work"

    say "-- dpkg-buildpackage"
    su - builder -c "
        cd '$tree' &&
        CARGO_HOME='$work/cache/cargo' DEB_BUILD_OPTIONS=nocheck \
            dpkg-buildpackage -b -us -uc
    " || fail "dpkg-buildpackage failed"
    package="$(find "$work" -maxdepth 1 -name "fzpm_${version}-*.deb" | head -n 1)"
    [ -n "$package" ] || fail "dpkg-buildpackage produced no .deb"
    check_runtime_dependencies "$package"
    contents="$(dpkg-deb -c "$package")"
    case "$contents" in
    *usr/share/doc/fzpm/README.md*) pass "README is packaged" ;;
    *) fail "README is missing from the .deb" ;;
    esac
    case "$contents" in
    *usr/share/doc/fzpm/changelog.gz*) pass "upstream changelog is packaged" ;;
    *) fail "the upstream changelog is missing from the .deb" ;;
    esac
    case "$contents" in
    *usr/share/doc/fzpm/copyright*) pass "copyright is packaged" ;;
    *) fail "copyright is missing from the .deb" ;;
    esac
    case "$contents" in
    *usr/share/doc/fzpm/LICENSE*) pass "LICENSE is packaged" ;;
    *) fail "LICENSE is missing from the .deb" ;;
    esac
    dpkg -i "$package" >/dev/null
    pass "dpkg installed $(basename "$package")"
    changes="$(find "$work" -maxdepth 1 -name 'fzpm_*.changes' | head -n 1)"
    buildinfo="$(find "$work" -maxdepth 1 -name 'fzpm_*.buildinfo' | head -n 1)"
    [ -n "$changes" ] || fail "dpkg-buildpackage produced no .changes"
    [ -n "$buildinfo" ] || fail "dpkg-buildpackage produced no .buildinfo"
    cp "$package" "$changes" "$buildinfo" "$artifacts/"
    pass "Debian changes and buildinfo written"
    ;;
fedora)
    say "-- installing Fedora build dependencies"
    dnf install -y --setopt=install_weak_deps=False \
        rpm-build cargo rust gcc util-linux findutils patch tar gzip \
        ca-certificates fzf hicolor-icon-theme >/dev/null
    check_rust
    check_fzf

    say "-- vendoring locked crates for the source RPM"
    mkdir -p "$tree/.cargo"
    if ! (cd "$tree" &&
        CARGO_HOME="$work/cache/cargo" \
            cargo vendor --locked vendor >.cargo/config.toml); then
        fail "cargo vendor failed"
    fi
    tar -C "$work" --transform "s,^fzpm,fzpm-$version," \
        -czf "$source_tarball" fzpm

    mkdir -p "$work/rpmbuild/BUILD" "$work/rpmbuild/BUILDROOT" \
        "$work/rpmbuild/RPMS" "$work/rpmbuild/SOURCES" \
        "$work/rpmbuild/SPECS" "$work/rpmbuild/SRPMS"
    cp "$source_tarball" "$work/rpmbuild/SOURCES/"

    say "-- rpmbuild"
    CARGO_HOME="$work/cache/cargo" rpmbuild -ba --nocheck \
        --define "_topdir $work/rpmbuild" \
        --define "_sourcedir $work/rpmbuild/SOURCES" \
        "$tree/packaging/fedora/fzpm.spec" || fail "rpmbuild failed"
    package="$(find "$work/rpmbuild/RPMS" -name "fzpm-${version}-*.rpm" | head -n 1)"
    [ -n "$package" ] || fail "rpmbuild produced no RPM"
    check_runtime_dependencies "$package"
    rpm -i --nosignature "$package" >/dev/null
    pass "rpm installed $(basename "$package")"
    srpm="$(find "$work/rpmbuild/SRPMS" -maxdepth 1 \
        -name "fzpm-${version}-*.src.rpm" | head -n 1)"
    [ -n "$srpm" ] || fail "rpmbuild produced no source RPM"
    cp "$package" "$srpm" "$artifacts/"
    pass "source RPM written"
    ;;
*)
    fail "unknown packaging target: $target"
    ;;
esac

check_binary
check_desktop

case "$target" in
arch | aur)
    # The archlinux container image excludes usr/share/doc in pacman.conf,
    # so the README was checked from the package contents above.
    check_license
    ;;
fedora)
    check_doc
    check_license
    ;;
debian)
    # Debian's slim images exclude /usr/share/doc at install time, so the
    # documentation and license were checked from the .deb above.
    ;;
esac
check_backend

say "PASS $target ($checks checks)"
