//! Blob transfer state: `BlobOffer` / `BlobRequest` / `BlobChunk` mechanics
//! (`docs/OVERLAY-CLIENT.md` §1.5).

use std::collections::{BTreeMap, HashMap, VecDeque};

use rustcord_proto::{BlobId, BlobKind, BlobMeta, Frame, NodeId};

/// `BlobChunk` payload size. Doc §1.5 says 64 KiB, but a 64 KiB chunk would
/// need 60 fragments per chunk; 16 KiB (15 fragments) keeps `frag_count`
/// comfortable while the fragmentation layer carries the bytes.
pub(crate) const BLOB_CHUNK_SIZE: usize = 16 * 1024;

/// Sanity cap for one blob transfer (64 MiB).
pub(crate) const BLOB_MAX_SIZE: u64 = 64 * 1024 * 1024;

/// Maximum concurrently offered blobs per peer; further offers queue
/// (`docs/OVERLAY-CLIENT.md` §1.5).
pub(crate) const OUTGOING_BLOBS_MAX_PER_PEER: usize = 4;

/// Re-offer interval when the peer never requests the blob; 3 attempts.
pub(crate) const OFFER_RETRY_INTERVAL_MS: i64 = 10_000;
pub(crate) const OFFER_MAX_ATTEMPTS: u32 = 3;

/// An outgoing blob waiting for (or serving) the peer's request.
#[derive(Debug)]
struct OutgoingBlob {
    data: Vec<u8>,
    /// Offer attempts sent without a request.
    attempts: u32,
    /// Unix milliseconds of the last offer.
    last_offer_unix_ms: i64,
}

/// An incoming blob accumulating chunks.
#[derive(Debug)]
struct IncomingBlob {
    size: u64,
    parts: BTreeMap<u64, Vec<u8>>,
}

/// Outcome of ingesting a `BlobChunk` frame.
#[derive(Debug)]
pub(crate) struct ChunkOutcome {
    /// True when this was the final chunk and the blake3 hash of the
    /// reassembled blob matched the advertised id.
    pub(crate) verified: bool,
}

/// All blob-transfer bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct BlobState {
    outgoing: HashMap<(NodeId, BlobId), OutgoingBlob>,
    queued: HashMap<NodeId, VecDeque<(BlobId, Vec<u8>)>>,
    incoming: HashMap<(NodeId, BlobId), IncomingBlob>,
}

/// What to do after a caller initiates an offer.
#[derive(Debug)]
pub(crate) enum OfferStart {
    /// Send this `Frame::BlobOffer` now.
    OfferNow(Frame),
    /// Queued behind the per-peer concurrency cap; nothing to send yet.
    Queued,
}

impl BlobState {
    /// Registers an outgoing blob. Returns [`OfferStart::OfferNow`] with the
    /// `BlobOffer` frame when under the concurrency cap.
    ///
    /// # Errors
    /// [`crate::OverlayError::BlobTooLarge`] when `bytes` exceeds
    /// [`BLOB_MAX_SIZE`].
    pub(crate) fn start_outgoing(
        &mut self,
        to: NodeId,
        blob: BlobId,
        bytes: Vec<u8>,
    ) -> Result<OfferStart, crate::error::OverlayError> {
        let size = bytes.len() as u64; // bounded by allocation, fits u64
        if size > BLOB_MAX_SIZE {
            return Err(crate::error::OverlayError::BlobTooLarge {
                size,
                max: BLOB_MAX_SIZE,
            });
        }
        let active = self
            .outgoing
            .iter()
            .filter(|((peer, _), _)| *peer == to)
            .count();
        let frame = Self::offer_frame(blob, size);
        if active >= OUTGOING_BLOBS_MAX_PER_PEER {
            let queue = self.queued.entry(to).or_default();
            queue.push_back((blob, bytes));
            tracing::debug!(node = %to, blob = %blob, "outgoing blob queued (cap reached)");
            return Ok(OfferStart::Queued);
        }
        let now = rustcord_proto::now_unix_ms();
        self.outgoing.insert(
            (to, blob),
            OutgoingBlob {
                data: bytes,
                attempts: 1,
                last_offer_unix_ms: now,
            },
        );
        Ok(OfferStart::OfferNow(frame))
    }

    /// `Frame::BlobOffer` with MVP metadata.
    #[must_use]
    fn offer_frame(blob: BlobId, size: u64) -> Frame {
        Frame::BlobOffer {
            blob,
            meta: BlobMeta {
                id: blob,
                name: "blob".to_string(),
                mime: "application/octet-stream".to_string(),
                size,
                width: 0,
                height: 0,
                kind: BlobKind::File,
                duration_ms: None,
            },
        }
    }

    /// Starts a queued offer once a slot frees up; returns the frame to send.
    pub(crate) fn pop_queued(&mut self, to: NodeId) -> Option<Frame> {
        let (blob, bytes) = self.queued.get_mut(&to)?.pop_front()?;
        let size = bytes.len() as u64;
        let now = rustcord_proto::now_unix_ms();
        self.outgoing.insert(
            (to, blob),
            OutgoingBlob {
                data: bytes,
                attempts: 1,
                last_offer_unix_ms: now,
            },
        );
        Some(Self::offer_frame(blob, size))
    }

    /// Peer requested a slice: produces the `BlobChunk` frames covering
    /// `[offset, offset + len)` in [`BLOB_CHUNK_SIZE`] steps, `eof` on the
    /// last one. Returns an empty vector when the blob is unknown.
    pub(crate) fn on_request(
        &mut self,
        from: NodeId,
        blob: BlobId,
        offset: u64,
        len: u32,
    ) -> Vec<Frame> {
        let Some(entry) = self.outgoing.get(&(from, blob)) else {
            return Vec::new();
        };
        let size = entry.data.len() as u64;
        if offset >= size {
            return Vec::new();
        }
        let end = size.min(offset + u64::from(len)).max(offset);
        let mut frames = Vec::new();
        let mut cursor = offset;
        while cursor < end {
            let stop = end.min(cursor + BLOB_CHUNK_SIZE as u64);
            let start = usize::try_from(cursor).unwrap_or(0);
            let stop_idx = usize::try_from(stop).unwrap_or(entry.data.len());
            let slice = entry.data.get(start..stop_idx).unwrap_or_default().to_vec();
            let eof = stop >= size;
            frames.push(Frame::BlobChunk {
                blob,
                offset: cursor,
                data: slice,
                eof,
            });
            cursor = stop;
        }
        frames
    }

    /// Frees the outgoing slot once the transfer's final chunk has been sent
    /// (a repeated request before that resends idempotently).
    pub(crate) fn finish_outgoing(&mut self, from: NodeId, blob: BlobId) {
        self.outgoing.remove(&(from, blob));
    }

    /// Builds a fresh `BlobOffer` frame for a registered outgoing blob.
    pub(crate) fn reoffer_frame(&mut self, node: NodeId, blob: BlobId) -> Option<Frame> {
        let entry = self.outgoing.get(&(node, blob))?;
        Some(Self::offer_frame(blob, entry.data.len() as u64))
    }

    /// Peer offered a blob: registers the incoming transfer and returns the
    /// `BlobRequest` frame. Oversized offers are rejected with `None`.
    pub(crate) fn on_offer(
        &mut self,
        from: NodeId,
        blob: BlobId,
        meta: &BlobMeta,
    ) -> Option<Frame> {
        if meta.size > BLOB_MAX_SIZE {
            tracing::warn!(node = %from, blob = %blob, size = meta.size, "offered blob too large, ignoring");
            return None;
        }
        self.incoming.insert(
            (from, blob),
            IncomingBlob {
                size: meta.size,
                parts: BTreeMap::new(),
            },
        );
        let len = u32::try_from(meta.size).unwrap_or(u32::MAX);
        Some(Frame::BlobRequest {
            blob,
            offset: 0,
            len,
        })
    }

    /// Ingests a chunk. Emits nothing itself; the caller forwards data
    /// events. On `eof` the reassembled blob is hash-verified.
    pub(crate) fn on_chunk(
        &mut self,
        from: NodeId,
        blob: BlobId,
        offset: u64,
        data: Vec<u8>,
        eof: bool,
    ) -> ChunkOutcome {
        let Some(entry) = self.incoming.get_mut(&(from, blob)) else {
            return ChunkOutcome { verified: false };
        };
        entry.parts.insert(offset, data);
        if !eof {
            return ChunkOutcome { verified: false };
        }
        let Some(entry) = self.incoming.remove(&(from, blob)) else {
            return ChunkOutcome { verified: false };
        };
        let mut assembled = Vec::with_capacity(usize::try_from(entry.size).unwrap_or(0));
        for part in entry.parts.values() {
            assembled.extend_from_slice(part);
        }
        let digest = blake3::hash(&assembled);
        let verified = digest.as_bytes() == blob.as_bytes();
        if !verified {
            tracing::warn!(node = %from, blob = %blob, "blob hash mismatch after eof, dropping");
        }
        ChunkOutcome { verified }
    }

    /// Re-offers blobs whose request never arrived (`docs/OVERLAY-CLIENT.md`
    /// §1.5: retry from the last offset, 3 attempts). Returns the node/blob
    /// pairs to re-offer.
    pub(crate) fn retries_due(&mut self, now_unix_ms: i64) -> Vec<(NodeId, BlobId)> {
        let mut due = Vec::new();
        for ((node, blob), entry) in &mut self.outgoing {
            if now_unix_ms - entry.last_offer_unix_ms >= OFFER_RETRY_INTERVAL_MS
                && entry.attempts < OFFER_MAX_ATTEMPTS
            {
                entry.attempts += 1;
                entry.last_offer_unix_ms = now_unix_ms;
                tracing::debug!(node = %node, blob = %blob, attempt = entry.attempts, "re-offering blob");
                due.push((*node, *blob));
            }
        }
        due
    }
}
