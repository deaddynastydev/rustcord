//! Error type shared by the whole media crate.

use thiserror::Error;

/// Result alias used across `rustcord-media`.
pub type Result<T> = std::result::Result<T, MediaError>;

/// Everything that can go wrong in the media pipeline.
#[derive(Debug, Error)]
pub enum MediaError {
    /// The bytes looked like a known format but decoding failed.
    #[error("image decode failed: {0}")]
    Decode(#[from] image::ImageError),
    /// The bytes matched no known magic signature.
    #[error("unrecognized media format")]
    UnknownFormat,
    /// Image (or GIF) is larger than the requested maximum dimension.
    #[error("image is too large: {width}x{height} exceeds max dimension {max}")]
    DimensionsTooLarge {
        /// Offending width in pixels.
        width: u32,
        /// Offending height in pixels.
        height: u32,
        /// Maximum allowed dimension.
        max: u32,
    },
    /// Payload exceeds the byte budget.
    #[error("image is too large: {size} bytes exceeds limit {max}")]
    TooLarge {
        /// Offending size in bytes.
        size: usize,
        /// Maximum allowed size in bytes.
        max: usize,
    },
    /// Socket / I/O failure.
    #[error("network I/O error: {0}")]
    Network(#[from] std::io::Error),
    /// TLS handshake or protocol failure.
    #[error("TLS error: {0}")]
    Tls(#[from] rustls::Error),
    /// Hostname could not be resolved or parsed as a TLS server name.
    #[error("invalid host or URL: {0}")]
    InvalidHost(String),
    /// Server answered with a non-200 status.
    #[error("HTTP status {status}: {body}")]
    Http {
        /// Response status code.
        status: u16,
        /// First bytes of the error body, for diagnostics.
        body: String,
    },
    /// JSON deserialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Bad caller-supplied configuration.
    #[error("invalid configuration: {0}")]
    Config(String),
    /// Clipboard error (desktop only).
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[error("clipboard error: {0}")]
    Clipboard(#[from] arboard::Error),
    /// Screen capture error (desktop only).
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[error("screen capture error: {0}")]
    Capture(#[from] xcap::XCapError),
    /// Feature is not available on this platform (android/ios).
    #[error("unsupported on this platform")]
    Unsupported,
    /// Anything else.
    #[error("{0}")]
    Other(String),
}
