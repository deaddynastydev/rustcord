#![forbid(unsafe_code)]
// Like the sibling crates: integer casts here are bounded by construction
// (wire lengths, fragment counts); public items document their errors, so
// those pedantic lints are accepted crate-wide.
#![allow(clippy::missing_errors_doc, clippy::module_name_repetitions)]
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]

//! Virtual-LAN overlay over UDP (`docs/PROTOCOL.md` §2–§3,
//! `docs/OVERLAY-CLIENT.md` §1).
//!
//! Each node owns one UDP socket. Peers are discovered via HELLO probes
//! (multicast group plus unicast bootstrap endpoints), authenticated with
//! Noise IK sessions (initiator = lexicographically smaller node id), and
//! exchange postcard-encoded [`Frame`]s as fragmented, AEAD-sealed DATA
//! records. Wire-level keepalive (PING/PONG) feeds an RTT estimate, and idle
//! peers are dropped after the session timeout.
//!
//! [`Overlay::start`] binds the socket, spawns the reader and core tasks on
//! the caller's current tokio runtime, and returns a cloneable
//! [`OverlayHandle`]. Events flow out through the caller-provided mpsc
//! channel.

pub mod config;
pub mod error;

mod blob;
mod core;
mod discovery;
mod packet;
mod peer;
mod session;

pub use config::OverlayConfig;
pub use error::OverlayError;

use std::net::SocketAddr;
use std::sync::Arc;

use rustcord_crypto::Identity;
use rustcord_proto::{BlobId, Frame, NodeId, VirtualIp};
use tokio::sync::mpsc;

use crate::core::{Command, Shared};

/// Reason a peer left the overlay (`docs/OVERLAY-CLIENT.md` §1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DownReason {
    /// No traffic for longer than the session timeout.
    Timeout,
    /// The local overlay shut down.
    Closed,
    /// Unrecoverable session error.
    Error,
}

/// Events emitted to the caller's channel (`docs/OVERLAY-CLIENT.md` §1.2).
#[derive(Debug, Clone)]
pub enum OverlayEvent {
    /// The overlay socket is bound; carried once at startup.
    Started {
        /// This node's overlay address.
        vip: VirtualIp,
        /// Actual local UDP endpoint (useful when binding port 0).
        local_addr: SocketAddr,
    },
    /// A peer completed its Noise handshake and is routable.
    PeerUp {
        /// Peer node id.
        node: NodeId,
        /// Peer overlay address.
        vip: VirtualIp,
        /// Peer UDP endpoint.
        endpoint: SocketAddr,
        /// Display name from the peer's `HELLO`/`HELLO_ACK`
        /// (kept fresh by `Frame::Presence`).
        display_name: String,
    },
    /// A peer left the overlay.
    PeerDown {
        /// Peer node id.
        node: NodeId,
        /// Why the peer went down.
        reason: DownReason,
    },
    /// Keepalive round-trip estimate updated.
    PeerUpdated {
        /// Peer node id.
        node: NodeId,
        /// Smoothed RTT estimate in milliseconds.
        rtt_ms: u32,
    },
    /// An application frame was received from a peer.
    Frame {
        /// Sender node id.
        from: NodeId,
        /// Decoded frame.
        frame: Frame,
    },
    /// A piece of a blob arrived. The `eof: true` event is only emitted
    /// after the blake3 hash of the reassembled blob matched the advertised
    /// [`BlobId`].
    BlobChunk {
        /// Sender node id.
        from: NodeId,
        /// Content-addressed blob id.
        blob: BlobId,
        /// Byte offset of `data` inside the blob.
        offset: u64,
        /// Chunk payload.
        data: Vec<u8>,
        /// True on the final, hash-verified chunk.
        eof: bool,
    },
    /// The transport path changed (relay MVP: always `via_relay: false`).
    TransportChanged {
        /// True when frames flow through the TCP relay.
        via_relay: bool,
    },
}

/// Immutable snapshot of a peer (`docs/OVERLAY-CLIENT.md` §1.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerSnapshot {
    /// Peer node id.
    pub node: NodeId,
    /// Peer overlay address.
    pub vip: VirtualIp,
    /// Advertised display name.
    pub display_name: String,
    /// Smoothed RTT estimate, once keepalives have run.
    pub rtt_ms: Option<u32>,
    /// Whether frames flow through the relay.
    pub via_relay: bool,
    /// Milliseconds since the last packet from this peer.
    pub last_seen_ms: i64,
}

/// Entry point; see [`Overlay::start`].
pub struct Overlay;

impl Overlay {
    /// Binds the overlay socket and spawns reader/core tasks on the current
    /// tokio runtime.
    ///
    /// # Errors
    /// [`OverlayError::Bind`] when the UDP socket cannot be bound or
    /// configured, [`OverlayError::Io`] when the socket setup otherwise fails.
    pub async fn start(
        cfg: OverlayConfig,
        identity: Arc<Identity>,
        events: mpsc::Sender<OverlayEvent>,
    ) -> Result<OverlayHandle, OverlayError> {
        core::spawn(cfg, identity, events).await
    }
}

/// Cloneable handle to a running overlay (`docs/OVERLAY-CLIENT.md` §1.3).
#[derive(Clone)]
pub struct OverlayHandle {
    cmd: mpsc::Sender<Command>,
    shared: Arc<Shared>,
    local_addr: SocketAddr,
}

impl OverlayHandle {
    /// Sends `frame` to peer `to`. Frames are queued (bounded at 32,
    /// drop-oldest) while the peer's session is still handshaking.
    ///
    /// # Errors
    /// [`OverlayError::UnknownPeer`] when `to` was never seen,
    /// [`OverlayError::Shutdown`] when the overlay tasks are gone, or
    /// encode/send failures.
    pub async fn send(&self, to: NodeId, frame: Frame) -> Result<(), OverlayError> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.cmd
            .send(Command::Send { to, frame, reply })
            .await
            .map_err(|_| OverlayError::Shutdown)?;
        rx.await.map_err(|_| OverlayError::Shutdown)?
    }

    /// Sends `frame` to every session that is currently up. Returns the
    /// number of recipients the frame was sent to.
    pub async fn broadcast(&self, frame: Frame) -> usize {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd
            .send(Command::Broadcast { frame, reply })
            .await
            .is_err()
        {
            return 0;
        }
        rx.await.unwrap_or(0)
    }

    /// Sends a blob to `to` per `docs/OVERLAY-CLIENT.md` §1.5: a `BlobOffer`
    /// goes out first, the peer answers with `BlobRequest`, and 16 KiB
    /// `BlobChunk` frames follow until `eof`.
    ///
    /// # Errors
    /// [`OverlayError::UnknownPeer`], [`OverlayError::BlobTooLarge`],
    /// [`OverlayError::Shutdown`], or send failures.
    pub async fn send_blob(
        &self,
        to: NodeId,
        blob: BlobId,
        bytes: &[u8],
    ) -> Result<(), OverlayError> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.cmd
            .send(Command::SendBlob {
                to,
                blob,
                bytes: bytes.to_vec(),
                reply,
            })
            .await
            .map_err(|_| OverlayError::Shutdown)?;
        rx.await.map_err(|_| OverlayError::Shutdown)?
    }

    /// [`Self::send_blob`] to every up peer; returns the recipient count.
    pub async fn broadcast_blob(&self, blob: BlobId, bytes: &[u8]) -> usize {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd
            .send(Command::BroadcastBlob {
                blob,
                bytes: bytes.to_vec(),
                reply,
            })
            .await
            .is_err()
        {
            return 0;
        }
        rx.await.unwrap_or(0)
    }

    /// Current peer snapshots.
    #[must_use]
    pub fn peers(&self) -> Vec<PeerSnapshot> {
        self.shared.snapshot_peers()
    }

    /// This node's overlay address.
    #[must_use]
    pub fn vip(&self) -> VirtualIp {
        self.shared.vip()
    }

    /// The bound UDP endpoint (the port is resolved even for a `:0` bind).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Sends a HELLO probe to `addr` right away and keeps probing it during
    /// discovery rounds.
    ///
    /// # Errors
    /// [`OverlayError::Shutdown`] or the probe's I/O error.
    pub async fn connect_endpoint(&self, addr: SocketAddr) -> Result<(), OverlayError> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.cmd
            .send(Command::ConnectEndpoint { addr, reply })
            .await
            .map_err(|_| OverlayError::Shutdown)?;
        rx.await.map_err(|_| OverlayError::Shutdown)?
    }

    /// Forces an immediate discovery round (multicast and bootstrap probing).
    pub async fn rediscover(&self) {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if self.cmd.send(Command::Rediscover { reply }).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Sends keepalive pings now so the RTT estimate refreshes immediately.
    pub async fn ping_all(&self) {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if self.cmd.send(Command::PingAll { reply }).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Stops all tasks, emits [`OverlayEvent::PeerDown`] with
    /// [`DownReason::Closed`] for every known peer, and closes the socket.
    pub async fn shutdown(&self) {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if self.cmd.send(Command::Shutdown { reply }).await.is_err() {
            return;
        }
        let _ = rx.await;
    }
}
