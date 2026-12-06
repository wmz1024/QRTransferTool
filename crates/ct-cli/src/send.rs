//! `ct send` – bulk file profile.

use std::path::PathBuf;

use anyhow::{bail, Context};
use clap::Parser;
use ct_proto::BulkEncoder;
use ct_qr::QrOptions;

use crate::source::BulkSource;

/// Bytes of every frame that are not symbol payload (single source: the protocol crate).
pub const FRAME_OVERHEAD: usize = ct_proto::FRAME_OVERHEAD;

#[derive(Parser, Debug)]
pub struct SendArgs {
    /// File to transmit.
    pub file: PathBuf,
    /// Write printable A4 pages to this PDF.
    #[arg(long)]
    pub pdf: Option<PathBuf>,
    /// Write a PNG frame sequence into this directory.
    #[arg(long)]
    pub png: Option<PathBuf>,
    /// Serve a looping player page on localhost.
    #[arg(long)]
    pub play: bool,

    /// QR density profile: print | screen | robust.
    #[arg(long, default_value = "print")]
    pub profile: String,
    /// PDF grid columns.
    #[arg(long)]
    pub cols: Option<u32>,
    /// PDF grid rows.
    #[arg(long)]
    pub rows: Option<u32>,
    /// Player frame rate.
    #[arg(long, default_value_t = 10)]
    pub fps: u32,
    /// HTTP port for --play (0 picks a free port).
    #[arg(long, default_value_t = 0)]
    pub port: u16,
    /// Bind the player page on 0.0.0.0 so a phone on the LAN can display it.
    #[arg(long)]
    pub lan: bool,
    /// Refuse files larger than this many bytes.
    #[arg(long, default_value_t = 1 << 20)]
    pub max_bytes: usize,
    /// gzip the payload when it helps: auto | on | off.
    #[arg(long, default_value = "auto")]
    pub compress: String,
}

pub fn options_for_profile(profile: &str) -> anyhow::Result<QrOptions> {
    Ok(match profile.to_ascii_lowercase().as_str() {
        "print" => QrOptions::print(),
        "screen" => QrOptions::screen(),
        "robust" => QrOptions::robust(),
        other => bail!("未知 profile `{other}`（可选 print | screen | robust）"),
    })
}

/// Symbol size that exactly fills a QR code of the given profile: `capacity - overhead`.
pub fn symbol_size_for(opts: &QrOptions) -> u16 {
    let capacity = ct_qr::payload_capacity(opts.max_version, opts.ecc);
    (capacity.saturating_sub(FRAME_OVERHEAD)).max(64) as u16
}

pub fn run(args: SendArgs) -> anyhow::Result<()> {
    let data = std::fs::read(&args.file)
        .with_context(|| format!("无法读取文件: {}", args.file.display()))?;
    if data.len() > args.max_bytes {
        bail!(
            "文件 {} 字节超过上限 {} 字节（可用 --max-bytes 调整）",
            data.len(),
            args.max_bytes
        );
    }
    if data.is_empty() {
        bail!("空文件没有可传输的内容");
    }

    let compress = match args.compress.as_str() {
        "auto" | "on" | "true" => true,
        "off" | "false" => false,
        other => bail!("未知 --compress 值 `{other}`（可选 auto | on | off）"),
    };

    let file_name = args
        .file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file.bin");
    let container = ct_proto::seal(file_name, &data, compress);
    let opts = options_for_profile(&args.profile)?;
    let symbol_size = symbol_size_for(&opts);
    let encoder = BulkEncoder::new(&container, symbol_size)?;

    let frames = encoder.frames().to_vec();
    let compressed = ct_proto::open(&container)
        .map(|(meta, _)| meta.compression == "gzip")
        .unwrap_or(false);

    println!("文件      : {} ({} 字节)", file_name, data.len());
    println!(
        "容器      : {} 字节{}",
        container.len(),
        if compressed { " (gzip)" } else { "" }
    );
    println!(
        "二维码    : ≤v{} ECC-{:?}, 每帧 {} 字节载荷",
        opts.max_version, opts.ecc, symbol_size
    );
    println!(
        "喷泉编码  : {} 源符号 / {} 块, 共 {} 帧",
        encoder.source_symbols(),
        encoder.blocks(),
        frames.len()
    );
    println!("会话      : 0x{:08X}", encoder.session());

    let mut produced = false;

    if let Some(pdf_path) = &args.pdf {
        let mut pdf_qr = opts;
        pdf_qr.module_px = 1; // embed at module resolution, the printer scales it
        let pdf_opts = ct_pdf::PdfOptions {
            qr: pdf_qr,
            cols: args.cols.unwrap_or(5),
            rows: args.rows.unwrap_or(7),
            title: format!("Optical Transfer · {file_name}"),
        };
        let layout = ct_pdf::write_pdf(pdf_path, &frames, &pdf_opts)?;
        println!(
            "PDF       : {} 页 ({}×{}/页) -> {}",
            layout.pages,
            layout.cols,
            layout.rows,
            pdf_path.display()
        );
        produced = true;
    }

    if let Some(dir) = &args.png {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("无法创建目录: {}", dir.display()))?;
        let mut png_qr = opts;
        png_qr.module_px = 8;
        for (index, frame) in frames.iter().enumerate() {
            let png = ct_qr::render_png(frame, &png_qr)?;
            let path = dir.join(format!("frame-{index:05}.png"));
            std::fs::write(&path, png)
                .with_context(|| format!("无法写入 {}", path.display()))?;
        }
        println!("PNG 序列  : {} 帧 -> {}", frames.len(), dir.display());
        produced = true;
    }

    if args.play {
        let mut play_qr = opts;
        play_qr.module_px = 8;
        let source = BulkSource {
            frames: frames.clone(),
            qr: play_qr,
            session: encoder.session(),
            blocks: encoder.blocks(),
            symbol_size,
            source_symbols: encoder.source_symbols(),
            name: file_name.to_string(),
            size: data.len(),
            compressed,
            fps: args.fps,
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
        println!("用手机/平板打开上面的地址，对准接收端摄像头。Ctrl+C 停止。");
        produced = true;
        std::thread::park();
    }

    if !produced {
        println!();
        println!("没有指定输出。加上 --pdf / --png / --play 之一，例如：");
        println!("  ct send {} --pdf out.pdf", args.file.display());
        println!("  ct send {} --play", args.file.display());
    }

    let per_frame = 1.0 / args.fps.max(1) as f64;
    println!(
        "预计耗时  : 10 fps 全采到 ≈ {:.0} s；50% 采到率 ≈ {:.0} s",
        frames.len() as f64 * per_frame,
        frames.len() as f64 * per_frame * 2.0
    );
    Ok(())
}
