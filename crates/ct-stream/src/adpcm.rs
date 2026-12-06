//! IMA/DVI 4-bit ADPCM: 8 kHz mono speech in 4 KiB/s, pure integer math.
//!
//! The codec is reset at every audio chunk boundary so that each chunk can be decoded
//! independently (that is a hard requirement for the optical channel: chunks are the
//! unit of erasure coding).

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

/// Codec state for one audio chunk.
#[derive(Clone, Copy, Debug, Default)]
pub struct AdpcmState {
    predictor: i32,
    index: i32,
}

impl AdpcmState {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn step(&self) -> i32 {
        STEP_TABLE[self.index as usize]
    }

    #[inline]
    fn update(&mut self, code: u8) {
        let step = self.step();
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
        if code & 8 != 0 {
            self.predictor -= diff;
        } else {
            self.predictor += diff;
        }
        self.predictor = self.predictor.clamp(i16::MIN as i32, i16::MAX as i32);
        self.index = (self.index + INDEX_TABLE[code as usize]).clamp(0, 88);
    }

    /// Encode one PCM sample into a 4 bit code.
    pub fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = self.step();
        let mut diff = sample as i32 - self.predictor;
        let mut code = 0u8;
        if diff < 0 {
            code = 8;
            diff = -diff;
        }
        if diff >= step {
            code |= 4;
            diff -= step;
        }
        if diff >= step >> 1 {
            code |= 2;
            diff -= step >> 1;
        }
        if diff >= step >> 2 {
            code |= 1;
        }
        self.update(code);
        code
    }

    /// Decode one 4 bit code into a PCM sample.
    pub fn decode_sample(&mut self, code: u8) -> i16 {
        self.update(code);
        self.predictor as i16
    }
}

/// Encode PCM (mono) into packed 4 bit ADPCM, two samples per byte (low nibble first).
pub fn encode(pcm: &[i16]) -> Vec<u8> {
    let mut state = AdpcmState::new();
    let mut out = Vec::with_capacity(pcm.len().div_ceil(2));
    let mut iter = pcm.iter();
    while let Some(&sample) = iter.next() {
        let low = state.encode_sample(sample);
        let high = match iter.next() {
            Some(&next) => state.encode_sample(next),
            None => 0,
        };
        out.push(low | (high << 4));
    }
    out
}

/// Decode packed ADPCM back into PCM (mono).
pub fn decode(bytes: &[u8]) -> Vec<i16> {
    let mut state = AdpcmState::new();
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(state.decode_sample(byte & 0x0F));
        out.push(state.decode_sample((byte >> 4) & 0x0F));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: u32, samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|i| {
                let t = i as f32 / rate as f32;
                (16000.0 * (2.0 * std::f32::consts::PI * freq * t).sin()) as i16
            })
            .collect()
    }

    #[test]
    fn roundtrip_is_recognisable() {
        let pcm = sine(440.0, 8000, 4000);
        let encoded = encode(&pcm);
        assert_eq!(encoded.len(), 2000);
        let decoded = decode(&encoded);
        assert_eq!(decoded.len(), pcm.len() + (pcm.len() % 2));
        // Energy preserving, and correlated with the input.
        let n = pcm.len().min(decoded.len());
        let mut signal = 0.0f64;
        let mut noise = 0.0f64;
        for i in 0..n {
            let s = pcm[i] as f64;
            let d = decoded[i] as f64;
            signal += s * s;
            noise += (s - d) * (s - d);
        }
        let snr = 10.0 * (signal / noise.max(1.0)).log10();
        assert!(snr > 20.0, "snr too low: {snr}");
    }

    #[test]
    fn silence_is_stable() {
        let pcm = vec![0i16; 1000];
        let decoded = decode(&encode(&pcm));
        assert!(decoded.iter().all(|&s| s == 0));
    }
}
