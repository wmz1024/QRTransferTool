//! `ct recv` – decode photos / rendered pages back into the original file.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use clap::Parser;
use ct_proto::{FeedResult, Session};

#[derive(Parser, Debug)]
pub struct RecvArgs {
    /// Image files, PDFs, or directories containing them.
    pub inputs: Vec<PathBuf>,
    /// Output path. Defaults to the file name stored inside the transfer.
    #[arg(long, short)]
    pub out: Option<PathBuf>,
    /// Maximum container size to accept (defends against garbage frames).
    #[arg(long, default_value_t = 1 << 20)]
    pub max_bytes: usize,
    /// Overwrite an existing output file.
    #[arg(long)]
    pub force: bool,
    /// Only accept frames of this session id (hex or decimal).
    #[arg(long)]
    pub session: Option<String>,
    /// Audio stream profile: decode a recorded audio stream into a WAV file.
    #[arg(long)]
    pub audio: bool,
}

pub fn run(args: RecvArgs) -> anyhow::Result<()> {
    if args.inputs.is_empty() {
        bail!("请给出至少一个图片/PDF 路径或目录");
    }
    let files = collect_inputs(&args.inputs)?;
    if files.is_empty() {
        bail!("没有找到可解码的图片或 PDF");
    }
    if args.audio {
        return recv_audio(&args, &files);
    }
    let expected_session = match &args.session {
        Some(text) => Some(parse_session(text)?),
        None => None,
    };

    let mut session = Session::new();
    let mut images = 0usize;
    let mut frames = 0usize;
    let mut last_report = Instant::now();

    for file in &files {
        let decoded =
            load_frames(file).with_context(|| format!("无法读取 {}", file.display()))?;
        images += 1;
        for payload in decoded {
            if let Some(wanted) = expected_session {
                if payload.len() >= 8 {
                    let actual =
                        u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
                    if actual != wanted {
                        continue;
                    }
                }
            }
            frames += 1;
            match session.feed(&payload) {
                FeedResult::Complete(container) => {
                    return finish(&args, &container);
                }
                FeedResult::Accepted(progress) => {
                    if last_report.elapsed() > Duration::from_millis(700) {
                        eprint!(
                            "\r已接收 {}/{} 帧 ({:.0}%) · 处理 {} 张图          ",
                            progress.received,
                            progress.needed,
                            progress.ratio() * 100.0,
                            images
                        );
                        last_report = Instant::now();
                    }
                }
                FeedResult::Ignored(_) => {}
            }
        }
    }

    let progress = session.progress();
    eprintln!();
    bail!(
        "传输未完成：收到 {}/{} 个有效帧（处理了 {} 张图 / {} 个二维码载荷）。\
         多拍几张、提高分辨率，或让发送端使用 robust 档重试。",
        progress.received,
        progress.needed,
        images,
        frames
    );
}

fn finish(args: &RecvArgs, container: &[u8]) -> anyhow::Result<()> {
    let (meta, data) = ct_proto::open(container)?;
    let out_path = match &args.out {
        Some(path) => path.clone(),
        None => PathBuf::from(&meta.name),
    };
    if out_path.exists() && !args.force {
        bail!(
            "输出已存在: {}（加 --force 覆盖，或用 -o 指定别的名字）",
            out_path.display()
        );
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }
    std::fs::write(&out_path, &data)
        .with_context(|| format!("无法写入 {}", out_path.display()))?;
    eprintln!();
    println!("完成      : {}", out_path.display());
    println!("大小      : {} 字节", data.len());
    println!("blake3    : {}", meta.blake3);
    println!("压缩      : {}", meta.compression);
    Ok(())
}

fn parse_session(text: &str) -> anyhow::Result<u32> {
    let trimmed = text.trim().trim_start_matches("0x");
    u32::from_str_radix(trimmed, 16).with_context(|| format!("无法解析 session `{text}`"))
}

fn collect_inputs(inputs: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for input in inputs {
        if input.is_dir() {
            let mut stack = vec![input.clone()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if is_supported(&path) {
                        files.push(path);
                    }
                }
            }
        } else if input.is_file() {
            files.push(input.clone());
        } else {
            bail!("输入不存在: {}", input.display());
        }
    }
    files.sort();
    Ok(files)
}

fn is_supported(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff" | "pdf"
    )
}

fn load_frames(path: &Path) -> anyhow::Result<Vec<Vec<u8>>> {
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("pdf"))
        .unwrap_or(false)
    {
        return Ok(ct_pdf::read_pdf_frames(path)?);
    }
    Ok(ct_qr::decode_image_file(path)?)
}

/// Offline audio decoder: turn recorded frames (PNG / photos) back into a WAV file.
fn recv_audio(args: &RecvArgs, files: &[PathBuf]) -> anyhow::Result<()> {
    use ct_stream::StreamDecoder;

    let mut decoder = StreamDecoder::new();
    let mut codes = 0usize;
    for file in files {
        for payload in
            load_frames(file).with_context(|| format!("无法读取 {}", file.display()))?
        {
            codes += 1;
            decoder.feed(&payload);
        }
    }
    let desc = decoder
        .desc()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("没有找到音频流描述帧，这可能不是 ct stream 生成的画面"))?;
    let rate = desc.rate;
    let gap_samples = (desc.chunk_ms as u64 * rate as u64 / 1000) as usize;

    let mut pcm: Vec<i16> = Vec::new();
    let mut chunks_ok = 0usize;
    let mut gaps = 0usize;
    for (_index, samples) in decoder.take_ready() {
        if samples.is_empty() {
            pcm.extend(std::iter::repeat_n(0i16, gap_samples));
            gaps += 1;
        } else {
            pcm.extend_from_slice(&samples);
            chunks_ok += 1;
        }
    }
    if pcm.is_empty() {
        bail!("没有解出任何音频数据（{codes} 个二维码，可能都是其它流或画面不完整）");
    }

    let out_path = match &args.out {
        Some(path) => path.clone(),
        None => PathBuf::from("received.wav"),
    };
    if out_path.exists() && !args.force {
        bail!(
            "输出已存在: {}（加 --force 覆盖，或用 -o 指定）",
            out_path.display()
        );
    }
    crate::audio::write_wav(&out_path, &pcm, rate)?;

    let seconds = pcm.len() as f64 / rate as f64;
    println!("音频流    : {} Hz mono, 每块 {} ms", rate, desc.chunk_ms);
    println!(
        "解码结果  : {} 个字块成功 / {} 个缺口, 共 {:.1} s",
        chunks_ok, gaps, seconds
    );
    println!("输出      : {}", out_path.display());
    Ok(())
}
