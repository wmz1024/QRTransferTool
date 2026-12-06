//! `ct stream` – audio streaming profile (near real time playback in the browser).

use std::path::PathBuf;

use anyhow::{bail, Context};
use clap::Parser;
use ct_qr::QrOptions;
use ct_stream::{StreamConfig, StreamEncoder};

use crate::source::AudioSource;

#[derive(Parser, Debug)]
pub struct StreamArgs {
    /// WAV file to stream (mono or stereo, any common sample rate).
    pub audio: PathBuf,
    /// voice-low (6 kHz, most robust) | voice (8 kHz) | wide (16 kHz) |
    /// latency (2+2 shards) | efficient (4+2 shards).
    #[arg(long, default_value = "voice")]
    pub preset: String,
    /// Data shards per audio chunk (K).
    #[arg(long)]
    pub shards: Option<u8>,
    /// Parity shards per audio chunk (R).
    #[arg(long)]
    pub parity: Option<u8>,
    /// Erasure coded shard size in bytes.
    #[arg(long = "symbol-size")]
    pub symbol_size: Option<u16>,
    /// Player frame rate. Locked on the player page: lowering it makes audio stutter.
    #[arg(long, default_value_t = 10)]
    pub fps: u32,
    /// HTTP port (0 picks a free port).
    #[arg(long, default_value_t = 0)]
    pub port: u16,
    /// Bind on 0.0.0.0 so a phone on the LAN can display the stream.
    #[arg(long)]
    pub lan: bool,
    /// Dump one pass of frames as PNG files into this directory and exit (offline testing).
    #[arg(long)]
    pub dump: Option<PathBuf>,
    /// With --dump: only dump this many seconds of audio (0 = one full pass).
    #[arg(long, default_value_t = 0)]
    pub seconds: u32,
}

pub fn resolve_config(args: &StreamArgs) -> anyhow::Result<StreamConfig> {
    let mut cfg = StreamConfig::preset(&args.preset).ok_or_else(|| {
        anyhow::anyhow!("未知 preset `{}`（可选 voice-low | voice | wide | latency | efficient）", args.preset)
    })?;
    if let Some(shards) = args.shards {
        cfg.shards = shards;
    }
    if let Some(parity) = args.parity {
        cfg.parity = parity;
    }
    if let Some(symbol_size) = args.symbol_size {
        cfg.symbol_size = symbol_size;
    }
    cfg.fps = args.fps;
    if cfg.shards < 2 {
        bail!("--shards 至少为 2（单分片无法纠删）");
    }
    if cfg.parity < 1 {
        bail!("--parity 至少为 1");
    }
    let capacity = ct_qr::payload_capacity(QrOptions::screen().max_version, QrOptions::screen().ecc);
    if cfg.symbol_size as usize + crate::send::FRAME_OVERHEAD > capacity {
        bail!(
            "--symbol-size {} 超过屏幕档 QR 容量（最多 {}）",
            cfg.symbol_size,
            capacity.saturating_sub(crate::send::FRAME_OVERHEAD)
        );
    }
    Ok(cfg)
}

pub fn run(args: StreamArgs) -> anyhow::Result<()> {
    let cfg = resolve_config(&args)?;
    let (pcm, source_rate) = crate::audio::load_mono(&args.audio)?;
    let pcm = crate::audio::resample(&pcm, source_rate, cfg.sample_rate);
    let name = args
        .audio
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("stream.wav")
        .to_string();
    let encoder = StreamEncoder::new(&name, &pcm, &cfg)?;
    let desc = encoder.desc().clone();

    let audio_seconds = encoder.audio_ms() as f64 / 1000.0;
    let required = desc.required_goodput();
    let symbol = desc.symbol_size as f64;

    println!("音频      : {} ({:.1} s, {} Hz 源)", name, audio_seconds, source_rate);
    println!(
        "编码      : IMA ADPCM {} Hz mono -> {:.0} B/s",
        desc.rate,
        desc.audio_bytes_per_second()
    );
    println!(
        "分块      : {}+{} 分片 × {} B = 每块 {} B ≈ {} ms（{} 块）",
        desc.shards, desc.parity, desc.symbol_size, desc.shards as u32 * desc.symbol_size as u32,
        desc.chunk_ms, desc.total_chunks
    );
    println!(
        "帧        : {} 帧/轮（含 1 帧流描述），{} fps",
        encoder.cycle_len(),
        desc.fps
    );
    println!("需求吞吐  : {:.1} KB/s（含纠删冗余）", required / 1024.0);
    for yield_rate in [0.3f64, 0.5, 0.7] {
        let goodput = symbol * desc.fps as f64 * yield_rate;
        let ratio = goodput / required;
        println!(
            "           采到率 {:.0}% -> {:.1} KB/s，实时余量 {:.2}×{}",
            yield_rate * 100.0,
            goodput / 1024.0,
            ratio,
            if ratio < 1.0 { "（会断音）" } else { "" }
        );
    }
    println!(
        "预估延迟  : ≈ {:.1} s（1 块 + 一组发送）",
        desc.chunk_ms as f64 / 1000.0 + desc.frames_per_chunk() as f64 / desc.fps as f64
    );
    println!("说明      : 播放页帧率已锁定，请勿调低，否则音频会断续。");

    if let Some(dir) = &args.dump {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("无法创建目录: {}", dir.display()))?;
        let qr = QrOptions::screen();
        let frames = if args.seconds == 0 {
            encoder.cycle_len()
        } else {
            let chunks = ((args.seconds as u64 * 1000).div_ceil(desc.chunk_ms as u64)) as usize;
            1 + chunks * desc.frames_per_chunk() as usize
        };
        for seq in 0..frames {
            let png = ct_qr::render_png(&encoder.frame(seq), &qr)?;
            let path = dir.join(format!("frame-{seq:05}.png"));
            std::fs::write(&path, png)
                .with_context(|| format!("无法写入 {}", path.display()))?;
        }
        println!();
        println!("已导出    : {frames} 帧 -> {}", dir.display());
        println!("离线解码  : ct recv --audio {} -o received.wav", dir.display());
        return Ok(());
    }

    let source = AudioSource {
        encoder,
        qr: QrOptions::screen(),
    };
    let server = ct_serve::serve_player(
        Box::new(source),
        ct_serve::ServeOptions {
            port: args.port,
            lan: args.lan,
        },
    )?;
    let url = server.url();
    println!();
    println!("播放页    : {url}");
    if let Some(qr) = ct_serve::terminal_qr(&url) {
        println!("{qr}");
    }
    println!("接收端打开 web 接收页（ct serve-recv），对准这个屏幕即可听到声音。Ctrl+C 停止。");
    std::thread::park();
    Ok(())
}
