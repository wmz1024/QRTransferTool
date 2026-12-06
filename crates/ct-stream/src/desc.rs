//! Stream descriptor: everything a late-joining receiver needs to start decoding.

use serde::{Deserialize, Serialize};

use crate::StreamError;

pub const STREAM_MAGIC_VERSION: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamDesc {
    /// Descriptor format version.
    pub v: u8,
    /// `"ima-adpcm"` for now.
    pub codec: String,
    /// PCM sample rate after decoding.
    pub rate: u32,
    pub channels: u8,
    /// Erasure coded shard size in bytes.
    pub symbol_size: u16,
    /// Data shards per chunk.
    pub shards: u8,
    /// Parity shards per chunk.
    pub parity: u8,
    /// Maximum ADPCM bytes per chunk (chunk payload is `crc32 ++ adpcm`).
    pub chunk_bytes: u32,
    /// Nominal duration of one chunk in milliseconds.
    pub chunk_ms: u32,
    /// Number of chunks in one pass over the source (0 while live).
    pub total_chunks: u32,
    /// Human readable stream name (usually the file name).
    pub name: String,
    /// Frame rate the player page is expected to run at.
    pub fps: u32,
}

impl StreamDesc {
    pub fn encode(&self) -> Result<Vec<u8>, StreamError> {
        serde_json::to_vec(self).map_err(|err| StreamError::Descriptor(err.to_string()))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StreamError> {
        let desc: StreamDesc =
            serde_json::from_slice(bytes).map_err(|err| StreamError::Descriptor(err.to_string()))?;
        desc.validate()?;
        Ok(desc)
    }

    pub fn validate(&self) -> Result<(), StreamError> {
        if self.v != STREAM_MAGIC_VERSION {
            return Err(StreamError::Descriptor(format!(
                "unsupported descriptor version {}",
                self.v
            )));
        }
        if self.codec != "ima-adpcm" {
            return Err(StreamError::Descriptor(format!(
                "unsupported codec {}",
                self.codec
            )));
        }
        if self.rate < 4000 || self.rate > 48000 {
            return Err(StreamError::Descriptor("bad sample rate".into()));
        }
        if self.channels != 1 {
            return Err(StreamError::Descriptor("only mono is supported".into()));
        }
        if self.symbol_size == 0 || self.shards == 0 || self.parity == 0 {
            return Err(StreamError::Descriptor("bad shard geometry".into()));
        }
        let total = self.shards as u32 + self.parity as u32;
        if total > 255 {
            return Err(StreamError::Descriptor("too many shards".into()));
        }
        let capacity = self.shards as u32 * self.symbol_size as u32;
        if capacity <= 4 || self.chunk_bytes == 0 || self.chunk_bytes > capacity - 4 {
            return Err(StreamError::Descriptor("bad chunk size".into()));
        }
        if self.fps == 0 {
            return Err(StreamError::Descriptor("bad fps".into()));
        }
        Ok(())
    }

    /// Goodput the sender must sustain (bytes per second) including erasure overhead.
    pub fn required_goodput(&self) -> f64 {
        let audio = self.rate as f64 * 0.5; // 4 bit per sample
        audio * (self.shards as f64 + self.parity as f64) / self.shards as f64
    }

    /// Effective audio bit rate in bytes per second (before erasure overhead).
    pub fn audio_bytes_per_second(&self) -> f64 {
        self.rate as f64 * 0.5
    }

    pub fn frames_per_chunk(&self) -> u32 {
        self.shards as u32 + self.parity as u32
    }

    pub fn total_frames_one_pass(&self) -> u32 {
        1 + self.total_chunks * self.frames_per_chunk()
    }
}
