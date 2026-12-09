//! IMA ADPCM (4-bit) for the 32 kbit/s voice tier.

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Encoder/decoder state for one audio stream.
#[derive(Debug, Clone, Default)]
pub struct AdpcmState {
    predictor: i32,
    index: i32,
}

fn clamp_predictor(value: i32) -> i32 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}

impl AdpcmState {
    /// Encodes one PCM sample to a 4-bit code.
    pub fn encode(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.index as usize];
        let sample = i32::from(sample);
        let sign = sample < self.predictor;
        let mut delta = if sign {
            self.predictor - sample
        } else {
            sample - self.predictor
        };

        let mut code = 0u8;
        if delta >= step {
            code |= 4;
            delta -= step;
        }
        if delta >= step >> 1 {
            code |= 2;
            delta -= step >> 1;
        }
        if delta >= step >> 2 {
            code |= 1;
        }

        let mut diff = step >> 3;
        if code & 4 != 0 {
            diff += step;
        }
        if code & 2 != 0 {
            diff += step >> 1;
        }
        if code & 1 != 0 {
            diff += step >> 2;
        }
        self.predictor = clamp_predictor(if sign {
            self.predictor - diff
        } else {
            self.predictor + diff
        });
        self.index = (self.index + INDEX_TABLE[code as usize]).clamp(0, 88);

        code | (u8::from(sign) << 3)
    }

    /// Decodes one 4-bit code to a PCM sample.
    pub fn decode(&mut self, code: u8) -> i16 {
        let step = STEP_TABLE[self.index as usize];
        let sign = code & 8 != 0;
        let code = code & 7;

        let mut diff = step >> 3;
        if code & 4 != 0 {
            diff += step;
        }
        if code & 2 != 0 {
            diff += step >> 1;
        }
        if code & 1 != 0 {
            diff += step >> 2;
        }
        self.predictor = clamp_predictor(if sign {
            self.predictor - diff
        } else {
            self.predictor + diff
        });
        self.index = (self.index + INDEX_TABLE[code as usize]).clamp(0, 88);
        i16::try_from(self.predictor).unwrap_or(0)
    }
}

/// Encodes two samples into one byte (low nibble first).
pub fn encode_pair(state: &mut AdpcmState, a: i16, b: i16) -> u8 {
    state.encode(a) | (state.encode(b) << 4)
}

/// Decodes one byte into two samples (low nibble first).
pub fn decode_pair(state: &mut AdpcmState, byte: u8) -> (i16, i16) {
    let a = state.decode(byte & 0x0f);
    let b = state.decode(byte >> 4);
    (a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_roundtrip_is_close() {
        let mut encoder = AdpcmState::default();
        let mut decoder = AdpcmState::default();
        let input: Vec<i16> = (0..160)
            .map(|i| ((i as f32 * 0.2).sin() * 12000.0) as i16)
            .collect();
        let mut coded = Vec::new();
        for pair in input.chunks(2) {
            coded.push(encode_pair(
                &mut encoder,
                pair[0],
                *pair.get(1).unwrap_or(&0),
            ));
        }
        let mut output = Vec::new();
        for byte in coded {
            let (a, b) = decode_pair(&mut decoder, byte);
            output.push(a);
            output.push(b);
        }
        let error: f64 = input
            .iter()
            .zip(&output)
            .map(|(a, b)| f64::from(*a - *b).powi(2))
            .sum::<f64>()
            / input.len() as f64;
        assert!(error.sqrt() < 2500.0, "rms error {error}");
    }
}
