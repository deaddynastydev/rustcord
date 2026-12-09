//! Error type for the overlay crate.

use std::net::SocketAddr;

use thiserror::Error;

/// Everything that can go wrong in the overlay (`docs/OVERLAY-CLIENT.md` §1).
#[derive(Debug, Error)]
pub enum OverlayError {
    /// The UDP socket could not be bound or configured.
    #[error("failed to bind UDP socket on {addr}: {source}")]
    Bind {
        /// Address passed to [`OverlayConfig::bind`](crate::OverlayConfig::bind).
        addr: SocketAddr,
        /// Underlying OS error.
        source: std::io::Error,
    },
    /// Socket send/recv failure.
    #[error("socket i/o: {0}")]
    Io(#[from] std::io::Error),
    /// Noise handshake or transport-crypto failure.
    #[error("crypto: {0}")]
    Crypto(#[from] rustcord_crypto::CryptoError),
    /// postcard codec failure (handshake bodies).
    #[error("protocol codec: {0}")]
    Codec(#[from] postcard::Error),
    /// Frame encode/decode failure from `rustcord-proto`.
    #[error("protocol: {0}")]
    Proto(#[from] rustcord_proto::ProtoError),
    /// The overlay tasks are gone (shutdown or handle dropped).
    #[error("overlay is shutting down")]
    Shutdown,
    /// The addressed peer was never seen on this overlay.
    #[error("unknown peer {0}")]
    UnknownPeer(rustcord_proto::NodeId),
    /// The encoded frame exceeded the 64 KiB frame limit.
    #[error("frame of {size} bytes exceeds the {max}-byte frame limit")]
    FrameTooLarge {
        /// Encoded frame size.
        size: usize,
        /// `rustcord_proto::MAX_FRAME`.
        max: usize,
    },
    /// The blob exceeds the transfer cap.
    #[error("blob of {size} bytes exceeds the {max}-byte blob limit")]
    BlobTooLarge {
        /// Blob size.
        size: u64,
        /// Transfer cap.
        max: u64,
    },
}
