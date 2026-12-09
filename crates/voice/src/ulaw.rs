//! G.711 Р’Вµ-law compression (ITU-T G.711), the codec used for Rustcord calls.
//!
//! 8 kHz mono, 160 samples per 20 ms packet. Pure integer math, no tables.

/// Silence in Р’Вµ-law.
pub const SILENCE: u8 = 0xff;

/// Encodes one 16-bit PCM sample to Р’Вµ-law.
#[must_use]
pub fn encode_sample(sample: i16) -> u8 {
    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32635;

    let sign = if sample < 0 { 0x80u8 } else { 0 };
    let magnitude = i32::from(sample).abs().min(CLIP) + BIAS;
    let exponent = ((31 - magnitude.leading_zeros()) as i32 - 7).clamp(0, 7) as u32;
    let mantissa = (magnitude >> (exponent + 3)) & 0x0f;
    !(sign | ((exponent as u8) << 4) | (mantissa as u8))
}

/// Decodes one Р’Вµ-law byte to 16-bit PCM.
#[must_use]
pub fn decode_sample(byte: u8) -> i16 {
    let byte = !byte;
    let sign = byte & 0x80;
    let exponent = (byte >> 4) & 0x07;
    let mantissa = byte & 0x0f;
    let magnitude = ((i32::from(mantissa) << 3) + 0x84) << exponent;
    let value = magnitude - 0x84;
    let signed = if sign != 0 { -value } else { value };
    i16::try_from(signed.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
}

/// Encodes a PCM block to Р’Вµ-law bytes.
#[must_use]
pub fn encode(samples: &[i16]) -> Vec<u8> {
    samples.iter().copied().map(encode_sample).collect()
}

/// Decodes Р’Вµ-law bytes to PCM samples.
#[must_use]
pub fn decode(payload: &[u8]) -> Vec<i16> {
    payload.iter().copied().map(decode_sample).collect()
}

/// Resamples mono PCM by linear interpolation.
#[must_use]
pub fn resample(samples: &[i16], from_hz: u32, to_hz: u32) -> Vec<i16> {
    if samples.is_empty() || from_hz == 0 || to_hz == 0 || from_hz == to_hz {
        return samples.to_vec();
    }
    let ratio = f64::from(to_hz) / f64::from(from_hz);
    let out_len = ((samples.len() as f64) * ratio).round() as usize;
    let mut out = Vec::with_capacity(out_len);
    for index in 0..out_len {
        let position = (index as f64) / ratio;
        let left = position.floor() as usize;
        let frac = position - position.floor();
        let a = f64::from(samples.get(left).copied().unwrap_or(0));
        let b = f64::from(
            samples
                .get(left + 1)
                .copied()
                .unwrap_or(samples[left.min(samples.len() - 1)]),
        );
        let value = a + (b - a) * frac;
        out.push(value.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_is_bounded() {
        let samples = [-30000i16, -10000, -1000, -1, 0, 1, 1000, 10000, 30000];
        for sample in samples {
            let decoded = decode_sample(encode_sample(sample));
            let error = i32::from(decoded) - i32::from(sample);
            assert!(
                error.abs() <= 512,
                "sample {sample} decoded to {decoded} (error {error})"
            );
        }
    }

    #[test]
    fn silence_encodes_to_silence_byte() {
        assert_eq!(encode_sample(0), SILENCE);
        assert!(decode_sample(SILENCE).abs() <= 8);
    }

    #[test]
    fn block_roundtrip() {
        let pcm: Vec<i16> = (0..160).map(|i| ((i as i16) * 100) - 8000).collect();
        let payload = encode(&pcm);
        assert_eq!(payload.len(), 160);
        assert_eq!(decode(&payload).len(), 160);
    }

    #[test]
    fn resample_changes_length() {
        let pcm = vec![0i16; 441];
        let down = resample(&pcm, 44_100, 8_000);
        assert!((down.len() as i32 - 80).abs() <= 1, "len {}", down.len());
        let up = resample(&pcm, 8_000, 48_000);
        assert_eq!(up.len(), 2646);
    }
}
