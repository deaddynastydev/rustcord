//! Persistent application configuration.
//!
//! `<data_dir>/config.json` holds the display name, the Tenor key, the visual
//! theme, and the list of configured networks (up to 100). Each network keeps
//! its own secret, bootstrap endpoints, colour, and data directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One configured network (server) shown in the rail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkProfile {
    /// Stable local id (hex).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Base32 network secret.
    pub secret_b32: String,
    /// Rail colour (`0xRRGGBB`).
    #[serde(default)]
    pub color: u32,
    /// Bootstrap endpoints (`host:port`) from invites.
    #[serde(default)]
    pub bootstrap: Vec<String>,
    /// Creation timestamp (unix ms).
    #[serde(default)]
    pub created_at: i64,
}

/// Public STUN servers used until the user changes them.
fn default_stun_servers() -> Vec<String> {
    vec![
        "stun:stun.cloudflare.com:3478".to_owned(),
        "stun:stun.nextcloud.com:3478".to_owned(),
        "stun:stun.l.google.com:19302".to_owned(),
    ]
}

/// The user-visible configuration persisted across runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    /// Name advertised to peers.
    #[serde(default)]
    pub display_name: String,
    /// Legacy single-network secret; migrated into `networks` on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    /// Preferred microphone device name.
    #[serde(default)]
    pub audio_input: Option<String>,
    /// Preferred speaker device name.
    #[serde(default)]
    pub audio_output: Option<String>,
    /// STUN servers used for 1:1 calls.
    #[serde(default = "default_stun_servers")]
    pub stun_servers: Vec<String>,
    /// Optional TURN relay URL.
    #[serde(default)]
    pub turn_url: Option<String>,
    /// TURN username.
    #[serde(default)]
    pub turn_username: Option<String>,
    /// TURN password.
    #[serde(default)]
    pub turn_password: Option<String>,
    /// Custom incoming ringtone (MP3/WAV/OGG path).
    #[serde(default)]
    pub sound_ringtone: Option<String>,
    /// Custom outgoing ringback.
    #[serde(default)]
    pub sound_ringback: Option<String>,
    /// Custom call-accepted sound.
    #[serde(default)]
    pub sound_accept: Option<String>,
    /// Custom call-ended (glass shatter) sound.
    #[serde(default)]
    pub sound_hangup: Option<String>,
    /// Configured networks, in rail order.
    #[serde(default)]
    pub networks: Vec<NetworkProfile>,
    /// Id of the network to connect to on start.
    #[serde(default)]
    pub active_network: Option<String>,
    /// Per-block theme overrides (empty = preset defaults).
    #[serde(default)]
    pub theme: crate::theme::ThemeConfig,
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
        let mut cfg: Self = serde_json::from_str(&text).unwrap_or_default();
        let had_legacy = cfg.secret_b32.is_some();
        cfg.migrate();
        if had_legacy && let Some(first) = cfg.networks.first() {
            let target = Self::network_dir(data_dir, &first.id);
            if std::fs::create_dir_all(&target).is_ok() {
                for name in ["identity.key", "store.db", "store.db.part", "blobs"] {
                    let source = data_dir.join(name);
                    let destination = target.join(name);
                    if source.exists() && !destination.exists() {
                        let _ = std::fs::rename(source, destination);
                    }
                }
            }
        }
        cfg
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

    /// Migrates the legacy single secret into the network list.
    pub fn migrate(&mut self) {
        if self.networks.is_empty()
            && let Some(secret) = self.secret_b32.take()
        {
            self.networks.push(NetworkProfile {
                id: profile_id(),
                name: "Моя сеть".to_owned(),
                secret_b32: secret,
                color: 0x58_65_f2,
                bootstrap: Vec::new(),
                created_at: rustcord_proto::now_unix_ms(),
            });
        }
        if self.active_network.is_none() {
            self.active_network = self.networks.first().map(|network| network.id.clone());
        }
        if self.display_name.trim().is_empty() {
            self.display_name = crate::config::default_display_name();
        }
        self.networks.truncate(100);
    }

    /// The active network profile, if any.
    #[must_use]
    pub fn active(&self) -> Option<&NetworkProfile> {
        let id = self.active_network.as_deref()?;
        self.networks.iter().find(|network| network.id == id)
    }

    /// Adds a network and returns it.
    pub fn add_network(
        &mut self,
        name: &str,
        secret_b32: String,
        bootstrap: Vec<String>,
    ) -> NetworkProfile {
        let index = self.networks.len();
        let palette = [
            0x58_65_f2, 0x3b_a5_5e, 0xed_42_45, 0xf5_a6_23, 0x9b_59_b6, 0x00_a8_a9, 0xe6_7e_22,
            0xeb_45_9c, 0x1a_bc_9c, 0x72_89_da,
        ];
        let profile = NetworkProfile {
            id: profile_id(),
            name: if name.trim().is_empty() {
                format!("Сеть {}", index + 1)
            } else {
                name.trim().to_owned()
            },
            secret_b32,
            color: palette[index % palette.len()],
            bootstrap,
            created_at: rustcord_proto::now_unix_ms(),
        };
        self.networks.push(profile.clone());
        self.active_network = Some(profile.id.clone());
        profile
    }

    /// Removes a network by id and returns it.
    pub fn remove_network(&mut self, id: &str) -> Option<NetworkProfile> {
        let index = self.networks.iter().position(|network| network.id == id)?;
        let removed = self.networks.remove(index);
        if self.active_network.as_deref() == Some(id) {
            self.active_network = self.networks.first().map(|network| network.id.clone());
        }
        Some(removed)
    }

    /// Per-network data directory: `<root>/networks/<id>`.
    #[must_use]
    pub fn network_dir(root: &Path, id: &str) -> PathBuf {
        root.join("networks").join(id)
    }
}

/// Random local profile id, stable across restarts.
#[must_use]
pub fn profile_id() -> String {
    let bytes = rustcord_crypto::random_network_secret();
    bytes[..8]
        .iter()
        .fold(String::with_capacity(16), |mut out, byte| {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
            out
        })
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
