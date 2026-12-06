//! Helper for `scripts/smoke-audio-wasm.mjs`: renders one full pass of the audio
//! streaming profile into a PNG frame sequence plus a small expectation manifest.
//!
//! The stream profile has no `--png` output in the CLI (it is meant for a live player
//! page), so this example produces deterministic frames for the headless wasm test.
//!
//! Usage:
//!   cargo run -p ct-wasm --example make_audio_frames -- <out-dir>

use std::path::PathBuf;

use ct_qr::QrOptions;

fn main() {
    if let Err(err) = run() {
        eprintln!("make_audio_frames: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir: PathBuf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("usage: make_audio_frames <out-dir>")?;

    let rate = 8000u32;
    let pcm: Vec<i16> = (0..rate as usize / 2)
        .map(|i| {
            let t = i as f32 / rate as f32;
            (11000.0 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()) as i16
        })
        .collect();
    let config = ct_stream::StreamConfig {
        sample_rate: rate,
        shards: 2,
        parity: 1,
        symbol_size: 512,
        fps: 10,
    };
    let encoder = ct_stream::StreamEncoder::new("smoke.wav", &pcm, &config)?;
    let desc = encoder.desc().clone();

    std::fs::create_dir_all(&out_dir)?;
    let mut qr = QrOptions::screen();
    qr.module_px = 8;
    for seq in 0..encoder.cycle_len() {
        let frame = encoder.frame(seq);
        let png = ct_qr::render_png(&frame, &qr)?;
        std::fs::write(out_dir.join(format!("audio-frame-{seq:05}.png")), png)?;
    }

    let expected_samples = ct_stream::adpcm::encode(&pcm).len() * 2;
    let manifest = serde_json::json!({
        "name": desc.name,
        "rate": desc.rate,
        "chunk_ms": desc.chunk_ms,
        "chunks": encoder.n_chunks(),
        "frames": encoder.cycle_len(),
        "total_samples": expected_samples,
        "fps": desc.fps,
    });
    std::fs::write(out_dir.join("audio-expect.json"), manifest.to_string())?;

    println!(
        "make_audio_frames: {} frames ({} chunk(s), {} ms/chunk, {} samples) -> {}",
        encoder.cycle_len(),
        encoder.n_chunks(),
        desc.chunk_ms,
        expected_samples,
        out_dir.display()
    );
    Ok(())
}
