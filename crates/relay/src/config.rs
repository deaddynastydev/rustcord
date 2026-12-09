//! Relay configuration: `relay.toml` parsing and validation.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use rustcord_proto::{NetworkId, base32_decode, derive_network_id};
use serde::Deserialize;

use crate::error::RelayError;

/// Raw configuration as written in `relay.toml`.
///
/// Only `network_secret` is strictly required; every other field falls back to
/// the defaults shown in the example below.
#[derive(Debug, Deserialize)]
pub struct RelayConfigFile {
    /// TCP listen address, e.g. `0.0.0.0:47812`.
    pub listen: String,
    /// Base32-encoded 32-byte network secret. Required.
    pub network_secret: String,
    /// Path of the relay identity file (a 32-byte Ed25519 seed).
    #[serde(default = "default_identity_path")]
    pub identity_path: String,
    /// Path of the `redb` mailbox database.
    #[serde(default = "default_mailbox_path")]
    pub mailbox_path: String,
    /// How long queued mailbox items live, in hours.
    #[serde(default = "default_mailbox_ttl_hours")]
    pub mailbox_ttl_hours: u64,
    /// Maximum number of live queued items across all nodes.
    #[serde(default = "default_max_mailbox_items")]
    pub max_mailbox_items: u64,
    /// Maximum sealed frame size in bytes.
    #[serde(default = "default_max_frame_bytes")]
    pub max_frame_bytes: u32,
    /// Per-connection inbound frame rate limit (frames per second).
    #[serde(default = "default_rate_limit_per_sec")]
    pub rate_limit_per_sec: u32,
}

fn default_identity_path() -> String {
    "relay-identity.key".to_owned()
}

fn default_mailbox_path() -> String {
    "relay-mailbox.redb".to_owned()
}

fn default_mailbox_ttl_hours() -> u64 {
    720
}

fn default_max_mailbox_items() -> u64 {
    10_000
}

fn default_max_frame_bytes() -> u32 {
    65_536
}

fn default_rate_limit_per_sec() -> u32 {
    100
}

/// Validated configuration with the network id derived from the secret.
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// Parsed TCP listen address.
    pub listen: SocketAddr,
    /// `blake3(network_secret)[0..16]`; bound into the Noise prologue.
    pub network: NetworkId,
    /// Path of the relay identity file.
    pub identity_path: PathBuf,
    /// Path of the `redb` mailbox database.
    pub mailbox_path: PathBuf,
    /// Mailbox item time-to-live in hours.
    pub mailbox_ttl_hours: u64,
    /// Maximum live queued items across all nodes.
    pub max_mailbox_items: u64,
    /// Maximum sealed frame size in bytes.
    pub max_frame_bytes: u32,
    /// Per-connection inbound frame rate limit.
    pub rate_limit_per_sec: u32,
}

impl RelayConfigFile {
    /// Validates the raw file and derives the network id.
    ///
    /// # Errors
    /// Fails with [`RelayError::Config`] when fields are missing, malformed,
    /// or outside their valid ranges.
    pub fn into_config(self) -> Result<RelayConfig, RelayError> {
        let listen: SocketAddr = self
            .listen
            .parse()
            .map_err(|_| RelayError::Config(format!("invalid listen address `{}`", self.listen)))?;
        let secret = base32_decode(&self.network_secret)
            .map_err(|err| RelayError::Config(format!("network_secret: {err}")))?;
        let secret: [u8; 32] = secret.try_into().map_err(|_| {
            RelayError::Config("network_secret must decode to exactly 32 bytes".to_owned())
        })?;
        if self.max_frame_bytes == 0 {
            return Err(RelayError::Config("max_frame_bytes must be > 0".to_owned()));
        }
        if self.rate_limit_per_sec == 0 {
            return Err(RelayError::Config(
                "rate_limit_per_sec must be > 0".to_owned(),
            ));
        }
        Ok(RelayConfig {
            listen,
            network: derive_network_id(&secret),
            identity_path: PathBuf::from(self.identity_path),
            mailbox_path: PathBuf::from(self.mailbox_path),
            mailbox_ttl_hours: self.mailbox_ttl_hours,
            max_mailbox_items: self.max_mailbox_items,
            max_frame_bytes: self.max_frame_bytes,
            rate_limit_per_sec: self.rate_limit_per_sec,
        })
    }
}

impl RelayConfig {
    /// Loads and validates a `relay.toml` file.
    ///
    /// # Errors
    /// Fails when the file cannot be read, is not valid TOML, or fails
    /// validation.
    pub fn load(path: &Path) -> Result<Self, RelayError> {
        let text = std::fs::read_to_string(path)?;
        let raw: RelayConfigFile = toml::from_str(&text)
            .map_err(|err| RelayError::Config(format!("{}: {err}", path.display())))?;
        raw.into_config()
    }
}
