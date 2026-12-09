//! Client error type: every failure surfaces as [`ClientError`] or, from the
//! background event pump, as a [`crate::ClientEvent::Error`].

use std::path::PathBuf;

use rustcord_crypto::CryptoError;
use rustcord_overlay::OverlayError;
use rustcord_store::StoreError;
use thiserror::Error;

/// Errors returned by the client API.
#[derive(Debug, Error)]
pub enum ClientError {
    /// Filesystem failure (data dir, identity file, blob files).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Embedded store failure.
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    /// Overlay network failure.
    #[error("overlay error: {0}")]
    Overlay(#[from] OverlayError),
    /// Identity handling failure.
    #[error("crypto error: {0}")]
    Crypto(#[from] CryptoError),
    /// Settings codec failure (channels/guild JSON in the store).
    #[error("settings codec error: {0}")]
    Json(#[from] serde_json::Error),
    /// An image attachment failed to decode.
    #[error("image decode failed: {0}")]
    Image(String),
    /// Attachment exceeds the 25 MiB limit.
    #[error("attachment exceeds the 25 MiB limit")]
    TooLarge,
    /// The referenced message does not exist.
    #[error("message not found")]
    NotFound,
    /// A background failure that could not be returned to a caller.
    #[error("protocol violation: {0}")]
    Protocol(String),
    /// Invalid configuration or argument.
    #[error("invalid argument: {0}")]
    Config(String),
    /// TUN/VPN backend failure.
    #[error("vpn error: {0}")]
    Vpn(String),
    /// Audio device failure during a call.
    #[error("audio error: {0}")]
    Audio(String),
    /// A path was expected relative to a directory that could not be
    /// represented (non-UTF-8 data dir).
    #[error("invalid path: {}", .0.display())]
    Path(PathBuf),
}
