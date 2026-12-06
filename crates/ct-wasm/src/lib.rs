//! WebAssembly bindings for the browser pages.
//!
//! Two independent decoders are exposed:
//!
//! * [`WasmReceiver`] – bulk file profile (`ct send`), fountain coded frames.
//! * [`WasmAudioReceiver`] – audio stream profile (`ct stream`), Reed-Solomon chunks.
//!
//! Both take RGBA frames straight from a canvas (`feed_rgba`) and return small JSON
//! status strings, so the JavaScript side stays trivial and no serde adapter is needed.
//!
//! The [`sender`] module adds the encoder side used by the static GitHub Pages sender
//! page (no server involved: the browser encodes the file or audio locally).
//!
//! The heavy lifting (QR detection, fountain / erasure decoding, container validation)
//! is shared with the native crates.  Everything here is deliberately panic free: a
//! camera frame is untrusted input, so every length is validated and every failure is
//! reported as an `"error"` field in the returned JSON instead of an abort.

pub mod sender;

use ct_proto::{FeedResult, Session};
use ct_stream::{FeedOutcome, StreamDecoder, StreamDesc};
use image::GrayImage;
use serde_json::{json, Value};
use wasm_bindgen::prelude::*;

/// Hard limit on the camera frame size (each side) accepted by [`rgba_to_gray`].
///
/// The browser page scales frames down to 1280 px, so this only guards against
/// obviously bogus arguments that would otherwise allocate gigabytes.
const MAX_FRAME_SIDE: u32 = 8192;

/// Rec. 601 luma weights rounded to integers: `0.299 R + 0.587 G + 0.114 B`.
///
/// Integer arithmetic keeps the conversion deterministic across wasm and native
/// targets (and a bit faster than f32 in the hot loop).
#[inline]
fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((299 * r as u32 + 587 * g as u32 + 114 * b as u32 + 500) / 1000) as u8
}

/// Convert an RGBA buffer (as returned by `CanvasRenderingContext2D.getImageData`) to
/// the grayscale image expected by [`ct_qr::decode_all`].
///
/// Returns `Err` with a human readable reason when the dimensions and buffer length do
/// not match or when the frame is unreasonably large.  Extra bytes at the end are
/// ignored, so a padded buffer is accepted.
fn rgba_to_gray(data: &[u8], width: u32, height: u32) -> Result<GrayImage, &'static str> {
    if width == 0 || height == 0 {
        return Err("empty frame");
    }
    if width > MAX_FRAME_SIDE || height > MAX_FRAME_SIDE {
        return Err("frame dimensions out of range");
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or("frame dimensions out of range")?;
    let needed = pixels
        .checked_mul(4)
        .ok_or("frame dimensions out of range")?;
    if data.len() < needed {
        return Err("rgba buffer shorter than width * height * 4");
    }
    let mut gray = vec![0u8; pixels];
    for (pixel, src) in gray.iter_mut().zip(data.chunks_exact(4)) {
        *pixel = luma(src[0], src[1], src[2]);
    }
    GrayImage::from_raw(width, height, gray).ok_or("frame buffer size mismatch")
}

fn initial_file_status() -> String {
    json!({
        "state": "progress",
        "received": 0,
        "needed": 0,
        "ratio": 0.0,
        "frames": 0,
        "codes": 0,
        "ignored": 0,
        "total_codes": 0,
        "total_ignored": 0,
        "session": 0,
        "blocks": 0,
    })
    .to_string()
}

/// Decode a camera frame with a cheap, phone friendly strategy.
///
/// A hand held phone rarely fills the frame with the code, and the receiver page
/// downscales the camera to 1280 px, so a full screen QR can end up at 2-3 pixels per
/// module where the fast decoder gives up. Therefore:
///
/// 1. `quirc` on the full frame (fast, ~25 ms per 1160² frame);
/// 2. `quirc` on two centred crops (about 1/4 and 1/12 of the area) - that doubles /
///    quadruples the effective pixels per module and is still cheap;
/// 3. only when `thorough` is set, the slower `rqrr` fallback on the full frame.
///
/// `thorough` is rate limited by the caller so a slow phone does not spend its whole
/// frame budget in the fallback decoder.
fn decode_camera_frame(img: &GrayImage, thorough: bool) -> Vec<Vec<u8>> {
    let fast = ct_qr::decode_fast(img);
    if !fast.is_empty() {
        return fast;
    }
    let (width, height) = (img.width(), img.height());
    for ratio in [0.5f32, 0.28f32] {
        let crop_w = (width as f32 * ratio).round() as u32;
        let crop_h = (height as f32 * ratio).round() as u32;
        if crop_w < 120 || crop_h < 120 {
            continue;
        }
        let x = (width - crop_w) / 2;
        let y = (height - crop_h) / 2;
        let crop = image::imageops::crop_imm(img, x, y, crop_w, crop_h).to_image();
        let found = ct_qr::decode_fast(&crop);
        if !found.is_empty() {
            return found;
        }
    }
    if thorough {
        return ct_qr::decode_thorough(img);
    }
    Vec::new()
}

/// Receives a fountain coded file (`ct send <file> --play`).
#[wasm_bindgen]
pub struct WasmReceiver {
    session: Session,
    /// Number of `feed_rgba` calls (camera frames processed).
    frames: u64,
    /// QR payloads decoded over the whole transfer.
    codes_total: u64,
    /// QR payloads that the session ignored over the whole transfer.
    ignored_total: u64,
    name: Option<String>,
    size: u64,
    /// Set once the container has been rebuilt and validated; taken by `take_file`.
    data: Option<Vec<u8>>,
    /// Latest status JSON, returned verbatim by `progress()`.
    last: String,
}

#[wasm_bindgen]
impl WasmReceiver {
    #[wasm_bindgen(constructor)]
    pub fn new() -> WasmReceiver {
        WasmReceiver {
            session: Session::new(),
            frames: 0,
            codes_total: 0,
            ignored_total: 0,
            name: None,
            size: 0,
            data: None,
            last: initial_file_status(),
        }
    }

    /// Feed one RGBA frame. Returns a JSON status object:
    ///
    /// ```json
    /// {"state":"progress|done","received":3,"needed":11,"ratio":0.27,
    ///  "frames":42,"codes":1,"ignored":0,"total_codes":5,"total_ignored":2,
    ///  "session":123,"blocks":1,
    ///  "file":{"name":"a.bin","size":1234}}
    /// ```
    ///
    /// `file` is present only once `state` is `"done"`.  `codes` / `ignored` count the
    /// QR payloads of *this* call; `total_codes` / `total_ignored` are running totals.
    /// An optional `"error"` string describes a rejected frame (never thrown).
    pub fn feed_rgba(&mut self, data: &[u8], width: u32, height: u32) -> String {
        self.frames += 1;
        let gray = match rgba_to_gray(data, width, height) {
            Ok(gray) => gray,
            Err(reason) => {
                let status = file_status_json(self, 0, 0, Some(reason));
                self.last = status;
                return self.last.clone();
            }
        };
        // Rate limit the slow fallback so a slow phone still decodes most frames.
        let thorough = self.frames % 2 == 0;
        let payloads = decode_camera_frame(&gray, thorough);
        self.absorb_payloads(&payloads)
    }

    /// Feed already extracted QR payloads instead of an image.
    ///
    /// Platform barcode scanners (the Web `BarcodeDetector` on Android Chrome, ML Kit in
    /// the native app) decode the QR code themselves with the OS/hardware pipeline and
    /// hand out the raw bytes; this method runs the transfer protocol on top of them.
    pub fn feed_payload(&mut self, payload: &[u8]) -> String {
        self.frames += 1;
        self.absorb_payloads(&[payload.to_vec()])
    }

    fn absorb_payloads(&mut self, payloads: &[Vec<u8>]) -> String {
        let call_codes = payloads.len();
        self.codes_total += call_codes as u64;

        let mut call_ignored = 0usize;
        let mut error: Option<String> = None;
        if self.data.is_none() {
            for payload in payloads {
                match self.session.feed(payload) {
                    FeedResult::Ignored(_) => call_ignored += 1,
                    FeedResult::Accepted(_) => {}
                    FeedResult::Complete(container) => {
                        match ct_proto::open(&container) {
                            Ok((meta, bytes)) => {
                                self.name = Some(meta.name);
                                self.size = meta.size;
                                self.data = Some(bytes);
                            }
                            Err(err) => error = Some(format!("container rejected: {err}")),
                        }
                        // `Session` is terminal after `Complete`; ignore the rest of this
                        // frame so the counters stay consistent.
                        break;
                    }
                }
            }
        } else {
            call_ignored = call_codes;
        }
        self.ignored_total += call_ignored as u64;

        let status = file_status_json(self, call_codes, call_ignored, error.as_deref());
        self.last = status.clone();
        status
    }

    /// Latest status JSON (same shape as [`Self::feed_rgba`]'s return value).
    pub fn progress(&self) -> String {
        self.last.clone()
    }

    /// File name advertised by the sender, available once the transfer completed.
    pub fn filename(&self) -> Option<String> {
        self.name.clone()
    }

    /// Take the reconstructed file bytes. Returns `None` when nothing (or nothing new)
    /// has been decoded yet.
    pub fn take_file(&mut self) -> Option<Vec<u8>> {
        self.data.take()
    }

    /// Drop the current session and start over (e.g. a different sender).
    pub fn reset(&mut self) {
        *self = WasmReceiver::new();
    }
}

fn file_status_json(
    receiver: &WasmReceiver,
    call_codes: usize,
    call_ignored: usize,
    error: Option<&str>,
) -> String {
    let progress = receiver.session.progress();
    let done = receiver.data.is_some();
    let mut status = json!({
        "state": if done { "done" } else { "progress" },
        "received": progress.received,
        "needed": progress.needed,
        "ratio": if done { 1.0f32 } else { progress.ratio() },
        "frames": receiver.frames,
        "codes": call_codes,
        "ignored": call_ignored,
        "total_codes": receiver.codes_total,
        "total_ignored": receiver.ignored_total,
        "session": progress.session,
        "blocks": progress.blocks,
    });
    if done {
        status["file"] = json!({
            "name": receiver
                .name
                .clone()
                .unwrap_or_else(|| "received.bin".to_string()),
            "size": receiver.size,
        });
    }
    if let Some(error) = error {
        status["error"] = Value::String(error.to_string());
    }
    status.to_string()
}

fn initial_audio_status() -> String {
    json!({
        "state": "progress",
        "has_descriptor": false,
        "rate": 0,
        "chunk_ms": 0,
        "desc": Value::Null,
        "frames": 0,
        "codes": 0,
        "ignored": 0,
        "chunks_ready": 0,
        "samples_ready": 0,
        "stats": {
            "shards_ok": 0,
            "shards_duplicate": 0,
            "chunks_ok": 0,
            "chunks_missed": 0,
            "chunks_crc_fail": 0,
            "descriptor_versions": 0,
            "buffered_chunks": 0,
            "queued_chunks": 0,
            "frames": 0,
            "codes": 0,
            "ignored": 0,
        },
    })
    .to_string()
}

/// Receives the audio streaming profile (`ct stream <wav>`).
///
/// PCM is handed out through [`Self::take_pcm`] and the matching chunk metadata through
/// [`Self::take_info`]; the JavaScript player turns that into an `AudioBuffer` queue.
#[wasm_bindgen]
pub struct WasmAudioReceiver {
    decoder: StreamDecoder,
    desc: Option<StreamDesc>,
    /// Chunks drained from the decoder but not yet handed out as PCM.
    ready: Vec<(u32, Vec<i16>)>,
    /// Chunk records corresponding to the last `take_pcm`, reported by `take_info`.
    pending_info: Vec<(u32, usize)>,
    frames: u64,
    codes_total: u64,
    ignored_total: u64,
    last: String,
}

#[wasm_bindgen]
impl WasmAudioReceiver {
    #[wasm_bindgen(constructor)]
    pub fn new() -> WasmAudioReceiver {
        WasmAudioReceiver {
            decoder: StreamDecoder::new(),
            desc: None,
            ready: Vec::new(),
            pending_info: Vec::new(),
            frames: 0,
            codes_total: 0,
            ignored_total: 0,
            last: initial_audio_status(),
        }
    }

    /// Feed one RGBA frame of camera / video.
    ///
    /// Returns `{"state":"descriptor","desc":{...},...}` when this frame contained a
    /// stream descriptor, otherwise `{"state":"progress",...}`.  Decoded PCM is queued
    /// until [`Self::take_pcm`] is called.
    ///
    /// Decoding uses [`decode_camera_frame`]: quirc on the frame and on two centred
    /// crops, plus a rate limited rqrr fallback (and always while the descriptor is
    /// still missing, because nothing can be decoded before it arrives).
    pub fn feed_rgba(&mut self, data: &[u8], width: u32, height: u32) -> String {
        self.frames += 1;
        let gray = match rgba_to_gray(data, width, height) {
            Ok(gray) => gray,
            Err(reason) => {
                let status = audio_progress_json(self, 0, 0, 0, 0, Some(reason));
                self.last = status;
                return self.last.clone();
            }
        };
        let thorough = self.desc.is_none() || self.frames % 3 == 0;
        let payloads = decode_camera_frame(&gray, thorough);
        self.absorb_payloads(&payloads)
    }

    /// Feed already extracted QR payloads (platform barcode scanner, e.g. ML Kit in the
    /// native Android receiver or the Web `BarcodeDetector`).
    pub fn feed_payload(&mut self, payload: &[u8]) -> String {
        self.frames += 1;
        self.absorb_payloads(&[payload.to_vec()])
    }

    fn absorb_payloads(&mut self, payloads: &[Vec<u8>]) -> String {
        let call_codes = payloads.len();
        self.codes_total += call_codes as u64;

        let mut call_ignored = 0usize;
        let mut saw_descriptor = false;
        for payload in payloads {
            match self.decoder.feed(payload) {
                FeedOutcome::Descriptor(desc) => {
                    self.desc = Some(desc);
                    saw_descriptor = true;
                }
                FeedOutcome::ChunkDecoded(_) => {}
                // `NeedDescriptor` just means this data frame arrived before the stream
                // descriptor: it is useless for the moment but not corrupt.
                FeedOutcome::NeedDescriptor => call_ignored += 1,
                FeedOutcome::Ignored(_) => call_ignored += 1,
            }
        }
        self.ignored_total += call_ignored as u64;

        let ready = self.decoder.take_ready();
        let ready_count = ready.len();
        let ready_samples: usize = ready.iter().map(|(_, samples)| samples.len()).sum();
        self.ready.extend(ready);

        let status = if saw_descriptor {
            json!({
                "state": "descriptor",
                "desc": serde_json::to_value(self.desc.as_ref()).unwrap_or(Value::Null),
                "has_descriptor": true,
                "rate": self.desc.as_ref().map(|desc| desc.rate).unwrap_or(0),
                "chunk_ms": self.desc.as_ref().map(|desc| desc.chunk_ms).unwrap_or(0),
                "frames": self.frames,
                "codes": call_codes,
                "ignored": call_ignored,
                "chunks_ready": ready_count,
                "samples_ready": ready_samples,
                "stats": audio_stats_json(self),
            })
            .to_string()
        } else {
            audio_progress_json(
                self,
                call_codes,
                call_ignored,
                ready_count,
                ready_samples,
                None,
            )
        };
        self.last = status.clone();
        status
    }

    /// Drain all decoded PCM in playback order and remember which chunks it belongs to.
    ///
    /// Returns an empty array when nothing new is ready.  Call [`Self::take_info`]
    /// immediately afterwards to learn the chunk indices and sample counts.
    pub fn take_pcm(&mut self) -> Vec<i16> {
        let chunks = std::mem::take(&mut self.ready);
        let mut pcm = Vec::new();
        for (index, samples) in chunks {
            self.pending_info.push((index, samples.len()));
            pcm.extend_from_slice(&samples);
        }
        pcm
    }

    /// Metadata for the PCM returned by the previous [`Self::take_pcm`] call:
    ///
    /// ```json
    /// {"rate":8000,"chunk_ms":1270,
    ///  "chunks":[{"i":12,"n":10160},{"i":14,"n":0}],
    ///  "stats":{"chunks_ok":12,"chunks_missed":1,...}}
    /// ```
    ///
    /// `n` is the sample count of the chunk; `n == 0` means the chunk was lost and the
    /// player must leave one `chunk_ms` hole on the timeline.  Calls are paired: the
    /// returned `chunks` array is drained by this call.
    pub fn take_info(&mut self) -> String {
        let (rate, chunk_ms) = self
            .desc
            .as_ref()
            .map(|desc| (desc.rate, desc.chunk_ms))
            .unwrap_or((0, 0));
        let chunks: Vec<Value> = self
            .pending_info
            .drain(..)
            .map(|(index, samples)| json!({ "i": index, "n": samples }))
            .collect();
        json!({
            "rate": rate,
            "chunk_ms": chunk_ms,
            "chunks": chunks,
            "stats": audio_stats_json(self),
        })
        .to_string()
    }

    /// Stream statistics / descriptor as JSON (does not touch the PCM queue).
    pub fn info(&self) -> String {
        json!({
            "has_descriptor": self.desc.is_some(),
            "desc": serde_json::to_value(self.desc.as_ref()).unwrap_or(Value::Null),
            "rate": self.desc.as_ref().map(|desc| desc.rate).unwrap_or(0),
            "chunk_ms": self.desc.as_ref().map(|desc| desc.chunk_ms).unwrap_or(0),
            "stats": audio_stats_json(self),
        })
        .to_string()
    }

    /// Latest status JSON (same shape as [`Self::feed_rgba`]'s return value).
    pub fn progress(&self) -> String {
        self.last.clone()
    }

    /// Drop the stream state (but keep the last statistics snapshot).
    pub fn reset(&mut self) {
        self.decoder.reset();
        self.desc = None;
        self.ready.clear();
        self.pending_info.clear();
        self.frames = 0;
        self.codes_total = 0;
        self.ignored_total = 0;
        self.last = initial_audio_status();
    }
}

fn audio_stats_json(receiver: &WasmAudioReceiver) -> Value {
    let stats = receiver.decoder.stats();
    json!({
        "shards_ok": stats.shards_ok,
        "shards_duplicate": stats.shards_duplicate,
        "chunks_ok": stats.chunks_ok,
        "chunks_missed": stats.chunks_missed,
        "chunks_crc_fail": stats.chunks_crc_fail,
        "descriptor_versions": stats.descriptor_versions,
        "buffered_chunks": receiver.decoder.buffered_chunks(),
        "queued_chunks": receiver.ready.len(),
        "frames": receiver.frames,
        "codes": receiver.codes_total,
        "ignored": receiver.ignored_total,
    })
}

#[allow(clippy::too_many_arguments)]
fn audio_progress_json(
    receiver: &WasmAudioReceiver,
    call_codes: usize,
    call_ignored: usize,
    ready_count: usize,
    ready_samples: usize,
    error: Option<&str>,
) -> String {
    let (rate, chunk_ms) = receiver
        .desc
        .as_ref()
        .map(|desc| (desc.rate, desc.chunk_ms))
        .unwrap_or((0, 0));
    let mut status = json!({
        "state": "progress",
        "has_descriptor": receiver.desc.is_some(),
        "rate": rate,
        "chunk_ms": chunk_ms,
        "desc": serde_json::to_value(receiver.desc.as_ref()).unwrap_or(Value::Null),
        "frames": receiver.frames,
        "codes": call_codes,
        "ignored": call_ignored,
        "chunks_ready": ready_count,
        "samples_ready": ready_samples,
        "stats": audio_stats_json(receiver),
    });
    if let Some(error) = error {
        status["error"] = Value::String(error.to_string());
    }
    status.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_qr::{Ecc, QrOptions};

    fn qr_options() -> QrOptions {
        QrOptions {
            ecc: Ecc::L,
            max_version: 30,
            module_px: 4,
            quiet: 4,
        }
    }

    /// Render a protocol frame as a QR code and return the canvas style RGBA buffer.
    fn frame_to_rgba(frame: &[u8]) -> (Vec<u8>, u32, u32) {
        let image = ct_qr::render(frame, &qr_options()).expect("frame must fit into a QR code");
        let (width, height) = (image.width(), image.height());
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for pixel in image.pixels() {
            let value = pixel[0];
            rgba.extend_from_slice(&[value, value, value, 255]);
        }
        (rgba, width, height)
    }

    fn feed_image_file(receiver: &mut WasmReceiver, frame: &[u8]) -> Value {
        let (rgba, width, height) = frame_to_rgba(frame);
        let status = receiver.feed_rgba(&rgba, width, height);
        serde_json::from_str(&status).expect("status is valid JSON")
    }

    #[test]
    fn luma_weights_are_rec601() {
        assert_eq!(luma(0, 0, 0), 0);
        assert_eq!(luma(255, 255, 255), 255);
        assert_eq!(luma(255, 0, 0), 76); // 0.299 * 255
        assert_eq!(luma(0, 255, 0), 150); // 0.587 * 255
        assert_eq!(luma(0, 0, 255), 29); // 0.114 * 255
    }

    #[test]
    fn rgba_rejects_malformed_frames() {
        assert!(rgba_to_gray(&[], 0, 0).is_err());
        assert!(rgba_to_gray(&[0u8; 15], 2, 2).is_err());
        assert!(rgba_to_gray(&[0u8; 16], 2, 2).is_ok());
        assert!(rgba_to_gray(&[0u8; 64], u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn bulk_rgba_end_to_end() {
        let content = b"optical transfer smoke test: the quick brown fox 0123456789\n".repeat(24);
        let container = ct_proto::seal("smoke.txt", &content, false);
        let encoder = ct_proto::BulkEncoder::new(&container, 128).expect("encoder");

        let mut receiver = WasmReceiver::new();
        let initial: Value = serde_json::from_str(&receiver.progress()).unwrap();
        assert_eq!(initial["state"], "progress");
        assert_eq!(initial["received"], 0);

        let mut saw_progress = false;
        for frame in encoder.frames() {
            let status = feed_image_file(&mut receiver, frame);
            if status["state"] == "progress" {
                saw_progress = true;
                assert!(status["needed"].as_u64().unwrap_or(0) > 0 || status["received"] == 0);
            }
        }
        assert!(saw_progress, "expected at least one progress status");

        let done: Value = serde_json::from_str(&receiver.progress()).unwrap();
        assert_eq!(done["state"], "done");
        assert_eq!(done["file"]["name"], "smoke.txt");
        assert_eq!(done["file"]["size"], content.len() as u64);
        assert!((done["ratio"].as_f64().unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(receiver.filename().as_deref(), Some("smoke.txt"));

        let bytes = receiver.take_file().expect("decoded file");
        assert_eq!(bytes, content);
        assert!(
            receiver.take_file().is_none(),
            "file must only be taken once"
        );
    }

    #[test]
    fn bulk_survives_noise_and_bad_arguments() {
        let mut receiver = WasmReceiver::new();
        let status: Value = serde_json::from_str(&receiver.feed_rgba(&[], 0, 0)).unwrap();
        assert_eq!(status["state"], "progress");
        assert!(status["error"].is_string());

        // Camera noise: no QR code -> no frames accepted, no panic.
        let mut noise = Vec::with_capacity(96 * 96 * 4);
        for i in 0..96 * 96 {
            let value = ((i * 37 + 11) % 256) as u8;
            noise.extend_from_slice(&[value, value / 2, 255 - value, 255]);
        }
        let status: Value = serde_json::from_str(&receiver.feed_rgba(&noise, 96, 96)).unwrap();
        assert_eq!(status["state"], "progress");
        assert_eq!(status["received"], 0);
        assert_eq!(status["frames"], 2);

        // A truncated buffer with valid dimensions is rejected, not a panic.
        let status: Value = serde_json::from_str(&receiver.feed_rgba(&[0u8; 10], 4, 4)).unwrap();
        assert!(status["error"].is_string());
    }

    fn tone_pcm(seconds: f32, rate: u32) -> Vec<i16> {
        let count = (seconds * rate as f32) as usize;
        (0..count)
            .map(|i| {
                let t = i as f32 / rate as f32;
                (11000.0 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()) as i16
            })
            .collect()
    }

    #[test]
    fn audio_rgba_end_to_end() {
        let rate = 8000u32;
        let pcm = tone_pcm(0.9, rate);
        let config = ct_stream::StreamConfig {
            sample_rate: rate,
            shards: 2,
            parity: 1,
            symbol_size: 256,
            fps: 10,
        };
        let encoder = ct_stream::StreamEncoder::new("tone.wav", &pcm, &config).expect("encoder");

        let mut receiver = WasmAudioReceiver::new();
        let mut saw_descriptor = false;
        let mut desc = Value::Null;
        let mut total_samples = 0usize;
        let mut next_index = 0u32;
        let mut indexes = Vec::new();

        for seq in 0..encoder.cycle_len() {
            let frame = encoder.frame(seq);
            let (rgba, width, height) = frame_to_rgba(&frame);
            let status: Value =
                serde_json::from_str(&receiver.feed_rgba(&rgba, width, height)).unwrap();
            if status["state"] == "descriptor" {
                saw_descriptor = true;
                desc = status["desc"].clone();
            }

            let samples = receiver.take_pcm();
            let info: Value = serde_json::from_str(&receiver.take_info()).unwrap();
            assert_eq!(info["rate"], rate);
            let chunks = info["chunks"].as_array().expect("chunks array");
            let info_samples: usize = chunks
                .iter()
                .map(|chunk| chunk["n"].as_u64().unwrap() as usize)
                .sum();
            assert_eq!(samples.len(), info_samples);
            for chunk in chunks {
                let index = chunk["i"].as_u64().unwrap() as u32;
                let count = chunk["n"].as_u64().unwrap() as usize;
                assert_eq!(index, next_index, "chunks must be emitted in order");
                assert!(count > 0, "a clean stream must not lose chunks");
                next_index += 1;
                total_samples += count;
                indexes.push(index);
            }
        }

        assert!(saw_descriptor, "descriptor frame must be recognized");
        assert_eq!(desc["rate"], rate);
        assert_eq!(desc["codec"], "ima-adpcm");
        assert_eq!(next_index, encoder.n_chunks());
        assert_eq!(indexes.len(), encoder.n_chunks() as usize);
        let adpcm_len = ct_stream::adpcm::encode(&pcm).len();
        assert_eq!(total_samples, adpcm_len * 2);
    }

    #[test]
    fn audio_ignores_garbage_and_resets() {
        let mut receiver = WasmAudioReceiver::new();
        let noise: Vec<u8> = (0..64 * 64 * 4).map(|i| ((i * 13) % 256) as u8).collect();
        let status: Value = serde_json::from_str(&receiver.feed_rgba(&noise, 64, 64)).unwrap();
        assert_eq!(status["state"], "progress");
        assert_eq!(status["has_descriptor"], false);
        assert_eq!(receiver.take_pcm().len(), 0);
        let info: Value = serde_json::from_str(&receiver.take_info()).unwrap();
        assert!(info["chunks"].as_array().unwrap().is_empty());

        let status: Value = serde_json::from_str(&receiver.feed_rgba(&[], 0, 0)).unwrap();
        assert!(status["error"].is_string());

        receiver.reset();
        let status: Value = serde_json::from_str(&receiver.progress()).unwrap();
        assert_eq!(status["frames"], 0);
        assert_eq!(status["has_descriptor"], false);
    }

    /// Smoke test against frames rendered by the real `ct send --png` CLI.
    ///
    /// Run it from the workspace root with:
    /// `$env:CT_SMOKE_FRAMES = "out/smoke/frames"; cargo test -p ct-wasm -- --ignored`
    #[test]
    #[ignore = "requires PNG frames generated by `ct send --png` (CT_SMOKE_FRAMES)"]
    fn cli_png_frames() {
        let dir = resolve_smoke_path(
            &std::env::var("CT_SMOKE_FRAMES").expect("set CT_SMOKE_FRAMES to a PNG frame dir"),
        );
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .expect("frame dir")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("png"))
            .collect();
        paths.sort();

        let mut receiver = WasmReceiver::new();
        for path in &paths {
            let rgba = image::open(path).expect("read png").to_rgba8();
            let (width, height) = (rgba.width(), rgba.height());
            let status: Value =
                serde_json::from_str(&receiver.feed_rgba(rgba.as_raw(), width, height)).unwrap();
            assert!(
                status["error"].is_null(),
                "frame {} rejected: {}",
                path.display(),
                status["error"]
            );
        }
        let done: Value = serde_json::from_str(&receiver.progress()).unwrap();
        assert_eq!(
            done["state"],
            "done",
            "decoded {} frames from {} PNGs: {done}",
            done["total_codes"],
            paths.len()
        );
        let bytes = receiver.take_file().expect("file bytes");
        assert!(!bytes.is_empty());

        if let Ok(expected_path) = std::env::var("CT_SMOKE_EXPECT") {
            let expected =
                std::fs::read(resolve_smoke_path(&expected_path)).expect("expected file");
            assert_eq!(bytes, expected);
        }
        eprintln!(
            "cli_png_frames: {} PNG frames -> {} bytes ({})",
            paths.len(),
            bytes.len(),
            receiver.filename().unwrap_or_default()
        );
    }

    /// Relative smoke-test paths are relative to the workspace root, not to this crate.
    fn resolve_smoke_path(raw: &str) -> std::path::PathBuf {
        let path = std::path::PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join(path)
        }
    }
}

#[cfg(test)]
mod payload_tests {
    use super::*;
    use ct_stream::{StreamConfig, StreamEncoder};

    #[test]
    fn file_receiver_accepts_raw_payloads() {
        let content = b"native barcode scanner payload path".repeat(12);
        let container = ct_proto::seal("raw.txt", &content, false);
        let encoder = ct_proto::BulkEncoder::new(&container, 256).expect("encoder");
        let mut receiver = WasmReceiver::new();
        let mut done = false;
        for frame in encoder.frames() {
            let status: Value = serde_json::from_str(&receiver.feed_payload(frame)).unwrap();
            if status["state"] == "done" {
                done = true;
                break;
            }
        }
        assert!(done, "raw payload path never completed");
        assert_eq!(receiver.take_file().expect("file"), content);
        assert_eq!(receiver.filename().as_deref(), Some("raw.txt"));
    }

    #[test]
    fn audio_receiver_accepts_raw_payloads() {
        let rate = 8000u32;
        let pcm: Vec<i16> = (0..rate as usize)
            .map(|i| (9000.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin()) as i16)
            .collect();
        let config = StreamConfig {
            sample_rate: rate,
            shards: 3,
            parity: 2,
            symbol_size: 512,
            fps: 10,
        };
        let encoder = StreamEncoder::new("raw.wav", &pcm, &config).expect("encoder");
        let mut receiver = WasmAudioReceiver::new();
        let mut samples = 0usize;
        let mut descriptor = false;
        for seq in 0..encoder.cycle_len() {
            let frame = encoder.frame(seq);
            let status: Value = serde_json::from_str(&receiver.feed_payload(&frame)).unwrap();
            if status["state"] == "descriptor" {
                descriptor = true;
            }
            samples += receiver.take_pcm().len();
        }
        assert!(descriptor, "descriptor not seen through the raw payload path");
        assert!(samples > 0, "no PCM decoded");
    }
}
