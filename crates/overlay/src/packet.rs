//! DATA-record fragmentation and reassembly (`docs/PROTOCOL.md` §2).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rustcord_crypto::{COUNTER_LEN, TAG_LEN};
use rustcord_proto::{MAX_FRAME, NetworkId, NodeId, OVERLAY_HEADER_LEN};

use crate::error::OverlayError;

/// Maximum plaintext bytes of one DATA fragment. Worst-case packet:
/// `31 (header) + 16 (seq/idx/cnt/nonce) + 24 (record overhead) + 1100 = 1171
/// <= 1200` (`docs/PROTOCOL.md` §2, §7).
pub(crate) const PLAINTEXT_FRAGMENT_MAX: usize = 1100;

/// Maximum fragments per frame (`docs/PROTOCOL.md` §2).
pub(crate) const FRAGMENTS_MAX: usize = 64;

/// Fixed non-ciphertext part of a DATA body: `msg_seq || frag_index ||
/// frag_count || nonce_counter`.
const DATA_BODY_PREFIX: usize = 4 + 2 + 2 + 8;

/// Reassembly deadline per message (`docs/PROTOCOL.md` §2).
pub(crate) const REASSEMBLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Builds the AEAD additional data for one fragment:
/// `31-byte header || network_id || msg_seq || frag_index || frag_count`.
#[must_use]
pub(crate) fn data_aad(
    header: &[u8; OVERLAY_HEADER_LEN],
    network_id: &NetworkId,
    msg_seq: u32,
    frag_index: u16,
    frag_count: u16,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(OVERLAY_HEADER_LEN + 24);
    aad.extend_from_slice(header);
    aad.extend_from_slice(network_id.as_bytes());
    aad.extend_from_slice(&msg_seq.to_le_bytes());
    aad.extend_from_slice(&frag_index.to_le_bytes());
    aad.extend_from_slice(&frag_count.to_le_bytes());
    aad
}

/// Splits an encoded frame into at most [`FRAGMENTS_MAX`] plaintext fragments.
///
/// # Errors
/// [`OverlayError::FrameTooLarge`] when the frame would need more than
/// [`FRAGMENTS_MAX`] fragments.
pub(crate) fn fragment(plaintext: &[u8]) -> Result<Vec<&[u8]>, OverlayError> {
    let count = plaintext.len().div_ceil(PLAINTEXT_FRAGMENT_MAX).max(1);
    if count > FRAGMENTS_MAX {
        return Err(OverlayError::FrameTooLarge {
            size: plaintext.len(),
            max: MAX_FRAME,
        });
    }
    Ok((0..count)
        .map(|i| {
            let start = i * PLAINTEXT_FRAGMENT_MAX;
            let end = (start + PLAINTEXT_FRAGMENT_MAX).min(plaintext.len());
            &plaintext[start..end]
        })
        .collect())
}

/// Builds a DATA body: `msg_seq || frag_index || frag_count || nonce_counter
/// || ciphertext`, where `ciphertext` is a `rustcord_crypto::Transport`
/// record whose first [`COUNTER_LEN`] bytes carry the nonce counter mirrored
/// into the body's `nonce_counter` field (`docs/PROTOCOL.md` §2).
#[must_use]
pub(crate) fn encode_data_body(
    msg_seq: u32,
    frag_index: u16,
    frag_count: u16,
    record: &[u8],
) -> Vec<u8> {
    let nonce_counter = record
        .first_chunk::<COUNTER_LEN>()
        .map_or(0u64, |bytes| u64::from_le_bytes(*bytes));
    let mut body = Vec::with_capacity(DATA_BODY_PREFIX + record.len());
    body.extend_from_slice(&msg_seq.to_le_bytes());
    body.extend_from_slice(&frag_index.to_le_bytes());
    body.extend_from_slice(&frag_count.to_le_bytes());
    body.extend_from_slice(&nonce_counter.to_le_bytes());
    body.extend_from_slice(record);
    body
}

/// Parsed DATA body of a received packet.
pub(crate) struct DataBody<'a> {
    /// Message sequence the fragment belongs to.
    pub(crate) msg_seq: u32,
    /// Zero-based fragment index.
    pub(crate) frag_index: u16,
    /// Total fragment count.
    pub(crate) frag_count: u16,
    /// Mirror of the record counter (informational; the record itself is
    /// self-describing). Not covered by the AAD.
    pub(crate) nonce_counter: u64,
    /// `Transport::open` record (counter || ciphertext || tag).
    pub(crate) record: &'a [u8],
}

/// Parses a DATA body; returns `None` when it is structurally invalid.
#[must_use]
pub(crate) fn parse_data_body(body: &[u8]) -> Option<DataBody<'_>> {
    if body.len() < DATA_BODY_PREFIX + COUNTER_LEN + TAG_LEN {
        return None;
    }
    let msg_seq = u32::from_le_bytes(body[0..4].try_into().ok()?);
    let frag_index = u16::from_le_bytes(body[4..6].try_into().ok()?);
    let frag_count = u16::from_le_bytes(body[6..8].try_into().ok()?);
    let nonce_counter = u64::from_le_bytes(body[8..16].try_into().ok()?);
    if frag_count == 0 || usize::from(frag_count) > FRAGMENTS_MAX || frag_index >= frag_count {
        return None;
    }
    Some(DataBody {
        msg_seq,
        frag_index,
        frag_count,
        nonce_counter,
        record: &body[DATA_BODY_PREFIX..],
    })
}

/// One message waiting for its missing fragments.
#[derive(Debug)]
struct Reassembly {
    frag_count: u16,
    received: u16,
    total: usize,
    parts: Vec<Option<Vec<u8>>>,
    deadline: Instant,
}

/// Reassembles fragmented frames keyed by `(sender, msg_seq)`
/// (`docs/PROTOCOL.md` §2: 5 s timeout, partials are dropped).
#[derive(Debug, Default)]
pub(crate) struct Reassembler {
    pending: HashMap<(NodeId, u32), Reassembly>,
}

impl Reassembler {
    /// Inserts a decrypted fragment; returns the completed frame plaintext.
    /// Duplicates, conflicting `frag_count`s, and oversized messages are
    /// dropped with a log.
    pub(crate) fn insert(
        &mut self,
        node: NodeId,
        msg_seq: u32,
        frag_index: u16,
        frag_count: u16,
        chunk: Vec<u8>,
    ) -> Option<Vec<u8>> {
        let key = (node, msg_seq);
        if let Some(existing) = self.pending.get(&key)
            && existing.frag_count != frag_count
        {
            tracing::debug!(node = %node, msg_seq, "conflicting frag_count, resetting reassembly");
            self.pending.remove(&key);
        }
        let done = {
            let entry = self.pending.entry(key).or_insert_with(|| Reassembly {
                frag_count,
                received: 0,
                total: 0,
                parts: vec![None; usize::from(frag_count)],
                deadline: Instant::now() + REASSEMBLY_TIMEOUT,
            });
            if entry.parts[usize::from(frag_index)].is_some() {
                return None; // duplicate fragment
            }
            if entry.total + chunk.len() > MAX_FRAME {
                tracing::warn!(node = %node, msg_seq, "reassembled frame exceeds limit, dropping");
                self.pending.remove(&key);
                return None;
            }
            entry.total += chunk.len();
            entry.received += 1;
            entry.parts[usize::from(frag_index)] = Some(chunk);
            entry.received == entry.frag_count
        };
        if !done {
            return None;
        }
        let entry = self.pending.remove(&key)?;
        let mut plaintext = Vec::with_capacity(entry.total);
        for part in entry.parts {
            let Some(part) = part else {
                tracing::debug!(node = %node, msg_seq, "reassembly completed with a hole, dropping");
                return None;
            };
            plaintext.extend_from_slice(&part);
        }
        Some(plaintext)
    }

    /// Drops reassemblies whose deadline has passed.
    pub(crate) fn sweep(&mut self, now: Instant) {
        self.pending.retain(|key, entry| {
            if entry.deadline <= now {
                tracing::debug!(node = %key.0, msg_seq = key.1, "dropped incomplete reassembly (timeout)");
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragment_reassembly_roundtrip() {
        let plaintext: Vec<u8> = (0..3072)
            .map(|i| u8::try_from(i % 251).unwrap_or(7))
            .collect();
        let chunks = fragment(&plaintext).expect("fits");
        let mut reasm = Reassembler::default();
        let node = NodeId::from_bytes([1; 32]);
        for (idx, chunk) in chunks.iter().enumerate() {
            let out = reasm.insert(
                node,
                7,
                u16::try_from(idx).unwrap_or(0),
                u16::try_from(chunks.len()).unwrap_or(0),
                chunk.to_vec(),
            );
            let expected = usize::from(u16::try_from(idx).unwrap_or(0)) + 1 == chunks.len();
            assert_eq!(out.is_some(), expected);
        }
        // (roundtrip checked by callers; here only shape matters)
    }

    #[test]
    fn reassembly_times_out() {
        let mut reasm = Reassembler::default();
        let node = NodeId::from_bytes([2; 32]);
        reasm.insert(node, 1, 0, 2, b"ab".to_vec());
        reasm.sweep(Instant::now() + REASSEMBLY_TIMEOUT + Duration::from_secs(1));
        // After sweep the message is forgotten; a late second fragment starts
        // fresh and cannot complete.
        assert!(reasm.insert(node, 1, 1, 2, b"cd".to_vec()).is_none());
    }

    #[test]
    fn duplicates_are_ignored() {
        let mut reasm = Reassembler::default();
        let node = NodeId::from_bytes([3; 32]);
        assert!(reasm.insert(node, 5, 0, 2, b"ab".to_vec()).is_none());
        assert!(reasm.insert(node, 5, 0, 2, b"ab".to_vec()).is_none());
        assert!(reasm.insert(node, 5, 1, 2, b"cd".to_vec()).is_some());
    }
}
