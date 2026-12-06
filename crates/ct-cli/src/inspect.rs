//! `ct inspect` – print the transmission plan before committing to a channel.

use std::path::PathBuf;

use anyhow::{bail, Context};
use ct_proto::BulkEncoder;
use ct_qr::QrOptions;
use ct_stream::StreamEncoder;

use crate::send::{options_for_profile, symbol_size_for, FRAME_OVERHEAD};
use crate::stream::resolve_config;
use crate::InspectArgs;

pub fn run(args: InspectArgs) -> anyhow::Result<()> {
    let file = match &args.file {
        Some(path) => path.clone(),
        None => bail!("请给出要分析的文件：ct inspect <file> 或 ct inspect --stream <audio.wav>"),
    };
    if args.stream {
        inspect_stream(&file)
    } else {
        inspect_bulk(&file, &args.profile)
    }
}

fn inspect_bulk(file: &PathBuf, profile: &str) -> anyhow::Result<()> {
    let data = std::fs::read(file)
        .with_context(|| format!("无法读取文件: {}", file.display()))?;
    if data.is_empty() {
        bail!("空文件");
    }
    let opts = options_for_profile(profile)?;
    let symbol_size = symbol_size_for(&opts);
    let name = file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file.bin");
    let container = ct_proto::seal(name, &data, true);
    let encoder = BulkEncoder::new(&container, symbol_size)?;
    let frames = encoder.len();

    let capacity = ct_qr::payload_capacity(opts.max_version, opts.ecc);
    let per_page = 5 * 7;
    let pages = frames.div_ceil(per_page);

    println!("profile   : {} (≤v{} ECC-{:?})", profile, opts.max_version, opts.ecc);
    println!("QR 容量   : {capacity} B/帧，符号载荷 {symbol_size} B（扣除 {FRAME_OVERHEAD} B 帧头）");
    println!("文件      : {} ({} B) -> 容器 {} B", name, data.len(), container.len());
    println!(
        "喷泉编码  : {} 源符号 / {} 块 / {} 帧（含约 20% 修复）",
        encoder.source_symbols(),
        encoder.blocks(),
        frames
    );
    println!("会话      : 0x{:08X}", encoder.session());
    println!("PDF       : {pages} 页 (5×7/页)，请使用 100% 缩放打印");
    println!();
    println!("帧率   采到率    有效吞吐    预计耗时");
    for fps in [8.0f64, 10.0, 15.0] {
        for yield_rate in [0.3f64, 0.5, 0.7] {
            let goodput = symbol_size as f64 * fps * yield_rate;
            let seconds = frames as f64 / (fps * yield_rate);
            println!(
                "{fps:>4.0}   {:>5.0}%   {:>7.1} KB/s   {:>6.0} s{}",
                yield_rate * 100.0,
                goodput / 1024.0,
                seconds,
                if goodput < 3.0 * 1024.0 { "  (偏慢)" } else { "" }
            );
        }
    }
    let needed = frames as f64 * 733.0 / 1024.0;
    println!();
    println!("提示      : 摄像头需要看到完整二维码，屏幕档建议 --profile screen；打印档更抗模糊。");
    let _ = needed;
    Ok(())
}

fn inspect_stream(file: &PathBuf) -> anyhow::Result<()> {
    // Re-use the same defaults as `ct stream` would use.
    let dummy = crate::stream::StreamArgs {
        audio: file.clone(),
        preset: "voice".to_string(),
        shards: None,
        parity: None,
        symbol_size: None,
        fps: 10,
        port: 0,
        lan: false,
        dump: None,
        seconds: 0,
    };
    let cfg = resolve_config(&dummy)?;
    let (pcm, source_rate) = crate::audio::load_mono(file)?;
    let pcm = crate::audio::resample(&pcm, source_rate, cfg.sample_rate);
    let name = file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("stream.wav");
    let encoder = StreamEncoder::new(name, &pcm, &cfg)?;
    let desc = encoder.desc();
    let required = desc.required_goodput();
    let symbol = desc.symbol_size as f64;

    println!("音频      : {name} ({:.1} s @ {} Hz)", encoder.audio_ms() as f64 / 1000.0, source_rate);
    println!(
        "编码      : IMA ADPCM {} Hz mono, {:.0} B/s, 每块 ≈ {} ms",
        desc.rate,
        desc.audio_bytes_per_second(),
        desc.chunk_ms
    );
    println!(
        "纠删      : {}+{} 分片 × {} B，每块 {} 帧（{} 块/轮）",
        desc.shards,
        desc.parity,
        desc.symbol_size,
        desc.frames_per_chunk(),
        desc.total_chunks
    );
    println!(
        "需求吞吐  : {:.1} KB/s（音频 {:.0} B/s × {:.2} 冗余）",
        required / 1024.0,
        desc.audio_bytes_per_second(),
        (desc.shards as f64 + desc.parity as f64) / desc.shards as f64
    );
    println!("预估延迟  : ≈ {:.1} s", desc.chunk_ms as f64 / 1000.0 + desc.frames_per_chunk() as f64 / desc.fps as f64);
    println!();
    println!("像素档   数    采到率   实际吞吐    实时余量");
    for fps in [desc.fps as f64, 12.0, 15.0] {
        for yield_rate in [0.3f64, 0.5, 0.7] {
            let goodput = symbol * fps * yield_rate;
            let ratio = goodput / required;
            println!(
                "{fps:>4.0}   {:>5.0}%   {:>8.1} KB/s   {:>6.2}×{}",
                yield_rate * 100.0,
                goodput / 1024.0,
                ratio,
                if ratio < 1.0 { "  (必然断音)" } else { "" }
            );
        }
    }
    println!();
    println!("说明      : 实时余量 < 1 表示音频数据产得比发得快，会持续断音。");
    println!("            允许的帧头开销: {FRAME_OVERHEAD} B/帧。");
    let cap = ct_qr::payload_capacity(QrOptions::screen().max_version, QrOptions::screen().ecc);
    println!("            屏幕档 QR 上限: {} B 载荷", cap - FRAME_OVERHEAD);
    Ok(())
}
