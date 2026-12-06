//! `ct` – optical transfer tool.
//!
//! Two profiles share one physical channel (QR codes shown on a screen or printed on
//! paper, read back by a camera):
//!
//! * **bulk** – a small file, fountain coded so frames may be lost or shuffled. Output
//!   can be a PDF sheet set, a PNG sequence, or a looping web player page.
//! * **audio** – a WAV file turned into 4 bit ADPCM, chunked, Reed-Solomon protected and
//!   played back near real time by the browser receiver.

mod audio;
mod inspect;
mod recv;
mod send;
mod source;
mod stream;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "ct",
    version,
    about = "Optical transfer (screen / paper -> camera): small files and live audio",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Encode a file into PDF pages, a PNG sequence, or a local web player page.
    Send(send::SendArgs),
    /// Turn an audio file into a looping QR animation for near real time playback.
    Stream(stream::StreamArgs),
    /// Decode photographs / rendered pages back into the original file.
    Recv(recv::RecvArgs),
    /// Serve the WebAssembly receiver page (camera decoding in the browser).
    ServeRecv(ServeRecvArgs),
    /// Show the transmission plan (symbol size, frame count, pages, latency).
    Inspect(InspectArgs),
}

#[derive(Parser, Debug)]
struct ServeRecvArgs {
    /// Directory that contains receiver.html, app.js and pkg/ (built by scripts/build-wasm.ps1).
    #[arg(long, default_value = "web")]
    dir: PathBuf,
    #[arg(long, default_value_t = 8080)]
    port: u16,
    /// Listen on 0.0.0.0 instead of 127.0.0.1.
    #[arg(long)]
    lan: bool,
}

#[derive(Parser, Debug)]
struct InspectArgs {
    /// File to analyse (bulk profile).
    file: Option<PathBuf>,
    /// Analyse the audio stream profile instead.
    #[arg(long)]
    stream: bool,
    /// Audio preset: voice-low | voice | wide | latency | efficient.
    #[arg(long, default_value = "voice")]
    preset: String,
    /// Bulk profile: print | screen | robust.
    #[arg(long, default_value = "print")]
    profile: String,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Send(args) => send::run(args),
        Command::Stream(args) => stream::run(args),
        Command::Recv(args) => recv::run(args),
        Command::ServeRecv(args) => {
            let server = ct_serve::serve_static(
                args.dir.clone(),
                ct_serve::ServeOptions {
                    port: args.port,
                    lan: args.lan,
                },
            )?;
            println!("接收端页面: {}", server.url());
            println!("在浏览器中打开上面的地址，允许摄像头权限即可开始解码。");
            std::thread::park();
            Ok(())
        }
        Command::Inspect(args) => inspect::run(args),
    }
}
