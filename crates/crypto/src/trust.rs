//! TOFU (trust-on-first-use) key store with JSON persistence.

use std::{collections::HashMap, path::Path};

use rustcord_proto::{NodeId, now_unix_ms};
use serde::{Deserialize, Serialize};

use crate::error::CryptoError;

/// Fingerprint of a node's public key: `blake3(pubkey)`.
#[must_use]
pub fn fingerprint(key: &[u8; 32]) -> [u8; 32] {
    *blake3::hash(key).as_bytes()
}

/// Outcome of checking a node against the trust store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    /// Never seen before.
    New,
    /// Seen before with the same key material.
    Known,
    /// Seen before with different key material: possible impersonation.
    Changed,
}

/// Bookkeeping for one trusted node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustRecord {
    /// Unix milliseconds of first contact.
    pub first_seen_ms: i64,
    /// Set once the user or an out-of-band check confirmed the key.
    pub verified: bool,
    /// blake3 fingerprint of the key material first seen.
    pub fingerprint: [u8; 32],
}

/// A node id paired with its record, the on-disk shape of [`TrustStore`].
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrustEntry {
    node: NodeId,
    record: TrustRecord,
}

/// The persisted JSON document: an array keeps `NodeId` keys out of JSON
/// object keys, which must be strings.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrustFile {
    entries: Vec<TrustEntry>,
}

/// Trust-on-first-use store mapping `NodeId` to the key material first seen.
///
/// A node's identity *is* its public key, so `pin` fingerprints the node id at
/// first contact and `check` compares the fingerprint of whatever key material
/// was presented. Presenting different material under a known node id yields
/// [`TrustStatus::Changed`].
#[derive(Debug, Clone, Default)]
pub struct TrustStore {
    known: HashMap<NodeId, TrustRecord>,
}

impl TrustStore {
    /// Empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// TOFU: record the node's key fingerprint at first contact. Returns
    /// [`TrustStatus::New`] when inserted, [`TrustStatus::Known`] or
    /// [`TrustStatus::Changed`] if the node was already pinned.
    pub fn pin(&mut self, node: &NodeId) -> TrustStatus {
        let fingerprint = fingerprint(node.as_bytes());
        if let Some(record) = self.known.get(node) {
            return if record.fingerprint == fingerprint {
                TrustStatus::Known
            } else {
                TrustStatus::Changed
            };
        }
        self.known.insert(
            *node,
            TrustRecord {
                first_seen_ms: now_unix_ms(),
                verified: false,
                fingerprint,
            },
        );
        TrustStatus::New
    }

    /// Checks presented key material against what was pinned. Does not
    /// mutate the store.
    #[must_use]
    pub fn check(&self, node: &NodeId, presented_key: &[u8; 32]) -> TrustStatus {
        let Some(record) = self.known.get(node) else {
            return TrustStatus::New;
        };
        if record.fingerprint == fingerprint(presented_key) {
            TrustStatus::Known
        } else {
            TrustStatus::Changed
        }
    }

    /// Marks a node as verified. Returns false when the node is unknown.
    pub fn mark_verified(&mut self, node: &NodeId) -> bool {
        if let Some(record) = self.known.get_mut(node) {
            record.verified = true;
            return true;
        }
        false
    }

    /// Borrows the stored record for a node.
    #[must_use]
    pub fn record(&self, node: &NodeId) -> Option<&TrustRecord> {
        self.known.get(node)
    }

    /// Number of pinned nodes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.known.len()
    }

    /// True when nothing is pinned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    /// Writes the store as pretty JSON to `path`.
    pub fn save(&self, path: &Path) -> Result<(), CryptoError> {
        let file = TrustFile {
            entries: self
                .known
                .iter()
                .map(|(node, record)| TrustEntry {
                    node: *node,
                    record: record.clone(),
                })
                .collect(),
        };
        std::fs::write(path, serde_json::to_vec_pretty(&file)?)?;
        Ok(())
    }

    /// Reads a store written by [`TrustStore::save`].
    pub fn load(path: &Path) -> Result<Self, CryptoError> {
        let data = std::fs::read(path)?;
        let file: TrustFile = serde_json::from_slice(&data)?;
        Ok(Self {
            known: file
                .entries
                .into_iter()
                .map(|entry| (entry.node, entry.record))
                .collect(),
        })
    }
}
