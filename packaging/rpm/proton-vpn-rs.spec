%global debug_package %{nil}
%global app_id com.chrisdaggas.protonvpn

Name:           proton-vpn-rs
Version:        1.0.0
Release:        1%{?dist}
Summary:        Native GTK client for Proton VPN
License:        GPL-3.0-or-later AND MIT
URL:            https://chrisdaggas.com
Packager:       Christos A. Daggas <info@chrisdaggas.com>
Source0:        %{name}-%{version}.tar.gz

ExclusiveArch:  %{rust_arches}
BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  cmake
BuildRequires:  make
BuildRequires:  pkgconfig(gtk4) >= 4.10
BuildRequires:  pkgconfig(libadwaita-1) >= 1.4
BuildRequires:  pkgconfig(libudev)
BuildRequires:  pkgconfig(openssl)
BuildRequires:  desktop-file-utils
BuildRequires:  appstream

Requires:       NetworkManager
Requires:       NetworkManager-openvpn
Requires:       hicolor-icon-theme
Requires:       /usr/bin/gpgv
Requires:       /usr/share/dbus-1/services/org.freedesktop.secrets.service

# Run against the final binary RPM, after file-based provides are generated.
%define _build_pkgcheck /bin/sh "%{_builddir}/check-%{name}-provides"
%global _nonzero_exit_pkgcheck_terminate_build 1

%description
A native Rust and GTK client for Proton VPN. Search for servers, save
favorites, and connect over WireGuard or OpenVPN using NetworkManager.
The dashboard shows your VPN exit location and live session details.

%prep
%autosetup

%build
cargo build --release --locked

%install
install -Dpm 0755 "${CARGO_TARGET_DIR:-target}/release/rust-client" \
    "%{buildroot}%{_bindir}/%{name}"
install -Dpm 0644 "assets/%{app_id}.desktop" \
    "%{buildroot}%{_datadir}/applications/%{app_id}.desktop"
install -Dpm 0644 "assets/%{app_id}.metainfo.xml" \
    "%{buildroot}%{_metainfodir}/%{app_id}.metainfo.xml"
install -Dpm 0644 assets/proton-vpn-logo.svg \
    "%{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg"
cat > "%{_builddir}/check-%{name}-provides" <<'CHECK_RPM'
set -eu
provides=$(rpm -qp --provides "$1")
for capability in "application(%{app_id}.desktop)" "metainfo(%{app_id}.metainfo.xml)"; do
    if ! printf '%%s\n' "$provides" | grep -Fxq "$capability"; then
        printf 'Missing RPM capability: %%s\n' "$capability" >&2
        exit 1
    fi
done
CHECK_RPM

%check
desktop-file-validate "%{buildroot}%{_datadir}/applications/%{app_id}.desktop"
appstreamcli validate-tree --no-net "%{buildroot}"
test "$("%{buildroot}%{_bindir}/%{name}" --version)" = "%{version}"

%files
%license LICENSE assets/flags-LICENSE
%doc README.md docs
%{_bindir}/%{name}
%{_datadir}/applications/%{app_id}.desktop
%{_metainfodir}/%{app_id}.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg

%changelog
* Sat Dec 26 2026 Christos A. Daggas <info@chrisdaggas.com> - 1.0.0-1
- First stable release with the redesigned interface, full-width exit map,
  country flag images, server load bars, and grouped settings.

* Sat Dec 26 2026 Christos A. Daggas <info@chrisdaggas.com> - 0.1.0-7
- Redesign the interface in the dark and light themes, with a full-width map
  that highlights the exit country.
- Show country flags as images and server load as a bar in the server list.
- Offer Disconnect beside Switch server while connected.
- Group the settings into cards and hide split tunneling rules while it is off.
- Correct the fallback map positions of Australia, Brazil, France and Kazakhstan.

* Thu Dec 10 2026 Christos A. Daggas <info@chrisdaggas.com> - 0.1.0-6
- Show the server IP in the session card for OpenVPN connections.
- Add inner padding to the server filter buttons.

* Thu Dec 10 2026 Christos A. Daggas <info@chrisdaggas.com> - 0.1.0-5
- Show the sidebar scrollbar beside the country cards and space out the filters.
- Show the app logo and developer on a single About page.
- Report an expired session as such and recover from an unreadable settings file.

* Thu Dec 10 2026 Christos A. Daggas <info@chrisdaggas.com> - 0.1.0-4
- Keep Proton VPN in the system tray when minimizing the window.

* Thu Dec 10 2026 Christos A. Daggas <info@chrisdaggas.com> - 0.1.0-3
- Rename the desktop application to Proton VPN and migrate its local storage.

* Thu Dec 10 2026 Christos A. Daggas <info@chrisdaggas.com> - 0.1.0-2
- Package the desktop launcher, AppStream metadata, and icon for GNOME Software.
