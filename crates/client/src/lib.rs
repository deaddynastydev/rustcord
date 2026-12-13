#![forbid(unsafe_code)]
// Like the sibling crates: casts here are bounded by construction (hash
// slices into fixed arrays, byte lengths), public fns document their errors
// in prose, and repetition of domain nouns is idiomatic for a facade crate.
#![allow(clippy::missing_errors_doc, clippy::module_name_repetitions)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
// The Р’В§2.2 API contract fixes these methods as `async` even where the body
// currently has no await point.
#![allow(clippy::unused_async, clippy::unused_async_trait_impl)]
// `ClientError` embeds `StoreError`, which embeds redb's large (160+ byte)
// error type; boxing would complicate the `#[from]` conversions without
// measurable benefit (same trade-off the store crate makes).
#![allow(clippy::result_large_err)]

//! The Rustcord client: orchestrates identity, storage, and the UDP overlay
//! into one high-level API (`docs/OVERLAY-CLIENT.md` Р’В§2).
//!
//! [`Client::start`] loads (or creates) the local identity in `data_dir`,
//! opens the embedded [`rustcord_store::Store`], ensures the deterministic
//! guild and `general` channel exist, spawns the overlay and the event pump,
//! and emits [`ClientEvent::Ready`]. All failures surface as
//! [`ClientError`] or [`ClientEvent::Error`]; the client never panics.

pub mod config;
pub mod error;

mod client;
mod sniff;
mod state;

pub use client::{CallSnapshot, CallStatus, Client, ClientEvent, Diagnostics, VoiceRoomSnapshot};
pub use config::ClientConfig;
pub use error::ClientError;
pub use rustcord_webrtc::{IceConfig, TurnServer};
