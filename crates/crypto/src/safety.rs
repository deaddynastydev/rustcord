//! Safety numbers and network secrets.

use blake3::Hasher;
use rustcord_proto::{NetworkId, NodeId};

/// Computes the human-verifiable safety number for a pair of peers.
///
/// The two public keys are sorted so the result is independent of argument
/// order, concatenated, hashed with blake3, and rendered as 12 groups of 5
/// decimal digits (60 digits total) separated by single spaces, e.g.
/// `04231 87109 00007 ...`.
#[must_use]
pub fn safety_number(a: &NodeId, b: &NodeId) -> String {
    let mut concatenated = [0u8; 64];
    let (first, second) = if a.as_bytes() <= b.as_bytes() {
        (a.as_bytes(), b.as_bytes())
    } else {
        (b.as_bytes(), a.as_bytes())
    };
    concatenated[..32].copy_from_slice(first);
    concatenated[32..].copy_from_slice(second);

    let mut hasher = Hasher::new();
    hasher.update(&concatenated);
    let digest = *hasher.finalize().as_bytes();

    let mut groups = Vec::with_capacity(12);
    for group in 0..12 {
        let value = u16::from_be_bytes([digest[group * 2], digest[group * 2 + 1]]);
        groups.push(format!("{value:05}"));
    }
    groups.join(" ")
}

/// Derives the network id from a network secret: `blake3(secret)[0..16]`
/// (PROTOCOL.md §1). Delegates to the protocol crate so both definitions
/// cannot drift.
#[must_use]
pub fn network_id(secret: &[u8; 32]) -> NetworkId {
    rustcord_proto::derive_network_id(secret)
}

/// Generates a fresh random 32-byte network secret.
#[must_use]
pub fn random_network_secret() -> [u8; 32] {
    rand::random()
}
