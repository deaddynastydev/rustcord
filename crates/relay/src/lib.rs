// Public fns returning Result document their errors in prose on each item;
// integer casts here are masked or by construction in range.
#![allow(clippy::missing_errors_doc, clippy::module_name_repetitions)]
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
#![forbid(unsafe_code)]

//! Self-hosted, untrusted relay for Rustcord (ARCHITECTURE.md §8).
//!
//! Deployed when peers cannot connect directly (NAT). The relay
//! authenticates nodes with Noise IK over TCP, forwards opaque
//! end-to-end-encrypted payloads between them, and stores offline messages
//! ("mail") sealed in a [`redb`](https://docs.rs/redb) database. It never
//! sees plaintext application payloads: `Transport::seal`/`open` only protect
//! the client↔relay hop, and mail bodies are persisted exactly as received.
//!
//! - Server: [`RelayServer::bind`] + `run`/`run_with_shutdown`; configured
//!   via `relay.toml` (see [`config::RelayConfigFile`]).
//! - Client: [`RelayClient::connect`] (the relay's node id must be pinned)
//!   with typed requests and [`RelayEvent`]s.
//! - Wire: [`wire::RelayMsg`] frames are
//!   `u32 LE len || seal(aad = b"relay-frame", postcard(msg))` after a
//!   `u16 LE len || Noise` handshake in which the relay is the responder.

pub mod client;
pub mod config;
pub mod error;
pub mod server;
pub mod store;
pub mod wire;

pub use client::{PING_INTERVAL, RelayClient, RelayEvent};
pub use config::{RelayConfig, RelayConfigFile};
pub use error::RelayError;
pub use server::RelayServer;
pub use store::MailboxPolicy;
pub use wire::{
    HANDSHAKE_MAX_LEN, MAX_FRAME_BYTES, MAX_MAILBOX_FETCH, MAX_MAILBOX_ITEM_BYTES, MailboxItem,
    PER_NODE_MAILBOX_CAP, PeerInfo, RECORD_OVERHEAD, RELAY_FRAME_AAD, RelayMsg, decode_record,
    handshake_initiator, read_frame_body, read_frame_header, write_record,
};
