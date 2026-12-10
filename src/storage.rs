use anyhow::{Context, Result};
use std::{
    fs::{self, DirBuilder},
    io::{self, ErrorKind},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const DATA_SUBDIR: &str = "daggas/protonvpn";

pub fn config_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("No XDG config directory")?
        .join(DATA_SUBDIR))
}

pub fn data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir()
        .context("No XDG data directory")?
        .join(DATA_SUBDIR))
}

pub fn cache_dir() -> Result<PathBuf> {
    Ok(dirs::cache_dir()
        .context("No XDG cache directory")?
        .join("protonvpn"))
}

pub fn legacy_config_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("No XDG config directory")?
        .join("proton-vpn-rs"))
}

pub fn prepare() -> Result<()> {
    let config = config_dir()?;
    let data = data_dir()?;
    for path in [&config, &data, &cache_dir()?] {
        create_private_dir(path)?;
    }
    import_legacy(&legacy_config_dir()?, &config, &data)
}

pub fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

fn import_legacy(legacy: &Path, config: &Path, data: &Path) -> Result<()> {
    let marker = config.join(".legacy-imported");
    if marker.try_exists()? {
        return Ok(());
    }

    match fs::read_dir(legacy) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let target = match name.as_ref() {
                    "preferences.json" => config,
                    "survey-seen.json" => data,
                    name if name.starts_with("recents-") && name.ends_with(".json") => data,
                    _ => continue,
                };
                let destination = target.join(name.as_ref());
                if !destination.try_exists()? && entry.file_type()?.is_file() {
                    let mut temp = tempfile::NamedTempFile::new_in(target)?;
                    io::copy(&mut fs::File::open(entry.path())?, temp.as_file_mut())?;
                    temp.as_file().sync_all()?;
                    if let Err(error) = temp.persist_noclobber(destination)
                        && error.error.kind() != ErrorKind::AlreadyExists
                    {
                        return Err(error.into());
                    }
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match fs::File::create_new(marker) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_import_preserves_new_settings_and_does_not_restore_deleted_history() -> Result<()> {
        let root = tempfile::tempdir()?;
        let legacy = root.path().join("old");
        let config = root.path().join("config");
        let data = root.path().join("data");
        for path in [&legacy, &config, &data] {
            create_private_dir(path)?;
        }
        fs::write(legacy.join("preferences.json"), "old preferences")?;
        fs::write(config.join("preferences.json"), "new preferences")?;
        fs::write(legacy.join("recents-test.json"), "history")?;
        fs::write(legacy.join("survey-seen.json"), "survey")?;
        fs::write(legacy.join("session.json"), "private")?;

        import_legacy(&legacy, &config, &data)?;
        assert_eq!(
            fs::read_to_string(config.join("preferences.json"))?,
            "new preferences"
        );
        assert_eq!(
            fs::read_to_string(data.join("recents-test.json"))?,
            "history"
        );
        assert_eq!(fs::read_to_string(data.join("survey-seen.json"))?, "survey");
        assert!(!config.join("session.json").exists());
        fs::remove_file(data.join("recents-test.json"))?;
        import_legacy(&legacy, &config, &data)?;
        assert!(!data.join("recents-test.json").exists());
        Ok(())
    }
}
