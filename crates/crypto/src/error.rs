//! Error type for the crypto crate.

use thiserror::Error;

/// Cryptographic and key-management errors.
#[derive(Debug, Error)]
pub enum CryptoError {
    /// Noise handshake / state machine failure (includes prologue mismatch,
    /// buffer-too-small, and state misuse reported by `snow`).
    #[error("noise protocol error: {0}")]
    Noise(#[from] snow::Error),
    /// AEAD failure from the transport cipher.
    #[error("record failed authentication (tampered, wrong key, or AAD mismatch)")]
    Decrypt(#[from] chacha20poly1305::aead::Error),
    /// Transport key derivation failed.
    #[error("transport key derivation failed")]
    KeyDerivation,
    /// The identity file did not contain exactly 32 seed bytes.
    #[error("identity file must contain exactly 32 bytes")]
    BadIdentityFile,
    /// The presented Ed25519 public key does not decompress to a valid,
    /// canonically encoded curve point.
    #[error("invalid ed25519 public key")]
    InvalidPoint,
    /// A handshake message exceeded `MAX_HANDSHAKE_LEN` bytes.
    #[error("handshake message exceeds 1024 bytes")]
    HandshakeTooLarge,
    /// A handshake method was called after the handshake already finished.
    #[error("handshake already finished")]
    HandshakeAlreadyFinished,
    /// Transport keys were not established before `into_transport`.
    #[error("transport keys missing (handshake incomplete)")]
    KeysMissing,
    /// The sending nonce counter reached `u64::MAX`; a new session is required
    /// (Noise cipher rules).
    #[error("nonce counter exhausted, session must be rekeyed or restarted")]
    NonceExhausted,
    /// A transport record is shorter than the 8-byte counter plus the 16-byte
    /// Poly1305 tag.
    #[error("transport record truncated")]
    Truncated,
    /// The record's counter was replayed or fell outside the 64-entry
    /// sliding window.
    #[error("replayed or too-old transport record")]
    Replay,
    /// Filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization failure (trust store persistence).
    #[error("serialization error: {0}")]
    SerdeJson(#[from] serde_json::Error),
}
