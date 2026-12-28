# Proton VPN

An unofficial **Linux client for Proton VPN**, built with Rust, GTK4, and
libadwaita. It uses your Proton account and connects through NetworkManager
with WireGuard or OpenVPN.

![Proton VPN connected to a server in Athens, with the map and the protection status](design/dark/connected.png)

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

## Screens

![Proton VPN app banner](docs/app.png)

Every screen of the interface design, in the dark and the light theme. The pictures are in
[`design/`](design). The app follows this design with a few small differences.

### Dark theme

| | |
| --- | --- |
| ![Connected](design/dark/connected.png)<br>Connected | ![Connecting](design/dark/connecting.png)<br>Connecting |
| ![Disconnected](design/dark/disconnected.png)<br>Disconnected | ![Switching server](design/dark/switching-server.png)<br>Switching server |
| ![Main menu](design/dark/main-menu.png)<br>Main menu | ![Narrow window](design/dark/narrow-window.png)<br>Narrow window |
| ![Search results](design/dark/search-results.png)<br>Search results | ![Search, no match](design/dark/search-no-match.png)<br>Search, no match |
| ![Loading servers](design/dark/loading-servers.png)<br>Loading servers | ![Servers did not load](design/dark/servers-did-not-load.png)<br>Servers did not load |
| ![Sign in](design/dark/sign-in.png)<br>Sign in | ![Sign in, wrong password](design/dark/sign-in-wrong-password.png)<br>Sign in, wrong password |
| ![Two-factor authentication](design/dark/two-factor-authentication.png)<br>Two-factor authentication | ![Settings, General](design/dark/settings-general.png)<br>Settings, General |
| ![Settings, Connection](design/dark/settings-connection.png)<br>Settings, Connection | ![Settings, Features](design/dark/settings-features.png)<br>Settings, Features |
| ![Settings, Account](design/dark/settings-account.png)<br>Settings, Account | ![About](design/dark/about.png)<br>About |

### Light theme

<details>
<summary>Show the light theme</summary>

| | |
| --- | --- |
| ![Connected](design/light/connected.png)<br>Connected | ![Connecting](design/light/connecting.png)<br>Connecting |
| ![Disconnected](design/light/disconnected.png)<br>Disconnected | ![Switching server](design/light/switching-server.png)<br>Switching server |
| ![Main menu](design/light/main-menu.png)<br>Main menu | ![Narrow window](design/light/narrow-window.png)<br>Narrow window |
| ![Search results](design/light/search-results.png)<br>Search results | ![Search, no match](design/light/search-no-match.png)<br>Search, no match |
| ![Loading servers](design/light/loading-servers.png)<br>Loading servers | ![Servers did not load](design/light/servers-did-not-load.png)<br>Servers did not load |
| ![Sign in](design/light/sign-in.png)<br>Sign in | ![Sign in, wrong password](design/light/sign-in-wrong-password.png)<br>Sign in, wrong password |
| ![Two-factor authentication](design/light/two-factor-authentication.png)<br>Two-factor authentication | ![Settings, General](design/light/settings-general.png)<br>Settings, General |
| ![Settings, Connection](design/light/settings-connection.png)<br>Settings, Connection | ![Settings, Features](design/light/settings-features.png)<br>Settings, Features |
| ![Settings, Account](design/light/settings-account.png)<br>Settings, Account | ![About](design/light/about.png)<br>About |

</details>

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
