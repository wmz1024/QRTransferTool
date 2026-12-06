//! Helper for `scripts/smoke-wasm.ps1`: render a bulk transfer into a PNG frame
//! sequence exactly like `ct send <file> --png <dir> --profile screen`.
//!
//! The native CLI is preferred for the smoke test, but it depends on crates that may be
//! under construction at the same time as this one. This example keeps the wasm smoke
//! test runnable with only `ct-wasm` and its dependencies.
//!
//! Usage:
//!   cargo run -p ct-wasm --example make_frames -- <file> <out-dir> [symbol-size]

use std::path::{Path, PathBuf};

use ct_qr::QrOptions;

/// Bytes per frame that are not symbol payload: 32 byte header + 4 byte FEC id
/// (must match `ct-cli::send::FRAME_OVERHEAD`).
const FRAME_OVERHEAD: usize = 36;

fn main() {
    if let Err(err) = run() {
        eprintln!("make_frames: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let input: PathBuf = args
        .next()
        .map(PathBuf::from)
        .ok_or("usage: make_frames <file> <out-dir> [symbol-size]")?;
    let out_dir: PathBuf = args
        .next()
        .map(PathBuf::from)
        .ok_or("usage: make_frames <file> <out-dir> [symbol-size]")?;
    let symbol_size: u16 = match args.next() {
        Some(text) => text.parse()?,
        None => {
            // Same choice as `ct send`: fill one QR code of the screen profile.
            let screen = QrOptions::screen();
            let capacity = ct_qr::payload_capacity(screen.max_version, screen.ecc);
            capacity.saturating_sub(FRAME_OVERHEAD).max(64) as u16
        }
    };

    let data = std::fs::read(&input)?;
    if data.is_empty() {
        return Err("input file is empty".into());
    }
    let name = input
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file.bin");
    let container = ct_proto::seal(name, &data, true);
    let encoder = ct_proto::BulkEncoder::new(&container, symbol_size)?;

    std::fs::create_dir_all(&out_dir)?;
    let mut qr = QrOptions::screen();
    qr.module_px = 8; // same as `ct send --png`
    for (index, frame) in encoder.frames().iter().enumerate() {
        let png = ct_qr::render_png(frame, &qr)?;
        write_frame(&out_dir, index, &png)?;
    }

    println!(
        "make_frames: {} ({} bytes) -> {} frames x {} bytes symbol -> {}",
        name,
        data.len(),
        encoder.frames().len(),
        symbol_size,
        out_dir.display()
    );
    Ok(())
}

fn write_frame(dir: &Path, index: usize, png: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let path = dir.join(format!("frame-{index:05}.png"));
    std::fs::write(&path, png)?;
    Ok(())
}
