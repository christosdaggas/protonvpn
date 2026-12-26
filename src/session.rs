//! Session persistence.
//!
//! Tokens are stored in the user's Secret Service collection. The old JSON
//! file is only removed after its replacement was successfully read back.

use anyhow::{Context, Result};
use secret_service::{EncryptionType, SecretService};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use zeroize::Zeroizing;

#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub username: String,
    pub uid: String,
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl Session {
    fn legacy_paths() -> Result<[PathBuf; 2]> {
        Ok([
            crate::storage::config_dir()?.join("session.json"),
            crate::storage::legacy_config_dir()?.join("session.json"),
        ])
    }

    fn attributes() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("application", crate::APP_ID),
            ("purpose", "account-session"),
        ])
    }

    pub(crate) async fn write_secret(
        label: &str,
        attributes: HashMap<&str, &str>,
        bytes: &[u8],
    ) -> Result<()> {
        let service = SecretService::connect(EncryptionType::Dh).await?;
        let collection = service.get_default_collection().await?;
        collection.unlock().await?;
        let item = collection
            .create_item(label, attributes, bytes, true, "application/json")
            .await?;
        anyhow::ensure!(
            Zeroizing::new(item.get_secret().await?).as_slice() == bytes,
            "Could not verify keyring storage"
        );
        Ok(())
    }

    pub async fn save(&self) -> Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(self)?);
        Self::write_secret("Proton VPN session", Self::attributes(), &bytes).await?;
        Self::remove_legacy()
    }

    fn load_legacy() -> Result<Option<Self>> {
        for path in Self::legacy_paths()? {
            let data = match fs::read(&path) {
                Ok(data) => Zeroizing::new(data),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot read {}", path.display()));
                }
            };
            return serde_json::from_slice(&data)
                .context("invalid session file")
                .map(Some);
        }
        Ok(None)
    }

    fn remove_legacy() -> Result<()> {
        for path in Self::legacy_paths()? {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(crate) async fn read_secret(
        attributes: HashMap<&str, &str>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let service = SecretService::connect(EncryptionType::Dh).await?;
        let items = service.search_items(attributes).await?;
        if let Some(item) = items.unlocked.first().or(items.locked.first()) {
            item.unlock().await?;
            return Ok(Some(Zeroizing::new(item.get_secret().await?)));
        }
        Ok(None)
    }

    pub(crate) async fn read_or_migrate_secret(
        label: &str,
        attributes: HashMap<&str, &str>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>> {
        if let Some(bytes) = Self::read_secret(attributes.clone()).await? {
            return Ok(Some(bytes));
        }
        let mut legacy = attributes.clone();
        legacy.insert("application", crate::LEGACY_APP_ID);
        let Some(bytes) = Self::read_secret(legacy.clone()).await? else {
            return Ok(None);
        };
        match Self::write_secret(label, attributes, &bytes).await {
            Ok(()) => {
                if let Err(error) = Self::delete_secret(legacy).await {
                    log::warn!("Could not remove the legacy keyring entry: {error:#}");
                }
            }
            Err(error) => log::warn!("Could not migrate the keyring entry: {error:#}"),
        }
        Ok(Some(bytes))
    }

    pub async fn load() -> Result<Option<Self>> {
        let stored = Self::read_or_migrate_secret("Proton VPN session", Self::attributes())
            .await
            .and_then(|bytes| {
                bytes
                    .map(|b| serde_json::from_slice(&b))
                    .transpose()
                    .map_err(Into::into)
            });
        if matches!(stored, Ok(Some(_))) {
            return stored;
        }
        if let Some(legacy) = Self::load_legacy()? {
            if let Err(error) = legacy.save().await {
                log::warn!("Could not migrate the saved session to the keyring: {error:#}");
            }
            return Ok(Some(legacy));
        }
        stored
    }

    async fn delete_secret(attributes: HashMap<&str, &str>) -> Result<()> {
        let service = SecretService::connect(EncryptionType::Dh).await?;
        let items = service.search_items(attributes).await?;
        for item in items.unlocked.into_iter().chain(items.locked) {
            item.unlock().await?;
            item.delete().await?;
        }
        Ok(())
    }

    pub(crate) async fn remove_secret(mut attributes: HashMap<&str, &str>) -> Result<()> {
        attributes.insert("application", crate::LEGACY_APP_ID);
        Self::delete_secret(attributes.clone()).await?;
        attributes.insert("application", crate::APP_ID);
        Self::delete_secret(attributes).await
    }

    pub async fn remove() -> Result<()> {
        Self::remove_legacy()?;
        Self::remove_secret(Self::attributes()).await
    }
}
