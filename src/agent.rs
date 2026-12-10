//! Proton's tunnel control channel (python-proton-vpn-api-core, local_agent).
use crate::{
    api::{PhysicalServer, ProtonApi},
    preferences::TunnelOptions,
    session::Session,
    vpn::{GATEWAY_V4, SERVER_IP_DETAIL, TUNNEL_IFACE},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use openssl::{
    pkey::{PKey, Private},
    x509::X509,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{
        self,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName},
    },
};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct Identity {
    pub key: PKey<Private>,
    pub cert: X509,
    refresh_time: u64,
}

#[derive(serde::Serialize, serde::Deserialize, zeroize::ZeroizeOnDrop)]
struct StoredIdentity {
    seed: Vec<u8>,
    certificate: Vec<u8>,
    refresh_time: u64,
}

impl Identity {
    pub(crate) fn attributes(uid: &str) -> std::collections::HashMap<&str, &str> {
        [
            ("application", crate::APP_ID),
            ("purpose", "vpn-certificate"),
            ("session", uid),
        ]
        .into()
    }

    fn restore(bytes: &[u8]) -> Result<Self> {
        let stored: StoredIdentity = serde_json::from_slice(bytes)?;
        let key = PKey::private_key_from_raw_bytes(&stored.seed, openssl::pkey::Id::ED25519)?;
        let cert = X509::from_der(&stored.certificate)?;
        ensure!(
            cert.public_key()?.public_eq(&key),
            "Saved certificate does not match the client key"
        );
        Ok(Self {
            key,
            cert,
            refresh_time: stored.refresh_time,
        })
    }

    fn fresh(&self, now: u64) -> bool {
        let Ok(at) = openssl::asn1::Asn1Time::from_unix(now as i64) else {
            return false;
        };
        now < self.refresh_time
            && self.cert.not_before() <= at.as_ref()
            && self.cert.not_after() > at.as_ref()
    }

    pub async fn obtain(api: &ProtonApi, session: &Session) -> Result<Self> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let mut cached = api.identity.lock().await;
        if let Some((uid, identity)) = cached.as_ref()
            && uid == &session.uid
            && identity.fresh(now)
        {
            return Ok(identity.clone());
        }
        let attributes = Self::attributes(&session.uid);
        if let Ok(Some(bytes)) =
            Session::read_or_migrate_secret("Proton VPN tunnel certificate", attributes.clone())
                .await
            && let Ok(identity) = Self::restore(&bytes)
            && identity.fresh(now)
        {
            *cached = Some((session.uid.clone(), identity.clone()));
            return Ok(identity);
        }
        let key = PKey::generate_ed25519()?;
        let public = String::from_utf8(key.public_key_to_pem()?)?;
        let reply = api
            .request(
                reqwest::Method::POST,
                "/vpn/v1/certificate",
                Some(json!({"ClientPublicKey":public, "Duration":"1440 min"})),
                Some(session),
            )
            .await?;
        let cert = X509::from_pem(
            reply["Certificate"]
                .as_str()
                .context("Proton returned no VPN certificate")?
                .as_bytes(),
        )?;
        ensure!(
            cert.public_key()?.public_eq(&key),
            "VPN certificate does not match the client key"
        );
        let refresh_time = reply["RefreshTime"].as_u64().unwrap_or(now + 12 * 3600);
        let identity = Self {
            key,
            cert,
            refresh_time,
        };
        let stored = StoredIdentity {
            seed: identity.key.raw_private_key()?,
            certificate: identity.cert.to_der()?,
            refresh_time,
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&stored)?);
        if let Err(e) =
            Session::write_secret("Proton VPN tunnel certificate", attributes, &bytes).await
        {
            log::warn!("Tunnel certificate is cached only until the app exits: {e}");
        }
        *cached = Some((session.uid.clone(), identity.clone()));
        Ok(identity)
    }

    pub fn wireguard_key(&self) -> Result<String> {
        // RFC 8032 expansion, equivalent to libsodium's sk_to_curve25519.
        let seed = Zeroizing::new(self.key.raw_private_key()?);
        let mut digest = Zeroizing::new(openssl::sha::sha512(&seed));
        digest[0] &= 248;
        digest[31] &= 127;
        digest[31] |= 64;
        Ok(STANDARD.encode(&digest[..32]))
    }

    async fn connect(&self, domain: &str) -> Result<TlsStream<TcpStream>> {
        let mut roots = rustls::RootCertStore::empty();
        for cert in X509::stack_from_pem(include_bytes!("../assets/proton-agent-ca.pem"))? {
            roots.add(CertificateDer::from(cert.to_der()?))?;
        }
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_client_auth_cert(
            vec![CertificateDer::from(self.cert.to_der()?)],
            PrivatePkcs8KeyDer::from(self.key.private_key_to_pkcs8()?).into(),
        )?;
        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.bind_device(Some(TUNNEL_IFACE.as_bytes()))?;
        let gateway: std::net::IpAddr = GATEWAY_V4.parse()?;
        let tcp = socket.connect((gateway, 65432).into()).await?;
        Ok(TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from(domain.to_owned())?, tcp)
            .await?)
    }
}

async fn send(stream: &mut TlsStream<TcpStream>, message: Value) -> Result<()> {
    let data = serde_json::to_vec(&message)?;
    stream.write_u32(data.len().try_into()?).await?;
    stream.write_all(&data).await?;
    stream.flush().await?;
    Ok(())
}

async fn receive(stream: &mut TlsStream<TcpStream>) -> Result<Value> {
    let length = stream.read_u32().await? as usize;
    ensure!(length <= 65536, "Oversized Proton control message");
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload).await?;
    let reply: Value = serde_json::from_slice(&payload)?;
    if let Some(error) = reply.get("error") {
        bail!(
            "Proton rejected the tunnel settings: {}",
            error["description"].as_str().unwrap_or("unknown error")
        );
    }
    let status = reply["status"].clone();
    if status["state"] == "hard-jailed" && status["reason"]["final"] == true {
        bail!(
            "Proton blocked the connection: {}",
            status["reason"]["description"]
                .as_str()
                .unwrap_or("account policy")
        );
    }
    Ok(status)
}

/// Proton allocates a port using a NAT-PMP mapping with a zero internal port.
async fn forwarded_port() -> Result<u16> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.bind_device(Some(TUNNEL_IFACE.as_bytes()))?;
    socket.connect((GATEWAY_V4, 5351)).await?;
    let packet = [0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 60];
    socket.send(&packet).await?;
    let mut reply = [0u8; 17];
    let n = timeout(Duration::from_secs(5), socket.recv(&mut reply)).await??;
    ensure!(
        n == 16 && reply[..4] == [0, 130, 0, 0],
        "Port forwarding request rejected"
    );
    let port = u16::from_be_bytes([reply[8], reply[9]]);
    ensure!(port != 0, "No port assigned");
    Ok(port)
}

pub async fn monitor(
    identity: &Identity,
    peer: &PhysicalServer,
    options: &TunnelOptions,
    paid: bool,
    updates: async_channel::Sender<String>,
) -> Result<()> {
    let mut requested = json!({});
    if paid {
        requested = json!({"netshield-level":options.netshield,"split-tcp":options.accelerator,
            "randomized-nat":!options.moderate_nat,"port-forwarding":options.port_forwarding});
    }
    if let Some(label) = peer.label.as_ref().filter(|l| !l.is_empty()) {
        requested["bouncing"] = json!(label);
    }
    let status_query = || json!({"status-get":{"features-statistics":true}});
    // The server echoes every feature it applied; all requested ones must match.
    let confirmed = |status: &Value| {
        requested.as_object().is_some_and(|wanted| {
            wanted
                .iter()
                .all(|(k, v)| status["features"].get(k) == Some(v))
        })
    };
    let (mut stream, mut status) = timeout(Duration::from_secs(35), async {
        // NM can publish Activated before routes and the server's control
        // listener are ready. Retry transient I/O, never certificate errors.
        let mut attempts = 0;
        let mut stream = loop {
            match identity.connect(&peer.domain).await {
                Ok(stream) => break stream,
                Err(e)
                    if attempts < 3
                        && e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                            matches!(
                                io.kind(),
                                std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionRefused
                                    | std::io::ErrorKind::UnexpectedEof
                            )
                        }) =>
                {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(e) => return Err(e.context("Cannot authenticate the tunnel control channel")),
            }
        };
        send(&mut stream, json!({"features-set":requested})).await?;
        loop {
            send(&mut stream, status_query()).await?;
            let status = receive(&mut stream).await?;
            if status["state"] == "connected" && confirmed(&status) {
                return Ok::<_, anyhow::Error>((stream, status));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .context("Timed out waiting for Proton to confirm the tunnel and its settings")??;
    loop {
        ensure!(
            status["state"] == "connected",
            "Proton stopped forwarding traffic"
        );
        ensure!(
            confirmed(&status),
            "The server no longer confirms the requested VPN settings"
        );
        let mut details = Vec::new();
        let server_ip = status["connection-details"]["server-ipv4"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| peer.exit_ip.map(|ip| ip.to_string()));
        if let Some(ip) = server_ip {
            details.push(format!("{SERVER_IP_DETAIL}{ip}"));
        }
        if let Some(level) = status["features"]["netshield-level"].as_u64() {
            details.push(format!(
                "NetShield: {}",
                match level {
                    1 => "malware",
                    2 => "malware, ads & trackers",
                    _ => "off",
                }
            ));
            let counts = &status["features-statistics"]["netshield-level"];
            for (field, label) in [
                ("DNSBL/1b", "malware domains"),
                ("DNSBL/2a", "ads"),
                ("DNSBL/2b", "trackers"),
            ] {
                if level > 0
                    && let Some(n) = counts[field].as_u64()
                {
                    details.push(format!("{n} {label} blocked"));
                }
            }
        }
        if options.port_forwarding {
            details.push(format!("Forwarded port: {}", forwarded_port().await?));
        }
        updates.send(details.join("  ·  ")).await?;
        // A separate query bounds liveness without cancelling a partially read frame.
        tokio::time::sleep(Duration::from_secs(25)).await;
        send(&mut stream, status_query()).await?;
        status = timeout(Duration::from_secs(12), receive(&mut stream)).await??;
    }
}
