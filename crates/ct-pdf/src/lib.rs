//! Printable carrier for optical transfer frames.
//!
//! The writer lays the frames out on A4 pages as one grayscale image per code. Each QR
//! code is embedded at *module resolution* (one image pixel per QR module) and scaled by
//! the PDF viewer / printer, which keeps the file small and the modules crisp.
//!
//! The reader only understands PDFs produced by [`write_pdf`]: it walks the pages,
//! extracts the embedded grayscale images and decodes them. No PDF rasterizer (pdfium,
//! mupdf, ...) is required.

use std::path::Path;

use ct_qr::QrOptions;

mod layout;
mod read;
mod write;

#[derive(Debug, thiserror::Error)]
pub enum PdfError {
    #[error("io error: {0}")]
    Io(String),
    #[error("pdf error: {0}")]
    Pdf(String),
    #[error("qr error: {0}")]
    Qr(#[from] ct_qr::QrError),
    #[error("pdf does not contain optical transfer frames produced by this tool")]
    Unsupported,
}

#[derive(Clone, Debug)]
pub struct PdfOptions {
    pub qr: QrOptions,
    pub cols: u32,
    pub rows: u32,
    pub title: String,
}

impl Default for PdfOptions {
    fn default() -> Self {
        Self {
            qr: QrOptions::print(),
            cols: 5,
            rows: 7,
            title: "Optical Transfer".to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdfLayout {
    pub pages: usize,
    pub cols: u32,
    pub rows: u32,
    pub per_page: usize,
}

impl PdfLayout {
    pub fn for_frames(count: usize, opts: &PdfOptions) -> Self {
        // 用饱和乘法防止极端 cols/rows 在 debug 下溢出 panic；实际网格远小于此。
        let per_page = opts.cols.saturating_mul(opts.rows).max(1) as usize;
        Self {
            pages: count.div_ceil(per_page),
            cols: opts.cols,
            rows: opts.rows,
            per_page,
        }
    }
}

/// Render `frames` onto A4 pages and write a printable PDF to `path`.
///
/// Every frame becomes one grayscale image XObject (one image pixel per QR module, see
/// [`PdfOptions::qr`]) laid out on a `cols` x `rows` grid. Returns the resulting
/// [`PdfLayout`] so callers can report the page count.
pub fn write_pdf(
    path: &Path,
    frames: &[Vec<u8>],
    opts: &PdfOptions,
) -> Result<PdfLayout, PdfError> {
    write::write(path, frames, opts)
}

/// Extract every optical-transfer frame embedded in a PDF produced by [`write_pdf`].
///
/// Returns [`PdfError::Unsupported`] when the document contains no decodable frame image
/// (a foreign PDF, an encrypted document, CMYK/DCT images, ...).
pub fn read_pdf_frames(path: &Path) -> Result<Vec<Vec<u8>>, PdfError> {
    read::read(path)
}
