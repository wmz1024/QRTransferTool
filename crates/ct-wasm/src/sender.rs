//! Browser side encoders: everything needed by the static sender page.
//!
//! The GitHub Pages deployment has no server, so the "sender" is a browser tab that
//! turns a file (or audio decoded by the browser) into QR frames locally:
//!
//! * [`WasmFileSender`] – bulk profile, same frame format as `ct send --play`.
//! * [`WasmAudioSender`] – audio profile, same frame format as `ct stream`.
//!
//! Both expose the rendered frame as a *module resolution* grayscale buffer
//! (`luma()` + `side()`): one byte per QR module including the quiet zone. The page
//! expands it into an `ImageData` and lets CSS scale it up with
//! `image-rendering: pixelated`, which is both crisp and far cheaper than encoding PNGs.
//!
//! Errors are returned as `String` (wasm-bindgen turns them into thrown JavaScript
//! exceptions) rather than `JsValue`, which keeps the whole module testable on the host
//! target where `JsValue` does not exist.

use std::collections::HashMap;

use ct_proto::{BulkEncoder, FRAME_OVERHEAD};
use ct_qr::QrOptions;
use ct_stream::{StreamConfig, StreamEncoder};
use serde_json::json;
use wasm_bindgen::prelude::*;

/// File mode is limited to the same payload size as the CLI.
const MAX_FILE_BYTES: usize = 1 << 20;

/// Sanity bound for the PCM handed over by the browser (10 minutes at 48 kHz).
const MAX_PCM_SAMPLES: usize = 48_000 * 600;

/// How many rendered frames the audio sender keeps cached.
///
/// A looping stream replays the same frames forever, so after the first pass almost
/// every frame is a cache hit. The cap keeps memory around 6 MiB (320 x ~21 KiB).
const FRAME_CACHE_LIMIT: usize = 320;

fn qr_for_profile(profile: &str) -> Result<QrOptions, String> {
    let mut options = match profile {
        "print" => QrOptions::print(),
        "screen" => QrOptions::screen(),
        "robust" => QrOptions::robust(),
        other => {
            return Err(format!(
                "未知 profile `{other}`（可选 print | screen | robust）"
            ))
        }
    };
    // Render at module resolution; the page scales the canvas with CSS.
    options.module_px = 1;
    Ok(options)
}

fn audio_qr_options() -> QrOptions {
    let mut options = QrOptions::screen();
    options.module_px = 1;
    options
}

/// Symbol size that exactly fills a QR code of the given profile.
fn symbol_size_for(qr: &QrOptions) -> u16 {
    let capacity = ct_qr::payload_capacity(qr.max_version, qr.ecc);
    (capacity.saturating_sub(FRAME_OVERHEAD)).max(64) as u16
}

fn render_luma(frame: &[u8], qr: &QrOptions) -> Result<(Vec<u8>, u32), String> {
    let image = ct_qr::render(frame, qr).map_err(|err| err.to_string())?;
    let side = image.width();
    Ok((image.into_raw(), side))
}

/// Encodes a file into the bulk (fountain coded) frame sequence.
#[wasm_bindgen]
pub struct WasmFileSender {
    encoder: BulkEncoder,
    qr: QrOptions,
    name: String,
    size: usize,
    profile: String,
    compressed: bool,
    luma: Vec<u8>,
    side: u32,
}

#[wasm_bindgen]
impl WasmFileSender {
    #[wasm_bindgen(constructor)]
    pub fn new(data: &[u8], name: &str, profile: &str) -> Result<WasmFileSender, String> {
        if data.is_empty() {
            return Err("文件为空，没有可传输的内容".to_string());
        }
        if data.len() > MAX_FILE_BYTES {
            return Err(format!(
                "文件 {} 字节超过上限 {} 字节",
                data.len(),
                MAX_FILE_BYTES
            ));
        }
        let qr = qr_for_profile(profile)?;
        let symbol_size = symbol_size_for(&qr);
        let container = ct_proto::seal(name, data, true);
        let compressed = ct_proto::open(&container)
            .map(|(meta, _)| meta.compression == "gzip")
            .unwrap_or(false);
        let encoder =
            BulkEncoder::new(&container, symbol_size).map_err(|err| err.to_string())?;
        Ok(Self {
            encoder,
            qr,
            name: ct_proto::sanitize_name(name),
            size: data.len(),
            profile: profile.to_string(),
            compressed,
            luma: Vec::new(),
            side: 0,
        })
    }

    /// Total number of distinct frames (the fountain code emits 40% repair symbols).
    pub fn frame_count(&self) -> u32 {
        self.encoder.len() as u32
    }

    pub fn session(&self) -> u32 {
        self.encoder.session()
    }

    /// Render frame `seq` into the internal luma buffer.
    pub fn render(&mut self, seq: u32) -> Result<(), String> {
        let frame = self
            .encoder
            .frames()
            .get(seq as usize)
            .ok_or_else(|| "帧序号越界".to_string())?;
        let (luma, side) = render_luma(frame, &self.qr)?;
        self.luma = luma;
        self.side = side;
        Ok(())
    }

    /// Grayscale pixels of the last rendered frame (`side * side` bytes, 0 or 255).
    pub fn luma(&self) -> Vec<u8> {
        self.luma.clone()
    }

    /// Side length of the last rendered frame in pixels (= QR modules including quiet zone).
    pub fn side(&self) -> u32 {
        self.side
    }

    pub fn info(&self) -> String {
        json!({
            "mode": "file",
            "name": self.name,
            "size": self.size,
            "frames": self.encoder.len(),
            "session": self.encoder.session(),
            "symbol_size": self.encoder.symbol_size(),
            "blocks": self.encoder.blocks(),
            "source_symbols": self.encoder.source_symbols(),
            "profile": self.profile,
            "compressed": self.compressed,
            "max_bytes": MAX_FILE_BYTES,
        })
        .to_string()
    }
}

/// Encodes browser decoded PCM into the audio stream frame sequence.
#[wasm_bindgen]
pub struct WasmAudioSender {
    encoder: StreamEncoder,
    preset: String,
    qr: QrOptions,
    /// Content rotation, in chunks. `chunk_index` in the frames stays monotonic.
    offset_chunks: u32,
    /// Rendered luma frames keyed by `seq % cycle_len` (cleared on seek).
    cache: HashMap<usize, (Vec<u8>, u32)>,
    luma: Vec<u8>,
    side: u32,
    input_rate: u32,
    input_samples: usize,
}

#[wasm_bindgen]
impl WasmAudioSender {
    /// `pcm` is mono float in `[-1, 1]` at `sample_rate`; the browser resamples to 8 kHz
    /// first when it can, otherwise Rust re-samples here.
    #[wasm_bindgen(constructor)]
    pub fn new(
        pcm: &[f32],
        sample_rate: u32,
        preset: &str,
        name: &str,
    ) -> Result<WasmAudioSender, String> {
        if pcm.is_empty() {
            return Err("音频为空".to_string());
        }
        if pcm.len() > MAX_PCM_SAMPLES {
            return Err("音频太长（上限约 10 分钟）".to_string());
        }
        if !(4000..=192_000).contains(&sample_rate) {
            return Err("采样率超出范围".to_string());
        }
        let config = StreamConfig::preset(preset).ok_or_else(|| {
            format!("未知 preset `{preset}`（可选 voice-low | voice | wide | latency | efficient）")
        })?;

        let pcm16: Vec<i16> = pcm
            .iter()
            .map(|sample| (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect();
        let resampled = ct_stream::resample(&pcm16, sample_rate, config.sample_rate);
        let encoder = StreamEncoder::new(name, &resampled, &config)
            .map_err(|err| err.to_string())?;

        Ok(Self {
            encoder,
            preset: preset.to_string(),
            qr: audio_qr_options(),
            offset_chunks: 0,
            cache: HashMap::new(),
            luma: Vec::new(),
            side: 0,
            input_rate: sample_rate,
            input_samples: pcm.len(),
        })
    }

    /// Jump to `ms` of content. Only the content rotation changes; frame indices keep
    /// growing so the receiver's playback clock never rewinds.
    pub fn seek_ms(&mut self, ms: u32) {
        let chunk_ms = self.encoder.desc().chunk_ms.max(1);
        let total = self.encoder.n_chunks().max(1);
        self.offset_chunks = (ms / chunk_ms) % total;
        self.cache.clear();
    }

    /// Render the frame at unbounded display position `seq`.
    pub fn render(&mut self, seq: u32) -> Result<(), String> {
        let cycle = self.encoder.cycle_len();
        if cycle == 0 {
            return Err("音频流没有帧".to_string());
        }
        let key = (seq as usize) % cycle;
        if let Some((luma, side)) = self.cache.get(&key) {
            self.luma = luma.clone();
            self.side = *side;
            return Ok(());
        }
        let frame = self.encoder.frame_at(seq as usize, self.offset_chunks);
        let (luma, side) = render_luma(&frame, &self.qr)?;
        if self.cache.len() >= FRAME_CACHE_LIMIT {
            self.cache.clear();
        }
        self.cache.insert(key, (luma.clone(), side));
        self.luma = luma;
        self.side = side;
        Ok(())
    }

    pub fn luma(&self) -> Vec<u8> {
        self.luma.clone()
    }

    pub fn side(&self) -> u32 {
        self.side
    }

    pub fn info(&self) -> String {
        let desc = self.encoder.desc();
        json!({
            "mode": "audio",
            "name": desc.name,
            "duration_ms": self.encoder.audio_ms(),
            "chunk_ms": desc.chunk_ms,
            "total_chunks": desc.total_chunks,
            "frames_per_chunk": desc.frames_per_chunk(),
            "cycle_len": self.encoder.cycle_len(),
            "fps": desc.fps,
            "rate": desc.rate,
            "preset": self.preset,
            "shards": desc.shards,
            "parity": desc.parity,
            "symbol_size": desc.symbol_size,
            "chunk_bytes": desc.chunk_bytes,
            "required_goodput": desc.required_goodput(),
            "audio_bytes_per_second": desc.audio_bytes_per_second(),
            "input_rate": self.input_rate,
            "input_samples": self.input_samples,
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{WasmAudioReceiver, WasmReceiver};

    /// Expand a module resolution luma buffer to the RGBA image a camera frame would
    /// look like, with `scale` pixels per module.
    fn luma_to_rgba(luma: &[u8], side: u32, scale: u32) -> (Vec<u8>, u32, u32) {
        let wide = side * scale;
        let mut rgba = Vec::with_capacity((wide * wide * 4) as usize);
        for y in 0..wide {
            for x in 0..wide {
                let value = luma[((y / scale) * side + (x / scale)) as usize];
                rgba.extend_from_slice(&[value, value, value, 255]);
            }
        }
        (rgba, wide, wide)
    }

    fn parse_json(text: &str) -> serde_json::Value {
        serde_json::from_str(text).expect("valid JSON")
    }

    #[test]
    fn file_sender_roundtrips_through_receiver() {
        let data: Vec<u8> = (0..4096u32).map(|i| (i * 37 % 251) as u8).collect();
        let mut sender = WasmFileSender::new(&data, "browser.bin", "screen").expect("sender");
        let info = parse_json(&sender.info());
        assert_eq!(info["mode"], "file");
        assert_eq!(info["size"], 4096);
        let frames = sender.frame_count();
        assert!(frames > 0);

        let mut receiver = WasmReceiver::new();
        let mut done = false;
        for seq in 0..frames {
            sender.render(seq).expect("render");
            let (rgba, width, height) = luma_to_rgba(&sender.luma(), sender.side(), 3);
            let status = parse_json(&receiver.feed_rgba(&rgba, width, height));
            if status["state"] == "done" {
                done = true;
                break;
            }
        }
        assert!(done, "receiver never completed");
        let decoded = receiver.take_file().expect("file decoded");
        assert_eq!(decoded, data);
        assert_eq!(receiver.filename().as_deref(), Some("browser.bin"));
    }

    #[test]
    fn file_sender_rejects_bad_input() {
        assert!(WasmFileSender::new(&[], "empty.bin", "screen").is_err());
        let big = vec![0u8; MAX_FILE_BYTES + 1];
        assert!(WasmFileSender::new(&big, "big.bin", "screen").is_err());
        assert!(WasmFileSender::new(&[1, 2, 3], "a.bin", "nope").is_err());
    }

    fn sine(rate: u32, seconds: f32, freq: f32) -> Vec<f32> {
        let count = (rate as f32 * seconds) as usize;
        (0..count)
            .map(|i| {
                (0.4 * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()) as f32
            })
            .collect()
    }

    #[test]
    fn audio_sender_roundtrips_through_receiver() {
        let pcm = sine(8000, 2.0, 523.25);
        let mut sender = WasmAudioSender::new(&pcm, 8000, "voice", "browser.wav").expect("sender");
        let info = parse_json(&sender.info());
        assert_eq!(info["mode"], "audio");
        assert_eq!(info["rate"], 8000);
        let cycle = info["cycle_len"].as_u64().unwrap() as u32;
        assert!(cycle > 1);
        let duration_ms = info["duration_ms"].as_u64().unwrap();
        assert!(duration_ms >= 1800, "duration {duration_ms}");

        let mut receiver = WasmAudioReceiver::new();
        let mut samples = 0usize;
        let mut descriptor_seen = false;
        for seq in 0..cycle {
            sender.render(seq).expect("render");
            let (rgba, width, height) = luma_to_rgba(&sender.luma(), sender.side(), 3);
            let status = parse_json(&receiver.feed_rgba(&rgba, width, height));
            if status["state"] == "descriptor" {
                descriptor_seen = true;
            }
            samples += receiver.take_pcm().len();
        }
        assert!(descriptor_seen, "descriptor frame not decoded");
        // 2 s at 8 kHz, 4 bit ADPCM -> 8000 bytes -> 16000 samples.
        assert!(samples >= 15_000, "decoded only {samples} samples");
    }

    #[test]
    fn audio_seek_changes_content_but_keeps_index() {
        let pcm = sine(8000, 3.0, 440.0);
        let mut sender = WasmAudioSender::new(&pcm, 8000, "voice", "seek.wav").expect("sender");
        sender.render(1).expect("render");
        let before = sender.luma().clone();
        sender.seek_ms(1500);
        sender.render(1).expect("render");
        let after = sender.luma().clone();
        assert_ne!(before, after, "seek must change the rendered content");

        // The frame index the receiver sees is still monotonic (offset only rotates content).
        let chunk_ms = sender.encoder.desc().chunk_ms;
        assert!(chunk_ms > 0);
        let frame = sender.encoder.frame_at(1, sender.offset_chunks);
        let (header, _) = ct_proto::parse_frame(&frame).expect("frame");
        assert_eq!(header.frame_index, 0);
        let later = sender
            .encoder
            .frame_at(sender.encoder.cycle_len() + 1, sender.offset_chunks);
        let (later_header, _) = ct_proto::parse_frame(&later).expect("frame");
        assert!(later_header.frame_index > header.frame_index);
    }

    #[test]
    fn audio_sender_rejects_bad_input() {
        assert!(WasmAudioSender::new(&[], 8000, "voice", "a.wav").is_err());
        assert!(WasmAudioSender::new(&[0.0], 8000, "nope", "a.wav").is_err());
        assert!(WasmAudioSender::new(&[0.0], 100, "voice", "a.wav").is_err());
    }

    #[test]
    fn render_out_of_range_fails_cleanly() {
        let data = vec![7u8; 256];
        let mut sender = WasmFileSender::new(&data, "x.bin", "screen").expect("sender");
        assert!(sender.render(sender.frame_count() + 10).is_err());
    }
}
