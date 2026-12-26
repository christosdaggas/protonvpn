//! Proton VPN — native GTK4 client (Rust).
//!
//! Proton SRP login, server browsing, NetworkManager WireGuard/OpenVPN tunnels
//! and tray controls.

mod agent;
mod api;
mod connection_map;
mod flags;
mod guard;
mod preferences;
mod security_key;
mod server_browser;
mod services;
mod session;
mod settings_ui;
mod srp;
mod storage;
mod support;
mod tray;
mod ui;
mod vpn;

use std::sync::OnceLock;
use tokio::runtime::Runtime;

const APP_ID: &str = "com.chrisdaggas.protonvpn";
const LEGACY_APP_ID: &str = "com.protonvpn.rust";

pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("cannot create Tokio runtime")
    })
}

/// The result of a spawned task, with a panicked or cancelled task as an error.
pub async fn joined<T>(task: tokio::task::JoinHandle<anyhow::Result<T>>) -> anyhow::Result<T> {
    task.await?
}

fn main() -> gtk4::glib::ExitCode {
    if std::env::args()
        .skip(1)
        .any(|arg| matches!(arg.as_str(), "-v" | "--version"))
    {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return gtk4::glib::ExitCode::SUCCESS;
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    support::crash_hook();
    if let Err(error) = storage::prepare() {
        log::error!("Could not prepare Proton VPN storage: {error:#}");
        return gtk4::glib::ExitCode::FAILURE;
    }

    let api = match runtime().block_on(api::ProtonApi::new()) {
        Ok(api) => api,
        Err(error) => {
            log::error!("cannot initialize Proton API client: {error:#}");
            return gtk4::glib::ExitCode::FAILURE;
        }
    };

    let session = match runtime().block_on(session::Session::load()) {
        Ok(session) => session,
        Err(e) => {
            log::warn!("Could not restore the session from the keyring: {e}");
            None
        }
    };
    runtime().block_on(api.use_session(session.clone()));
    ui::run(api, session)
}
