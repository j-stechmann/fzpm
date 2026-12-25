# SPDX-License-Identifier: GPL-2.0-only
%global debug_package %{nil}

Name:           fzpm
Version:        0.6.4
Release:        1%{?dist}
Summary:        Instant, automation-friendly fzf frontend for package managers
License:        GPL-2.0-only
URL:            https://github.com/j-stechmann/fzpm
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/%{name}-%{version}.tar.gz

BuildRequires:  ca-certificates
BuildRequires:  cargo
BuildRequires:  gcc
BuildRequires:  rust >= 1.88
BuildRequires:  util-linux
Requires:       fzf >= 0.71
Requires:       hicolor-icon-theme
Recommends:     flatpak
Recommends:     xdg-terminal-exec >= 0.13

%description
fzpm is a frontend to package managers rather than a replacement for them.
It opens fzf immediately from a cached package list and streams fresh results
from pacman/AUR, apt, dnf and Flatpak in the background.

Explicit package names skip the picker; actions run without a confirmation
prompt by default (set FZPM_CONFIRM=1 to restore it; --yes skips it); --json
produces machine-readable output, and every command has a stable exit code.
Preview and action commands are delegated to the package managers themselves.

%prep
%autosetup

%build
cargo build --release --locked

%check
cargo test --release --locked --all-targets

%install
install -Dm755 target/release/fzpm %{buildroot}%{_bindir}/fzpm
# Cargo's release profile strips the binary, but Fedora's Rust flags pass
# -Cstrip=none. This package has no debuginfo subpackage, so strip the
# installed binary explicitly instead of shipping its symbols.
%{__strip} %{buildroot}%{_bindir}/fzpm
install -Dm644 assets/desktop/fzpm-install.desktop \
    %{buildroot}%{_datadir}/applications/fzpm-install.desktop
install -Dm644 assets/desktop/fzpm-update.desktop \
    %{buildroot}%{_datadir}/applications/fzpm-update.desktop
install -Dm644 assets/desktop/fzpm-remove.desktop \
    %{buildroot}%{_datadir}/applications/fzpm-remove.desktop
install -Dm644 assets/desktop/fzpm.png \
    %{buildroot}%{_datadir}/icons/hicolor/512x512/apps/fzpm.png

%files
%{_bindir}/fzpm
%{_datadir}/applications/fzpm-install.desktop
%{_datadir}/applications/fzpm-update.desktop
%{_datadir}/applications/fzpm-remove.desktop
%{_datadir}/icons/hicolor/512x512/apps/fzpm.png
%license LICENSE
%doc README.md CHANGELOG.md

%changelog
* Fri Dec 25 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.6.4-1
- Release 0.6.4 with a compact ALL update card and confirmation summary.

* Wed Dec 16 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.6.3-1
- Add a Keep a Changelog changelog and verify the Arch source checksum in the packaging test.

* Wed Dec 16 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.6.2-1
- Release 0.6.2 with a hold prompt that ignores keys typed during the action.

* Sat Dec 12 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.6.1-1
- Release 0.6.1 with crates.io packaging and without the Flatpak package.

* Sat Dec 12 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.6.0-1
- Release 0.6.0 with the modular architecture and strict cache locking.

* Mon Dec 07 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.5.0-1
- Release 0.5.0 with dependency cleanup and opt-in confirmation.

* Sun Dec 06 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.4.1-1
- Release 0.4.1 with Ctrl+C picker cleanup.

* Sun Dec 06 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.4.0-1
- Release 0.4.0 with the in-binary desktop terminal launcher.

* Fri Dec 04 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.3.0-1
- Release 0.3.0 with CI distro matrices and cache/action hardening.

* Wed Dec 02 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.2.0-1
- Release 0.2.0 with native packaging for Arch/AUR, Debian/Ubuntu, Fedora and Flatpak.

* Tue Dec 01 2026 Jonathan Stechmann <69059260+j-stechmann@users.noreply.github.com> - 0.1.0-1
- Initial Fedora packaging.
