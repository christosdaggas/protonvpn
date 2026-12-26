//! Interfaces supplied by Proton's privileged Linux services.
use crate::preferences::{Split, SplitMode};
use anyhow::{Context, Result};
use std::collections::HashMap;
use zbus::{Connection, Proxy, zvariant::Value};

pub const SPLIT: &str = "me.proton.vpn.split_tunneling";

async fn proxy<'a>(bus: &'a Connection, name: &'static str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(bus, name, format!("/{}", name.replace('.', "/")), name).await
}

pub async fn available(name: &str) -> bool {
    let Ok(bus) = Connection::system().await else {
        return false;
    };
    let Ok(dbus) = zbus::fdo::DBusProxy::new(&bus).await else {
        return false;
    };
    let (active, installed) = tokio::join!(dbus.list_names(), dbus.list_activatable_names());
    active.into_iter().flatten().any(|n| n.as_str() == name)
        || installed.into_iter().flatten().any(|n| n.as_str() == name)
}

pub async fn split(bus: &Connection, rules: Option<&Split>) -> Result<()> {
    let service = proxy(bus, SPLIT).await?;
    let uid = u16::try_from(rustix::process::getuid().as_raw())
        .context("UID exceeds the split tunneling service limit")?;
    let result: zbus::Result<()> = if let Some(rules) = rules {
        let mode = if rules.mode == SplitMode::Include {
            "include"
        } else {
            "exclude"
        };
        let config = HashMap::from([
            ("mode", Value::from(mode)),
            ("app_paths", Value::from(rules.apps.clone())),
            ("ip_ranges", Value::from(rules.ranges.clone())),
        ]);
        service.call("SetConfig", &(uid, config)).await
    } else {
        service.call("ClearConfig", &(uid,)).await
    };
    result.context("Proton split tunneling service could not apply the routing rules")
}
