//! Audio streaming over the optical link.
//!
//! The sender turns PCM into 4 bit ADPCM, cuts it into fixed duration *chunks*, protects
//! every chunk with a systematic Reed-Solomon code and emits `K + R` QR frames per chunk.
//! A receiver that sees any `K` of those frames can rebuild the chunk and play it, which
//! keeps latency bounded by a single chunk duration no matter how many frames are lost.
//!
//! Frame bodies are produced by [`ct_proto::frame`], using the stream flags; a stream
//! descriptor frame precedes every pass so late joiners can start decoding.

pub mod adpcm;
pub mod desc;
pub mod gf;
pub mod rs;

use std::collections::{BTreeMap, HashMap};

use ct_proto::frame::{build_frame, flags, parse_frame, FrameHeader, FrameKind};

pub use desc::StreamDesc;
pub use rs::RsCodec;

/// Linear re-sampler used by both the CLI and the browser sender.
///
/// Good enough for narrow band speech at the ratios we care about (`44.1 kHz` /
/// `48 kHz` down to `8 kHz`); the codec that follows is 4 bit ADPCM anyway.
pub fn resample(input: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || input.is_empty() || from == 0 || to == 0 {
        return input.to_vec();
    }
    let ratio = to as f64 / from as f64;
    let out_len = ((input.len() as f64) * ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for index in 0..out_len {
        let position = index as f64 / ratio;
        let base = position.floor() as usize;
        let fraction = position - base as f64;
        let a = input[base.min(input.len() - 1)] as f64;
        let b = input[(base + 1).min(input.len() - 1)] as f64;
        out.push((a + (b - a) * fraction).round() as i16);
    }
    out
}

/// How many missing chunks may pass before we give up on a chunk and emit silence.
const GAP_TOLERANCE: u32 = 2;

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("bad configuration: {0}")]
    BadConfig(&'static str),
    #[error("not enough shards to reconstruct the chunk")]
    NotEnoughShards,
    #[error("malformed stream frame")]
    BadFrame,
    #[error("chunk crc mismatch")]
    Crc,
    #[error("descriptor error: {0}")]
    Descriptor(String),
    #[error("protocol error: {0}")]
    Proto(#[from] ct_proto::ProtoError),
}

#[derive(Clone, Copy, Debug)]
pub struct StreamConfig {
    pub sample_rate: u32,
    pub shards: u8,
    pub parity: u8,
    pub symbol_size: u16,
    pub fps: u32,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            sample_rate: 8000,
            shards: 3,
            parity: 2,
            symbol_size: 1696,
            fps: 10,
        }
    }
}

impl StreamConfig {
    pub fn preset(name: &str) -> Option<Self> {
        match name {
            "voice-low" => Some(Self {
                sample_rate: 6000,
                ..Self::default()
            }),
            "voice" => Some(Self::default()),
            "wide" => Some(Self {
                sample_rate: 16000,
                ..Self::default()
            }),
            "latency" => Some(Self {
                shards: 2,
                parity: 2,
                ..Self::default()
            }),
            "efficient" => Some(Self {
                shards: 4,
                parity: 2,
                ..Self::default()
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Chunk {
    shards: Vec<Vec<u8>>,
    /// Length of `crc32 ++ adpcm` before zero padding to `k * symbol_size`.
    len: u32,
}

/// Sender side: pre-computes every chunk, exposes an infinite frame sequence.
pub struct StreamEncoder {
    desc: StreamDesc,
    session: u32,
    chunks: Vec<Chunk>,
}

impl StreamEncoder {
    pub fn new(name: &str, pcm: &[i16], cfg: &StreamConfig) -> Result<Self, StreamError> {
        if pcm.is_empty() {
            return Err(StreamError::BadConfig("empty audio"));
        }
        if cfg.shards == 0 || cfg.parity == 0 || cfg.symbol_size == 0 || cfg.fps == 0 {
            return Err(StreamError::BadConfig("bad stream configuration"));
        }
        let k = cfg.shards as usize;
        let r = cfg.parity as usize;
        let t = cfg.symbol_size as usize;
        let capacity = k * t;
        if capacity <= 4 {
            return Err(StreamError::BadConfig("symbol too small"));
        }
        let max_audio = capacity - 4;
        // PCM samples that fit into one chunk. The ADPCM state is reset per chunk so the
        // receiver can decode any chunk in isolation after an erasure.
        let chunk_samples = max_audio * 2;
        let n_chunks = pcm.len().div_ceil(chunk_samples).max(1);
        let codec = RsCodec::new(k, r)?;

        let mut chunks = Vec::with_capacity(n_chunks);
        let mut total_adpcm = 0usize;
        for index in 0..n_chunks {
            let start = index * chunk_samples;
            let end = (start + chunk_samples).min(pcm.len());
            let slice = adpcm::encode(&pcm[start..end]);
            total_adpcm += slice.len();
            let mut payload = Vec::with_capacity(capacity);
            payload.extend_from_slice(&ct_proto::crc::crc32(&slice).to_le_bytes());
            payload.extend_from_slice(&slice);
            payload.resize(capacity, 0);

            let mut shards: Vec<Vec<u8>> = (0..k + r).map(|_| vec![0u8; t]).collect();
            for (shard_index, shard) in shards.iter_mut().enumerate().take(k) {
                shard.copy_from_slice(&payload[shard_index * t..(shard_index + 1) * t]);
            }
            codec.encode_shards(&mut shards)?;
            chunks.push(Chunk {
                shards,
                len: (4 + slice.len()) as u32,
            });
        }

        let chunk_ms = ((max_audio as u64 * 2 * 1000) / cfg.sample_rate as u64) as u32;
        let desc = StreamDesc {
            v: desc::STREAM_MAGIC_VERSION,
            codec: "ima-adpcm".to_string(),
            rate: cfg.sample_rate,
            channels: 1,
            symbol_size: cfg.symbol_size,
            shards: cfg.shards,
            parity: cfg.parity,
            chunk_bytes: max_audio as u32,
            chunk_ms: chunk_ms.max(1),
            total_chunks: n_chunks as u32,
            name: ct_proto::sanitize_name(name),
            fps: cfg.fps,
        };
        desc.validate()?;

        let mut hasher = blake3::Hasher::new();
        hasher.update(desc.name.as_bytes());
        hasher.update(&cfg.sample_rate.to_le_bytes());
        hasher.update(&(total_adpcm as u64).to_le_bytes());
        let digest = hasher.finalize();
        let session = u32::from_le_bytes([
            digest.as_bytes()[0],
            digest.as_bytes()[1],
            digest.as_bytes()[2],
            digest.as_bytes()[3],
        ]);

        Ok(Self {
            desc,
            session,
            chunks,
        })
    }

    pub fn desc(&self) -> &StreamDesc {
        &self.desc
    }

    pub fn session(&self) -> u32 {
        self.session
    }

    pub fn n_chunks(&self) -> u32 {
        self.chunks.len() as u32
    }

    /// Frames in one full pass, including the leading descriptor frame.
    pub fn cycle_len(&self) -> usize {
        1 + self.chunks.len() * self.desc.frames_per_chunk() as usize
    }

    /// Total audio duration of one pass, in milliseconds.
    pub fn audio_ms(&self) -> u64 {
        self.chunks
            .iter()
            .map(|chunk| (chunk.len as u64 - 4) * 2 * 1000 / self.desc.rate as u64)
            .sum()
    }

    pub fn desc_frame(&self) -> Vec<u8> {
        let body = self.desc.encode().unwrap_or_default();
        let header = FrameHeader {
            flags: flags::STREAM_DESC,
            session: self.session,
            frame_index: 0,
            payload_crc: 0,
            transfer_len: body.len() as u64,
            symbol_size: 0,
            k: 0,
            idx: 0,
            r: 0,
        };
        build_frame(&header, &body)
    }

    /// Build the frame for an unbounded display position.
    ///
    /// `seq` grows forever: every `cycle_len` frames the descriptor is repeated and the
    /// chunk index keeps increasing, so a looping player produces one continuous stream
    /// (chunk `n` simply maps back onto the source again).
    pub fn frame(&self, seq: usize) -> Vec<u8> {
        self.frame_at(seq, 0)
    }

    /// Like [`Self::frame`], but the *content* is rotated by `chunk_offset` chunks while
    /// the emitted `chunk_index` keeps growing monotonically.
    ///
    /// This is what the browser sender's progress bar needs: seeking must not rewind the
    /// receiver's playback clock (the receiver derives content time from `chunk_index`),
    /// it only changes which audio is playing at that clock position.
    pub fn frame_at(&self, seq: usize, chunk_offset: u32) -> Vec<u8> {
        let cycle = self.cycle_len();
        let position = seq % cycle;
        if position == 0 {
            return self.desc_frame();
        }
        let pass = seq / cycle;
        let data_index = pass * (cycle - 1) + (position - 1);
        let per_chunk = self.desc.frames_per_chunk() as usize;
        let chunk_global = (data_index / per_chunk) as u32;
        let shard = (data_index % per_chunk) as u8;
        let chunk_count = self.chunks.len() as u64;
        let local = ((chunk_global as u64 + chunk_offset as u64) % chunk_count) as usize;
        let chunk = &self.chunks[local];
        let header = FrameHeader {
            flags: flags::STREAM_DATA,
            session: self.session,
            frame_index: chunk_global,
            payload_crc: 0,
            transfer_len: chunk.len as u64,
            symbol_size: self.desc.symbol_size,
            k: self.desc.shards,
            idx: shard,
            r: self.desc.parity,
        };
        build_frame(&header, &chunk.shards[shard as usize])
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamStats {
    pub shards_ok: u64,
    pub shards_duplicate: u64,
    pub chunks_ok: u64,
    pub chunks_missed: u64,
    pub chunks_crc_fail: u64,
    pub descriptor_versions: u64,
}

#[derive(Debug)]
pub enum FeedOutcome {
    Ignored(&'static str),
    Descriptor(StreamDesc),
    ChunkDecoded(u32),
    NeedDescriptor,
}

struct ChunkState {
    shards: Vec<Option<Vec<u8>>>,
    got: usize,
    len: u32,
}

impl ChunkState {
    fn new(total: usize, len: u32) -> Self {
        Self {
            shards: (0..total).map(|_| None).collect(),
            got: 0,
            len,
        }
    }
}

/// Receiver side: collects shards, rebuilds chunks and hands out ordered PCM.
pub struct StreamDecoder {
    desc: Option<StreamDesc>,
    session: Option<u32>,
    chunks: HashMap<u32, ChunkState>,
    next_emit: Option<u32>,
    pending: BTreeMap<u32, Vec<i16>>,
    ready: Vec<(u32, Vec<i16>)>,
    stats: StreamStats,
}

impl Default for StreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamDecoder {
    pub fn new() -> Self {
        Self {
            desc: None,
            session: None,
            chunks: HashMap::new(),
            next_emit: None,
            pending: BTreeMap::new(),
            ready: Vec::new(),
            stats: StreamStats::default(),
        }
    }

    pub fn desc(&self) -> Option<&StreamDesc> {
        self.desc.as_ref()
    }

    pub fn stats(&self) -> StreamStats {
        self.stats
    }

    pub fn buffered_chunks(&self) -> usize {
        self.pending.len()
    }

    pub fn reset(&mut self) {
        let stats = self.stats;
        *self = Self::new();
        self.stats = stats;
    }

    pub fn feed(&mut self, frame: &[u8]) -> FeedOutcome {
        let (header, body) = match parse_frame(frame) {
            Ok(parsed) => parsed,
            Err(_) => return FeedOutcome::Ignored("invalid frame"),
        };
        if header.kind() == FrameKind::StreamDesc {
            let desc = match StreamDesc::decode(body) {
                Ok(desc) => desc,
                Err(_) => return FeedOutcome::Ignored("bad descriptor"),
            };
            return match &self.desc {
                Some(existing) if existing == &desc => {
                    FeedOutcome::Ignored("descriptor repeat")
                }
                Some(_) => FeedOutcome::Ignored("descriptor changed"),
                None => {
                    self.desc = Some(desc.clone());
                    self.session = Some(header.session);
                    self.stats.descriptor_versions += 1;
                    FeedOutcome::Descriptor(desc)
                }
            };
        }
        if header.kind() != FrameKind::StreamData {
            return FeedOutcome::Ignored("not a stream frame");
        }
        let desc = match self.desc.clone() {
            Some(desc) => desc,
            None => return FeedOutcome::NeedDescriptor,
        };
        if header.k != desc.shards
            || header.r != desc.parity
            || header.symbol_size != desc.symbol_size
        {
            return FeedOutcome::Ignored("stream shape mismatch");
        }
        if let Some(session) = self.session {
            if session != header.session {
                return FeedOutcome::Ignored("stream session mismatch");
            }
        }

        let chunk_index = header.frame_index;
        let shard_index = header.idx as usize;
        let total = desc.frames_per_chunk() as usize;
        if shard_index >= total {
            return FeedOutcome::Ignored("shard index out of range");
        }
        if chunk_index < self.next_emit.unwrap_or(0) {
            return FeedOutcome::Ignored("chunk already played");
        }

        let state = self
            .chunks
            .entry(chunk_index)
            .or_insert_with(|| ChunkState::new(total, header.transfer_len as u32));
        if state.shards[shard_index].is_some() {
            self.stats.shards_duplicate += 1;
            return FeedOutcome::Ignored("duplicate shard");
        }
        state.shards[shard_index] = Some(body.to_vec());
        state.got += 1;
        self.stats.shards_ok += 1;

        if state.got < desc.shards as usize {
            return FeedOutcome::Ignored("waiting for shards");
        }

        // Enough shards: rebuild the chunk.
        let mut state = self
            .chunks
            .remove(&chunk_index)
            .expect("chunk state inserted above");
        let outcome = match rebuild_chunk(&desc, &mut state) {
            Ok(samples) => {
                self.stats.chunks_ok += 1;
                self.pending.insert(chunk_index, samples);
                FeedOutcome::ChunkDecoded(chunk_index)
            }
            Err(_) => {
                self.stats.chunks_crc_fail += 1;
                FeedOutcome::Ignored("chunk corrupt")
            }
        };
        // Bound memory for chunks that can never complete.
        if self.chunks.len() > 32 {
            if let Some(oldest) = self.chunks.keys().copied().min() {
                self.chunks.remove(&oldest);
            }
        }
        self.flush();
        outcome
    }

    fn flush(&mut self) {
        if self.next_emit.is_none() {
            if let Some((&first, _)) = self.pending.iter().next() {
                self.next_emit = Some(first);
            } else {
                return;
            }
        }
        loop {
            let next = self.next_emit.expect("initialized above");
            if let Some(samples) = self.pending.remove(&next) {
                self.ready.push((next, samples));
                self.next_emit = Some(next.saturating_add(1));
                continue;
            }
            let max_pending = match self.pending.keys().next_back() {
                Some(&max) => max,
                None => break,
            };
            if max_pending > next.saturating_add(GAP_TOLERANCE) {
                // This chunk is not coming: emit an empty marker so the player knows the
                // timeline moved on instead of silently drifting.
                self.ready.push((next, Vec::new()));
                self.stats.chunks_missed += 1;
                self.next_emit = Some(next.saturating_add(1));
                continue;
            }
            break;
        }
    }

    /// Drain PCM chunks in playback order. An empty sample vector marks a lost chunk
    /// (the player must skip `chunk_ms` of audio there).
    pub fn take_ready(&mut self) -> Vec<(u32, Vec<i16>)> {
        std::mem::take(&mut self.ready)
    }
}

fn rebuild_chunk(desc: &StreamDesc, state: &mut ChunkState) -> Result<Vec<i16>, StreamError> {
    let k = desc.shards as usize;
    let t = desc.symbol_size as usize;
    let codec = RsCodec::new(k, desc.parity as usize)?;
    codec.reconstruct(&mut state.shards, t)?;
    let mut payload = Vec::with_capacity(k * t);
    for shard in state.shards.iter().take(k) {
        payload.extend_from_slice(shard.as_ref().ok_or(StreamError::NotEnoughShards)?);
    }
    let len = state.len as usize;
    if len < 4 || len > payload.len() {
        return Err(StreamError::BadFrame);
    }
    let crc = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let adpcm = &payload[4..len];
    if ct_proto::crc::crc32(adpcm) != crc {
        return Err(StreamError::Crc);
    }
    Ok(adpcm::decode(adpcm))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(seconds: f32, rate: u32) -> Vec<i16> {
        let count = (seconds * rate as f32) as usize;
        (0..count)
            .map(|i| {
                let t = i as f32 / rate as f32;
                (12000.0 * (2.0 * std::f32::consts::PI * 330.0 * t).sin()) as i16
            })
            .collect()
    }

    fn config() -> StreamConfig {
        StreamConfig {
            sample_rate: 8000,
            shards: 3,
            parity: 2,
            symbol_size: 512,
            fps: 10,
        }
    }

    #[test]
    fn encode_decode_stream_in_order() {
        let source = pcm(2.0, 8000);
        let encoder = StreamEncoder::new("tone.wav", &source, &config()).unwrap();
        assert!(encoder.n_chunks() >= 2);

        let mut decoder = StreamDecoder::new();
        let mut saw_desc = false;
        let mut total_samples = 0usize;
        let mut last_index = None;
        for seq in 0..encoder.cycle_len() {
            match decoder.feed(&encoder.frame(seq)) {
                FeedOutcome::Descriptor(_) => saw_desc = true,
                _ => {}
            }
            for (index, samples) in decoder.take_ready() {
                assert!(!samples.is_empty(), "no gap expected in a clean stream");
                if let Some(prev) = last_index {
                    assert_eq!(index, prev + 1);
                }
                last_index = Some(index);
                total_samples += samples.len();
            }
        }
        assert!(saw_desc);
        let adpcm_len = adpcm::encode(&source).len();
        assert_eq!(total_samples, adpcm_len * 2);
    }

    #[test]
    fn survives_two_lost_shards_per_chunk() {
        let source = pcm(1.5, 8000);
        let encoder = StreamEncoder::new("tone.wav", &source, &config()).unwrap();
        let mut decoder = StreamDecoder::new();
        let per_chunk = encoder.desc().frames_per_chunk() as usize;
        let mut decoded = 0usize;
        for seq in 0..encoder.cycle_len() {
            if seq == 0 {
                decoder.feed(&encoder.frame(0));
                continue;
            }
            let slot = (seq - 1) % per_chunk;
            // Drop the last two shards of every chunk: still within the parity budget.
            if slot >= per_chunk - 2 {
                continue;
            }
            decoder.feed(&encoder.frame(seq));
            decoded += decoder.take_ready().len();
        }
        assert_eq!(decoded as u32, encoder.n_chunks());
    }

    #[test]
    fn lost_chunks_become_gap_markers() {
        let source = pcm(3.0, 8000);
        let encoder = StreamEncoder::new("tone.wav", &source, &config()).unwrap();
        let mut decoder = StreamDecoder::new();
        for seq in 0..encoder.cycle_len() {
            if seq == 0 {
                decoder.feed(&encoder.frame(0));
                continue;
            }
            // Entirely drop the second chunk (all of its shards).
            let per_chunk = encoder.desc().frames_per_chunk() as usize;
            let chunk = (seq - 1) / per_chunk;
            if chunk == 1 {
                continue;
            }
            decoder.feed(&encoder.frame(seq));
        }
        let ready = decoder.take_ready();
        assert!(ready.iter().any(|(_, samples)| samples.is_empty()));
        // Timeline is monotonic even with a missing chunk.
        let mut previous = None;
        for (index, _) in ready {
            if let Some(prev) = previous {
                assert!(index > prev);
            }
            previous = Some(index);
        }
        assert!(decoder.stats().chunks_missed >= 1);
    }

    #[test]
    fn ignores_other_traffic() {
        let mut decoder = StreamDecoder::new();
        assert!(matches!(
            decoder.feed(b"garbage garbage garbage"),
            FeedOutcome::Ignored(_)
        ));
        assert!(matches!(
            decoder.feed(&vec![0u8; 64]),
            FeedOutcome::Ignored(_)
        ));
    }
}

#[cfg(test)]



#[cfg(test)]
mod waveform_checks {
    use super::*;

    fn sine_pcm(rate: u32, seconds: f32, freq: f32) -> Vec<i16> {
        let count = (rate as f32 * seconds) as usize;
        (0..count)
            .map(|i| {
                (12000.0 * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()) as i16
            })
            .collect()
    }

    fn snr_db(a: &[i16], b: &[i16]) -> f64 {
        let n = a.len().min(b.len());
        let mut signal = 0.0f64;
        let mut noise = 0.0f64;
        for i in 0..n {
            let x = a[i] as f64;
            let y = b[i] as f64;
            signal += x * x;
            noise += (x - y) * (x - y);
        }
        10.0 * (signal / noise.max(1.0)).log10()
    }

    fn config() -> StreamConfig {
        StreamConfig {
            sample_rate: 8000,
            shards: 3,
            parity: 2,
            symbol_size: 512,
            fps: 10,
        }
    }

    #[test]
    fn stream_preserves_waveform() {
        let cfg = config();
        let source = sine_pcm(8000, 2.0, 523.25);
        let encoder = StreamEncoder::new("tone", &source, &cfg).unwrap();
        let mut decoder = StreamDecoder::new();
        let mut out: Vec<i16> = Vec::new();
        for seq in 0..encoder.cycle_len() {
            decoder.feed(&encoder.frame(seq));
            for (_index, samples) in decoder.take_ready() {
                out.extend_from_slice(&samples);
            }
        }
        assert_eq!(out.len(), source.len());
        let snr = snr_db(&source, &out);
        assert!(snr > 15.0, "waveform SNR too low after chunking: {snr:.1} dB");
    }

    #[test]
    fn lost_chunk_does_not_shift_later_audio() {
        let cfg = config();
        let source = sine_pcm(8000, 2.0, 523.25);
        let encoder = StreamEncoder::new("tone", &source, &cfg).unwrap();
        let per_chunk = encoder.desc().frames_per_chunk() as usize;
        let mut decoder = StreamDecoder::new();
        let mut out: Vec<i16> = Vec::new();
        let mut gap_markers = 0;
        for seq in 0..encoder.cycle_len() {
            if seq == 0 {
                decoder.feed(&encoder.frame(0));
                continue;
            }
            let chunk = (seq - 1) / per_chunk;
            if chunk == 1 {
                continue; // drop the whole second chunk
            }
            decoder.feed(&encoder.frame(seq));
            for (_index, samples) in decoder.take_ready() {
                if samples.is_empty() {
                    gap_markers += 1;
                    out.extend(std::iter::repeat_n(0i16, 3064));
                } else {
                    out.extend_from_slice(&samples);
                }
            }
        }
        assert!(gap_markers >= 1, "expected a gap marker for the lost chunk");
        // The audio after the gap must still line up with the source.
        let tail = &out[out.len() - 4000..];
        let expected = &source[source.len() - 4000..];
        let snr = snr_db(expected, tail);
        assert!(snr > 12.0, "audio after a lost chunk is misaligned: {snr:.1} dB");
    }
}

#[cfg(test)]
mod sender_support_tests {
    use super::*;

    fn sine(rate: u32, seconds: f32, freq: f32) -> Vec<i16> {
        let count = (rate as f32 * seconds) as usize;
        (0..count)
            .map(|i| {
                (9000.0 * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()) as i16
            })
            .collect()
    }

    fn config() -> StreamConfig {
        StreamConfig {
            sample_rate: 8000,
            shards: 3,
            parity: 2,
            symbol_size: 512,
            fps: 10,
        }
    }

    #[test]
    fn frame_at_rotates_content_but_keeps_monotonic_index() {
        let pcm = sine(8000, 2.0, 440.0);
        let encoder = StreamEncoder::new("tone", &pcm, &config()).unwrap();
        assert!(encoder.n_chunks() >= 3);
        let per_chunk = encoder.desc().frames_per_chunk() as usize;

        // First data frame (seq 1) is chunk 0, shard 0.
        let plain = encoder.frame_at(1, 0);
        let offset = encoder.frame_at(1, 1);
        let (plain_header, plain_body) = ct_proto::parse_frame(&plain).unwrap();
        let (offset_header, offset_body) = ct_proto::parse_frame(&offset).unwrap();

        assert_eq!(plain_header.frame_index, offset_header.frame_index);
        assert_eq!(offset_header.frame_index, 0);
        assert_ne!(plain_body, offset_body, "offset must change the chunk content");

        // The rotated frame equals the frame of the next chunk from a plain stream.
        let next_chunk_first = encoder.frame_at(1 + per_chunk, 0);
        let (_, next_body) = ct_proto::parse_frame(&next_chunk_first).unwrap();
        assert_eq!(offset_body, next_body);

        // The descriptor frame is unaffected by the offset.
        assert_eq!(encoder.frame_at(0, 0), encoder.frame_at(0, 5));
    }

    #[test]
    fn offset_frame_sequence_still_decodes() {
        let pcm = sine(8000, 2.0, 523.25);
        let encoder = StreamEncoder::new("tone", &pcm, &config()).unwrap();
        let mut decoder = StreamDecoder::new();
        // Play two full cycles, with the content rotated by one chunk: the decoder must
        // still produce ordered PCM (it only looks at chunk_index, not at content).
        for seq in 0..encoder.cycle_len() * 2 {
            decoder.feed(&encoder.frame_at(seq, 1));
        }
        let ready = decoder.take_ready();
        assert!(!ready.is_empty());
        let mut previous = None;
        for (index, samples) in ready {
            if let Some(prev) = previous {
                assert!(index > prev);
            }
            assert!(!samples.is_empty());
            previous = Some(index);
        }
    }

    #[test]
    fn resample_keeps_duration_and_is_noop_for_same_rate() {
        let input = sine(48_000, 0.5, 440.0);
        let out = resample(&input, 48_000, 8_000);
        assert!((out.len() as i64 - 4000).abs() <= 2, "len={}", out.len());
        assert!(out.iter().any(|&s| s != 0));
        assert_eq!(resample(&input, 48_000, 48_000), input);
        assert!(resample(&[], 48000, 8000).is_empty());
    }
}
