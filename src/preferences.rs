use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io::ErrorKind, net::IpAddr, path::Path};

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    #[default]
    OpenVpnTcp,
    OpenVpnUdp,
    WireGuard,
    ProtunSmart,
    ProtunUdp,
    ProtunTcp,
    Stealth,
}

impl Protocol {
    pub const ALL: [(Self, &'static str); 7] = [
        (Self::OpenVpnTcp, "OpenVPN TCP"),
        (Self::OpenVpnUdp, "OpenVPN UDP"),
        (Self::WireGuard, "WireGuard"),
        (Self::ProtunSmart, "Smart"),
        (Self::ProtunUdp, "Proton WireGuard UDP"),
        (Self::ProtunTcp, "Proton WireGuard TCP"),
        (Self::Stealth, "Stealth"),
    ];
    pub fn openvpn(self) -> bool {
        matches!(self, Self::OpenVpnTcp | Self::OpenVpnUdp)
    }
    pub fn protun(self) -> bool {
        !self.openvpn() && self != Self::WireGuard
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub telemetry: bool,
    pub crash_reports: bool,
    pub startup: String,
    pub minimized: bool,
    pub appearance: Appearance,
    pub pins: Vec<String>,
    pub capture_directory: std::path::PathBuf,
    pub tunnel: TunnelOptions,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunnelOptions {
    pub protocol: Protocol,
    pub ipv6: bool,
    pub dns: Vec<IpAddr>,
    pub netshield: u8,
    pub accelerator: bool,
    pub moderate_nat: bool,
    pub port_forwarding: bool,
    pub kill_switch: KillSwitch,
    pub split: Split,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum KillSwitch {
    #[default]
    Off,
    Standard,
    Advanced,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Split {
    pub mode: SplitMode,
    pub apps: Vec<String>,
    pub ranges: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum SplitMode {
    #[default]
    Off,
    Include,
    Exclude,
}

impl Default for TunnelOptions {
    fn default() -> Self {
        Self {
            protocol: Protocol::default(),
            ipv6: true,
            dns: vec![],
            netshield: 0,
            accelerator: true,
            moderate_nat: false,
            port_forwarding: false,
            kill_switch: KillSwitch::Off,
            split: Split::default(),
        }
    }
}

impl Preferences {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.tunnel.netshield <= 2, "Unknown NetShield level");
        ensure!(
            self.tunnel.dns.is_empty() || self.tunnel.netshield == 0,
            "Turn off NetShield to use custom DNS."
        );
        ensure!(
            self.tunnel.ipv6 || self.tunnel.dns.iter().all(IpAddr::is_ipv4),
            "Enable IPv6 to use an IPv6 DNS server."
        );
        ensure!(
            !self.tunnel.port_forwarding || !self.tunnel.moderate_nat,
            "Port forwarding and Moderate NAT cannot both be enabled."
        );
        if self.tunnel.split.mode != SplitMode::Off {
            ensure!(
                !self.tunnel.protocol.openvpn() && self.tunnel.kill_switch == KillSwitch::Off,
                "Split tunneling requires WireGuard or a Proton protocol and Kill switch off."
            );
            ensure!(
                !self.tunnel.split.apps.is_empty() || !self.tunnel.split.ranges.is_empty(),
                "Add an application or IP range for split tunneling."
            );
            for range in &self.tunnel.split.ranges {
                ensure!(
                    range.parse::<IpAddr>().is_ok() || range.parse::<ipnet::IpNet>().is_ok(),
                    "Invalid IP range: {range}"
                );
            }
            for app in &self.tunnel.split.apps {
                ensure!(
                    Path::new(app).is_absolute(),
                    "Enter an absolute application path: {app}"
                );
            }
        }
        Ok(())
    }
    pub fn load() -> Result<Self> {
        Self::load_at(&crate::storage::config_dir()?.join("preferences.json"))
    }

    fn load_at(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(data) => {
                let prefs: Self =
                    serde_json::from_slice(&data).context("Cannot read saved settings")?;
                prefs.validate()?;
                Ok(prefs)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }
    /// Load the saved settings. A file that can no longer be read as valid
    /// settings is moved aside and replaced by the defaults; the returned text
    /// tells the user what happened.
    pub fn load_or_reset() -> Result<(Self, Option<String>)> {
        Self::load_or_reset_at(&crate::storage::config_dir()?.join("preferences.json"))
    }

    fn load_or_reset_at(path: &Path) -> Result<(Self, Option<String>)> {
        let error = match Self::load_at(path) {
            Ok(prefs) => return Ok((prefs, None)),
            Err(error) => error,
        };
        let kept = path.with_extension("json.invalid");
        fs::rename(path, &kept)
            .with_context(|| format!("Settings could not be loaded: {error:#}"))?;
        let notice = format!(
            "{error:#}\n\nThe default settings are in use. Your previous settings file was kept as {}.",
            kept.display()
        );
        Ok((Self::default(), Some(notice)))
    }

    pub fn save(&self) -> Result<()> {
        self.validate()?;
        let path = crate::storage::config_dir()?.join("preferences.json");
        save_json(&path, self)
    }
}

pub fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("Missing settings directory")?;
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&temp, value)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_settings_are_kept_aside_and_replaced_by_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("preferences.json");
        let kept = dir.path().join("preferences.json.invalid");

        let (_, notice) = Preferences::load_or_reset_at(&path)?;
        assert!(notice.is_none(), "no file means the defaults, silently");

        let mut saved = Preferences::default();
        saved.tunnel.ipv6 = !saved.tunnel.ipv6;
        save_json(&path, &saved)?;
        let (loaded, notice) = Preferences::load_or_reset_at(&path)?;
        assert!(notice.is_none());
        assert_eq!(loaded.tunnel.ipv6, saved.tunnel.ipv6);
        assert!(!kept.exists());

        fs::write(&path, b"{ not json")?;
        let (reset, notice) = Preferences::load_or_reset_at(&path)?;
        assert!(notice.is_some_and(|text| text.contains("preferences.json.invalid")));
        assert_eq!(reset.tunnel.ipv6, Preferences::default().tunnel.ipv6);
        assert!(!path.exists());
        assert_eq!(fs::read(&kept)?, b"{ not json");
        Ok(())
    }
}
