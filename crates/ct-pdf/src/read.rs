//! 从 PDF 里取回帧载荷。
//!
//! 只认本工具 [`crate::write_pdf`] 写出的形态：图像 XObject 是 8bpc、
//! `/DeviceGray`、`/Filter /FlateDecode`。不依赖任何 PDF 光栅化器（pdfium /
//! mupdf），直接取流对象解压得到原始像素，再交给 `ct_qr::decode_all`。
//!
//! 由于写入端按「一模块一像素」内嵌，读回来的图像先按原分辨率解码，少数在
//! 1 像素/模块下检测不到的再整数倍最近邻放大重试（见 [`decode_payloads`]）。
//!
//! 读路径的约定是「绝不 panic」：任何结构异常都退化成跳过该图像或返回
//! [`PdfError`]，一个载荷都解不出来时返回 [`PdfError::Unsupported`]。

use std::path::Path;

use ct_qr::decode_all;
use image::GrayImage;
use lopdf::xobject::PdfImage;
use lopdf::Document;

use crate::PdfError;

/// 单张内嵌图像的像素上限。
///
/// 本工具在 `module_px = 1` 时最多约 (177 + 2*4)^2 ≈ 3.4 万像素；留到 400 万
/// 既容得下 `module_px` 调大的自产文件，也能挡住外来 PDF 里的大图与
/// 解压炸弹，避免在无关图像上白跑二维码检测。
const MAX_IMAGE_PIXELS: usize = 4 * 1024 * 1024;

/// 解码前希望图像达到的最长边像素数；模块级内嵌的图像会按整数倍放大到这里。
const DECODE_TARGET_PX: u32 = 480;
/// 放大倍数上限，避免异常小的图像被放大到不合理的大小。
const MAX_UPSCALE: u32 = 8;

/// 逐页、逐图提取并解码，返回所有解出的帧载荷（保持页面顺序）。
pub(crate) fn read(path: &Path) -> Result<Vec<Vec<u8>>, PdfError> {
    let document = Document::load(path).map_err(|err| PdfError::Pdf(err.to_string()))?;

    // 加密文档的流内容在内存里仍是密文，还原不出像素。
    if document.is_encrypted() {
        return Err(PdfError::Unsupported);
    }

    let mut payloads = Vec::new();
    for (_page_number, page_id) in document.get_pages() {
        let images = document
            .get_page_images(page_id)
            .map_err(|err| PdfError::Pdf(err.to_string()))?;
        for image in images {
            payloads.extend(decode_image(&document, &image));
        }
    }

    if payloads.is_empty() {
        return Err(PdfError::Unsupported);
    }
    Ok(payloads)
}

/// 把一张图像 XObject 还原成 `GrayImage`，解码其中的二维码。
///
/// 不符合本工具图像形态的（无色域 / 非灰度 / 非 8bpc / 用了 DCT 等解码器 /
/// 尺寸异常）直接返回空，不当作错误：一个 PDF 里可能混着无关图像。
fn decode_image(document: &Document, image: &PdfImage<'_>) -> Vec<Vec<u8>> {
    // 8bpc 灰度图每像素 1 字节，行宽天然按字节对齐，不需要处理行列填充。
    if image.bits_per_component != Some(8) {
        return Vec::new();
    }
    match image.color_space.as_deref() {
        Some(name) if name.eq_ignore_ascii_case("DeviceGray") => {}
        _ => return Vec::new(),
    }
    // 除 FlateDecode 以外的过滤器（DCTDecode / JPXDecode / CCITTFaxDecode ...）
    // 解出来的不是原始采样值，本工具不会写这种流，也无法还原成像素。
    if let Some(filters) = &image.filters {
        if filters
            .iter()
            .any(|filter| !filter.eq_ignore_ascii_case("FlateDecode"))
        {
            return Vec::new();
        }
    }

    let (Ok(width), Ok(height)) = (u32::try_from(image.width), u32::try_from(image.height)) else {
        return Vec::new();
    };
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let Some(expected) = (width as usize).checked_mul(height as usize) else {
        return Vec::new();
    };
    if expected > MAX_IMAGE_PIXELS {
        return Vec::new();
    }

    let Ok(object) = document.get_object(image.id) else {
        return Vec::new();
    };
    let Ok(stream) = object.as_stream() else {
        return Vec::new();
    };
    // 解压上限恰好设成一帧所需字节数：既接受正常文件（输出正好 expected 字节），
    // 又让 `/Width` `/Height` 撒谎或压缩炸弹在分配大量内存之前失败。
    let Ok(mut pixels) = stream.decompressed_content_with_limit(expected) else {
        return Vec::new();
    };
    if pixels.len() < expected {
        return Vec::new();
    }
    pixels.truncate(expected);

    let Some(gray) = GrayImage::from_raw(width, height, pixels) else {
        return Vec::new();
    };
    decode_payloads(&gray)
}

/// 先按原分辨率解码，失败再放大重试。
///
/// 大部分图像在恰好 1 像素/模块时也能直接解出，这条快路径省掉放大和额外检测
/// 的开销；少数检测不到的（实测 60 个随机 v24 载荷里有 16 个）再走
/// [`fit_for_decoding`] 放大后重试。
fn decode_payloads(gray: &GrayImage) -> Vec<Vec<u8>> {
    let payloads = decode_all(gray);
    if !payloads.is_empty() {
        return payloads;
    }
    decode_all(&fit_for_decoding(gray.clone()))
}

/// 解码前把「按模块分辨率内嵌」的图像整数放大到约 [`DECODE_TARGET_PX`] 像素。
///
/// 写入端把二维码按一模块一像素内嵌（`QrOptions::print()` 的 `module_px = 1`），
/// 而 rqrr 的网格检测在恰好 1 像素/模块时并不可靠：实测 60 个随机 v24 载荷里
/// 有 16 个检测不到，最近邻放大 2x 后 60/60 全部命中。整数倍最近邻不改变模块
/// 矩阵，只是给检测器更多像素，所以对写入端是透明的。
fn fit_for_decoding(image: GrayImage) -> GrayImage {
    let longest = image.width().max(image.height());
    if longest == 0 || longest >= DECODE_TARGET_PX {
        return image;
    }
    let factor = DECODE_TARGET_PX.div_ceil(longest).clamp(1, MAX_UPSCALE);
    image::imageops::resize(
        &image,
        image.width() * factor,
        image.height() * factor,
        image::imageops::FilterType::Nearest,
    )
}
