//! Overlay node configuration (`docs/OVERLAY-CLIENT.md` §1.1).

use std::net::SocketAddr;
use std::time::Duration;

use rustcord_proto::{OVERLAY_PORT, SESSION_TIMEOUT_SECS};

/// Overlay node configuration.
#[derive(Debug, Clone)]
pub struct OverlayConfig {
    /// Network secret; every member of the network must share it.
    pub secret: [u8; 32],
    /// Local UDP bind address, e.g. `0.0.0.0:47811`.
    pub bind: SocketAddr,
    /// Name advertised to peers via `Frame::Presence`.
    pub display_name: String,
    /// Join the LAN multicast discovery group and multicast HELLOs.
    pub enable_multicast: bool,
    /// Unicast HELLO targets from invites/settings.
    pub bootstrap: Vec<SocketAddr>,
    /// Optional TCP relay endpoint (stage 4; not used by this MVP).
    pub relay: Option<SocketAddr>,
    /// Extension beyond doc §1.1: idle time after which an up peer is
    /// dropped with `PeerDown(timeout)`. Defaults to 45 s; tests may
    /// shorten it.
    pub session_timeout: Duration,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            secret: [0; 32],
            bind: SocketAddr::from(([0, 0, 0, 0], OVERLAY_PORT)),
            display_name: String::new(),
            enable_multicast: true,
            bootstrap: Vec::new(),
            relay: None,
            session_timeout: Duration::from_secs(SESSION_TIMEOUT_SECS),
        }
    }
}
