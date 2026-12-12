//! Default call sounds, synthesized in code (no third-party audio licensing).
//!
//! Each function returns a complete WAV file (16-bit mono 44.1 kHz).

#![allow(clippy::needless_range_loop)]

const RATE: f32 = 44_100.0;

/// Paper cup with a shuffling cube (outgoing ringback), ~1.4 s loop.
#[must_use]
pub fn ringback() -> Vec<u8> {
    let seconds = 1.4;
    let mut samples = vec![0.0f32; (RATE * seconds) as usize];
    let mut rng = Lcg::new(0x51_7c_c1_b7);

    // Three rattles per loop, each a short burst of filtered noise.
    for start in [0.0f32, 0.46, 0.92] {
        let at = (start * RATE) as usize;
        let length = (0.16 * RATE) as usize;
        for index in 0..length {
            if at + index >= samples.len() {
                break;
            }
            let t = index as f32 / RATE;
            let env = (-t * 22.0).exp() * (1.0 - (-t * 300.0).exp());
            let noise = rng.next_f32();
            let rattle = noise * 0.5 + (t * 2.0 * std::f32::consts::PI * 900.0).sin() * 0.08;
            samples[at + index] += rattle * env * 0.55;
        }
    }

    // Low thump as the cup hits the table.
    for index in 0..(0.35 * RATE) as usize {
        let t = index as f32 / RATE;
        let env = (-t * 9.0).exp();
        samples[index] += (t * 2.0 * std::f32::consts::PI * 95.0).sin() * env * 0.35;
    }

    encode_wav(&samples)
}

/// Cheerful two-tone ringtone (incoming call), ~2.6 s loop.
#[must_use]
pub fn ringtone() -> Vec<u8> {
    let notes = [523.25f32, 659.25, 783.99, 659.25, 523.25, 783.99];
    let note_len = 0.34f32;
    let seconds = note_len * notes.len() as f32 + 0.25;
    let mut samples = vec![0.0f32; (RATE * seconds) as usize];

    for (index, frequency) in notes.iter().enumerate() {
        let at = (index as f32 * note_len * RATE) as usize;
        let length = (note_len * RATE) as usize;
        for offset in 0..length {
            if at + offset >= samples.len() {
                break;
            }
            let t = offset as f32 / RATE;
            let env = (-t * 3.0).exp() * (1.0 - (-t * 400.0).exp());
            let tone = (t * std::f32::consts::TAU * frequency).sin()
                + 0.35 * (t * std::f32::consts::TAU * frequency * 2.0).sin();
            samples[at + offset] += tone * env * 0.22;
        }
    }

    encode_wav(&samples)
}

/// Two champagne glasses clinking (call accepted), ~1.3 s one-shot.
#[must_use]
pub fn accept_clink() -> Vec<u8> {
    let seconds = 1.3;
    let mut samples = vec![0.0f32; (RATE * seconds) as usize];
    let mut rng = Lcg::new(0x9e_37_79_b9);

    for (start, gain) in [(0.0f32, 1.0f32), (0.13, 0.75)] {
        let at = (start * RATE) as usize;
        let length = (0.9 * RATE) as usize;
        for index in 0..length {
            if at + index >= samples.len() {
                break;
            }
            let t = index as f32 / RATE;
            let env = (-t * 6.5).exp();
            let partials = (t * std::f32::consts::TAU * 2_200.0).sin() * 0.5
                + (t * std::f32::consts::TAU * 3_350.0).sin() * 0.32
                + (t * std::f32::consts::TAU * 4_900.0).sin() * 0.18;
            let attack = rng.next_f32() * (-t * 90.0).exp() * 0.25;
            samples[at + index] += (partials + attack) * env * 0.34 * gain;
        }
    }

    encode_wav(&samples)
}

/// A full glass shattering (call dropped by the other side), ~1.5 s.
#[must_use]
pub fn hangup_shatter() -> Vec<u8> {
    let seconds = 1.5;
    let mut samples = vec![0.0f32; (RATE * seconds) as usize];
    let mut rng = Lcg::new(0x12_34_56_78);

    // Initial crash: noise with a fast decay.
    let noise_len = (0.35 * RATE) as usize;
    for index in 0..noise_len.min(samples.len()) {
        let t = index as f32 / RATE;
        let env = (-t * 12.0).exp();
        samples[index] += rng.next_f32() * env * 0.55;
    }

    // Shards: several high partials with different decays.
    let partials = [1_450.0f32, 2_100.0, 2_950.0, 3_800.0, 5_200.0];
    for (index, frequency) in partials.iter().enumerate() {
        let decay = 5.0 + index as f32 * 2.2;
        for sample in 0..(1.2 * RATE) as usize {
            let t = sample as f32 / RATE;
            let env = (-t * decay).exp();
            samples[sample] += (t * std::f32::consts::TAU * frequency).sin() * env * 0.12;
        }
    }

    // Low thud of the glass hitting the floor.
    for index in 0..(0.3 * RATE) as usize {
        let t = index as f32 / RATE;
        let env = (-t * 10.0).exp();
        samples[index] += (t * std::f32::consts::TAU * 70.0).sin() * env * 0.4;
    }

    encode_wav(&samples)
}

/// Straight sine test tone for the speaker check.
#[must_use]
pub fn tone(frequency: f32, millis: u64) -> Vec<u8> {
    let length = ((RATE * millis as f32) / 1000.0) as usize;
    let fade = (RATE * 0.02) as usize;
    let mut samples = vec![0.0f32; length];
    for (index, sample) in samples.iter_mut().enumerate() {
        let t = index as f32 / RATE;
        let envelope = if index < fade {
            index as f32 / fade as f32
        } else if index + fade > length {
            (length.saturating_sub(index)) as f32 / fade as f32
        } else {
            1.0
        };
        *sample = (t * std::f32::consts::TAU * frequency).sin() * envelope * 0.35;
    }
    encode_wav(&samples)
}

fn encode_wav(samples: &[f32]) -> Vec<u8> {
    let rate = 44_100u32;
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32_767.0) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

struct Lcg(u32);

impl Lcg {
    fn new(seed: u32) -> Self {
        Self(seed)
    }

    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / 16_777_215.0 * 2.0 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_are_valid_wav() {
        for bytes in [ringtone(), ringback(), accept_clink(), hangup_shatter()] {
            assert_eq!(&bytes[0..4], b"RIFF");
            assert_eq!(&bytes[8..12], b"WAVE");
            assert!(bytes.len() > 2_000, "too short: {}", bytes.len());
            let (pairs, _) = bytes[44..].as_chunks::<2>();
            let audible = pairs.iter().any(|pair| i16::from_le_bytes(*pair) != 0);
            assert!(audible, "silent sound");
        }
    }

    #[test]
    fn rodio_decodes_every_default() {
        for bytes in [ringtone(), ringback(), accept_clink(), hangup_shatter()] {
            let decoder =
                rodio::Decoder::try_from(std::io::Cursor::new(bytes)).expect("decoder accepts wav");
            assert!(decoder.count() > 0);
        }
    }
}
