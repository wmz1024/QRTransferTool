//! Tiny blocking HTTP server used by the sender side.
//!
//! * [`serve_player`] serves the animated-QR player page plus `/f/{seq}.png` frames. It
//!   is used both for `ct send --play` (bulk file) and `ct stream` (audio): the page does
//!   not care what the frames mean, it only paces them.
//! * [`serve_static`] serves a directory (the WebAssembly receiver page).

use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tiny_http::{Header, Request, Response, Server as HttpServer, StatusCode};

const PLAYER_HTML: &str = include_str!("../../../web/player.html");
const PLAYER_JS: &str = include_str!("../../../web/player.js");
const FRAME_CACHE: usize = 192;

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("cannot bind server: {0}")]
    Bind(String),
    #[error("io error: {0}")]
    Io(String),
}

/// Anything that can hand out QR frames as PNG images.
pub trait FrameSource: Send + Sync {
    /// `true` when `frame_png` accepts an ever growing sequence number (looping audio).
    fn unlimited(&self) -> bool;
    /// Number of frames in one pass (including the leading descriptor, for audio).
    fn cycle_len(&self) -> usize;
    fn frame_png(&mut self, seq: usize) -> Option<Vec<u8>>;
    fn meta_json(&self) -> String;
}

#[derive(Clone, Copy, Debug)]
pub struct ServeOptions {
    pub port: u16,
    pub lan: bool,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self { port: 0, lan: false }
    }
}

pub struct Server {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    http: Arc<HttpServer>,
    handle: Option<JoinHandle<()>>,
}

impl Server {
    pub fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn is_lan(&self) -> bool {
        !self.addr.ip().is_loopback()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.http.unblock();
        // Wake the accept loop in case `unblock` races with a pending poll.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(150));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn spawn(addr: SocketAddr, handler: impl Fn(Request) + Send + 'static) -> Result<Server, ServeError> {
    let http = Arc::new(HttpServer::http(addr).map_err(|err| ServeError::Bind(err.to_string()))?);
    let addr = http
        .server_addr()
        .to_ip()
        .ok_or_else(|| ServeError::Bind("server did not bind to an IP socket".to_string()))?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let http_thread = http.clone();
    let handle = thread::spawn(move || {
        for request in http_thread.incoming_requests() {
            handler(request);
        }
    });
    Ok(Server {
        addr,
        shutdown,
        http,
        handle: Some(handle),
    })
}

fn bind_addr(port: u16, lan: bool) -> SocketAddr {
    let ip = if lan {
        std::net::Ipv4Addr::UNSPECIFIED
    } else {
        std::net::Ipv4Addr::LOCALHOST
    };
    SocketAddr::from((ip, port))
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "wasm" => "application/wasm",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "map" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn reply(request: Request, status: u16, content_type: &str, body: Vec<u8>) {
    let header = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes())
        .expect("static header is valid");
    let response = Response::from_data(body)
        .with_status_code(StatusCode(status))
        .with_header(header)
        .with_header(
            Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]).expect("valid header"),
        );
    let _ = request.respond(response);
}

fn reply_text(request: Request, status: u16, message: &str) {
    reply(request, status, "text/plain; charset=utf-8", message.as_bytes().to_vec());
}

/// Serve the animated QR player page and its frames.
pub fn serve_player(
    source: Box<dyn FrameSource>,
    opts: ServeOptions,
) -> Result<Server, ServeError> {
    let cache: Arc<Mutex<HashMap<usize, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let source = Arc::new(Mutex::new(source));
    let meta = source
        .lock()
        .map(|guard| guard.meta_json())
        .unwrap_or_else(|_| "{}".to_string());

    spawn(bind_addr(opts.port, opts.lan), move |request| {
        let url = request.url().to_string();
        let path = url.split('?').next().unwrap_or("/");
        match path {
            "/" | "/index.html" => reply(request, 200, "text/html; charset=utf-8", PLAYER_HTML.as_bytes().to_vec()),
            "/player.js" => reply(request, 200, "text/javascript; charset=utf-8", PLAYER_JS.as_bytes().to_vec()),
            "/api/meta" => {
                let body = source
                    .lock()
                    .map(|guard| guard.meta_json())
                    .unwrap_or_else(|_| meta.clone());
                reply(request, 200, "application/json; charset=utf-8", body.into_bytes());
            }
            "/favicon.ico" => reply(request, 204, "image/x-icon", Vec::new()),
            other => {
                if let Some(rest) = other.strip_prefix("/f/") {
                    let name = rest.strip_suffix(".png").unwrap_or(rest);
                    match name.parse::<usize>() {
                        Ok(seq) => {
                            let cached = cache.lock().ok().and_then(|guard| guard.get(&seq).cloned());
                            let png = match cached {
                                Some(png) => Some(png),
                                None => {
                                    let rendered = source
                                        .lock()
                                        .ok()
                                        .and_then(|mut guard| guard.frame_png(seq));
                                    if let Some(png) = &rendered {
                                        if let Ok(mut guard) = cache.lock() {
                                            if guard.len() >= FRAME_CACHE {
                                                guard.clear();
                                            }
                                            guard.insert(seq, png.clone());
                                        }
                                    }
                                    rendered
                                }
                            };
                            match png {
                                Some(png) => reply(request, 200, "image/png", png),
                                None => reply_text(request, 404, "frame out of range"),
                            }
                        }
                        Err(_) => reply_text(request, 400, "bad frame index"),
                    }
                } else {
                    reply_text(request, 404, "not found")
                }
            }
        }
    })
}

fn safe_join(root: &Path, url_path: &str) -> Option<PathBuf> {
    let trimmed = url_path.trim_start_matches('/');
    let relative = Path::new(trimmed);
    let mut out = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

/// Serve a directory of static assets (receiver page). `/` maps to `receiver.html`.
pub fn serve_static(root: PathBuf, opts: ServeOptions) -> Result<Server, ServeError> {
    spawn(bind_addr(opts.port, opts.lan), move |request| {
        let url = request.url().to_string();
        let path = url.split('?').next().unwrap_or("/");
        let target = if path == "/" || path.is_empty() {
            // GitHub Pages serves `index.html` for `/`, so the local server must do the
            // same (the landing page links to the sender and receiver pages). Older
            // builds only had receiver.html, hence the fallback.
            let index = root.join("index.html");
            if index.exists() {
                index
            } else {
                root.join("receiver.html")
            }
        } else {
            match safe_join(&root, path) {
                Some(path) => path,
                None => {
                    reply_text(request, 400, "bad path");
                    return;
                }
            }
        };
        if !target.is_file() {
            reply_text(request, 404, "not found");
            return;
        }
        match std::fs::read(&target) {
            Ok(body) => {
                let content_type = content_type_for(&target);
                reply(request, 200, content_type, body);
            }
            Err(err) => reply_text(request, 500, &format!("read error: {err}")),
        }
    })
}

/// Print a QR code for a URL into the terminal (half block characters).
pub fn terminal_qr(url: &str) -> Option<String> {
    let code = qrcode_terminal(url)?;
    Some(code)
}

fn qrcode_terminal(url: &str) -> Option<String> {
    // Implemented here to keep the CLI free of terminal rendering code.
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let width = code.to_colors().len();
    let side = (width as f64).sqrt() as usize;
    if side * side != width {
        return None;
    }
    let colors = code.to_colors();
    let dark = |x: usize, y: usize| colors[y * side + x] == qrcode::Color::Dark;
    let mut out = String::with_capacity((side + 2) * (side / 2 + 1) * 2);
    // top quiet zone
    for _ in 0..2 {
        out.push_str(&"\u{2588}".repeat(side + 4));
        out.push('\n');
    }
    for y in (0..side).step_by(2) {
        out.push_str("\u{2588}\u{2588}");
        for x in 0..side {
            let top = dark(x, y);
            let bottom = if y + 1 < side { dark(x, y + 1) } else { false };
            out.push(match (top, bottom) {
                (true, true) => '\u{2588}',
                (true, false) => '\u{2580}',
                (false, true) => '\u{2584}',
                (false, false) => ' ',
            });
        }
        out.push_str("\u{2588}\u{2588}\n");
    }
    for _ in 0..2 {
        out.push_str(&"\u{2588}".repeat(side + 4));
        out.push('\n');
    }
    Some(out)
}
