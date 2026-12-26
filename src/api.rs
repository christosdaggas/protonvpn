//! Proton VPN REST API client.
//!
//! The API host is pinned to the addresses returned by DNS-over-HTTPS so that
//! a stale `/etc/hosts` entry for `vpn-api.proton.me` cannot blackhole the
//! client. TLS/SNI still uses the real hostname.

use crate::session::Session;
use crate::srp::{SrpClient, auth_version_supported, extract_modulus};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub const API_HOST: &str = "vpn-api.proton.me";
const API_BASE: &str = "https://vpn-api.proton.me";
const FALLBACK_IPS: &[&str] = &["185.159.159.148"];

/// `Features` bits of a logical server.
pub const FEATURE_SECURE_CORE: i64 = 1;
pub const FEATURE_TOR: i64 = 2;
pub const FEATURE_P2P: i64 = 4;
pub const FEATURE_IPV6: i64 = 16;

fn app_version() -> String {
    format!("linux-vpn-gui@6.3.0+{}", std::env::consts::ARCH)
}

fn user_agent() -> String {
    let os = |key| gtk4::glib::os_info(key).map(|value| value.to_string());
    format!(
        "ProtonVPN/{} (Linux; {}/{})",
        env!("CARGO_PKG_VERSION"),
        os("ID").unwrap_or_else(|| "linux".to_owned()),
        os("VERSION_ID").unwrap_or_default()
    )
}

/// Proton rejected the refresh token: only a new sign-in can recover.
#[derive(Debug)]
pub struct SessionExpired;

impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Your Proton session expired. Sign out and sign in again.")
    }
}

impl std::error::Error for SessionExpired {}

#[derive(Clone)]
pub struct ProtonApi {
    http: Client,
    base_url: &'static str,
    pub api_ip: IpAddr,
    current: std::sync::Arc<tokio::sync::Mutex<Option<Session>>>,
    pub(crate) identity:
        std::sync::Arc<tokio::sync::Mutex<Option<(String, crate::agent::Identity)>>>,
}

#[derive(Debug, Clone)]
pub struct TwoFactorInfo {
    pub totp: bool,
    pub fido2: Option<Value>,
}

impl TwoFactorInfo {
    fn from_value(value: &Value) -> Self {
        // `Enabled` only says that 2FA is required; `TOTP`/`FIDO2` say which
        // methods the account actually has configured.
        let totp = match value.get("TOTP") {
            Some(Value::Number(number)) => number.as_i64().unwrap_or(0) == 1,
            Some(Value::Object(_)) => true,
            Some(Value::Bool(enabled)) => *enabled,
            _ => false,
        };
        // Proton sends `FIDO2: {AuthenticationOptions: null, RegisteredKeys: []}`
        // when the account does not have a security key. Only treat FIDO2 as
        // available when the server actually supplied a WebAuthn publicKey.
        let fido2 = value
            .get("FIDO2")
            .and_then(|fido| fido.get("AuthenticationOptions"))
            .and_then(|options| options.get("publicKey"))
            .map(|public_key| !public_key.is_null())
            .unwrap_or(false);

        // Log only the field names and method availability, never challenges or
        // credentials, so we can diagnose 2FA setups without touching secrets.
        let fields = value
            .as_object()
            .map(|object| object.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        log::info!("2FA setup: fields={fields:?}, totp={totp}, fido2={fido2}");

        Self {
            totp,
            fido2: fido2.then(|| value["FIDO2"]["AuthenticationOptions"].clone()),
        }
    }
}

#[derive(Clone)]
pub enum LoginOutcome {
    Authenticated(Session),
    TwoFactorRequired {
        session: Session,
        info: TwoFactorInfo,
    },
}

#[derive(Debug, Deserialize)]
struct AuthInfo {
    #[serde(rename = "Modulus")]
    modulus: String,
    #[serde(rename = "ServerEphemeral")]
    server_ephemeral: String,
    #[serde(rename = "Salt")]
    salt: String,
    #[serde(rename = "Version")]
    version: i64,
    #[serde(rename = "SRPSession")]
    srp_session: String,
}

#[derive(Debug, Deserialize)]
struct AuthResponse {
    #[serde(rename = "UID")]
    uid: String,
    #[serde(rename = "AccessToken")]
    access_token: String,
    #[serde(rename = "RefreshToken")]
    refresh_token: String,
    #[serde(rename = "Scopes", default)]
    scopes: Vec<String>,
    #[serde(rename = "ServerProof")]
    server_proof: Option<String>,
    #[serde(rename = "2FA")]
    two_factor: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LogicalServer {
    #[serde(rename = "Score", default)]
    pub score: Option<f64>,
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "EntryCountry", default)]
    pub entry_country: String,
    #[serde(rename = "ExitCountry", default)]
    pub exit_country: String,
    #[serde(rename = "City", default)]
    pub city: Option<String>,
    #[serde(rename = "State", default)]
    pub state: Option<String>,
    #[serde(rename = "ExitLocation", default, deserialize_with = "map_coordinates")]
    exit_coordinates: Option<(f64, f64)>,
    #[serde(rename = "Location", default, deserialize_with = "map_coordinates")]
    legacy_coordinates: Option<(f64, f64)>,
    #[serde(rename = "Tier", default)]
    pub tier: i64,
    #[serde(rename = "Load", default)]
    pub load: Option<u8>,
    #[serde(rename = "Status", default)]
    pub status: Option<u8>,
    #[serde(rename = "Features", default)]
    pub features: i64,
    #[serde(rename = "Servers", default)]
    pub physical_servers: Vec<PhysicalServer>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PhysicalServer {
    #[serde(rename = "X25519PublicKey", default)]
    pub public_key: Option<String>,
    #[serde(rename = "EntryIP")]
    pub ip: IpAddr,
    /// The address the internet sees for this server.
    #[serde(rename = "ExitIP", default, deserialize_with = "optional_ip")]
    pub exit_ip: Option<IpAddr>,
    #[serde(rename = "Domain")]
    pub domain: String,
    #[serde(rename = "Label", default)]
    pub label: Option<String>,
    #[serde(rename = "Status")]
    pub status: u8,
}

/// A missing or unreadable address must not reject the whole server list.
fn optional_ip<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<IpAddr>, D::Error> {
    Ok(Option::<String>::deserialize(value)?.and_then(|text| text.parse().ok()))
}

#[derive(Deserialize)]
pub struct VpnCredentials {
    #[serde(rename = "PlanTitle", default)]
    pub plan: Option<String>,
    #[serde(rename = "Name")]
    pub username: String,
    #[serde(rename = "Password")]
    pub password: String,
    #[serde(rename = "MaxTier")]
    pub max_tier: i64,
}

impl LogicalServer {
    pub fn exit_coordinates(&self) -> Option<(f64, f64)> {
        self.exit_coordinates.or(self.legacy_coordinates)
    }

    pub fn has(&self, feature: i64) -> bool {
        self.features & feature != 0
    }

    pub fn supports_ipv6(&self) -> bool {
        self.has(FEATURE_IPV6)
    }

    /// The city, or the state when Proton lists no city.
    pub fn city(&self) -> Option<&str> {
        self.city
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(self.state.as_deref().filter(|s| !s.is_empty()))
    }

    pub fn location(&self) -> &str {
        self.city().unwrap_or("Other locations")
    }
}

fn map_coordinates<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<(f64, f64)>, D::Error> {
    let location = Value::deserialize(deserializer)?;
    let degrees = |key, legacy_key| {
        let value = location.get(key).or_else(|| location.get(legacy_key))?;
        value.as_f64().or_else(|| value.as_str()?.parse().ok())
    };
    Ok(degrees("Latitude", "Lat")
        .zip(degrees("Longitude", "Long"))
        .filter(|&(lat, lon)| {
            (lat, lon) != (0.0, 0.0)
                && (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
        }))
}

#[derive(Debug, Deserialize)]
struct ServerListResponse {
    #[serde(rename = "LogicalServers")]
    logical_servers: Vec<LogicalServer>,
}

impl ProtonApi {
    pub async fn new() -> Result<Self> {
        let mut builder = Client::builder()
            .timeout(Duration::from_secs(45))
            .user_agent(user_agent());

        let addresses = resolve_api_addresses()
            .await
            .unwrap_or_else(|_| fallback_addresses());
        let api_ip = addresses.first().context("No Proton API address")?.ip();
        builder = builder.resolve_to_addrs(API_HOST, &addresses);

        let http = builder.build().context("cannot build HTTP client")?;
        Ok(Self {
            http,
            base_url: API_BASE,
            api_ip,
            current: Default::default(),
            identity: Default::default(),
        })
    }

    fn request_builder(
        &self,
        method: Method,
        path: &str,
        session: Option<&Session>,
    ) -> reqwest::RequestBuilder {
        let url = format!("{}{path}", self.base_url);
        let mut request = self
            .http
            .request(method, &url)
            .header("x-pm-appversion", app_version());

        if let Some(session) = session {
            request = request
                .header("x-pm-uid", &session.uid)
                .bearer_auth(&session.access_token);
        }
        request
    }

    pub async fn use_session(&self, session: Option<Session>) {
        *self.current.lock().await = session;
    }

    async fn send(
        &self,
        session: Option<&Session>,
        build: impl Fn(Option<&Session>) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let Some(session) = session else {
            return Ok(build(None).send().await?);
        };
        let current = self
            .current
            .lock()
            .await
            .as_ref()
            .filter(|s| s.uid == session.uid)
            .cloned();
        let used = current.as_ref().unwrap_or(session);
        let response = build(Some(used)).send().await?;
        if response.status() != StatusCode::UNAUTHORIZED || current.is_none() {
            return Ok(response);
        }
        // Several requests may encounter an expired token at once. Only the
        // first one rotates it; others reuse the replacement for their retry.
        let mut stored = self.current.lock().await;
        let Some(latest) = stored.as_mut().filter(|s| s.uid == session.uid) else {
            return Ok(response);
        };
        if latest.access_token == used.access_token {
            let refreshed = self
                .request_builder(Method::POST, "/auth/refresh", Some(latest))
                .json(&json!({"ResponseType":"token","GrantType":"refresh_token","RefreshToken":latest.refresh_token,"RedirectURI":"http://protonmail.ch"}))
                .send()
                .await?;
            // Proton answers a refresh token it no longer accepts with 422
            // (code 10013). That is not a connectivity problem: report it as
            // an expired session, so the interface can ask for a new sign-in.
            if matches!(
                refreshed.status(),
                StatusCode::BAD_REQUEST
                    | StatusCode::UNAUTHORIZED
                    | StatusCode::UNPROCESSABLE_ENTITY
            ) {
                return Err(SessionExpired.into());
            }
            let reply: Value = refreshed.error_for_status()?.json().await?;
            let access = reply["AccessToken"].as_str().ok_or(SessionExpired)?;
            let refresh = reply["RefreshToken"]
                .as_str()
                .context("Missing refreshed session")?;
            let scopes = serde_json::from_value(reply["Scopes"].clone())?;
            latest.access_token = access.into();
            latest.refresh_token = refresh.into();
            latest.scopes = scopes;
            latest
                .save()
                .await
                .context("Could not save renewed tokens to the keyring")?;
        }
        let retry = build(Some(latest));
        drop(stored);
        Ok(retry.send().await?)
    }

    pub async fn logout(&self, session: &Session) -> Result<()> {
        let result = self
            .send(Some(session), |s| {
                self.request_builder(Method::DELETE, "/auth", s)
            })
            .await;
        self.use_session(None).await;
        self.identity.lock().await.take();
        let certificate_cleanup =
            Session::remove_secret(crate::agent::Identity::attributes(&session.uid)).await;
        Session::remove().await?;
        certificate_cleanup?;
        // The local session is gone. A remote session that already expired
        // has nothing left to revoke, so it is not a failed sign-out.
        match result {
            Err(error) if error.is::<SessionExpired>() => {}
            Err(error) => return Err(error),
            Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {}
            Ok(response) => {
                response.error_for_status()?;
            }
        }
        Ok(())
    }

    pub(crate) async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        session: Option<&Session>,
    ) -> Result<Value> {
        let response = self
            .send(session, |session| {
                let request = self.request_builder(method.clone(), path, session);
                match &body {
                    Some(data) => request.json(data),
                    None => request,
                }
            })
            .await
            .with_context(|| format!("request to {path} failed"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .with_context(|| format!("cannot read {path} response"))?;
        let value: Value =
            serde_json::from_str(&text).with_context(|| format!("invalid JSON from {path}"))?;

        if !status.is_success() || value.get("Code").and_then(Value::as_i64) != Some(1000) {
            let code = value
                .get("Code")
                .and_then(Value::as_i64)
                .unwrap_or(status.as_u16() as i64);
            let error = value
                .get("Error")
                .and_then(Value::as_str)
                .unwrap_or("unknown Proton API error");
            bail!("Proton API error {code}: {error}");
        }

        Ok(value)
    }

    /// Start the SRP login flow.
    pub async fn login(&self, username: &str, password: &str) -> Result<LoginOutcome> {
        let info_value = self
            .request(
                Method::POST,
                "/auth/info",
                Some(json!({ "Username": username })),
                None,
            )
            .await?;
        let info: AuthInfo =
            serde_json::from_value(info_value).context("invalid /auth/info response")?;

        if !auth_version_supported(info.version) {
            bail!(
                "this account uses unsupported auth version {}; sign in once through the Proton web client",
                info.version
            );
        }

        let modulus = extract_modulus(&info.modulus)?;
        let server_ephemeral = STANDARD
            .decode(info.server_ephemeral)
            .context("invalid ServerEphemeral")?;
        let salt = STANDARD.decode(info.salt).context("invalid SRP salt")?;

        let mut srp = SrpClient::new(password, &modulus)?;
        let client_ephemeral = srp.public_ephemeral();
        let client_proof = srp.process_challenge(&salt, &server_ephemeral)?;

        let auth_value = self
            .request(
                Method::POST,
                "/auth",
                Some(json!({
                    "Username": username,
                    "ClientEphemeral": STANDARD.encode(client_ephemeral),
                    "ClientProof": STANDARD.encode(client_proof),
                    "SRPSession": info.srp_session,
                })),
                None,
            )
            .await?;

        let auth: AuthResponse =
            serde_json::from_value(auth_value).context("invalid /auth response")?;

        let server_proof = auth
            .server_proof
            .as_deref()
            .and_then(|proof| STANDARD.decode(proof).ok())
            .ok_or_else(|| anyhow!("missing ServerProof"))?;
        if !srp.verify_server_proof(&server_proof) {
            bail!("Proton server proof verification failed");
        }

        let needs_two_factor = auth.scopes.iter().any(|scope| scope == "twofactor");
        log::info!("login scopes contain twofactor={needs_two_factor}");

        let session = Session {
            username: username.to_owned(),
            uid: auth.uid,
            access_token: auth.access_token,
            refresh_token: auth.refresh_token,
            scopes: auth.scopes,
        };

        if needs_two_factor {
            if let Some(two_factor) = auth.two_factor {
                Ok(LoginOutcome::TwoFactorRequired {
                    session,
                    info: TwoFactorInfo::from_value(&two_factor),
                })
            } else {
                bail!("Proton requires 2FA but did not provide 2FA options")
            }
        } else {
            // The API can include an informational 2FA object even when the
            // session does not need a second factor. Only the `twofactor`
            // scope determines whether the login is actually complete.
            Ok(LoginOutcome::Authenticated(session))
        }
    }

    /// Complete a two-factor challenge with a TOTP/recovery code or a FIDO2 assertion.
    pub async fn submit_2fa(&self, session: &Session, answer: Value) -> Result<Session> {
        let reply = self
            .request(Method::POST, "/auth/2fa", Some(answer), Some(session))
            .await?;
        let mut session = session.clone();
        session.scopes = serde_json::from_value(reply["Scopes"].clone())
            .context("Missing authenticated session scopes")?;
        Ok(session)
    }

    /// Fetch the full logical server list.
    pub async fn fetch_servers(&self, session: &Session) -> Result<Vec<LogicalServer>> {
        // The v1 catalog includes load and maintenance state on each logical
        // server. v2 supplies those separately in a binary status document.
        let response = self
            .send(Some(session), |s| {
                self.request_builder(
                    Method::GET,
                    "/vpn/v1/logicals?SecureCoreFilter=all&WithState=true",
                    s,
                )
            })
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(SessionExpired.into());
        }
        Ok(response
            .error_for_status()?
            .json::<ServerListResponse>()
            .await?
            .logical_servers)
    }

    pub async fn vpn_account(&self, session: &Session) -> Result<VpnCredentials> {
        let account = self
            .request(Method::GET, "/vpn/v2", None, Some(session))
            .await?;
        serde_json::from_value(account["VPN"].clone())
            .context("Proton did not return VPN credentials. Sign in again.")
    }

    pub async fn report_issue(
        &self,
        session: Option<&Session>,
        email: String,
        title: String,
        description: String,
        diagnostics: Option<String>,
    ) -> Result<()> {
        let response = self
            .send(session, |s| {
                let mut form = reqwest::multipart::Form::new()
                    .text("OS", "Linux")
                    .text(
                        "OSVersion",
                        gtk4::glib::os_info("VERSION_ID")
                            .map(|s| s.to_string())
                            .unwrap_or_default(),
                    )
                    .text("Client", "Rust GTK client")
                    .text("ClientVersion", env!("CARGO_PKG_VERSION"))
                    .text("ClientType", "2")
                    .text(
                        "Username",
                        session.map(|s| s.username.clone()).unwrap_or_default(),
                    )
                    .text("Email", email.clone())
                    .text("Title", title.clone())
                    .text("Description", description.clone());
                if let Some(text) = &diagnostics {
                    form = form.part(
                        "Attachment-0",
                        reqwest::multipart::Part::text(text.clone()).file_name("diagnostics.txt"),
                    );
                }
                self.request_builder(Method::POST, "/core/v4/reports/bug", s)
                    .multipart(form)
            })
            .await?;
        let r: Value = response.json().await?;
        if r["Code"] != 1000 {
            bail!(
                "{}",
                r["Error"]
                    .as_str()
                    .unwrap_or("Proton did not accept the report")
            );
        }
        Ok(())
    }

    pub async fn active_survey(&self, session: &Session) -> Result<Option<String>> {
        let value = self
            .request(Method::GET, "/core/v4/notifications", None, Some(session))
            .await?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        Ok(value["Notifications"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| {
                n["Type"] == 4
                    && n["StartTime"].as_u64().is_some_and(|t| t <= now)
                    && n["EndTime"].as_u64().is_some_and(|t| t > now)
            })
            .find_map(|n| n["NotificationID"].as_str().map(str::to_owned)))
    }

    pub async fn survey_response(
        &self,
        session: &Session,
        answer: Option<(u8, String)>,
    ) -> Result<()> {
        let location = self
            .request(Method::GET, "/vpn/v1/location", None, Some(session))
            .await?;
        let (endpoint, data) =
            answer.map_or(("/vpn/v1/nps/dismiss", json!({})), |(score, comment)| {
                (
                    "/vpn/v1/nps/submit",
                    json!({"Score":score,"Comment":comment}),
                )
            });
        let reply: Value = self
            .send(Some(session), |s| {
                self.request_builder(Method::POST, endpoint, s)
                    .header(
                        "x-pm-country",
                        location["Country"].as_str().unwrap_or_default(),
                    )
                    .json(&data)
            })
            .await?
            .error_for_status()?
            .json()
            .await?;
        anyhow::ensure!(
            reply["Code"] == 1000,
            "Proton could not accept the survey response"
        );
        Ok(())
    }

    /// Callers send this only while the `LinuxTelemetry` feature flag is enabled.
    pub async fn telemetry(&self, session: &Session, event: Value) -> Result<()> {
        self.request(
            Method::POST,
            "/data/v1/stats/multiple",
            Some(json!({"EventInfo":[event]})),
            Some(session),
        )
        .await?;
        Ok(())
    }

    pub async fn feature_flags(
        &self,
        session: &Session,
    ) -> Result<std::collections::HashSet<String>> {
        let flags: Value = self
            .send(Some(session), |s| {
                self.request_builder(Method::GET, "/feature/v2/frontend", s)
            })
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(flags["toggles"]
            .as_array()
            .context("No Proton feature flags")?
            .iter()
            .filter(|f| f["enabled"] == true)
            .filter_map(|f| f["name"].as_str().map(str::to_owned))
            .collect())
    }

    pub async fn openvpn_config(
        &self,
        session: &Session,
        server: &LogicalServer,
        tcp: bool,
    ) -> Result<String> {
        let config = self
            .send(Some(session), |s| {
                self.request_builder(Method::GET, "/vpn/config", s).query(&[
                    ("LogicalID", server.id.as_str()),
                    ("Platform", "Linux"),
                    ("Protocol", if tcp { "tcp" } else { "udp" }),
                ])
            })
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(config)
    }
}

async fn resolve_api_addresses() -> Result<Vec<SocketAddr>> {
    // Ask both resolvers at once and keep the first answer, so an unreachable
    // resolver cannot hold back startup for one full timeout each.
    let client = Client::builder().timeout(Duration::from_secs(4)).build()?;
    let lookups = [
        "https://dns.google/resolve",
        "https://cloudflare-dns.com/dns-query",
    ]
    .map(|endpoint| Box::pin(doh_lookup(&client, endpoint)));
    let (addresses, _) = futures_util::future::select_ok(lookups)
        .await
        .context("DNS-over-HTTPS resolution failed")?;
    Ok(addresses)
}

async fn doh_lookup(client: &Client, endpoint: &str) -> Result<Vec<SocketAddr>> {
    let reply: Value = client
        .get(endpoint)
        .query(&[("name", API_HOST), ("type", "A")])
        .header("Accept", "application/dns-json")
        .send()
        .await?
        .json()
        .await?;
    let addresses: Vec<_> = reply["Answer"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|answer| answer["data"].as_str()?.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 443))
        .collect();
    anyhow::ensure!(!addresses.is_empty(), "No address in the DNS answer");
    Ok(addresses)
}

fn fallback_addresses() -> Vec<SocketAddr> {
    FALLBACK_IPS
        .iter()
        .filter_map(|ip| ip.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 443))
        .collect()
}

pub fn status_hint(error: &anyhow::Error) -> String {
    let text = error.to_string();
    if text.contains("8002") {
        "Invalid username or password.".to_owned()
    } else if text.contains("8003") {
        "Too many login attempts. Try again later.".to_owned()
    } else if let Some(index) = text.find("Proton API error") {
        text[index..].to_owned()
    } else {
        "Login failed. Check your connection and try again.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires a private keyring and local test API in tests/network-namespace.sh auth"]
    async fn private_namespace_session() -> Result<()> {
        crate::vpn::require_test_namespace()?;
        anyhow::ensure!(
            std::env::var("DBUS_SESSION_BUS_ADDRESS")? == "unix:path=/run/pvr-test-bus"
        );
        let api = ProtonApi {
            http: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()?,
            base_url: "http://127.0.0.1:18443",
            api_ip: std::net::Ipv4Addr::LOCALHOST.into(),
            current: Default::default(),
            identity: Default::default(),
        };
        let session = Session {
            username: "fixture".into(),
            uid: "local-session".into(),
            access_token: "expired".into(),
            refresh_token: "refresh-once".into(),
            scopes: vec![],
        };
        let legacy = std::collections::HashMap::from([
            ("application", crate::LEGACY_APP_ID),
            ("purpose", "account-session"),
        ]);
        Session::write_secret(
            "Legacy Proton VPN test session",
            legacy.clone(),
            &serde_json::to_vec(&session)?,
        )
        .await?;
        let migrated = Session::load().await?.context("Legacy session was lost")?;
        anyhow::ensure!(migrated.uid == session.uid);
        anyhow::ensure!(Session::read_secret(legacy).await?.is_none());
        api.use_session(Some(session.clone())).await;
        tokio::try_join!(
            api.request(Method::GET, "/authenticated", None, Some(&session)),
            api.request(Method::GET, "/authenticated", None, Some(&session)),
        )?;
        let restored = Session::load().await?.context("Renewed session was lost")?;
        anyhow::ensure!(restored.access_token == "renewed" && restored.refresh_token == "rotated");
        let cert = crate::agent::Identity::obtain(&api, &restored).await?;
        api.identity.lock().await.take();
        let reused = crate::agent::Identity::obtain(&api, &restored).await?;
        anyhow::ensure!(
            cert.cert.to_der()? == reused.cert.to_der()? && cert.key.public_eq(&reused.key)
        );
        api.logout(&session).await?;
        anyhow::ensure!(Session::load().await?.is_none());
        anyhow::ensure!(
            Session::read_secret(crate::agent::Identity::attributes(&session.uid))
                .await?
                .is_none()
        );
        let response = api
            .request_builder(Method::GET, "/authenticated", Some(&restored))
            .send()
            .await?;
        anyhow::ensure!(response.status() == StatusCode::UNAUTHORIZED);

        // A refresh token the API no longer accepts is an expired session,
        // not a failed request, and signing out of it still succeeds.
        api.use_session(Some(session.clone())).await;
        let error = api
            .request(Method::GET, "/authenticated", None, Some(&session))
            .await
            .expect_err("a revoked session must not authenticate");
        anyhow::ensure!(error.is::<SessionExpired>(), "unexpected: {error:#}");
        api.logout(&session).await?;
        Ok(())
    }

    #[test]
    fn exit_address_is_read_when_the_server_list_has_one() {
        let exit_ip = |server: Value| {
            serde_json::from_value::<PhysicalServer>(server)
                .expect("a server entry")
                .exit_ip
        };
        let entry = json!({"EntryIP":"192.0.2.1","Domain":"node.example","Status":1});
        assert_eq!(exit_ip(entry.clone()), None);
        let mut listed = entry.clone();
        listed["ExitIP"] = json!("192.0.2.9");
        assert_eq!(exit_ip(listed), Some("192.0.2.9".parse().unwrap()));
        // An unreadable address must not reject the server.
        let mut unreadable = entry;
        unreadable["ExitIP"] = json!("");
        assert_eq!(exit_ip(unreadable), None);
    }

    #[test]
    #[ignore = "requires network access to the Proton API"]
    fn invalid_credentials_reach_the_proton_api() {
        let api = crate::runtime()
            .block_on(ProtonApi::new())
            .expect("API client");
        let result = crate::runtime().block_on(api.login("srp-test-user", "wrong-password"));
        let error = result.err().expect("wrong credentials must fail");
        assert!(
            error.to_string().starts_with("Proton API error")
                && (error.to_string().contains("8002")
                    || error.to_string().contains("8001")
                    || error.to_string().contains("Invalid credentials")),
            "unexpected error: {error:#}"
        );
    }
}
