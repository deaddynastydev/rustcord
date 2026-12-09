#![forbid(unsafe_code)]
// Casts between fixed-width integers here are masked or by construction in
// range; the pedantic cast lints cannot see that. Errors are documented via
// doc comments on every public item, so the missing-Errors-section lint is
// accepted crate-wide.
#![allow(clippy::missing_errors_doc, clippy::module_name_repetitions)]
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]

//! Rustcord wire protocol: identifier newtypes, application frames, the outer
//! UDP envelope, and invite URIs (see `docs/PROTOCOL.md`).
//!
//! This crate is the binding contract between `rustcord-proto` and every other
//! crate: the byte formats defined here (postcard payloads, the 31-byte
//! overlay header, base32 invite URIs) are stable. No async, no `tokio`.

pub mod error;
pub mod frame;
pub mod ids;
pub mod invite;
pub mod models;
pub mod wire;

pub use error::ProtoError;
pub use frame::Frame;
pub use ids::{
    BlobId, ChannelId, GuildId, MessageId, NetworkId, NodeId, VirtualIp, base32_decode,
    base32_encode, hex_encode,
};
pub use invite::Invite;
pub use models::{
    BlobKind, BlobMeta, ChannelInfo, ChannelKind, GuildInfo, MemberInfo, Message, PresenceStatus,
    now_unix_ms,
};
pub use wire::{Hello, HelloAck, OVERLAY_HEADER_LEN, OverlayHeader, PacketKind};

/// Protocol version carried in `HELLO`/`HELLO_ACK` bodies (PROTOCOL.md §8).
pub const PROTO_VERSION: u16 = 1;

/// UDP port of the overlay network (PROTOCOL.md §7).
pub const OVERLAY_PORT: u16 = 47811;

/// TCP port of the relay (PROTOCOL.md §7).
pub const RELAY_PORT: u16 = 47812;

/// Multicast group used for LAN discovery (PROTOCOL.md §7).
pub const MULTICAST_ADDR: &str = "239.144.7.11";

/// Maximum byte size of a single UDP datagram on the overlay (PROTOCOL.md §7).
pub const MAX_UDP_PAYLOAD: usize = 1200;

/// Maximum size of an encoded application frame (PROTOCOL.md §7).
pub const MAX_FRAME: usize = 65536;

/// Blob chunk payload size (PROTOCOL.md §7).
pub const CHUNK_SIZE: usize = 65536;

/// Keepalive interval in seconds (PROTOCOL.md §7).
pub const KEEPALIVE_SECS: u64 = 10;

/// Idle session timeout in seconds (PROTOCOL.md §7).
pub const SESSION_TIMEOUT_SECS: u64 = 45;

/// Magic bytes every overlay packet starts with (PROTOCOL.md §2).
pub const MAGIC: [u8; 4] = *b"RCV1";

/// Derives the 16-byte network id from a network secret:
/// `blake3(secret)[0..16]` (PROTOCOL.md §1, §6).
#[must_use]
pub fn derive_network_id(secret: &[u8; 32]) -> NetworkId {
    let hash = blake3::hash(secret);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash.as_bytes()[..16]);
    NetworkId::from_bytes(bytes)
}
