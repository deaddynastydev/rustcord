//! Voice for Rustcord calls: G.711 Вµ-law codec and a cpal microphone/speaker
//! engine. The audio is carried inside the encrypted overlay, so call packets
//! have the same confidentiality as chat messages.

#![forbid(unsafe_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

pub mod engine;
pub mod ulaw;

pub use engine::{AudioEngine, Result, VoiceError};
