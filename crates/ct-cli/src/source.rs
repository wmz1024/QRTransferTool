//! [`ct_serve::FrameSource`] implementations for the sender side.

use ct_qr::QrOptions;
use ct_stream::StreamEncoder;

pub struct BulkSource {
    pub frames: Vec<Vec<u8>>,
    pub qr: QrOptions,
    pub session: u32,
    pub blocks: u8,
    pub symbol_size: u16,
    pub source_symbols: u32,
    pub name: String,
    pub size: usize,
    pub compressed: bool,
    pub fps: u32,
}

impl ct_serve::FrameSource for BulkSource {
    fn unlimited(&self) -> bool {
        false
    }

    fn cycle_len(&self) -> usize {
        self.frames.len()
    }

    fn frame_png(&mut self, seq: usize) -> Option<Vec<u8>> {
        let frame = self.frames.get(seq)?;
        ct_qr::render_png(frame, &self.qr).ok()
    }

    fn meta_json(&self) -> String {
        serde_json::json!({
            "mode": "bulk",
            "unlimited": false,
            "frames": self.frames.len(),
            "fps": self.fps,
            "name": self.name,
            "size": self.size,
            "compressed": self.compressed,
            "session": self.session,
            "blocks": self.blocks,
            "symbol_size": self.symbol_size,
            "source_symbols": self.source_symbols,
        })
        .to_string()
    }
}

pub struct AudioSource {
    pub encoder: StreamEncoder,
    pub qr: QrOptions,
}

impl ct_serve::FrameSource for AudioSource {
    fn unlimited(&self) -> bool {
        true
    }

    fn cycle_len(&self) -> usize {
        self.encoder.cycle_len()
    }

    fn frame_png(&mut self, seq: usize) -> Option<Vec<u8>> {
        let frame = self.encoder.frame(seq);
        ct_qr::render_png(&frame, &self.qr).ok()
    }

    fn meta_json(&self) -> String {
        let desc = self.encoder.desc();
        serde_json::json!({
            "mode": "audio",
            "unlimited": true,
            "frames": self.encoder.cycle_len(),
            "fps": desc.fps,
            "name": desc.name,
            "audio_ms": self.encoder.audio_ms(),
            "desc": desc,
        })
        .to_string()
    }
}
