//! ct-pdf 往返测试。
//!
//! 验收目标：60 个 ~900 字节的伪随机帧 -> `write_pdf` -> `read_pdf_frames` 后
//! 载荷集合完全一致，且分页符合 `ceil(60 / 35) == 2`。另外覆盖外来/异常 PDF
//! 不得 panic 的路径，以及一个手工运行的大文件体积测量。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ct_pdf::{read_pdf_frames, write_pdf, PdfError, PdfLayout, PdfOptions};

/// 系统临时目录下的唯一子目录，`Drop` 时自动清理。
///
/// 优先用 `std::env::temp_dir()`；在只允许写工作区的沙箱里（部分 CI /
/// 受限容器）退回 Cargo 给集成测试准备的 `target/tmp`，这条回退同样落在
/// 已被 .gitignore 忽略的目录里，不会污染仓库。
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let unique = format!(
            "ct-pdf-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos()
        );
        let preferred = std::env::temp_dir().join(&unique);
        let path = match create_dir(&preferred) {
            Ok(()) => preferred,
            Err(_) => {
                let fallback = fallback_base().join(&unique);
                create_dir(&fallback)
                    .unwrap_or_else(|err| panic!("create test dir {}: {err}", fallback.display()));
                fallback
            }
        };
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

fn create_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

fn fallback_base() -> PathBuf {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_TMPDIR") {
        return PathBuf::from(dir);
    }
    // CARGO_MANIFEST_DIR = <workspace>/crates/ct-pdf
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("ct-pdf-tests")
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 可复现的伪随机字节（xorshift32），模拟喷泉编码出来的二进制帧。
fn pseudo_random(seed: u32, len: usize) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

#[test]
fn sixty_frames_roundtrip() {
    let dir = TempDir::new("roundtrip");
    let pdf_path = dir.path().join("frames.pdf");
    // 60 帧 × 900 字节 ≈ 54 KB 载荷，默认 5×7 网格 -> 2 页。
    let frames: Vec<Vec<u8>> = (0..60)
        .map(|index| pseudo_random(0x9E37_79B9_u32.wrapping_add(index as u32), 900))
        .collect();
    let options = PdfOptions::default();

    let layout = write_pdf(&pdf_path, &frames, &options).expect("write_pdf");
    assert_eq!(
        layout,
        PdfLayout {
            pages: 2,
            cols: 5,
            rows: 7,
            per_page: 35,
        }
    );
    assert!(pdf_path.is_file(), "PDF 没有落盘");

    let recovered = read_pdf_frames(&pdf_path).expect("read_pdf_frames");
    assert_eq!(recovered.len(), frames.len(), "解出的帧数与写入不一致");
    let decoded: BTreeSet<&Vec<u8>> = recovered.iter().collect();
    let expected: BTreeSet<&Vec<u8>> = frames.iter().collect();
    assert_eq!(decoded, expected, "载荷集合与写入不一致");
}

#[test]
fn layout_pages_follow_the_grid() {
    let options = PdfOptions::default();
    assert_eq!(PdfLayout::for_frames(0, &options).pages, 0);
    assert_eq!(PdfLayout::for_frames(1, &options).pages, 1);
    assert_eq!(PdfLayout::for_frames(35, &options).pages, 1);
    assert_eq!(PdfLayout::for_frames(36, &options).pages, 2);
    assert_eq!(PdfLayout::for_frames(60, &options).pages, 2);
    assert_eq!(PdfLayout::for_frames(71, &options).pages, 3);

    let small = PdfOptions {
        cols: 3,
        rows: 2,
        ..PdfOptions::default()
    };
    let layout = PdfLayout::for_frames(7, &small);
    assert_eq!((layout.per_page, layout.pages), (6, 2));
    // 0×0 网格退化成 1 帧/页，不能除零。
    let degenerate = PdfOptions {
        cols: 0,
        rows: 0,
        ..PdfOptions::default()
    };
    let layout = PdfLayout::for_frames(3, &degenerate);
    assert_eq!((layout.per_page, layout.pages), (1, 3));
}

#[test]
fn written_objects_match_the_contract() {
    let dir = TempDir::new("objects");
    let pdf_path = dir.path().join("one-frame.pdf");
    let frames = vec![pseudo_random(0x5151_5151, 900)];
    write_pdf(&pdf_path, &frames, &PdfOptions::default()).expect("write_pdf");

    let document = lopdf::Document::load(&pdf_path).expect("load written pdf");
    let pages = document.get_pages();
    assert_eq!(pages.len(), 1, "1 帧应当只有 1 页");
    let page_id = *pages.values().next().unwrap();

    // 每帧一张 8bpc DeviceGray 图，FlateDecode + Interpolate false。
    let images = document.get_page_images(page_id).expect("page images");
    assert_eq!(images.len(), 1);
    let image = &images[0];
    assert_eq!(image.color_space.as_deref(), Some("DeviceGray"));
    assert_eq!(image.bits_per_component, Some(8));
    assert_eq!(
        image.filters.as_deref().map(|filters| filters.join(",")),
        Some("FlateDecode".to_string())
    );
    assert_eq!(
        image
            .origin_dict
            .get(b"Interpolate")
            .and_then(|object| object.as_bool())
            .ok(),
        Some(false)
    );
    // 图像尺寸必须与 ct_qr::render 的输出完全一致（一模块一像素，含静区）。
    let reference =
        ct_qr::render(&frames[0], &ct_qr::QrOptions::print()).expect("render reference");
    assert_eq!(
        (image.width, image.height),
        (i64::from(reference.width()), i64::from(reference.height()))
    );

    // 正文流里有标签与页码提示。
    let contents = document.get_page_contents(page_id);
    assert_eq!(contents.len(), 1);
    let content = document
        .get_object(contents[0])
        .and_then(|object| object.as_stream())
        .and_then(|stream| stream.decompressed_content())
        .expect("decompress content stream");
    let content = String::from_utf8_lossy(&content);
    assert!(content.contains("(#0000)"), "缺少序号标签: {content}");
    assert!(content.contains("page 1 / 1"), "缺少页码: {content}");
    assert!(content.contains("print at 100%"), "缺少打印提示: {content}");
}

#[test]
fn mixed_payload_sizes_roundtrip() {
    // 不同载荷长度会落在不同 QR 版本上（21x21 到 121x121），读端都要能解出来。
    let dir = TempDir::new("mixed");
    let pdf_path = dir.path().join("mixed.pdf");
    let frames: Vec<Vec<u8>> = [1usize, 50, 300, 700, 900]
        .iter()
        .enumerate()
        .map(|(index, &len)| pseudo_random(0xABCD_0000_u32.wrapping_add(index as u32), len))
        .collect();

    let layout = write_pdf(&pdf_path, &frames, &PdfOptions::default()).expect("write_pdf");
    assert_eq!(layout.pages, 1);

    let recovered = read_pdf_frames(&pdf_path).expect("read_pdf_frames");
    let decoded: BTreeSet<&Vec<u8>> = recovered.iter().collect();
    let expected: BTreeSet<&Vec<u8>> = frames.iter().collect();
    assert_eq!(decoded, expected);
}

#[test]
fn oversized_frame_is_reported_as_qr_error() {
    let dir = TempDir::new("oversized");
    let pdf_path = dir.path().join("oversized.pdf");
    // 2000 字节超过默认 print() 选项（ECC-M / v25）的容量。
    let frames = vec![vec![0x5Au8; 2000]];
    assert!(matches!(
        write_pdf(&pdf_path, &frames, &PdfOptions::default()),
        Err(PdfError::Qr(_))
    ));
    assert!(!pdf_path.exists(), "渲染失败时不应留下半成品 PDF");
}

#[test]
fn encrypted_pdf_never_panics() {
    let dir = TempDir::new("encrypted");
    let pdf_path = dir.path().join("encrypted.pdf");
    write_encrypted_marker_pdf(&pdf_path);
    // 加密文档的流内是密文，实现里 `is_encrypted()` 直接返回 Unsupported；
    // 如果手工构造的加密字典不被 lopdf 接受，则退化成普通 Err。两种都可以，但不能 panic。
    match read_pdf_frames(&pdf_path) {
        Err(PdfError::Unsupported) | Err(PdfError::Pdf(_)) => {}
        other => panic!("encrypted PDF 的读取结果不符合预期: {other:?}"),
    }
}

#[test]
fn empty_frame_list_writes_a_valid_file() {
    let dir = TempDir::new("empty");
    let pdf_path = dir.path().join("empty.pdf");
    let layout = write_pdf(&pdf_path, &[], &PdfOptions::default()).expect("write_pdf");
    assert_eq!(layout.pages, 0);
    assert!(pdf_path.is_file());
    assert!(matches!(
        read_pdf_frames(&pdf_path),
        Err(PdfError::Unsupported)
    ));
}

#[test]
fn zero_grid_is_rejected() {
    let dir = TempDir::new("bad-grid");
    let pdf_path = dir.path().join("bad.pdf");
    let options = PdfOptions {
        cols: 0,
        rows: 7,
        ..PdfOptions::default()
    };
    assert!(matches!(
        write_pdf(&pdf_path, &[b"payload".to_vec()], &options),
        Err(PdfError::Pdf(_))
    ));
}

#[test]
fn read_missing_file_is_an_error() {
    let missing = std::env::temp_dir().join("ct-pdf-definitely-missing-file.pdf");
    assert!(matches!(read_pdf_frames(&missing), Err(PdfError::Pdf(_))));
}

#[test]
fn read_garbage_is_an_error_not_a_panic() {
    let dir = TempDir::new("garbage");
    let pdf_path = dir.path().join("garbage.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\nthis is not a real document").expect("write garbage");
    assert!(read_pdf_frames(&pdf_path).is_err());
}

#[test]
fn text_only_pdf_is_unsupported() {
    let dir = TempDir::new("text-only");
    let pdf_path = dir.path().join("text.pdf");
    write_foreign_pdf(&pdf_path, None);
    assert!(matches!(
        read_pdf_frames(&pdf_path),
        Err(PdfError::Unsupported)
    ));
}

#[test]
fn cmyk_image_pdf_is_unsupported() {
    let dir = TempDir::new("cmyk");
    let pdf_path = dir.path().join("cmyk.pdf");
    // 8bpc CMYK：本工具只写灰度，这种图必须被跳过而不是误当成帧。
    let pixels = vec![0x40u8; 8 * 8 * 4];
    write_foreign_pdf(&pdf_path, Some(("DeviceCMYK", 8, 8, 8, pixels)));
    assert!(matches!(
        read_pdf_frames(&pdf_path),
        Err(PdfError::Unsupported)
    ));
}

#[test]
fn non_qr_gray_image_pdf_is_unsupported() {
    let dir = TempDir::new("gray");
    let pdf_path = dir.path().join("gray.pdf");
    // 32×32 纯白 8bpc 灰度图：形态对，但不是二维码。
    write_foreign_pdf(
        &pdf_path,
        Some(("DeviceGray", 8, 32, 32, vec![0xFF; 32 * 32])),
    );
    assert!(matches!(
        read_pdf_frames(&pdf_path),
        Err(PdfError::Unsupported)
    ));
}

/// ~1 MB 载荷的 PDF 页数/体积测量（手工运行）：
///
/// `cargo test -p ct-pdf --test roundtrip -- --ignored --nocapture`
#[test]
#[ignore = "手工测量 ~1MB 帧集的页数与体积"]
fn measure_one_megabyte_pdf() {
    const FRAME_BYTES: usize = 900;
    // 1165 × 900 B ≈ 1.02 MB 载荷，正好是「1 MB 左右」的帧集。
    const FRAME_COUNT: usize = 1_048_576 / FRAME_BYTES;

    let dir = TempDir::new("measure");
    let pdf_path = dir.path().join("one-megabyte.pdf");
    let frames: Vec<Vec<u8>> = (0..FRAME_COUNT)
        .map(|index| pseudo_random(0x1234_5678_u32.wrapping_add(index as u32), FRAME_BYTES))
        .collect();
    let payload_bytes: usize = frames.iter().map(Vec::len).sum();
    let options = PdfOptions::default();

    let started = std::time::Instant::now();
    let layout = write_pdf(&pdf_path, &frames, &options).expect("write_pdf");
    let write_time = started.elapsed();
    let pdf_bytes = std::fs::metadata(&pdf_path).expect("metadata").len();

    println!(
        "载荷 {} 帧 × {} B = {:.2} MB",
        frames.len(),
        FRAME_BYTES,
        payload_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "PDF  {} 页 ({}×{}/页), {:.2} MB, 写入耗时 {:?}",
        layout.pages,
        layout.cols,
        layout.rows,
        pdf_bytes as f64 / (1024.0 * 1024.0),
        write_time
    );
    assert_eq!(layout.pages, FRAME_COUNT.div_ceil(35));
    assert!(pdf_bytes > 0);

    // 读回同样规模的文件，确认大文件路径也没有退化。
    let started = std::time::Instant::now();
    let recovered = read_pdf_frames(&pdf_path).expect("read_pdf_frames");
    let read_time = started.elapsed();
    let decoded: BTreeSet<&Vec<u8>> = recovered.iter().collect();
    let expected: BTreeSet<&Vec<u8>> = frames.iter().collect();
    println!(
        "读回 {} 帧, 耗时 {:?}, 集合一致 = {}",
        recovered.len(),
        read_time,
        decoded == expected
    );
    assert_eq!(decoded, expected);
}

/// 造一个非本工具生成的 PDF：可选塞一张指定色域的图像 XObject。
fn write_foreign_pdf(path: &Path, image: Option<(&str, i64, u32, u32, Vec<u8>)>) {
    use lopdf::{dictionary, Document, Object, Stream};

    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();

    let mut resources = dictionary! {};
    let mut content: Vec<u8> = b"BT /F1 12 Tf 72 720 Td (hello) Tj ET".to_vec();
    if let Some((color_space, bits, width, height, pixels)) = image {
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(width),
                "Height" => i64::from(height),
                "ColorSpace" => color_space,
                "BitsPerComponent" => bits,
            },
            pixels,
        ));
        resources.set(
            "XObject",
            dictionary! {
                "Im0" => image_id,
            },
        );
        content.extend_from_slice(b"\nq 100 0 0 100 72 500 cm /Im0 Do Q");
    }
    let content_id = document.add_object(Stream::new(dictionary! {}, content));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => Object::Array(vec![
            Object::Integer(0),
            Object::Integer(0),
            Object::Integer(595),
            Object::Integer(842),
        ]),
        "Resources" => resources,
        "Contents" => content_id,
    });
    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(page_id)],
        "Count" => 1,
    };
    document.objects.insert(pages_id, Object::Dictionary(pages));
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(path).expect("save foreign pdf");
}

/// 造一个 trailer 带 `/Encrypt` 的最小 PDF（不真正加密，只触发加密检测路径）。
fn write_encrypted_marker_pdf(path: &Path) {
    use lopdf::{dictionary, Document, Object, Stream};

    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => Object::Array(vec![
            Object::Integer(0),
            Object::Integer(0),
            Object::Integer(595),
            Object::Integer(842),
        ]),
        "Contents" => content_id,
    });
    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(page_id)],
        "Count" => 1,
    };
    document.objects.insert(pages_id, Object::Dictionary(pages));
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);

    let encrypt_id = document.add_object(dictionary! {
        "Filter" => "Standard",
        "V" => 1i64,
        "R" => 2i64,
        "O" => Object::string_literal(vec![0u8; 32]),
        "U" => Object::string_literal(vec![0u8; 32]),
        "P" => -44i64,
    });
    document.trailer.set("Encrypt", encrypt_id);
    document.save(path).expect("save marker-encrypted pdf");
}
