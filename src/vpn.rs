//! Activate and monitor account-authenticated VPN profiles through NetworkManager.
use crate::api::{FEATURE_P2P, LogicalServer, PhysicalServer, ProtonApi, VpnCredentials};
use crate::session::Session;
use crate::{
    agent::Identity,
    preferences::{KillSwitch, Protocol, SplitMode, TunnelOptions},
    services,
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::StreamExt;
use std::{collections::HashMap, net::IpAddr, path::Path, time::Duration};
use tempfile::TempDir;
use tokio::sync::oneshot;
use zbus::{
    Connection, Proxy,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

pub(crate) const NM: &str = "org.freedesktop.NetworkManager";
pub(crate) const NM_PATH: &str = "/org/freedesktop/NetworkManager";
pub(crate) const NM_ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
pub const PROTON_FWMARK: u32 = 245447468;
/// Every protocol uses the same tunnel interface name.
pub(crate) const TUNNEL_IFACE: &str = "proton0";
/// Proton's in-tunnel gateway: DNS, the local agent and NAT-PMP.
pub(crate) const GATEWAY_V4: &str = "10.2.0.1";
pub(crate) const GATEWAY_V6: &str = "2a07:b944::2:1";
/// Prefix of the connection detail that carries the server address to the session card.
pub(crate) const SERVER_IP_DETAIL: &str = "Server IP: ";
pub(crate) type Props = HashMap<&'static str, Value<'static>>;
pub(crate) type Settings = HashMap<&'static str, Props>;

/// NetworkManager `connection.permissions` limiting a profile to this user.
pub(crate) fn owner_permission() -> Value<'static> {
    Value::from(vec![format!(
        "user:{}:",
        gtk4::glib::user_name().to_string_lossy()
    )])
}

pub(crate) fn ip_disabled() -> Props {
    HashMap::from([("method", Value::from("disabled"))])
}

fn block<'a>(config: &'a str, begin: &str, end: &str) -> Result<&'a str> {
    let (_, rest) = config
        .split_once(begin)
        .context("Incomplete OpenVPN configuration from Proton")?;
    let (value, _) = rest
        .split_once(end)
        .context("Incomplete OpenVPN configuration from Proton")?;
    Ok(value.trim())
}

fn peer<'a>(config: &str, server: &'a LogicalServer) -> Result<(&'a PhysicalServer, Vec<String>)> {
    let endpoints: Vec<_> = config
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            if words.next()? != "remote" {
                return None;
            }
            Some((
                words.next()?.parse::<IpAddr>().ok()?,
                words.next()?.parse::<u16>().ok()?,
            ))
        })
        .collect();
    let peer = server
        .physical_servers
        .iter()
        .find(|peer| {
            peer.status == 1
                && !peer.domain.is_empty()
                && endpoints.iter().any(|(ip, _)| *ip == peer.ip)
        })
        .context("No active OpenVPN endpoint matches this server. Refresh the server list.")?;
    let remotes = endpoints
        .into_iter()
        .filter(|(ip, _)| *ip == peer.ip)
        .map(|(ip, port)| std::net::SocketAddr::new(ip, port).to_string())
        .collect();
    Ok((peer, remotes))
}

fn profile<'a>(
    server: &'a LogicalServer,
    creds: VpnCredentials,
    config: &str,
    dir: &Path,
    options: &TunnelOptions,
    identity: Option<&Identity>,
) -> Result<(Settings, &'a PhysicalServer)> {
    let (peer, remotes) = peer(config, server)?;
    let ca = dir.join("ca.pem");
    let tls = dir.join("tls-crypt.key");
    // Read only the trust material and endpoints, never run scripts from the downloaded .ovpn.
    std::fs::write(&ca, block(config, "<ca>", "</ca>")?)?;
    std::fs::write(&tls, block(config, "<tls-crypt>", "</tls-crypt>")?)?;
    let mut username = creds.username;
    if let Some(label) = peer.label.as_deref().filter(|s| !s.is_empty()) {
        username.push_str("+b:");
        username.push_str(label);
    }
    let mut data: HashMap<&str, String> = HashMap::from([
        ("connection-type", "password".into()),
        ("username", username),
        ("remote", remotes.join(",")),
        ("ca", ca.to_string_lossy().into_owned()),
        ("tls-crypt", tls.to_string_lossy().into_owned()),
        ("remote-cert-tls", "server".into()),
        ("verify-x509-name", format!("name:{}", peer.domain)),
        ("cipher", "AES-256-GCM".into()),
        ("reneg-seconds", "0".into()),
    ]);
    data.insert("dev", TUNNEL_IFACE.into());
    data.insert("dev-type", "tun".into());
    if options.protocol == Protocol::OpenVpnTcp {
        data.insert("proto-tcp", "yes".into());
    }
    if options.ipv6 && server.supports_ipv6() {
        data.insert("push-peer-info", "yes".into());
    }
    let mut secrets = HashMap::new();
    if let Some(identity) = identity {
        let cert = dir.join("client.crt");
        let key = dir.join("client.key");
        std::fs::write(&cert, identity.cert.to_pem()?)?;
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key)?
            .write_all(&zeroize::Zeroizing::new(
                identity.key.private_key_to_pem_pkcs8()?,
            ))?;
        data.remove("username");
        data.insert("connection-type", "tls".into());
        data.insert("cert", cert.to_string_lossy().into_owned());
        data.insert("key", key.to_string_lossy().into_owned());
    } else {
        secrets.insert("password", creds.password);
    }
    let ip = || {
        HashMap::from([
            ("method", Value::from("auto")),
            ("dns-priority", Value::from(-1500i32)),
            ("dns-search", Value::from(vec!["~."])),
        ])
    };
    let mut settings = HashMap::from([
        (
            "connection",
            HashMap::from([
                ("id", Value::from(format!("Proton VPN · {}", server.name))),
                ("type", Value::from("vpn")),
                ("permissions", owner_permission()),
                ("autoconnect", Value::from(false)),
            ]),
        ),
        (
            "vpn",
            HashMap::from([
                (
                    "service-type",
                    Value::from("org.freedesktop.NetworkManager.openvpn"),
                ),
                ("data", Value::from(data)),
                ("secrets", Value::from(secrets)),
                ("timeout", Value::from(45u32)),
            ]),
        ),
        ("ipv4", ip()),
        ("ipv6", ip()),
    ]);
    configure_ip(&mut settings, options, server.supports_ipv6())?;
    Ok((settings, peer))
}

fn configure_ip(settings: &mut Settings, options: &TunnelOptions, supports_v6: bool) -> Result<()> {
    let v6 = options.ipv6 && supports_v6;
    for (family, is_v6) in [("ipv4", false), ("ipv6", true)] {
        let ip = settings.get_mut(family).context("Missing IP settings")?;
        if is_v6 && !v6 {
            ensure!(
                !options.dns.iter().any(IpAddr::is_ipv6),
                "This server cannot use the configured IPv6 DNS server."
            );
            *ip = ip_disabled();
            continue;
        }
        if !options.dns.is_empty() || !options.protocol.openvpn() {
            let dns = if options.dns.is_empty() {
                vec![if is_v6 { GATEWAY_V6 } else { GATEWAY_V4 }.to_owned()]
            } else {
                options
                    .dns
                    .iter()
                    .filter(|a| a.is_ipv6() == is_v6)
                    .map(ToString::to_string)
                    .collect()
            };
            ip.insert("dns-data", Value::from(dns));
            ip.insert("ignore-auto-dns", Value::from(true));
        }
    }
    Ok(())
}

fn wg_profile(
    server: &LogicalServer,
    peer: &PhysicalServer,
    key: String,
    ports: &serde_json::Value,
    opt: &TunnelOptions,
) -> Result<Settings> {
    let public = peer
        .public_key
        .as_deref()
        .context("Missing WireGuard public key")?;
    let ip = |address: &'static str, prefix: u32| {
        HashMap::from([
            ("method", Value::from("manual")),
            (
                "address-data",
                Value::from(vec![HashMap::from([
                    ("address", Value::from(address)),
                    ("prefix", Value::from(prefix)),
                ])]),
            ),
            ("dns-priority", Value::from(-1500i32)),
            ("dns-search", Value::from(vec!["~."])),
        ])
    };
    let mut s = HashMap::from([
        (
            "connection",
            HashMap::from([
                ("id", Value::from(format!("Proton VPN · {}", server.name))),
                ("autoconnect", Value::from(false)),
                ("permissions", owner_permission()),
            ]),
        ),
        ("ipv4", ip("10.2.0.2", 32)),
        ("ipv6", ip("2a07:b944::2:2", 128)),
    ]);
    if opt.protocol.protun() {
        use serde_json::json;
        let transport = |name, protocol| {
            if matches!(opt.protocol, Protocol::ProtunSmart) || opt.protocol == protocol {
                ports.get(name).cloned().unwrap_or(json!([]))
            } else {
                json!([])
            }
        };
        let config = json!({"version":1,"peers":[{"id":server.name,"public-key":public,"endpoint":peer.ip,
            "priority":0,"udp-ports":transport("UDP",Protocol::ProtunUdp),"tcp-ports":transport("TCP",Protocol::ProtunTcp),
            "tls-ports":transport("TLS",Protocol::Stealth)}],"pcap-file":null});
        s.get_mut("connection").unwrap().extend([
            ("type", Value::from("vpn")),
            ("interface-name", Value::from(TUNNEL_IFACE)),
        ]);
        let data = HashMap::from([
            ("settings", config.to_string().replace(',', r"\,")),
            ("private-key-flags", "0".into()),
        ]);
        s.insert(
            "vpn",
            HashMap::from([
                (
                    "service-type",
                    Value::from("org.freedesktop.NetworkManager.protun"),
                ),
                ("data", Value::from(data)),
                (
                    "secrets",
                    Value::from(HashMap::from([("private-key", key)])),
                ),
            ]),
        );
        for family in ["ipv4", "ipv6"] {
            s.get_mut(family)
                .unwrap()
                .insert("auto-route-ext-gw", Value::from(0i32));
        }
    } else {
        let port = ports["UDP"][0]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .context("No WireGuard UDP port")?;
        let mut allowed = vec!["0.0.0.0/0"];
        if opt.ipv6 && server.supports_ipv6() {
            allowed.push("::/0");
        }
        let p = HashMap::from([
            (
                "endpoint",
                Value::from(std::net::SocketAddr::new(peer.ip, port).to_string()),
            ),
            ("public-key", Value::from(public.to_owned())),
            ("allowed-ips", Value::from(allowed)),
        ]);
        s.get_mut("connection").unwrap().extend([
            ("type", Value::from("wireguard")),
            ("interface-name", Value::from(TUNNEL_IFACE)),
        ]);
        s.insert(
            "wireguard",
            HashMap::from([
                ("private-key", Value::from(key)),
                ("peers", Value::from(vec![p])),
                ("fwmark", Value::from(PROTON_FWMARK)),
            ]),
        );
    }
    configure_ip(&mut s, opt, server.supports_ipv6())?;
    Ok(s)
}

pub(crate) async fn activate(bus: &Connection, settings: Settings) -> Result<OwnedObjectPath> {
    let nm = Proxy::new(bus, NM, NM_PATH, NM).await?;
    let options = HashMap::from([
        ("persist", Value::from("volatile")),
        ("bind-activation", Value::from("dbus-client")),
    ]);
    let auto = ObjectPath::from_static_str("/")?;
    let (_, active, _): (
        OwnedObjectPath,
        OwnedObjectPath,
        HashMap<String, OwnedValue>,
    ) = nm
        .call(
            "AddAndActivateConnection2",
            &(settings, &auto, &auto, options),
        )
        .await
        .context("NetworkManager could not activate the profile")?;
    Ok(active)
}

async fn watch_tunnel(
    bus: &Connection,
    active: OwnedObjectPath,
    connected: async_channel::Sender<()>,
) -> Result<()> {
    let proxy = Proxy::new(
        bus,
        NM,
        active,
        "org.freedesktop.NetworkManager.VPN.Connection",
    )
    .await?;
    let mut changes = proxy.receive_signal("VpnStateChanged").await?;
    let mut state = proxy.get_property::<u32>("VpnState").await?;
    let mut reason = 0u32;
    let mut reported = false;
    loop {
        match state {
            5 if !reported => {
                connected.send(()).await?;
                reported = true;
            }
            6 | 7 => {
                let message = match reason {
                    4 => "The network device disconnected.",
                    7 => "The VPN could not reach the server in time.",
                    9 => {
                        "The NetworkManager VPN plugin could not start. Check that it is installed."
                    }
                    10 | 11 => {
                        "Proton rejected the VPN credentials or the account connection limit was reached."
                    }
                    _ => "The VPN tunnel closed.",
                };
                bail!("{message} (NetworkManager reason {reason})");
            }
            _ => {}
        }
        // Check for a removed D-Bus object too (e.g. NetworkManager restarting).
        match tokio::time::timeout(Duration::from_secs(8), changes.next()).await {
            Ok(Some(signal)) => (state, reason) = signal.body().deserialize()?,
            Ok(None) => bail!("Lost contact with NetworkManager."),
            Err(_) => {
                let props = zbus::fdo::PropertiesProxy::builder(bus)
                    .destination(NM)?
                    .path(proxy.path().clone())?
                    .build()
                    .await?;
                state = props
                    .get(proxy.interface().clone(), "VpnState")
                    .await?
                    .try_into()?;
            }
        }
    }
}

// NM can report an activated OpenVPN profile after the TLS handshake but before
// the data channel can carry packets. Verify a reply on that interface before
// showing Connected for profiles which don't use Proton's local agent.
async fn confirm_openvpn(
    bus: &Connection,
    active: &OwnedObjectPath,
    options: &TunnelOptions,
) -> Result<()> {
    let mut resolvers = options.dns.clone();
    if resolvers.is_empty() {
        let connection = Proxy::new(bus, NM, active, NM_ACTIVE).await?;
        let path: OwnedObjectPath = connection.get_property("Ip4Config").await?;
        let config = Proxy::new(bus, NM, path, "org.freedesktop.NetworkManager.IP4Config").await?;
        let nameservers: Vec<HashMap<String, OwnedValue>> =
            config.get_property("NameserverData").await?;
        resolvers.extend(nameservers.iter().filter_map(|s| {
            <&str>::try_from(s.get("address")?)
                .ok()?
                .parse::<IpAddr>()
                .ok()
        }));
    }
    ensure!(
        !resolvers.is_empty(),
        "OpenVPN did not provide a DNS resolver"
    );
    let verify = async {
        loop {
            for ip in &resolvers {
                let socket =
                    tokio::net::UdpSocket::bind(if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })
                        .await?;
                socket.bind_device(Some(TUNNEL_IFACE.as_bytes()))?;
                if socket
                    .connect(std::net::SocketAddr::new(*ip, 53))
                    .await
                    .is_err()
                {
                    continue;
                }
                let mut query = [0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1]; // root NS, class IN
                query[..2].copy_from_slice(&rand::random::<u16>().to_be_bytes());
                if socket.send(&query).await.is_err() {
                    continue;
                }
                let mut reply = [0u8; 512];
                if let Ok(Ok(n)) =
                    tokio::time::timeout(Duration::from_secs(2), socket.recv(&mut reply)).await
                    && n >= 12
                    && reply[..2] == query[..2]
                    && reply[2] & 0x80 != 0
                {
                    return Ok::<(), anyhow::Error>(());
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(15), verify)
        .await
        .context("No DNS reply through the OpenVPN tunnel")?
}

pub async fn run(
    api: ProtonApi,
    session: Session,
    server: LogicalServer,
    options: TunnelOptions,
    stop: oneshot::Receiver<bool>,
    updates: async_channel::Sender<String>,
) -> Result<()> {
    // A dedicated bus connection is the lifetime of this specific VPN. Dropping it
    // also tells NM to tear down a pending activation, including on process exit.
    let bus = Connection::system()
        .await
        .context("Cannot reach NetworkManager on the system bus")?;
    let mut split_requested = false;
    let mut firewall_requested = false;
    let mut cancelled = false;
    let mut activated = None;
    let mut openvpn_files = None;
    let result = tokio::select! {
        biased;
        resume = stop => {cancelled = !resume.unwrap_or(false); Ok(())},
        result = async {
            if options.kill_switch == KillSwitch::Advanced {
                crate::guard::set(options.kill_switch,api.api_ip).await?;
                firewall_requested = true;
            }
            let credentials = api.vpn_account(&session).await?;
            ensure!(credentials.max_tier >= server.tier, "Your plan does not include {}. Choose a Free server.",server.name);
            let paid = credentials.max_tier > 0;
            ensure!(paid || (options.dns.is_empty() && options.netshield == 0 && !options.moderate_nat && !options.port_forwarding && options.split.mode == SplitMode::Off),
                "The selected VPN features require a paid plan.");
            ensure!(!options.port_forwarding || server.has(FEATURE_P2P),"Port forwarding requires a P2P server.");
            let has_ipv6 = options.ipv6 && server.supports_ipv6();
            let manual = options.protocol.openvpn() && options.netshield == 0 && options.accelerator && !options.moderate_nat && !options.port_forwarding;
            let identity = if manual { None } else { Some(Identity::obtain(&api,&session).await?) };
            let (mut settings,peer) = if options.protocol.openvpn() {
                // Fedora's confined OpenVPN helper can read these temporary files in ~/.cert.
                let parent = dirs::home_dir().context("No home directory")?.join(".cert");
                crate::storage::create_private_dir(&parent)?;
                let dir = openvpn_files.insert(TempDir::with_prefix_in("protonvpn-", parent)?);
                let config = api.openvpn_config(&session,&server,options.protocol == Protocol::OpenVpnTcp).await?;
                profile(&server,credentials,&config,dir.path(),&options,identity.as_ref())?
            } else {
                let p = server.physical_servers.iter().find(|p| p.status == 1 && p.public_key.is_some() && !p.domain.is_empty()).context("No available WireGuard peer")?;
                let config = api.request(reqwest::Method::GET,"/vpn/v2/clientconfig",None,Some(&session)).await?;
                (wg_profile(&server,p,identity.as_ref().unwrap().wireguard_key()?,&config["DefaultPorts"]["WireGuard"],&options)?,p)
            };
            if options.kill_switch != KillSwitch::Off {
                // Advanced mode was already enabled before the first API request.
                if !firewall_requested {
                    firewall_requested = true;
                    crate::guard::set(options.kill_switch,api.api_ip).await?;
                }
                crate::guard::permit_peer(&bus,peer.ip).await?;
                settings.get_mut("ipv4").unwrap().insert("route-table",Value::from(crate::guard::TUNNEL_TABLE));
            } else if options.split.mode == SplitMode::Off {
                crate::guard::ipv6_guard(&bus).await?;
            }
            if has_ipv6 && options.split.mode==SplitMode::Off {
                settings.get_mut("ipv6").unwrap().insert("route-table",Value::from(crate::guard::TUNNEL_TABLE));
            }
            if options.protocol.protun() && options.split.mode==SplitMode::Off {
                crate::guard::protun_lookup(&bus,options.kill_switch!=KillSwitch::Off,has_ipv6).await?;
            }
            if let Some(wg) = settings.get_mut("wireguard") {
                // NM's automatic WireGuard default route goes into a separate
                // fwmark table. For guarded families our explicit rules must
                // find it in TUNNEL_TABLE before reaching the blackhole.
                if options.kill_switch != KillSwitch::Off { wg.insert("ip4-auto-default-route",Value::from(0i32)); }
                if options.split.mode == SplitMode::Off { wg.insert("ip6-auto-default-route",Value::from(0i32)); }
            }
            if options.split.mode != SplitMode::Off {
                if options.protocol==Protocol::WireGuard{
                    let wg=settings.get_mut("wireguard").unwrap();
                    wg.insert("ip4-auto-default-route",Value::from(0i32));
                    wg.insert("ip6-auto-default-route",Value::from(0i32));
                    settings.get_mut("ipv4").unwrap().insert("route-table",Value::from(crate::guard::TUNNEL_TABLE));
                    if has_ipv6{settings.get_mut("ipv6").unwrap().insert("route-table",Value::from(crate::guard::TUNNEL_TABLE));}
                }
                if !options.split.apps.is_empty() {
                    split_requested = true;
                    services::split(&bus,Some(&options.split)).await?;
                }
                crate::guard::split_routes(&bus,&options,peer.ip,has_ipv6).await?;
            }
            let active = activate(&bus, settings).await?;
            activated = Some(active.clone());
            let (tx,rx) = async_channel::bounded(1);
            let monitor_nm = async {
                if options.protocol != Protocol::WireGuard { return watch_tunnel(&bus,active.clone(),tx).await; }
                let proxy = Proxy::new(&bus,NM,&active,NM_ACTIVE).await?;
                let mut changes = proxy.receive_property_changed::<u32>("State").await;
                let mut state = proxy.get_property::<u32>("State").await?;
                let mut ready = false;
                loop {
                    if state == 2 && !ready {tx.send(()).await?; ready = true;}
                    ensure!(state < 3,"The WireGuard interface disconnected");
                    state = changes.next().await.context("Lost NetworkManager")?.get().await?;
                }
            };
            tokio::select! {
                result = monitor_nm => result,
                result = async {
                    rx.recv().await?;
                    if let Some(identity) = &identity {
                        crate::agent::monitor(identity,peer,&options,paid,updates).await
                    } else {
                        confirm_openvpn(&bus,&active,&options).await?;
                        // No control channel reports the address here: use the server list's.
                        updates.send(peer.exit_ip.map(|ip| format!("{SERVER_IP_DETAIL}{ip}")).unwrap_or_default()).await?;
                        std::future::pending().await
                    }
                } => result
            }
        } => result,
    };
    #[cfg(test)]
    if result.is_err() && std::env::var_os("PVR_ROUTE_DEBUG").is_some() {
        for args in [
            &["rule", "list"][..],
            &["route", "get", "10.2.0.1", "oif", "proton0"],
            &["route", "show", "table", "245447468"],
            &["route", "show", "table", "39051"],
        ] {
            let _ = std::process::Command::new("ip").args(args).status();
        }
    }
    let split_cleanup = if split_requested {
        services::split(&bus, None).await
    } else {
        Ok(())
    };
    let closed = bus.close().await;
    let removed = if let Some(active) = activated {
        wait_removed(&active).await
    } else {
        Ok(())
    };
    // A Standard guard stays up after a failure; only a requested stop lifts it.
    if firewall_requested && cancelled && options.kill_switch == KillSwitch::Standard {
        crate::guard::set(KillSwitch::Off, api.api_ip).await?;
    }
    split_cleanup?;
    closed?;
    removed?;
    result
}

async fn wait_removed(active: &OwnedObjectPath) -> Result<()> {
    let observer = Connection::system().await?;
    let nm = Proxy::new(&observer, NM, NM_PATH, NM).await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let paths: Vec<OwnedObjectPath> = nm.get_property("ActiveConnections").await?;
            if !paths.contains(active) {
                return Ok::<_, zbus::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("NetworkManager did not finish disconnecting")??;
    Ok(())
}

#[cfg(test)]
pub fn require_test_namespace() -> Result<()> {
    let host = std::env::var("PVR_HOST_NET")?;
    ensure!(
        host.starts_with("net:[")
            && std::fs::read_link("/proc/self/ns/net")?.as_os_str() != std::ffi::OsStr::new(&host)
            && std::env::var("DBUS_SYSTEM_BUS_ADDRESS").as_deref()
                == Ok("unix:path=/run/pvr-test-bus"),
        "Use tests/network-namespace.sh"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires the private NetworkManager in tests/network-namespace.sh"]
    async fn private_namespace_split() -> Result<()> {
        require_test_namespace()?;
        let session = Session::load().await?.context("Sign in first")?;
        let api = ProtonApi::new().await?;
        let name = std::env::var("PROTON_TEST_SERVER")?;
        let server = api
            .fetch_servers(&session)
            .await?
            .into_iter()
            .find(|s| s.name == name)
            .context("Unknown server")?;
        for mode in [SplitMode::Include, SplitMode::Exclude] {
            let opt = TunnelOptions {
                protocol: Protocol::WireGuard,
                ipv6: false,
                netshield: 1,
                split: crate::preferences::Split {
                    mode,
                    ranges: vec!["1.1.1.1/32".into(), "2606:4700:4700::1111/128".into()],
                    apps: vec![],
                },
                ..Default::default()
            };
            let (stop, rx) = oneshot::channel();
            let (updates, events) = async_channel::bounded(1);
            let task = tokio::spawn(run(
                api.clone(),
                session.clone(),
                server.clone(),
                opt,
                rx,
                updates,
            ));
            if tokio::time::timeout(Duration::from_secs(60), events.recv())
                .await?
                .is_err()
            {
                task.await??;
                bail!("No tunnel");
            }
            for (dst, inside) in [
                ("1.1.1.1", mode == SplitMode::Include),
                ("9.9.9.9", mode == SplitMode::Exclude),
                ("10.2.0.1", true),
            ] {
                let route = std::process::Command::new("ip")
                    .args(["route", "get", dst])
                    .output()?;
                ensure!(
                    route.status.success()
                        && String::from_utf8_lossy(&route.stdout).contains("dev proton0") == inside,
                    "Incorrect split route to {dst}"
                );
            }
            let dns = std::process::Command::new("dig")
                .args([
                    "+short",
                    "+tries=1",
                    "+time=4",
                    "@10.2.0.1",
                    "example.org",
                    "A",
                ])
                .output()?;
            ensure!(
                dns.status.success()
                    && String::from_utf8_lossy(&dns.stdout)
                        .lines()
                        .any(|s| s.parse::<std::net::Ipv4Addr>().is_ok()),
                "VPN DNS failed"
            );
            let _ = stop.send(false);
            task.await??;
        }
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires an isolated network namespace with a private NetworkManager, uplink and signed-in account"]
    async fn private_namespace_full_tunnel() -> Result<()> {
        require_test_namespace()?;
        let api = ProtonApi::new().await?;
        let session = Session::load().await?.context("Sign in first")?;
        let name = std::env::var("PROTON_TEST_SERVER")?;
        let custom = std::env::var_os("PVR_TEST_CUSTOM").is_some();
        let servers = api.fetch_servers(&session).await?;
        let server = if custom {
            servers
                .into_iter()
                .filter(|s| s.status == Some(1) && s.features & 23 == 20 && s.tier <= 2)
                .min_by(|a, b| {
                    a.score
                        .unwrap_or(f64::MAX)
                        .total_cmp(&b.score.unwrap_or(f64::MAX))
                })
        } else {
            servers.into_iter().find(|s| s.name == name)
        }
        .context("No suitable test server")?;
        async fn public_ip() -> Result<IpAddr> {
            let trace = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(12))
                .resolve("one.one.one.one", "1.1.1.1:443".parse()?)
                .build()?
                .get("https://one.one.one.one/cdn-cgi/trace")
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            Ok(trace
                .lines()
                .find_map(|s| s.strip_prefix("ip="))
                .context("No public IP response")?
                .parse()?)
        }
        let uplink_ip = public_ip()
            .await
            .context("Reading uplink IPv4 before connection")?;
        let protocol = match std::env::var("PROTON_TEST_PROTOCOL").as_deref() {
            Ok("stealth") => Protocol::Stealth,
            Ok("smart") => Protocol::ProtunSmart,
            Ok("protun-tcp") => Protocol::ProtunTcp,
            Ok("protun-udp") => Protocol::ProtunUdp,
            Ok("udp") => Protocol::OpenVpnUdp,
            Ok("tcp") => Protocol::OpenVpnTcp,
            _ => Protocol::WireGuard,
        };
        let opts = if custom {
            TunnelOptions {
                protocol: Protocol::WireGuard,
                port_forwarding: true,
                dns: vec!["9.9.9.9".parse()?],
                ..Default::default()
            }
        } else {
            TunnelOptions {
                protocol,
                netshield: if protocol.openvpn() && std::env::var_os("PVR_TEST_MANUAL").is_some() {
                    0
                } else {
                    1
                },
                kill_switch: if std::env::var_os("PVR_TEST_NO_KS").is_some() {
                    KillSwitch::Off
                } else {
                    KillSwitch::Standard
                },
                ..Default::default()
            }
        };
        let (stop, rx) = oneshot::channel();
        let (updates, events) = async_channel::bounded(1);
        let expect_netshield = opts.netshield == 1;
        let run = tokio::spawn(super::run(api, session, server, opts, rx, updates));
        if let Ok(details) = tokio::time::timeout(Duration::from_secs(90), events.recv()).await? {
            let capture_file = std::path::Path::new("/run/protun-test.pcap");
            if protocol.protun() {
                crate::support::capture(Some(capture_file))
                    .await
                    .context("Starting isolated packet capture")?;
            }
            if expect_netshield {
                ensure!(
                    details.contains("NetShield: malware"),
                    "Unconfirmed NetShield"
                );
            }
            let route = std::process::Command::new("ip")
                .args(["route", "get", "203.0.113.1"])
                .output()?;
            ensure!(
                String::from_utf8_lossy(&route.stdout).contains("dev proton0"),
                "Default route missed tunnel"
            );
            let dns = std::process::Command::new("nmcli")
                .args(["-g", "IP4.DNS", "device", "show", "proton0"])
                .output()?;
            let servers = std::str::from_utf8(&dns.stdout)?;
            let dns_ip = servers
                .lines()
                .next()
                .context("No VPN DNS resolver")?
                .parse::<std::net::Ipv4Addr>()?;
            if std::env::var_os("PVR_ROUTE_DEBUG").is_some() {
                for args in [
                    &["rule", "show"][..],
                    &["route", "show", "table", "main"],
                    &["route", "show", "table", "39051"],
                ] {
                    let _ = std::process::Command::new("ip").args(args).status();
                }
            }
            if protocol.openvpn() {
                ensure!(
                    dns_ip.is_private(),
                    "Expected a tunnel-local OpenVPN resolver"
                );
            } else {
                ensure!(
                    servers
                        .lines()
                        .eq([if custom { "9.9.9.9" } else { "10.2.0.1" }]),
                    "Wrong VPN DNS"
                );
            }
            let dns_query = std::process::Command::new("dig")
                .args([
                    "+time=4",
                    "+tries=1",
                    "+short",
                    &format!("@{dns_ip}"),
                    "example.org",
                    "A",
                ])
                .output()?;
            ensure!(
                dns_query.status.success()
                    && String::from_utf8_lossy(&dns_query.stdout)
                        .lines()
                        .any(|s| s.parse::<std::net::Ipv4Addr>().is_ok()),
                "DNS query through the tunnel failed"
            );
            ensure!(
                public_ip()
                    .await
                    .context("Checking IPv4 inside the tunnel")?
                    != uplink_ip,
                "Public traffic still uses the uplink IP"
            );
            if protocol.protun() {
                crate::support::capture(None)
                    .await
                    .context("Stopping isolated packet capture")?;
                ensure!(
                    std::fs::metadata(capture_file)?.len() > 24,
                    "No traffic recorded"
                );
            }
            if custom {
                let ip6 = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(12))
                    .resolve("one.one.one.one", "[2606:4700:4700::1111]:443".parse()?)
                    .build()?
                    .get("https://one.one.one.one/cdn-cgi/trace")
                    .send()
                    .await
                    .context("Checking IPv6 inside the tunnel")?
                    .error_for_status()?
                    .text()
                    .await?;
                ensure!(
                    ip6.lines()
                        .filter_map(|s| s.strip_prefix("ip="))
                        .any(|s| s.parse::<std::net::Ipv6Addr>().is_ok()),
                    "No IPv6 egress"
                );
                let port = details
                    .split("Forwarded port: ")
                    .nth(1)
                    .context("No forwarded port")?
                    .parse::<u16>()?;
                let renewed =
                    tokio::time::timeout(Duration::from_secs(45), events.recv()).await??;
                ensure!(
                    port > 0 && renewed.ends_with(&format!("Forwarded port: {port}")),
                    "Mapping did not renew"
                );
            }
            let _ = stop.send(false);
            run.await??;
            ensure!(
                public_ip()
                    .await
                    .context("Checking uplink IPv4 after disconnect")?
                    == uplink_ip,
                "Disconnect did not restore the uplink"
            );
            Ok(())
        } else {
            run.await??;
            bail!("Tunnel ended before confirmation")
        }
    }

    #[tokio::test]
    #[ignore = "requires an authenticated paid account and an available Proton server"]
    async fn feature_session_without_default_routes() -> Result<()> {
        let session = Session::load().await?.context("Sign in first")?;
        let api = ProtonApi::new().await?;
        let name = std::env::var("PROTON_TEST_SERVER")?;
        let server = api
            .fetch_servers(&session)
            .await?
            .into_iter()
            .find(|s| s.name == name)
            .context("Unknown server")?;
        let identity = Identity::obtain(&api, &session).await?;
        let protocol = match std::env::var("PROTON_TEST_PROTOCOL").as_deref() {
            Ok("tcp") => Protocol::OpenVpnTcp,
            Ok("udp") => Protocol::OpenVpnUdp,
            _ => Protocol::WireGuard,
        };
        let opt = TunnelOptions {
            protocol,
            netshield: 1,
            ipv6: false,
            ..Default::default()
        };
        let parent = dirs::home_dir().unwrap().join(".cert");
        std::fs::create_dir_all(&parent)?;
        let dir = TempDir::with_prefix_in("proton-test-", parent)?;
        let (mut settings, p) = if protocol.openvpn() {
            let config = api
                .openvpn_config(&session, &server, protocol == Protocol::OpenVpnTcp)
                .await?;
            profile(
                &server,
                api.vpn_account(&session).await?,
                &config,
                dir.path(),
                &opt,
                Some(&identity),
            )?
        } else {
            let p = server
                .physical_servers
                .iter()
                .find(|p| p.status == 1 && p.public_key.is_some())
                .context("No WireGuard peer")?;
            let config = api
                .request(
                    reqwest::Method::GET,
                    "/vpn/v2/clientconfig",
                    None,
                    Some(&session),
                )
                .await?;
            let mut s = wg_profile(
                &server,
                p,
                identity.wireguard_key()?,
                &config["DefaultPorts"]["WireGuard"],
                &opt,
            )?;
            s.get_mut("wireguard")
                .unwrap()
                .insert("peer-routes", Value::from(false));
            (s, p)
        };
        let v4 = settings.get_mut("ipv4").unwrap();
        for key in ["dns-priority", "dns-search", "dns-data"] {
            v4.remove(key);
        }
        for key in ["ignore-auto-routes", "ignore-auto-dns", "never-default"] {
            v4.insert(key, Value::from(true));
        }
        v4.insert(
            "route-data",
            Value::from(vec![HashMap::from([
                ("dest", Value::from("10.2.0.1")),
                ("prefix", Value::from(32u32)),
            ])]),
        );
        let bus = Connection::system().await?;
        let active = activate(&bus, settings).await?;
        let (tx, rx) = async_channel::bounded(1);
        let result = timeout_test(async {
            let proxy = Proxy::new(&bus,NM,active,NM_ACTIVE).await?;
            while proxy.get_property::<u32>("State").await? != 2 { tokio::time::sleep(Duration::from_millis(100)).await; }
            tokio::select! {
                r = crate::agent::monitor(&identity,p,&opt,true,tx) => r,
                detail = rx.recv() => {ensure!(detail?.contains("NetShield: malware"),"Unconfirmed NetShield level");Ok(())}
            }
        }).await;
        bus.close().await?;
        result
    }

    async fn timeout_test(future: impl Future<Output = Result<()>>) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(60), future).await?
    }

    #[test]
    fn profile_uses_the_selected_physical_peer_and_circuit() {
        let server: LogicalServer = serde_json::from_value(serde_json::json!({
            "ID":"logical", "Name":"EX#2", "Servers":[
                {"EntryIP":"192.0.2.1","Domain":"node.example","Label":"0","Status":1}
            ]
        }))
        .unwrap();
        let creds = VpnCredentials {
            plan: None,
            username: "vpn-user".into(),
            password: "test".into(),
            max_tier: 2,
        };
        let config = "remote 192.0.2.100 443\nremote 192.0.2.1 7770\nremote 192.0.2.1 443\n\
                      <ca>\ncertificate\n</ca>\n<tls-crypt>\nkey\n</tls-crypt>";
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            peer(config, &server).unwrap().1,
            ["192.0.2.1:7770", "192.0.2.1:443"]
        );
        let (settings, _) = profile(
            &server,
            creds,
            config,
            dir.path(),
            &TunnelOptions::default(),
            None,
        )
        .unwrap();
        let data =
            HashMap::<String, String>::try_from(settings["vpn"]["data"].try_clone().unwrap())
                .unwrap();
        assert_eq!(data["username"], "vpn-user+b:0");
        assert_eq!(data["verify-x509-name"], "name:node.example");
        assert!(peer("remote 192.0.2.100 443", &server).is_err());
    }

    #[tokio::test]
    #[ignore = "requires an authenticated account, PROTON_TEST_SERVER, NetworkManager and a live Proton endpoint"]
    async fn networkmanager_establishes_a_tunnel_without_default_routes() -> Result<()> {
        let name = std::env::var("PROTON_TEST_SERVER")?;
        let session = Session::load().await?.context("Sign in first")?;
        let api = ProtonApi::new().await?;
        let server = api
            .fetch_servers(&session)
            .await?
            .into_iter()
            .find(|s| s.name == name)
            .context("Unknown server")?;
        let credentials = api.vpn_account(&session).await?;
        let config = api.openvpn_config(&session, &server, true).await?;
        let parent = dirs::home_dir().unwrap().join(".cert");
        std::fs::create_dir_all(&parent)?;
        let dir = TempDir::with_prefix_in("proton-vpn-test-", parent)?;
        let (mut settings, _) = profile(
            &server,
            credentials,
            &config,
            dir.path(),
            &TunnelOptions::default(),
            None,
        )?;
        for family in ["ipv4", "ipv6"] {
            let ip = settings.get_mut(family).unwrap();
            ip.remove("dns-priority");
            ip.remove("dns-search");
            for key in ["never-default", "ignore-auto-routes", "ignore-auto-dns"] {
                ip.insert(key, Value::from(true));
            }
        }
        let bus = Connection::system().await?;
        let path = activate(&bus, settings).await?;
        let (tx, rx) = async_channel::bounded(1);
        let result = tokio::select! {
            result = watch_tunnel(&bus, path.clone(), tx) => result,
            result = rx.recv() => result.map_err(anyhow::Error::from),
            _ = tokio::time::sleep(Duration::from_secs(60)) => Err(anyhow::anyhow!("VPN handshake timed out")),
        };
        // Same disconnect path as the application: NM owns the volatile
        // profile, and must remove the tunnel when its D-Bus client leaves.
        bus.close().await?;
        result?;
        wait_removed(&path).await
    }
}
