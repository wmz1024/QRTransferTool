//! End-to-end tests for the `ct` binary: encode -> images -> decode -> bytes.
//!
//! These tests only use the public CLI surface, so they cover the real pipeline:
//! container -> fountain coding -> QR rendering -> PNG files -> QR detection ->
//! fountain decoding -> container verification.

use std::path::{Path, PathBuf};
use std::process::Command;

fn workdir(name: &str) -> PathBuf {
    // `CARGO_TARGET_TMPDIR` is provided by cargo for integration tests and lives inside
    // the workspace, so the tests also work when the system temp dir is read-only.
    let mut dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    dir.push(format!("e2e-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn ct() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ct"))
}

fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as u8
        })
        .collect()
}

fn write_wav(path: &Path, samples: &[i16], rate: u32) {
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32 + samples.len() as u32 * 2).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(samples.len() as u32 * 2).to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, out).expect("write wav");
}

fn read_wav(path: &Path) -> (Vec<i16>, u32) {
    let bytes = std::fs::read(path).expect("read wav");
    assert_eq!(&bytes[0..4], b"RIFF", "not a RIFF file");
    assert_eq!(&bytes[8..12], b"WAVE", "not a WAVE file");
    let mut pos = 12usize;
    let mut rate = 0u32;
    let mut samples = Vec::new();
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body = pos + 8;
        match id {
            b"fmt " => {
                rate = u32::from_le_bytes([
                    bytes[body + 4],
                    bytes[body + 5],
                    bytes[body + 6],
                    bytes[body + 7],
                ]);
            }
            b"data" => {
                let end = (body + size).min(bytes.len());
                for chunk in bytes[body..end].chunks_exact(2) {
                    samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
                }
            }
            _ => {}
        }
        pos = body + size + (size & 1);
    }
    (samples, rate)
}

fn sine(rate: u32, seconds: f32, freq: f32, amplitude: f32) -> Vec<i16> {
    let count = (rate as f32 * seconds) as usize;
    (0..count)
        .map(|index| {
            let value =
                amplitude * (2.0 * std::f32::consts::PI * freq * index as f32 / rate as f32).sin();
            (value * 32000.0) as i16
        })
        .collect()
}

fn snr_db(expected: &[i16], actual: &[i16]) -> f64 {
    let length = expected.len().min(actual.len());
    let mut signal = 0.0f64;
    let mut noise = 0.0f64;
    for index in 0..length {
        let want = expected[index] as f64;
        let got = actual[index] as f64;
        signal += want * want;
        noise += (want - got) * (want - got);
    }
    10.0 * (signal / noise.max(1.0)).log10()
}

#[test]
fn bulk_png_roundtrip_is_byte_identical() {
    let dir = workdir("bulk");
    let payload = pseudo_random(8192, 0xABCD_1234);
    let source = dir.join("payload.bin");
    std::fs::write(&source, &payload).unwrap();

    let send = ct()
        .args(["send"])
        .arg(&source)
        .arg("--png")
        .arg(dir.join("frames"))
        .args(["--profile", "screen"])
        .output()
        .expect("run ct send");
    assert!(
        send.status.success(),
        "send failed: {}",
        String::from_utf8_lossy(&send.stderr)
    );

    let target = dir.join("decoded.bin");
    let recv = ct()
        .args(["recv"])
        .arg(dir.join("frames"))
        .arg("-o")
        .arg(&target)
        .output()
        .expect("run ct recv");
    assert!(
        recv.status.success(),
        "recv failed: {}",
        String::from_utf8_lossy(&recv.stderr)
    );
    assert_eq!(std::fs::read(&target).unwrap(), payload);
}

#[test]
fn bulk_survives_lost_frames() {
    let dir = workdir("loss");
    let payload = pseudo_random(8192, 0x5555_0001);
    let source = dir.join("payload.bin");
    std::fs::write(&source, &payload).unwrap();

    let frames_dir = dir.join("frames");
    let send = ct()
        .args(["send"])
        .arg(&source)
        .arg("--png")
        .arg(&frames_dir)
        .args(["--profile", "screen"])
        .output()
        .expect("run ct send");
    assert!(send.status.success());

    // Delete every 5th frame (20% loss, well inside the 40% repair budget).
    let mut files: Vec<PathBuf> = std::fs::read_dir(&frames_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    let total = files.len();
    for (index, file) in files.iter().enumerate() {
        if index % 5 == 0 {
            std::fs::remove_file(file).unwrap();
        }
    }
    assert!(total >= 5, "expected several frames, got {total}");

    let target = dir.join("decoded.bin");
    let recv = ct()
        .args(["recv"])
        .arg(&frames_dir)
        .arg("-o")
        .arg(&target)
        .output()
        .expect("run ct recv");
    assert!(
        recv.status.success(),
        "lost-frame decode failed: {}",
        String::from_utf8_lossy(&recv.stderr)
    );
    assert_eq!(std::fs::read(&target).unwrap(), payload);
}

#[test]
fn audio_stream_roundtrip() {
    let dir = workdir("audio");
    let rate = 8000;
    let source_pcm = sine(rate, 2.0, 523.25, 0.45);
    let wav = dir.join("tone.wav");
    write_wav(&wav, &source_pcm, rate);

    let frames_dir = dir.join("frames");
    let dump = ct()
        .args(["stream"])
        .arg(&wav)
        .arg("--dump")
        .arg(&frames_dir)
        .output()
        .expect("run ct stream");
    assert!(
        dump.status.success(),
        "stream dump failed: {}",
        String::from_utf8_lossy(&dump.stderr)
    );

    let decoded_wav = dir.join("decoded.wav");
    let recv = ct()
        .args(["recv", "--audio"])
        .arg(&frames_dir)
        .arg("-o")
        .arg(&decoded_wav)
        .output()
        .expect("run ct recv --audio");
    assert!(
        recv.status.success(),
        "audio decode failed: {}",
        String::from_utf8_lossy(&recv.stderr)
    );

    let (decoded, decoded_rate) = read_wav(&decoded_wav);
    assert_eq!(decoded_rate, rate);
    let expected_len = source_pcm.len();
    let length_error = (decoded.len() as f64 - expected_len as f64).abs() / expected_len as f64;
    assert!(
        length_error < 0.05,
        "duration mismatch: {} vs {} samples",
        decoded.len(),
        expected_len
    );
    let snr = snr_db(&source_pcm, &decoded);
    assert!(snr > 15.0, "ADPCM roundtrip SNR too low: {snr:.1} dB");
}

#[test]
fn bulk_pdf_roundtrip_is_byte_identical() {
    let dir = workdir("pdf");
    let payload = pseudo_random(6000, 0x00C0_FFEE);
    let source = dir.join("payload.bin");
    std::fs::write(&source, &payload).unwrap();

    let pdf = dir.join("sheet.pdf");
    let send = ct()
        .args(["send"])
        .arg(&source)
        .arg("--pdf")
        .arg(&pdf)
        .args(["--profile", "print"])
        .output()
        .expect("run ct send --pdf");
    assert!(
        send.status.success(),
        "pdf send failed: {}",
        String::from_utf8_lossy(&send.stderr)
    );
    assert!(
        std::fs::metadata(&pdf).unwrap().len() > 1000,
        "pdf looks empty"
    );

    let target = dir.join("decoded.bin");
    let recv = ct()
        .args(["recv"])
        .arg(&pdf)
        .arg("-o")
        .arg(&target)
        .output()
        .expect("run ct recv on pdf");
    assert!(
        recv.status.success(),
        "pdf decode failed: {}",
        String::from_utf8_lossy(&recv.stderr)
    );
    assert_eq!(std::fs::read(&target).unwrap(), payload);
}

#[test]
fn inspect_reports_a_plan() {
    let dir = workdir("inspect");
    let source = dir.join("data.bin");
    std::fs::write(&source, pseudo_random(4096, 42)).unwrap();
    let output = ct()
        .arg("inspect")
        .arg(&source)
        .args(["--profile", "print"])
        .output()
        .expect("run ct inspect");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("PDF"), "inspect output: {text}");
    assert!(text.contains("源符号"), "inspect output: {text}");
}
