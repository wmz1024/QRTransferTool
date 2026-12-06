//! Systematic Reed-Solomon erasure code over GF(2^8).
//!
//! `K` data shards are followed by `R` parity shards; *any* `K` of the `K + R` shards
//! are enough to rebuild the chunk. This is exactly what the optical audio stream needs:
//! short blocks, deterministic 1:1 erasure behaviour and no decoder matrix overhead on
//! the receive path (unlike a fountain code with very small `K`).

use crate::gf;
use crate::StreamError;

#[derive(Clone, Debug)]
pub struct RsCodec {
    k: usize,
    r: usize,
    /// `r x k` parity coefficient matrix.
    coef: Vec<Vec<u8>>,
}

impl RsCodec {
    pub fn new(k: usize, r: usize) -> Result<Self, StreamError> {
        if k == 0 || r == 0 || k + r > 255 {
            return Err(StreamError::BadConfig("reed-solomon shard count"));
        }
        // Evaluation points: 1, 2, 4, ... (powers of the field generator).
        let vandermonde_row = |m: usize| -> Vec<u8> {
            (0..k).map(|i| gf::pow(gf::exp(m as u8), i)).collect()
        };
        let top: Vec<Vec<u8>> = (0..k).map(vandermonde_row).collect();
        let inv_top = gf::invert(&top).ok_or(StreamError::BadConfig("singular matrix"))?;
        let mut coef = vec![vec![0u8; k]; r];
        for j in 0..r {
            let row = vandermonde_row(k + j);
            for c in 0..k {
                let mut acc = 0u8;
                for i in 0..k {
                    acc ^= gf::mul(row[i], inv_top[i][c]);
                }
                coef[j][c] = acc;
            }
        }
        Ok(Self { k, r, coef })
    }

    pub fn data_shards(&self) -> usize {
        self.k
    }

    pub fn parity_shards(&self) -> usize {
        self.r
    }

    pub fn total_shards(&self) -> usize {
        self.k + self.r
    }

    /// Fill the parity shards of `shards` (`k + r` entries, all the same length).
    pub fn encode_shards(&self, shards: &mut [Vec<u8>]) -> Result<(), StreamError> {
        if shards.len() != self.k + self.r {
            return Err(StreamError::BadConfig("shard count mismatch"));
        }
        let len = shards[0].len();
        if shards.iter().any(|shard| shard.len() != len) {
            return Err(StreamError::BadConfig("shard length mismatch"));
        }
        let (data, parity) = shards.split_at_mut(self.k);
        for parity_shard in parity.iter_mut() {
            parity_shard.iter_mut().for_each(|byte| *byte = 0);
        }
        for j in 0..self.r {
            for i in 0..self.k {
                let factor = self.coef[j][i];
                if factor == 0 {
                    continue;
                }
                let src = &data[i];
                let dst = &mut parity[j];
                for b in 0..len {
                    dst[b] ^= gf::mul(src[b], factor);
                }
            }
        }
        Ok(())
    }

    /// Rebuild every missing shard (data and parity). Requires at least `k` present.
    pub fn reconstruct(
        &self,
        shards: &mut [Option<Vec<u8>>],
        shard_len: usize,
    ) -> Result<(), StreamError> {
        if shards.len() != self.k + self.r {
            return Err(StreamError::BadConfig("shard count mismatch"));
        }
        let available: Vec<usize> = shards
            .iter()
            .enumerate()
            .filter_map(|(index, shard)| shard.as_ref().map(|_| index))
            .collect();
        if available.len() < self.k {
            return Err(StreamError::NotEnoughShards);
        }
        let chosen = &available[..self.k];

        let mut matrix = vec![vec![0u8; self.k]; self.k];
        for (row, &index) in chosen.iter().enumerate() {
            if index < self.k {
                matrix[row][index] = 1;
            } else {
                matrix[row].copy_from_slice(&self.coef[index - self.k]);
            }
        }
        let inverse = gf::invert(&matrix).ok_or(StreamError::NotEnoughShards)?;

        let mut data = vec![vec![0u8; shard_len]; self.k];
        for (row, &index) in chosen.iter().enumerate() {
            let source = shards[index].as_ref().ok_or(StreamError::NotEnoughShards)?;
            if source.len() < shard_len {
                return Err(StreamError::BadFrame);
            }
            for (i, data_row) in data.iter_mut().enumerate() {
                let factor = inverse[i][row];
                if factor == 0 {
                    continue;
                }
                for b in 0..shard_len {
                    data_row[b] ^= gf::mul(source[b], factor);
                }
            }
        }

        for (i, data_shard) in data.iter().enumerate() {
            if shards[i].is_none() {
                shards[i] = Some(data_shard.clone());
            }
        }
        if shards[self.k..].iter().any(Option::is_none) {
            let mut full: Vec<Vec<u8>> = (0..self.k + self.r)
                .map(|index| match &shards[index] {
                    Some(shard) => shard.clone(),
                    None => vec![0u8; shard_len],
                })
                .collect();
            self.encode_shards(&mut full)?;
            for index in self.k..self.k + self.r {
                if shards[index].is_none() {
                    shards[index] = Some(full[index].clone());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(k: usize, len: usize) -> Vec<Vec<u8>> {
        (0..k)
            .map(|i| (0..len).map(|b| ((i * 31 + b * 7) % 251) as u8).collect())
            .collect()
    }

    fn encoded(k: usize, r: usize, len: usize) -> (RsCodec, Vec<Vec<u8>>) {
        let codec = RsCodec::new(k, r).unwrap();
        let mut shards = payload(k, len);
        shards.extend((0..r).map(|_| vec![0u8; len]));
        codec.encode_shards(&mut shards).unwrap();
        (codec, shards)
    }

    #[test]
    fn every_erasure_pattern_up_to_r_is_recoverable() {
        let k = 3;
        let r = 2;
        let len = 64;
        let (codec, full) = encoded(k, r, len);
        // Drop all combinations of up to r shards.
        for a in 0..k + r {
            for b in a + 1..=k + r {
                let mut shards: Vec<Option<Vec<u8>>> =
                    full.iter().map(|s| Some(s.clone())).collect();
                shards[a] = None;
                if b < k + r {
                    shards[b] = None;
                }
                codec.reconstruct(&mut shards, len).unwrap();
                for (i, shard) in shards.iter().enumerate() {
                    assert_eq!(shard.as_ref().unwrap(), &full[i], "shard {i} after dropping {a},{b}");
                }
            }
        }
    }

    #[test]
    fn rejects_when_too_many_missing() {
        let (codec, full) = encoded(3, 2, 16);
        let mut shards: Vec<Option<Vec<u8>>> = full.iter().map(|s| Some(s.clone())).collect();
        shards[0] = None;
        shards[1] = None;
        shards[3] = None;
        assert!(matches!(
            codec.reconstruct(&mut shards, 16),
            Err(StreamError::NotEnoughShards)
        ));
    }
}
