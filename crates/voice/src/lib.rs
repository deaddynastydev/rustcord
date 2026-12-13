//! Voice for Rustcord: adaptive G.711/ADPCM/PCM codec ladder and a cpal
//! microphone/speaker engine. Audio travels inside the encrypted overlay, so
//! call packets have the same confidentiality as chat messages.

#![forbid(unsafe_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

pub mod adpcm;
pub mod codec;
pub mod engine;
pub mod playback;
pub mod ulaw;

pub use adpcm::AdpcmState;
pub use codec::{FRAME_SAMPLES, VoiceCodec, VoiceDecoder, VoiceEncoder, codec_for_network};
pub use engine::{AudioConfig, AudioEngine, Result, VoiceError, input_devices, output_devices};
