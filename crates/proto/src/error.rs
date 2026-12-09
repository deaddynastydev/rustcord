//! Error type for the wire protocol crate.

use thiserror::Error;

/// Everything that can go wrong while encoding, decoding, or parsing protocol
/// data.
#[derive(Debug, Error)]
pub enum ProtoError {
    /// A postcard (de)serialization failure.
    #[error("postcard codec: {0}")]
    Postcard(#[from] postcard::Error),
    /// The overlay magic bytes were not [`crate::MAGIC`].
    #[error("bad overlay packet magic")]
    BadMagic,
    /// Packet kind byte outside `1..=6`.
    #[error("unknown packet kind {0}")]
    BadPacketKind(u8),
    /// Structural problem with an invite URI; the message explains what.
    #[error("invalid invite: {0}")]
    Invite(&'static str),
    /// Base32 decoding failed.
    #[error("invalid base32: {0}")]
    Base32(String),
    /// The invite's network id did not match blake3(secret)[0..16].
    #[error("invite network id does not match its secret")]
    NetworkIdMismatch,
}
