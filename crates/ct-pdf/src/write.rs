//! 用 lopdf 手工组装 PDF 对象树。
//!
//! 输出结构（每页一份资源字典，图像按页编号命名 `/Im0..`）：
//!
//! ```text
//! 1 0 obj <</Type/Catalog /Pages 2 0 R>>            trailer /Root -> 1 0 R
//! 2 0 obj <</Type/Pages /Kids[..] /Count n>>
//! 3 0 obj <</Type/Font /Subtype/Type1 /BaseFont/Helvetica /Encoding/WinAnsiEncoding>>
//! 4 0 obj <</Title(..) /Producer(ct-pdf)>>           trailer /Info -> 4 0 R
//! 5 0 obj <</Type/Page /Parent 2 0 R /MediaBox[..] /Resources<</XObject<</Im0 6 0 R>> /Font<</F1 3 0 R>>>> /Contents 7 0 R>>
//! 6 0 obj <</Type/XObject /Subtype/Image /Width w /Height h /ColorSpace/DeviceGray
//!            /BitsPerComponent 8 /Interpolate false /Filter/FlateDecode /Length n>> stream .. endstream
//! 7 0 obj <</Length n>> stream ...51.2 0 0 51.2 12.6 740.1 cm /Im0 Do... endstream
//! ```
//!
//! 二维码按「一像素一模块」内嵌（`QrOptions::module_px` 由调用方决定，CLI 用 1），
//! 由 PDF 查看器/打印机放大到单元格尺寸，这样文件小、模块边缘也不会有重采样毛刺。

use std::io::Write as _;
use std::path::Path;

use ct_qr::render;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

use crate::layout::{self, Grid};
use crate::{PdfError, PdfLayout, PdfOptions};

/// 把 `frames` 写成 PDF；返回布局信息（页数等）。
pub(crate) fn write(
    path: &Path,
    frames: &[Vec<u8>],
    opts: &PdfOptions,
) -> Result<PdfLayout, PdfError> {
    if opts.cols == 0 || opts.rows == 0 {
        return Err(PdfError::Pdf(
            "grid must have at least one column and one row".to_string(),
        ));
    }

    let layout = PdfLayout::for_frames(frames.len(), opts);
    let grid = Grid::new(opts.cols, opts.rows);

    let mut doc = Document::with_version("1.4");
    // 页树根节点先占好 id，子页要往回引用。
    let pages_id = doc.try_new_object_id().map_err(lopdf_error)?;
    let font_id = doc
        .try_add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            // 标准 14 字体，无需内嵌字形数据。
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        })
        .map_err(lopdf_error)?;
    let catalog_id = doc
        .try_add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        })
        .map_err(lopdf_error)?;
    doc.trailer.set("Root", catalog_id);
    let info_id = doc
        .try_add_object(dictionary! {
            "Producer" => Object::string_literal("ct-pdf"),
            "Title" => Object::string_literal(layout::win_ansi(&opts.title)),
        })
        .map_err(lopdf_error)?;
    doc.trailer.set("Info", info_id);

    let mut page_ids: Vec<ObjectId> = Vec::with_capacity(layout.pages);
    for (page_index, on_page) in frames.chunks(layout.per_page).enumerate() {
        let page_id = build_page(
            &mut doc,
            pages_id,
            font_id,
            &grid,
            page_index,
            layout.pages,
            page_index * layout.per_page,
            on_page,
            opts,
        )?;
        page_ids.push(page_id);
    }

    let kids: Vec<Object> = page_ids.iter().map(|id| Object::Reference(*id)).collect();
    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => kids,
        "Count" => page_ids.len() as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    // 压缩正文流（图像流已经带 /Filter，会被跳过），文本内容通常能缩一半以上。
    doc.compress();

    doc.save(path).map_err(io_error)?;
    Ok(layout)
}

/// 组装一页：渲染本页的帧、内嵌图像 XObject、生成内容流。
#[allow(clippy::too_many_arguments)]
fn build_page(
    doc: &mut Document,
    pages_id: ObjectId,
    font_id: ObjectId,
    grid: &Grid,
    page_index: usize,
    page_count: usize,
    frame_offset: usize,
    frames: &[Vec<u8>],
    opts: &PdfOptions,
) -> Result<ObjectId, PdfError> {
    let mut content = String::new();
    let mut xobjects = Dictionary::new();

    // 标题：左上角一行，过长的用户标题先截断，避免压出右边距。
    let title = layout::truncate_to_width(&opts.title, layout::TITLE_SIZE, grid.content_width());
    layout::show_text(
        &mut content,
        layout::TITLE_SIZE,
        layout::PAGE_MARGIN,
        grid.title_baseline(),
        &title,
    );

    for (slot, frame) in frames.iter().enumerate() {
        // 8bpc 灰度图，一个像素一个模块（具体比例由 opts.qr.module_px 决定）。
        let image = render(frame, &opts.qr)?; // QrError -> PdfError::Qr
        let (width, height) = image.dimensions();
        let compressed = deflate(&image.into_raw())?;

        let xobject = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(width),
                "Height" => i64::from(height),
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
                // 放大时不做插值：模块边缘保持硬边，摄像头更容易采样。
                "Interpolate" => false,
                "Filter" => "FlateDecode",
            },
            compressed,
        );
        let object_id = doc.try_add_object(xobject).map_err(lopdf_error)?;

        let name = format!("Im{slot}");
        xobjects.set(name.clone(), object_id);

        let label = format!("#{:04}", frame_offset + slot);
        let cell = grid.cell(slot, &label);
        // 图像空间是单位正方形，cm 直接把一个像素映射到 side pt。
        content.push_str(&format!(
            "q {side:.2} 0 0 {side:.2} {x:.2} {y:.2} cm /{name} Do Q\n",
            side = cell.side,
            x = cell.image_x,
            y = cell.image_y,
        ));
        layout::show_text(
            &mut content,
            layout::LABEL_SIZE,
            cell.label_x,
            cell.label_y,
            &label,
        );
    }

    // 页脚：页码 + 接收端提示（打印时必须保持 100% 缩放，否则模块尺寸失真）。
    let footer = format!(
        "page {} / {} - {}",
        page_index + 1,
        page_count,
        layout::FOOTER_HINT
    );
    layout::show_text(
        &mut content,
        layout::FOOTER_SIZE,
        layout::PAGE_MARGIN,
        grid.footer_baseline(),
        &footer,
    );

    let content_id = doc
        .try_add_object(Stream::new(dictionary! {}, content.into_bytes()))
        .map_err(lopdf_error)?;
    let proc_set = Object::Array(vec![
        Object::Name(b"PDF".to_vec()),
        Object::Name(b"Text".to_vec()),
        Object::Name(b"ImageB".to_vec()),
    ]);
    let page_id = doc
        .try_add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Real(layout::PAGE_WIDTH as f64),
                Object::Real(layout::PAGE_HEIGHT as f64),
            ]),
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => xobjects,
                "ProcSet" => proc_set,
            },
            "Contents" => content_id,
        })
        .map_err(lopdf_error)?;
    Ok(page_id)
}

/// zlib 压缩（`/FlateDecode` 要的就是 zlib 容器格式）。
fn deflate(data: &[u8]) -> Result<Vec<u8>, PdfError> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(data).map_err(io_error)?;
    encoder.finish().map_err(io_error)
}

fn lopdf_error(err: lopdf::Error) -> PdfError {
    PdfError::Pdf(err.to_string())
}

fn io_error(err: std::io::Error) -> PdfError {
    PdfError::Io(err.to_string())
}
