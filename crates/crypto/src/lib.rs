#![forbid(unsafe_code)]
// Public fns returning Result document their errors in prose on each item;
// integer casts here are masked or by construction in range.
#![allow(clippy::missing_errors_doc, clippy::cast_possible_truncation)]
#![allow(clippy::cast_possible_wrap, clippy::module_name_repetitions)]

//! Cryptography for Rustcord: node identities, Noise sessions, transport
//! records, safety numbers, and TOFU trust (see `docs/PROTOCOL.md` §3).
//!
//! Pure Rust only — no C build dependencies. The Noise stack is
//! `Noise_IK_25519_ChaChaPoly_BLAKE2s` via `snow`'s default (pure-Rust)
//! resolver; transport records are self-describing ChaCha20-Poly1305 with AAD
//! and a 64-entry sliding replay window.

pub mod error;
pub mod identity;
pub mod noise;
pub mod safety;
pub mod transport;
pub mod trust;

pub use error::CryptoError;
pub use identity::{Identity, Signature};
pub use noise::{MAX_HANDSHAKE_LEN, NOISE_PATTERN, NoiseSession, PROLOGUE_PREFIX, prologue};
pub use safety::{network_id, random_network_secret, safety_number};
pub use transport::{COUNTER_LEN, MIN_RECORD_LEN, REPLAY_WINDOW, TAG_LEN, Transport};
pub use trust::{TrustRecord, TrustStatus, TrustStore, fingerprint};

use curve25519_dalek::edwards::CompressedEdwardsY;
use rustcord_proto::NodeId;

/// Converts an Ed25519 public key to the X25519 public key of the same
/// keypair, the libsodium `crypto_sign_ed25519_pk_to_curve25519` way:
/// decompress the Edwards point, reject non-canonical or invalid encodings,
/// map to the Montgomery u-coordinate.
pub fn ed25519_pub_to_x25519(pubkey: &NodeId) -> Result<x25519_dalek::PublicKey, CryptoError> {
    let compressed =
        CompressedEdwardsY::from_slice(pubkey.as_bytes()).map_err(|_| CryptoError::InvalidPoint)?;
    let point = compressed.decompress().ok_or(CryptoError::InvalidPoint)?;
    // Round-trip check: canonical inputs recompress to themselves; encodings
    // with a non-canonical y (or a sign bit inconsistent with x) do not.
    if point.compress().to_bytes() != *pubkey.as_bytes() {
        return Err(CryptoError::InvalidPoint);
    }
    let u = point.to_montgomery();
    Ok(x25519_dalek::PublicKey::from(u.to_bytes()))
}
