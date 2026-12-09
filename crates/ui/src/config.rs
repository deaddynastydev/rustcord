//! Persistent application configuration (ARCHITECTURE.md §7).
//!
//! `<data_dir>/config.json` holds the display name, the optional network
//! secret (base32), and the optional Tenor API key. The client identity and
//! the message store live next to it in the same data directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The user-visible configuration persisted across runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    /// Name advertised to peers.
    #[serde(default)]
    pub display_name: String,
    /// Base32 network secret; `None` until the user creates or joins a network.
    #[serde(default)]
    pub secret_b32: Option<String>,
    /// Tenor GIF API key, optional.
    #[serde(default)]
    pub tenor_key: Option<String>,
    /// Light theme instead of the default dark one.
    #[serde(default)]
    pub light_theme: bool,
    /// Interface scale in percent (80–140, 100 = default).
    #[serde(default = "default_scale_percent")]
    pub ui_scale_percent: u32,
}

fn default_scale_percent() -> u32 {
    100
}

impl AppConfig {
    /// Path of the config file inside `data_dir`.
    #[must_use]
    pub fn config_path(data_dir: &Path) -> PathBuf {
        data_dir.join("config.json")
    }

    /// Loads the config; a missing or malformed file yields the default
    /// (empty) configuration instead of an error or a panic.
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let path = Self::config_path(data_dir);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Writes the config back to `config.json`.
    ///
    /// # Errors
    /// Fails when the directory cannot be created or the file cannot be
    /// written; the caller shows the message as a toast.
    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let path = Self::config_path(data_dir);
        std::fs::create_dir_all(data_dir).map_err(|err| err.to_string())?;
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        std::fs::write(&path, text).map_err(|err| err.to_string())
    }
}

/// Resolves the data directory by hand (no external crate):
/// `%RUSTCORD_DATA_DIR%` when set (lets two instances run side by side),
/// `%APPDATA%\rustcord` on Windows, `$XDG_DATA_HOME/rustcord` or
/// `~/.local/share/rustcord` elsewhere. Falls back to `.` when the
/// environment provides nothing, so the app always has a place to write.
#[must_use]
pub fn app_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTCORD_DATA_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    data_dir_from_env(
        std::env::var_os("APPDATA"),
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
    )
}

/// Pure helper of [`app_data_dir`] for testability.
#[must_use]
pub fn data_dir_from_env(
    appdata: Option<impl AsRef<Path>>,
    xdg: Option<impl AsRef<Path>>,
    home: Option<impl AsRef<Path>>,
) -> PathBuf {
    let leaf = Path::new("rustcord");
    if let Some(dir) = appdata {
        return PathBuf::from(dir.as_ref()).join(leaf);
    }
    if let Some(dir) = xdg {
        return PathBuf::from(dir.as_ref()).join(leaf);
    }
    if let Some(dir) = home {
        return PathBuf::from(dir.as_ref())
            .join(".local")
            .join("share")
            .join(leaf);
    }
    PathBuf::from(".")
}

/// A sensible default display name: the hostname when available,
/// «Пользователь» otherwise.
#[must_use]
pub fn default_display_name() -> String {
    default_display_name_from(
        std::env::var("COMPUTERNAME").ok(),
        std::env::var("HOSTNAME").ok(),
    )
}

/// Pure helper of [`default_display_name`].
#[must_use]
pub fn default_display_name_from(computername: Option<String>, hostname: Option<String>) -> String {
    let name = computername.or(hostname);
    match name {
        Some(name) if !name.trim().is_empty() => name.trim().to_string(),
        _ => "Пользователь".to_string(),
    }
}
