//! Adaptive voice codec ladder: 32 → 256 kbit/s.
//!
//! One 20 ms frame is 320 samples at 16 kHz. Lower tiers downsample to 8 kHz;
//! the payload starts with the codec id so the receiver adapts without
//! signaling.

use crate::adpcm::{AdpcmState, decode_pair, encode_pair};
use crate::ulaw;

/// Samples in one 20 ms frame at 16 kHz.
pub const FRAME_SAMPLES: usize = 320;

/// Voice tiers ordered from lowest to highest bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCodec {
    /// 32 kbit/s: IMA ADPCM, 8 kHz.
    Adpcm32,
    /// 64 kbit/s: G.711 µ-law, 8 kHz.
    Ulaw64,
    /// 128 kbit/s: 16-bit PCM, 8 kHz.
    Pcm128,
    /// 256 kbit/s: 16-bit PCM, 16 kHz.
    Pcm256,
}

impl VoiceCodec {
    /// All tiers, low to high.
    pub const ALL: [Self; 4] = [Self::Adpcm32, Self::Ulaw64, Self::Pcm128, Self::Pcm256];

    /// Stable wire id.
    #[must_use]
    pub const fn id(self) -> u8 {
        match self {
            Self::Adpcm32 => 0,
            Self::Ulaw64 => 1,
            Self::Pcm128 => 2,
            Self::Pcm256 => 3,
        }
    }

    /// Parses a wire id.
    #[must_use]
    pub const fn from_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Adpcm32),
            1 => Some(Self::Ulaw64),
            2 => Some(Self::Pcm128),
            3 => Some(Self::Pcm256),
            _ => None,
        }
    }

    /// Nominal bitrate in kbit/s.
    #[must_use]
    pub const fn bitrate_kbps(self) -> u32 {
        match self {
            Self::Adpcm32 => 32,
            Self::Ulaw64 => 64,
            Self::Pcm128 => 128,
            Self::Pcm256 => 256,
        }
    }

    /// Human-readable name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Adpcm32 => "ADPCM 32k",
            Self::Ulaw64 => "G.711 64k",
            Self::Pcm128 => "PCM 128k",
            Self::Pcm256 => "PCM 256k",
        }
    }

    /// Encodes a 16 kHz frame (codec id is not included).
    #[must_use]
    pub fn encode(self, state: &mut AdpcmState, pcm16k: &[i16]) -> Vec<u8> {
        match self {
            Self::Adpcm32 => {
                let pcm8k = downsample(pcm16k);
                let mut out = Vec::with_capacity(pcm8k.len().div_ceil(2));
                for pair in pcm8k.chunks(2) {
                    out.push(encode_pair(
                        state,
                        pair[0],
                        *pair.get(1).unwrap_or(&pair[0]),
                    ));
                }
                out
            }
            Self::Ulaw64 => ulaw::encode(&downsample(pcm16k)),
            Self::Pcm128 => pcm_bytes(&downsample(pcm16k)),
            Self::Pcm256 => pcm_bytes(pcm16k),
        }
    }

    /// Decodes a payload (codec id is not included) to 16 kHz samples.
    #[must_use]
    pub fn decode(self, state: &mut AdpcmState, data: &[u8]) -> Vec<i16> {
        match self {
            Self::Adpcm32 => {
                let mut out = Vec::with_capacity(data.len() * 4);
                for byte in data {
                    let (a, b) = decode_pair(state, *byte);
                    out.push(a);
                    out.push(b);
                }
                upsample(&out)
            }
            Self::Ulaw64 => upsample(&ulaw::decode(data)),
            Self::Pcm128 => upsample(&from_pcm_bytes(data)),
            Self::Pcm256 => from_pcm_bytes(data),
        }
    }
}

/// Picks a tier from measured network quality.
#[must_use]
pub fn codec_for_network(rtt_ms: u32, loss_percent: f32) -> VoiceCodec {
    if loss_percent >= 8.0 || rtt_ms >= 300 {
        VoiceCodec::Adpcm32
    } else if loss_percent >= 3.0 || rtt_ms >= 180 {
        VoiceCodec::Ulaw64
    } else if rtt_ms >= 90 {
        VoiceCodec::Pcm128
    } else {
        VoiceCodec::Pcm256
    }
}

fn downsample(pcm16k: &[i16]) -> Vec<i16> {
    pcm16k.iter().step_by(2).copied().collect()
}

fn upsample(pcm8k: &[i16]) -> Vec<i16> {
    let mut out = Vec::with_capacity(pcm8k.len() * 2);
    for sample in pcm8k {
        out.push(*sample);
        out.push(*sample);
    }
    out
}

fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn from_pcm_bytes(bytes: &[u8]) -> Vec<i16> {
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0;
    while index + 1 < bytes.len() {
        out.push(i16::from_le_bytes([bytes[index], bytes[index + 1]]));
        index += 2;
    }
    out
}

/// Stateful encoder: carries the ADPCM predictors between frames.
pub struct VoiceEncoder {
    codec: VoiceCodec,
    state: AdpcmState,
}

impl VoiceEncoder {
    /// Creates an encoder for the given tier.
    #[must_use]
    pub fn new(codec: VoiceCodec) -> Self {
        Self {
            codec,
            state: AdpcmState::default(),
        }
    }

    /// Current tier.
    #[must_use]
    pub fn codec(&self) -> VoiceCodec {
        self.codec
    }

    /// Switches tier, resetting ADPCM state.
    pub fn set_codec(&mut self, codec: VoiceCodec) {
        if codec != self.codec {
            self.codec = codec;
            self.state = AdpcmState::default();
        }
    }

    /// Encodes a frame, prefixing the codec id.
    #[must_use]
    pub fn encode(&mut self, pcm16k: &[i16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + pcm16k.len() * 2);
        out.push(self.codec.id());
        out.extend_from_slice(&self.codec.encode(&mut self.state, pcm16k));
        out
    }
}

/// Stateful decoder that follows the sender's tier.
pub struct VoiceDecoder {
    codec: VoiceCodec,
    state: AdpcmState,
}

impl Default for VoiceDecoder {
    fn default() -> Self {
        Self {
            codec: VoiceCodec::Pcm256,
            state: AdpcmState::default(),
        }
    }
}

impl VoiceDecoder {
    /// Decodes a frame produced by [`VoiceEncoder`] to 16 kHz samples.
    #[must_use]
    pub fn decode(&mut self, data: &[u8]) -> Vec<i16> {
        let Some((&id, rest)) = data.split_first() else {
            return Vec::new();
        };
        let Some(codec) = VoiceCodec::from_id(id) else {
            return Vec::new();
        };
        if codec != self.codec {
            self.codec = codec;
            self.state = AdpcmState::default();
        }
        codec.decode(&mut self.state, rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone() -> Vec<i16> {
        (0..FRAME_SAMPLES)
            .map(|i| ((i as f32 * 0.1).sin() * 9000.0) as i16)
            .collect()
    }

    #[test]
    fn every_tier_roundtrips() {
        for codec in VoiceCodec::ALL {
            let mut encoder = VoiceEncoder::new(codec);
            let mut sink = VoiceDecoder::default();
            let frame = tone();
            let payload = encoder.encode(&frame);
            let samples_out = sink.decode(&payload);
            assert_eq!(samples_out.len(), FRAME_SAMPLES, "{codec:?}");
            let error: f64 = frame
                .iter()
                .zip(&samples_out)
                .map(|(a, b)| f64::from(*a - *b).powi(2))
                .sum::<f64>()
                / frame.len() as f64;
            assert!(error.sqrt() < 4000.0, "{codec:?} rms {error}");
        }
    }

    #[test]
    fn bitrate_ladder_matches_network() {
        assert_eq!(codec_for_network(20, 0.0), VoiceCodec::Pcm256);
        assert_eq!(codec_for_network(120, 0.0), VoiceCodec::Pcm128);
        assert_eq!(codec_for_network(220, 0.0), VoiceCodec::Ulaw64);
        assert_eq!(codec_for_network(400, 0.0), VoiceCodec::Adpcm32);
        assert_eq!(codec_for_network(20, 10.0), VoiceCodec::Adpcm32);
    }

    #[test]
    fn payload_sizes_match_bitrates() {
        let frame = tone();
        for codec in VoiceCodec::ALL {
            let mut encoder = VoiceEncoder::new(codec);
            let payload = encoder.encode(&frame);
            let expected = usize::try_from(codec.bitrate_kbps() * 5 / 2).unwrap_or(0) + 1;
            assert_eq!(payload.len(), expected, "{codec:?}");
        }
    }
}
