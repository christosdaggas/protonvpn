//! NetworkManager policy routing: consult the tunnel table, then a blackhole
//! table. The blocking route is independent of the VPN interface's lifetime.
use crate::{
    preferences::{KillSwitch, SplitMode, TunnelOptions},
    vpn::{
        GATEWAY_V4, GATEWAY_V6, NM, NM_ACTIVE, NM_PATH, PROTON_FWMARK, Props, Settings, activate,
        ip_disabled, owner_permission,
    },
};
use anyhow::{Context, Result, bail, ensure};
use std::{collections::HashMap, net::IpAddr, time::Duration};
use zbus::{
    Connection, Proxy,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

pub const TUNNEL_TABLE: u32 = 39051;
const BLOCK_TABLE: u32 = 39052;
const ENDPOINT_TABLE: u32 = 39053;
const TRANSPORT_TABLE: u32 = 39054;
const KILL_SWITCH_ID: &str = "Proton VPN Rust kill switch";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";

/// Match only packets carrying Proton's own socket mark.
fn marked(mut rule: Props) -> Props {
    rule.insert("fwmark", Value::from(PROTON_FWMARK));
    rule.insert("fwmask", Value::from(u32::MAX));
    rule
}

fn rule(family: i32, priority: u32, table: u32) -> Props {
    HashMap::from([
        ("family", Value::from(family)),
        ("priority", Value::from(priority)),
        ("table", Value::from(table)),
    ])
}

fn allow(ip: IpAddr, https: bool) -> Props {
    let mut r = rule(if ip.is_ipv4() { 2 } else { 10 }, 101, 254);
    r.insert("to", Value::from(ip.to_string()));
    r.insert(
        "to-len",
        Value::from(if ip.is_ipv4() { 32u8 } else { 128u8 }),
    );
    if https {
        r.insert("ipproto", Value::from(6u8));
        r.insert("dport-start", Value::from(443u16));
    }
    r
}

fn ip_config(addr: &'static str, table: u32) -> Props {
    HashMap::from([
        ("method", Value::from("manual")),
        ("route-table", Value::from(table)),
        (
            "address-data",
            Value::from(vec![HashMap::from([
                ("address", Value::from(addr)),
                (
                    "prefix",
                    Value::from(if addr.contains(':') { 128u32 } else { 32u32 }),
                ),
            ])]),
        ),
    ])
}

fn block(v6: bool, api: Option<IpAddr>) -> Props {
    let family = if v6 { 10 } else { 2 };
    let mut rules = vec![
        rule(family, 102, TUNNEL_TABLE),
        rule(family, 103, BLOCK_TABLE),
    ];
    if let Some(api) = api.filter(|ip| ip.is_ipv6() == v6) {
        rules.push(allow(api, true));
    }
    let mut ip = ip_config(
        if v6 {
            "fd64:7d3f:4d8e::1"
        } else {
            "192.0.2.253"
        },
        BLOCK_TABLE,
    );
    ip.insert("routing-rules", Value::from(rules));
    ip.insert(
        "route-data",
        Value::from(vec![HashMap::from([
            ("dest", Value::from(if v6 { "::" } else { "0.0.0.0" })),
            ("prefix", Value::from(0u32)),
            ("type", Value::from("blackhole")),
        ])]),
    );
    ip
}

fn dummy(id: &str, iface: &str, permanent: bool) -> Settings {
    let mut connection = HashMap::from([
        ("id", Value::from(id.to_owned())),
        ("type", Value::from("dummy")),
        ("interface-name", Value::from(iface.to_owned())),
        ("autoconnect", Value::from(permanent)),
    ]);
    if !permanent {
        connection.insert("permissions", owner_permission());
    }
    HashMap::from([("connection", connection), ("dummy", Props::new())])
}

fn uuid(permanent: bool) -> String {
    format!(
        "4e3e8070-fc62-4834-{}-{:012x}",
        if permanent { "abe1" } else { "abe0" },
        rustix::process::getuid().as_raw()
    )
}

async fn existing(bus: &Connection, permanent: bool) -> Result<Option<Proxy<'_>>> {
    let settings = Proxy::new(
        bus,
        NM,
        "/org/freedesktop/NetworkManager/Settings",
        SETTINGS,
    )
    .await?;
    let path: OwnedObjectPath = match settings
        .call("GetConnectionByUuid", &(uuid(permanent),))
        .await
    {
        Ok(path) => path,
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str().ends_with(".InvalidConnection")
                || name.as_str().ends_with(".UnknownConnection") =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    let proxy = Proxy::new(bus, NM, path, PROFILE).await?;
    let settings: HashMap<String, HashMap<String, OwnedValue>> =
        proxy.call("GetSettings", &()).await?;
    ensure!(
        settings
            .get("connection")
            .and_then(|c| c.get("id"))
            .and_then(|v| <&str>::try_from(v).ok())
            == Some(KILL_SWITCH_ID),
        "Another profile owns the kill switch UUID"
    );
    Ok(Some(proxy))
}

async fn wait_active(bus: &Connection, path: OwnedObjectPath) -> Result<()> {
    let p = Proxy::new(bus, NM, path, NM_ACTIVE).await?;
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let state: u32 = p.get_property("State").await?;
            if state == 2 {
                return Ok(());
            }
            if state >= 3 {
                bail!("NetworkManager could not activate the routing guard");
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await?
}

async fn enable(bus: &Connection, permanent: bool, api: IpAddr) -> Result<()> {
    let nm = Proxy::new(bus, NM, NM_PATH, NM).await?;
    let auto = ObjectPath::from_static_str("/")?;
    let path = if let Some(profile) = existing(bus, permanent).await? {
        let active: Vec<OwnedObjectPath> = nm.get_property("ActiveConnections").await?;
        for path in active {
            let ac = Proxy::new(bus, NM, path.clone(), NM_ACTIVE).await?;
            if ac
                .get_property::<OwnedObjectPath>("Connection")
                .await
                .ok()
                .is_some_and(|p| p.as_str() == profile.path().as_str())
            {
                return wait_active(bus, path).await;
            }
        }
        nm.call("ActivateConnection", &(profile.path(), &auto, &auto))
            .await?
    } else {
        let mut s = dummy(
            KILL_SWITCH_ID,
            if permanent {
                "pvr-permanent"
            } else {
                "pvr-standard"
            },
            permanent,
        );
        s.get_mut("connection")
            .unwrap()
            .insert("uuid", Value::from(uuid(permanent)));
        s.insert("ipv4", block(false, Some(api)));
        s.insert("ipv6", block(true, Some(api)));
        let options = HashMap::from([(
            "persist",
            Value::from(if permanent { "disk" } else { "memory" }),
        )]);
        let (_, path, _): (
            OwnedObjectPath,
            OwnedObjectPath,
            HashMap<String, OwnedValue>,
        ) = nm
            .call("AddAndActivateConnection2", &(s, &auto, &auto, options))
            .await?;
        path
    };
    wait_active(bus, path).await
}

pub async fn set(mode: KillSwitch, api: IpAddr) -> Result<()> {
    let bus = Connection::system().await?;
    if mode != KillSwitch::Off {
        enable(&bus, mode == KillSwitch::Advanced, api).await?;
    }
    for permanent in [true, false] {
        if (mode == KillSwitch::Advanced && permanent)
            || (mode == KillSwitch::Standard && !permanent)
        {
            continue;
        }
        if let Some(profile) = existing(&bus, permanent).await? {
            profile.call::<_, _, ()>("Delete", &()).await?;
        }
    }
    Ok(())
}

pub async fn active_mode() -> Result<KillSwitch> {
    let bus = Connection::system().await?;
    let nm = Proxy::new(&bus, NM, NM_PATH, NM).await?;
    let active: Vec<OwnedObjectPath> = nm.get_property("ActiveConnections").await?;
    let standard = uuid(false);
    let advanced = uuid(true);
    let mut mode = KillSwitch::Off;
    for path in active {
        let ac = Proxy::new(&bus, NM, path, NM_ACTIVE).await?;
        let id: String = ac.get_property("Uuid").await?;
        if (id == standard || id == advanced) && ac.get_property::<u32>("State").await? == 2 {
            if id == advanced {
                return Ok(KillSwitch::Advanced);
            }
            mode = KillSwitch::Standard;
        }
    }
    Ok(mode)
}

pub async fn permit_peer(bus: &Connection, ip: IpAddr) -> Result<()> {
    let mut s = dummy("Proton VPN endpoint route", "pvr-endpoint", false);
    let v6 = ip.is_ipv6();
    let mut config = ip_config(
        if v6 {
            "fd64:7d3f:4d8e::2"
        } else {
            "192.0.2.254"
        },
        ENDPOINT_TABLE,
    );
    config.insert("routing-rules", Value::from(vec![allow(ip, false)]));
    s.insert(if v6 { "ipv6" } else { "ipv4" }, config);
    s.insert(if v6 { "ipv4" } else { "ipv6" }, ip_disabled());
    wait_active(bus, activate(bus, s).await?)
        .await
        .context("Could not allow the VPN endpoint")
}

pub async fn ipv6_guard(bus: &Connection) -> Result<()> {
    let mut s = dummy("Proton VPN IPv6 leak protection", "pvr-v6", false);
    s.insert("ipv4", ip_disabled());
    s.insert("ipv6", block(true, None));
    wait_active(bus, activate(bus, s).await?)
        .await
        .context("Could not enable IPv6 leak protection")
}

pub async fn protun_lookup(bus: &Connection, v4: bool, v6: bool) -> Result<()> {
    if !v4 && !v6 {
        return Ok(());
    }
    // VPN plugin settings aren't devices: NM doesn't install routing-rules
    // attached to the VPN profile. Bind these to the same lifetime as the VPN.
    let mut profile = dummy("Proton VPN transport routes", "pvr-transport", false);
    for (family, num, enabled, addr) in [
        ("ipv4", 2, v4, "192.0.2.250"),
        ("ipv6", 10, v6, "fd64:7d3f:4d8e::4"),
    ] {
        let config = if enabled {
            let mut r = marked(rule(num, 102, PROTON_FWMARK));
            r.insert("invert", Value::from(true));
            let mut cfg = ip_config(addr, TRANSPORT_TABLE);
            cfg.insert("routing-rules", Value::from(vec![r]));
            cfg
        } else {
            ip_disabled()
        };
        profile.insert(family, config);
    }
    wait_active(bus, activate(bus, profile).await?).await
}

/// The daemon marks sockets by application. IP rules and IP-only split
/// tunneling are local NetworkManager policy, scoped to this activation.
pub async fn split_routes(
    bus: &Connection,
    options: &TunnelOptions,
    endpoint: IpAddr,
    has_ipv6: bool,
) -> Result<()> {
    let uid = rustix::process::getuid().as_raw();
    let include = options.split.mode == SplitMode::Include;
    let cidrs = options
        .split
        .ranges
        .iter()
        .map(|s| {
            s.parse::<ipnet::IpNet>()
                .or_else(|_| s.parse::<IpAddr>().map(ipnet::IpNet::from))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut profile = dummy("Proton VPN split routes", "pvr-split", false);
    for (family, num, v6) in [("ipv4", 2, false), ("ipv6", 10, true)] {
        let mut config = block(v6, None);
        let tunnel = if v6 && !has_ipv6 {
            BLOCK_TABLE
        } else if options.protocol.protun() {
            PROTON_FWMARK
        } else {
            TUNNEL_TABLE
        };
        let dest_rule = |priority, table, net: ipnet::IpNet| {
            let mut r = rule(num, priority, table);
            r.insert("to", Value::from(net.network().to_string()));
            r.insert("to-len", Value::from(net.prefix_len()));
            r
        };
        let user_rule = |mut r: Props| {
            r.insert("uid-range-start", Value::from(uid));
            r.insert("uid-range-end", Value::from(uid));
            r
        };
        let mut rules = Vec::new();
        if endpoint.is_ipv6() == v6 {
            rules.push(marked(dest_rule(90, 254, endpoint.into())));
        }
        let internal = if v6 { GATEWAY_V6 } else { GATEWAY_V4 }.parse::<IpAddr>()?;
        for ip in std::iter::once(internal)
            .chain(options.dns.iter().copied().filter(|ip| ip.is_ipv6() == v6))
        {
            rules.push(dest_rule(91, tunnel, ip.into()));
        }
        for net in cidrs.iter().filter(|n| n.addr().is_ipv6() == v6) {
            rules.push(user_rule(dest_rule(
                92,
                if include { tunnel } else { 254 },
                *net,
            )));
        }
        rules.push(marked(rule(num, 93, 254)));
        if include && options.split.apps.is_empty() {
            rules.push(user_rule(rule(num, 94, 254)));
        }
        rules.push(rule(num, 95, tunnel));
        if v6 {
            rules.push(rule(num, 96, BLOCK_TABLE));
        }
        config.insert("routing-rules", Value::from(rules));
        profile.insert(family, config);
    }
    wait_active(bus, activate(bus, profile).await?)
        .await
        .context("Could not activate split routes")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires a private NetworkManager in an isolated network namespace"]
    async fn private_namespace_kill_switch() -> Result<()> {
        crate::vpn::require_test_namespace()?;
        let route = |ip: &str| {
            std::process::Command::new("ip")
                .args(["route", "get", ip])
                .output()
                .unwrap()
        };
        let api = "198.51.100.1".parse()?;
        ensure!(
            route("203.0.113.1").status.success(),
            "Missing simulated uplink"
        );
        for mode in [KillSwitch::Standard, KillSwitch::Advanced] {
            set(mode, api).await?;
            ensure!(
                active_mode().await? == mode,
                "Guard status did not reflect activation"
            );
            ensure!(!route("203.0.113.1").status.success(), "IPv4 escaped");
            ensure!(!route("2001:db8::1").status.success(), "IPv6 escaped");
            let bus = Connection::system().await?;
            permit_peer(&bus, "203.0.113.5".parse()?).await?;
            ensure!(
                route("203.0.113.5").status.success(),
                "VPN endpoint blocked"
            );
            ensure!(
                !route("203.0.113.6").status.success(),
                "Non-endpoint traffic escaped"
            );
            let ip = |args: &[&str]| -> Result<()> {
                ensure!(
                    std::process::Command::new("ip")
                        .args(args)
                        .status()?
                        .success(),
                    "ip failed"
                );
                Ok(())
            };
            ip(&["link", "add", "testvpn", "type", "dummy"])?;
            ip(&["link", "set", "testvpn", "up"])?;
            ip(&[
                "route", "add", "default", "dev", "testvpn", "table", "39051",
            ])?;
            ip(&[
                "-6", "route", "add", "default", "dev", "testvpn", "table", "39051",
            ])?;
            for dest in ["203.0.113.6", "2001:db8::1"] {
                ensure!(
                    String::from_utf8_lossy(&route(dest).stdout).contains("dev testvpn"),
                    "Traffic missed tunnel"
                );
            }
            ip(&["link", "del", "testvpn"])?;
            ensure!(
                !route("203.0.113.6").status.success(),
                "Traffic escaped after tunnel loss"
            );
            bus.close().await?;
            set(KillSwitch::Off, api).await?;
            ensure!(
                active_mode().await? == KillSwitch::Off,
                "Guard status did not reflect deactivation"
            );
            ensure!(
                route("203.0.113.1").status.success(),
                "Disconnect left the guard behind"
            );
        }
        if std::env::var_os("PVR_TEST_RESTART_NM").is_some() {
            set(KillSwitch::Advanced, api).await?;
        }
        Ok(())
    }
}
