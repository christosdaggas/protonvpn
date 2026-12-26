# Proton VPN

An unofficial **Linux client for Proton VPN**, built with Rust, GTK4, and
libadwaita. It uses your Proton account and connects through NetworkManager
with WireGuard or OpenVPN.

![Proton VPN app banner](docs/app.png)

## Install on Fedora

Download the RPM for your Fedora release and architecture from
[GitHub Releases](https://github.com/christosdaggas/protonvpn/releases/latest),
or [build one below](#build-from-source). Example for Fedora 45 (`x86_64`):

```bash
sudo dnf install ./proton-vpn-rs-1.0.0-1.fc45.x86_64.rpm
```

This also upgrades an existing installation. Open **Proton VPN** from the app
menu. To uninstall, use **GNOME Software → Installed → Proton VPN → Uninstall**
or `sudo dnf remove proton-vpn-rs`.

## Using Proton VPN

Sign in and choose **Quick connect**, or search for a server and save favorites.
The dashboard shows your VPN exit, session time, and traffic. Some servers and
features require a paid plan.

On desktops with a compatible system tray, minimizing keeps the VPN running.
Choose **Open Proton VPN** from the tray to bring back the window.

## Build from source

On Fedora, install build dependencies and build the RPM:

```bash
sudo dnf builddep packaging/rpm/proton-vpn-rs.spec
bash scripts/package-rpm.sh
```

The RPM goes in `dist/rpm/`. To build and run without packaging:

```bash
cargo build --release --locked
./target/release/rust-client
```

Run the unit tests with `cargo test --locked`.

## App data

The app ID is `com.chrisdaggas.protonvpn`. Default paths are
`~/.config/daggas/protonvpn` for settings, `~/.local/share/daggas/protonvpn`
for recent connections, and `~/.cache/protonvpn` for temporary files.
Session tokens stay in the desktop keyring.

## License

[GPL-3.0-or-later](LICENSE). The Linux release history in `assets/` comes from
[Proton's GTK app](https://github.com/ProtonVPN/proton-vpn-gtk-app/tree/7abaa305f0bd8f98778b46281edd7d792521d3c1/proton/vpn/app/gtk/assets).
The country flags come from [flag-icons](https://github.com/lipis/flag-icons)
under the [MIT license](assets/flags-LICENSE).

Maintainer: [Christos A. Daggas](https://chrisdaggas.com) ·
[info@chrisdaggas.com](mailto:info@chrisdaggas.com)
