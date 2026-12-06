//! QR rendering and detection: frames <-> grayscale images.
//!
//! Rendering is done by hand from the module matrix (instead of the `qrcode` image
//! backend) because we need exact control over the module pixel scale, the quiet zone
//! and whether the output is color or grayscale.

use image::{GrayImage, Luma};
use qrcode::{EcLevel, QrCode, Version};

#[derive(Debug, thiserror::Error)]
pub enum QrError {
    #[error("payload of {0} bytes does not fit into QR version {1} with the selected ecc level")]
    PayloadTooLarge(usize, u8),
    #[error("invalid QR options: {0}")]
    BadOptions(&'static str),
    #[error("qr encode error: {0}")]
    Encode(String),
    #[error("png encode error: {0}")]
    Png(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ecc {
    L,
    M,
    Q,
    H,
}

impl Ecc {
    fn to_qrcode(self) -> EcLevel {
        match self {
            Ecc::L => EcLevel::L,
            Ecc::M => EcLevel::M,
            Ecc::Q => EcLevel::Q,
            Ecc::H => EcLevel::H,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "l" => Some(Ecc::L),
            "m" => Some(Ecc::M),
            "q" => Some(Ecc::Q),
            "h" => Some(Ecc::H),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct QrOptions {
    pub ecc: Ecc,
    /// Highest QR version that may be used (1..=40).
    pub max_version: u8,
    /// Pixels per QR module.
    pub module_px: u32,
    /// Quiet zone in modules (QR specs require at least 4).
    pub quiet: u32,
}

impl Default for QrOptions {
    fn default() -> Self {
        Self {
            ecc: Ecc::L,
            max_version: 30,
            module_px: 8,
            quiet: 4,
        }
    }
}

impl QrOptions {
    pub fn screen() -> Self {
        Self::default()
    }

    pub fn print() -> Self {
        Self {
            ecc: Ecc::M,
            max_version: 25,
            module_px: 1,
            quiet: 4,
        }
    }

    pub fn robust() -> Self {
        Self {
            ecc: Ecc::Q,
            max_version: 20,
            module_px: 8,
            quiet: 4,
        }
    }

    fn validate(&self) -> Result<(), QrError> {
        if !(1..=40).contains(&self.max_version) {
            return Err(QrError::BadOptions("max_version must be in 1..=40"));
        }
        if self.module_px == 0 {
            return Err(QrError::BadOptions("module_px must be >= 1"));
        }
        if self.quiet < 4 {
            return Err(QrError::BadOptions("quiet zone must be >= 4 modules"));
        }
        Ok(())
    }
}

/// Largest payload (bytes) that fits into `max_version` at the given ecc level.
///
/// The payload is always encoded as one byte-mode segment, so this number is exact and
/// does not depend on the content (the qrcode crate's automatic segmentation can
/// occasionally pick a slightly worse layout at full capacity, which used to make a
/// "fits exactly" frame fail to render).
pub fn payload_capacity(max_version: u8, ecc: Ecc) -> usize {
    let ec = ecc.to_qrcode();
    let version = Version::Normal(max_version as i16);
    let mut lo = 1usize;
    let mut hi = 3000usize;
    let mut best = 0usize;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        if try_encode_byte_mode(&vec![0u8; mid], version, ec).is_some() {
            best = mid;
            lo = mid + 1;
        } else {
            hi = mid.saturating_sub(1);
        }
    }
    best
}

fn try_encode_byte_mode(payload: &[u8], version: Version, ec: EcLevel) -> Option<QrCode> {
    let mut bits = qrcode::bits::Bits::new(version);
    bits.push_byte_data(payload).ok()?;
    bits.push_terminator(ec).ok()?;
    QrCode::with_bits(bits, ec).ok()
}

fn encode(payload: &[u8], opts: &QrOptions) -> Result<QrCode, QrError> {
    let ec = opts.ecc.to_qrcode();
    for version in 1..=opts.max_version as i16 {
        if let Some(code) = try_encode_byte_mode(payload, Version::Normal(version), ec) {
            return Ok(code);
        }
    }
    Err(QrError::PayloadTooLarge(payload.len(), opts.max_version))
}

/// Render `payload` into a grayscale QR image (dark modules = 0, light = 255).
pub fn render(payload: &[u8], opts: &QrOptions) -> Result<GrayImage, QrError> {
    opts.validate()?;
    let code = encode(payload, opts)?;
    let colors = code.to_colors();
    let modules = colors.len().checked_sqrt().ok_or(QrError::BadOptions(
        "module matrix is not square",
    ))?;
    let scale = opts.module_px;
    let quiet = opts.quiet;
    let size = (modules as u32 + 2 * quiet) * scale;
    let mut img = GrayImage::from_pixel(size, size, Luma([255u8]));
    for (i, color) in colors.iter().enumerate() {
        if *color == qrcode::Color::Light {
            continue;
        }
        let mx = (i % modules) as u32;
        let my = (i / modules) as u32;
        let x0 = (mx + quiet) * scale;
        let y0 = (my + quiet) * scale;
        for y in y0..y0 + scale {
            for x in x0..x0 + scale {
                img.put_pixel(x, y, Luma([0u8]));
            }
        }
    }
    Ok(img)
}

/// Render and encode as PNG.
pub fn render_png(payload: &[u8], opts: &QrOptions) -> Result<Vec<u8>, QrError> {
    let img = render(payload, opts)?;
    let mut out = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut out),
        image::ImageFormat::Png,
    )
    .map_err(|err| QrError::Png(err.to_string()))?;
    Ok(out)
}

/// Detect and decode every QR code found in a grayscale image.
///
/// Uses the fast `quirc` detector first (about 30 ms per 1160x1160 frame, i.e. fast
/// enough for live video) and falls back to `rqrr`, which is slower but more tolerant of
/// blurry phone photos.
pub fn decode_all(img: &GrayImage) -> Vec<Vec<u8>> {
    let fast = decode_fast(img);
    if !fast.is_empty() {
        return fast;
    }
    decode_thorough(img)
}

/// Fast path only (quirc). This is what the live audio receiver uses: a screen shows a
/// clean, high contrast code, so the expensive fallback is not worth the frame budget.
pub fn decode_fast(img: &GrayImage) -> Vec<Vec<u8>> {
    let width = img.width() as usize;
    let height = img.height() as usize;
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mut quirc = quircs::Quirc::default();
    let mut out = Vec::new();
    for code in quirc.identify(width, height, img.as_raw()) {
        let Ok(code) = code else { continue };
        match code.decode() {
            Ok(payload) if !payload.payload.is_empty() => out.push(payload.payload),
            _ => {}
        }
    }
    out
}

/// Slower, more tolerant decoder (rqrr). Kept as the fallback for photographs.
pub fn decode_thorough(img: &GrayImage) -> Vec<Vec<u8>> {
    let mut prepared = rqrr::PreparedImage::prepare(img.clone());
    let grids = prepared.detect_grids();
    let mut out = Vec::with_capacity(grids.len());
    for grid in grids {
        // `decode_to` writes the raw payload bytes; the convenience `decode` would
        // convert to a `String` and silently corrupt binary frames.
        let mut payload = Vec::new();
        if grid.decode_to(&mut payload).is_ok() && !payload.is_empty() {
            out.push(payload);
        }
    }
    out
}

/// Decode a single QR code from an image file (PNG/JPEG) without any assumption about
/// the image layout.
pub fn decode_image_file(path: &std::path::Path) -> Result<Vec<Vec<u8>>, QrError> {
    let img = image::open(path)
        .map_err(|err| QrError::Png(err.to_string()))?
        .to_luma8();
    Ok(decode_all(&img))
}

trait CheckedSqrt {
    fn checked_sqrt(self) -> Option<usize>;
}

impl CheckedSqrt for usize {
    fn checked_sqrt(self) -> Option<usize> {
        let root = (self as f64).sqrt() as usize;
        for candidate in root.saturating_sub(1)..=root + 1 {
            if candidate * candidate == self {
                return Some(candidate);
            }
        }
        None
    }
}
