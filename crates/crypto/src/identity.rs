//! Long-term node identity: Ed25519 signing key plus the X25519 keys derived
//! from it (PROTOCOL.md §3).

use std::path::Path;

use ed25519_dalek::Signer;
use sha2::Digest;
use zeroize::Zeroize;

use crate::error::CryptoError;
use rustcord_proto::NodeId;

/// An Ed25519 signature produced by [`Identity::sign`]: exactly 64 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Signature([u8; 64]);

impl Signature {
    /// Wraps the 64 raw signature bytes (`R || s`).
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }

    /// Borrows the 64 raw signature bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }
}

impl From<[u8; 64]> for Signature {
    fn from(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }
}

/// A node's long-term identity.
///
/// The Ed25519 seed is the root of everything: the node id (the Ed25519
/// public key), signatures, and — via the libsodium-compatible SHA-512 clamp —
/// the X25519 static secret used by Noise.
pub struct Identity {
    signing: ed25519_dalek::SigningKey,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("node_id", &self.node_id())
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// Generates a fresh random identity.
    #[must_use]
    pub fn generate() -> Self {
        let signing = ed25519_dalek::SigningKey::generate(&mut rand::rng());
        Self { signing }
    }

    /// Restores an identity from a 32-byte Ed25519 seed (RFC 8032 secret key).
    #[must_use]
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self {
            signing: ed25519_dalek::SigningKey::from_bytes(seed),
        }
    }

    /// Returns the 32-byte seed this identity was created from.
    #[must_use]
    pub fn seed(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    /// Loads an identity saved by [`Identity::save`]: the file must contain
    /// exactly 32 seed bytes.
    pub fn from_file(path: &Path) -> Result<Self, CryptoError> {
        let bytes = std::fs::read(path)?;
        let seed: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| CryptoError::BadIdentityFile)?;
        Ok(Self::from_seed(&seed))
    }

    /// Writes the 32-byte seed to `path`. On unix the file is created with
    /// `0600` permissions; other platforms get the filesystem default
    /// (best-effort restriction).
    pub fn save(&self, path: &Path) -> Result<(), CryptoError> {
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(&self.seed())?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(path, self.seed())?;
        }
        Ok(())
    }

    /// The node id: the Ed25519 public key.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        NodeId::from_bytes(*self.signing.verifying_key().as_bytes())
    }

    /// Signs `message`; returns the detached 64-byte signature.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Signature {
        Signature(self.signing.sign(message).to_bytes())
    }

    /// Verifies `signature` over `message` against the peer's node id.
    /// Rejects non-canonical / malleable signatures.
    #[must_use]
    pub fn verify(&self, peer: &NodeId, message: &[u8], signature: &Signature) -> bool {
        let Ok(verifying) = ed25519_dalek::VerifyingKey::from_bytes(peer.as_bytes()) else {
            return false;
        };
        let Ok(sig) = ed25519_dalek::Signature::from_slice(signature.as_bytes()) else {
            return false;
        };
        verifying.verify_strict(message, &sig).is_ok()
    }

    /// Derives the X25519 static secret from the Ed25519 seed the libsodium
    /// way: `SHA-512(seed)[0..32]`, clamped.
    #[must_use]
    pub fn x25519_secret(&self) -> x25519_dalek::StaticSecret {
        let mut hash = [0u8; 64];
        hash.copy_from_slice(&sha2::Sha512::digest(self.signing.to_bytes()));
        hash[0] &= 0b1111_1000;
        hash[31] &= 0b0111_1111;
        hash[31] |= 0b0100_0000;
        let mut scalar = [0u8; 32];
        scalar.copy_from_slice(&hash[..32]);
        hash.zeroize();
        x25519_dalek::StaticSecret::from(scalar)
    }

    /// The public half of [`Identity::x25519_secret`].
    #[must_use]
    pub fn x25519_public(&self) -> x25519_dalek::PublicKey {
        x25519_dalek::PublicKey::from(&self.x25519_secret())
    }
}
