//! Config persistence (shared by the GUI and the CLI).
//!
//! Both front ends read and write preferences through the same path.
//!
//! The on-disk location comes from [`crate::io::paths::AppPaths`]; this module
//! never looks at platform directories itself.

use crate::app::state::Settings;
use crate::io::paths::AppPaths;

/// Do not include TOML parser messages in logs. They may echo credentials.
fn parse(content: &str) -> Result<Settings, String> {
    #[derive(serde::Deserialize)]
    struct Version {
        schema_version: Option<u32>,
    }
    let malformed = |_: toml::de::Error| {
        "Malformed config.toml. Repair the file or move it aside to reset settings".to_string()
    };
    let version: Version = toml::from_str(content).map_err(malformed)?;
    if version.schema_version.unwrap_or(1) != 1 {
        return Err("Unsupported config.toml schema version".into());
    }
    toml::from_str(content).map_err(malformed)
}

pub fn try_load_config() -> Result<Option<Settings>, String> {
    match std::fs::read_to_string(AppPaths::discover().config_file()) {
        Ok(s) => parse(&s).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot read config.toml: {e}")),
    }
}

/// Explicit repair only. A newer schema must never be silently downgraded.
/// Keep the exact damaged bytes private before publishing valid defaults.
pub fn recover_malformed(paths: &AppPaths) -> Result<bool, String> {
    use sha2::{Digest, Sha256};
    let _guard = super::blocks::lock(&paths.config_dir)?;
    let path = paths.config_file();
    let bytes = match std::fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    if let Ok(text) = std::str::from_utf8(&bytes) {
        match parse(text) {
            Ok(_) => return Ok(false),
            Err(e) if e.starts_with("Unsupported") => return Err(e),
            _ => (),
        }
    }
    let backup = path.with_extension(format!("rejected-{:02x?}", &Sha256::digest(&bytes)[..12]));
    super::write_atomic_private(&backup, &bytes).map_err(|e| e.to_string())?;
    if std::fs::read(backup).map_err(|e| e.to_string())? != bytes {
        return Err("Config backup verification failed".into());
    }
    let defaults =
        toml::to_string_pretty(&Settings::default()).map_err(|_| "Cannot encode defaults")?;
    super::write_atomic_private(&path, format!("schema_version = 1\n{defaults}").as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn load_config() -> Option<Settings> {
    try_load_config().unwrap_or_else(|e| {
        log::error!("[config] {e}");
        None
    })
}

pub fn try_save_config(settings: &Settings) -> Result<(), String> {
    let paths = AppPaths::discover();
    let _guard = super::blocks::lock(&paths.config_dir)?;
    save_locked(settings, &paths)
}

/// Apply a targeted edit against the latest settings under the writer lock.
pub fn update_config(edit: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
    let paths = AppPaths::discover();
    let _guard = super::blocks::lock(&paths.config_dir)?;
    let mut settings = try_load_config()?.unwrap_or_default();
    edit(&mut settings);
    save_locked(&settings, &paths)?;
    Ok(settings)
}

/// Serialize the read-modify-write with CLI edits and delayed GUI flushes.
pub fn rotate_token(token: String) -> Result<(), String> {
    let paths = AppPaths::discover();
    let _guard = super::blocks::lock(&paths.config_dir)?;
    let mut settings = try_load_config()?.ok_or("Missing config during token rotation")?;
    settings.refresh_token = Some(token);
    save_locked(&settings, &paths)
}

pub fn save_preferences(mut settings: Settings) -> Result<(), String> {
    let paths = AppPaths::discover();
    let _guard = super::blocks::lock(&paths.config_dir)?;
    if let Some(latest) = try_load_config()? {
        settings.refresh_token = latest.refresh_token
    }
    save_locked(&settings, &paths)
}

fn save_locked(settings: &Settings, paths: &AppPaths) -> Result<(), String> {
    let path = paths.config_file();
    let content = format!(
        "schema_version = 1\n{}",
        toml::to_string_pretty(settings).map_err(|_| "Could not serialize settings")?
    );
    match std::fs::read_to_string(&path) {
        Ok(old) if old == content => return Ok(()),
        Ok(old) => {
            parse(&old)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.to_string()),
    }
    crate::io::write_atomic_private(&path, content.as_bytes()).map_err(|e| e.to_string())
}

pub fn save_config(settings: &Settings) {
    if let Err(e) = try_save_config(settings) {
        log::error!("[config] save failed: {e}")
    }
}

/// Restrict an existing config file to owner-only (`0600`). Called at boot so
/// configs written by older versions (which used the default umask, e.g.
/// `0644`) stop exposing the refresh token to other local users.
pub fn fix_config_permissions() {
    if let Some(path) = config_path() {
        if !path.exists() {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(not(unix))]
        let _ = &path;
    }
}

/// The active config file (`<config dir>/config.toml`).
pub fn config_path() -> Option<std::path::PathBuf> {
    Some(AppPaths::discover().config_file())
}

/// Where the persistent on-disk image cache lives.
///
/// This is the OS *cache* directory: the bytes are re-downloadable, so they do
/// not belong in the data directory that backup tools and the library live in.
/// [`crate::image::cache`] migrates any pre-existing
/// `<data>/pixiv-manager/cache` contents on first start.
pub fn cache_dir() -> std::path::PathBuf {
    AppPaths::discover().image_cache_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_repair_preserves_original_and_rejects_future_versions() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(root.path().into());
        let file = paths.config_file();
        std::fs::write(&file, "schema_version=40").unwrap();
        assert!(recover_malformed(&paths).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "schema_version=40");
        std::fs::write(&file, b"broken = [").unwrap();
        assert!(recover_malformed(&paths).unwrap());
        assert!(!recover_malformed(&paths).unwrap());
        assert!(std::fs::read_dir(root.path()).unwrap().flatten().any(|e| e
            .file_name()
            .to_string_lossy()
            .contains("rejected")
            && std::fs::read(e.path()).unwrap() == b"broken = ["));
    }
    #[test]
    fn config_path_is_the_path_layer_config_file() {
        assert_eq!(config_path(), Some(AppPaths::discover().config_file()));
    }

    #[test]
    fn cache_dir_lives_under_the_cache_directory() {
        let paths = AppPaths::discover();
        assert_eq!(cache_dir(), paths.image_cache_dir());
        assert!(cache_dir().starts_with(&paths.cache_dir));
    }
}
