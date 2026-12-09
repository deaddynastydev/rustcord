//! Error type shared by the relay server, the relay client, and the binary.

use thiserror::Error;

/// Everything that can go wrong while running or talking to a relay.
#[derive(Debug, Error)]
pub enum RelayError {
    /// Socket or stream failures.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Noise handshake or transport record failures.
    #[error("crypto error: {0}")]
    Crypto(#[from] rustcord_crypto::CryptoError),
    /// Invalid or malformed configuration.
    #[error("config error: {0}")]
    Config(String),
    /// The Noise handshake did not complete (wrong network, closed peer, ...).
    #[error("handshake failed: {0}")]
    Handshake(String),
    /// Persistent mailbox storage failures.
    #[error("storage error: {0}")]
    Store(String),
    /// `postcard` frame encoding/decoding failures.
    #[error("encoding error: {0}")]
    Encoding(String),
    /// A frame exceeded the configured size limit.
    #[error("frame too large: {len} bytes exceeds limit of {max}")]
    FrameTooLarge { len: u32, max: u32 },
    /// A payload exceeded the size limit for its message type.
    #[error("payload too large: {len} bytes exceeds limit of {max}")]
    PayloadTooLarge { len: usize, max: usize },
    /// The global mailbox capacity is exhausted.
    #[error("mailbox is full")]
    MailboxFull,
    /// The relay sent an `Error` message.
    #[error("relay error {code}: {message}")]
    Server { code: u16, message: String },
    /// The connection was closed by either side.
    #[error("connection closed")]
    Disconnected,
    /// A request did not get a reply in time.
    #[error("timed out waiting for a response")]
    Timeout,
    /// A spawned task failed to join.
    #[error("task join error: {0}")]
    Join(String),
}
