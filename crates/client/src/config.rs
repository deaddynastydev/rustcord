//! Client configuration (`docs/OVERLAY-CLIENT.md` §2.2).

use std::net::SocketAddr;
use std::path::PathBuf;

use rustcord_proto::OVERLAY_PORT;

/// Configuration for [`crate::Client::start`].
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Data directory: `identity.key`, `store.db`, and `blobs/` live here
    /// (`%APPDATA%/rustcord` or `~/.local/share/rustcord` in production).
    pub data_dir: PathBuf,
    /// Name advertised to peers.
    pub display_name: String,
    /// Network secret; `None` creates (or reuses the stored) network and
    /// generates a fresh secret on first run.
    pub secret: Option<[u8; 32]>,
    /// Bootstrap overlay endpoints from invites/settings.
    pub bootstrap: Vec<SocketAddr>,
    /// Tenor GIF API key (forwarded to the media layer; unused by this MVP).
    pub tenor_key: Option<String>,
    /// Overlay UDP bind address; `None` binds `0.0.0.0:47811`. Tests bind
    /// `127.0.0.1:0`.
    pub bind: Option<SocketAddr>,
    /// Preferred microphone device name (`None` = OS default).
    pub audio_input: Option<String>,
    /// Preferred speaker device name (`None` = OS default).
    pub audio_output: Option<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("."),
            display_name: String::new(),
            secret: None,
            bootstrap: Vec::new(),
            tenor_key: None,
            bind: None,
            audio_input: None,
            audio_output: None,
        }
    }
}

impl ClientConfig {
    /// Resolves the effective overlay bind address.
    #[must_use]
    pub fn bind_addr(&self) -> SocketAddr {
        self.bind
            .unwrap_or(SocketAddr::from(([0, 0, 0, 0], OVERLAY_PORT)))
    }
}
