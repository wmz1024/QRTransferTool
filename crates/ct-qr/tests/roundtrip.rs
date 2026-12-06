use ct_qr::{decode_all, payload_capacity, render, render_png, Ecc, QrOptions};

#[test]
fn binary_payload_roundtrip() {
    // Deliberately binary: exercising the decoder's raw byte path (not UTF-8 strings).
    let payload: Vec<u8> = (0..1200u32).map(|i| ((i * 37) % 256) as u8).collect();
    let opts = QrOptions {
        ecc: Ecc::L,
        max_version: 30,
        module_px: 3,
        quiet: 4,
    };
    let img = render(&payload, &opts).expect("render");
    let decoded = decode_all(&img);
    assert!(
        decoded.iter().any(|candidate| candidate == &payload),
        "decoded payloads: {:?}",
        decoded.iter().map(Vec::len).collect::<Vec<_>>()
    );
}

#[test]
fn png_roundtrip_through_file_format() {
    let payload = b"optical transfer test payload".to_vec();
    let opts = QrOptions {
        ecc: Ecc::Q,
        max_version: 20,
        module_px: 4,
        quiet: 4,
    };
    let png = render_png(&payload, &opts).expect("png");
    let img = image::load_from_memory(&png).expect("decode png").to_luma8();
    let decoded = decode_all(&img);
    assert!(decoded.iter().any(|candidate| candidate == &payload));
}

#[test]
fn capacity_is_monotonic_and_plausible() {
    let small = payload_capacity(25, Ecc::M);
    let large = payload_capacity(40, Ecc::L);
    assert!(small > 500, "v25 M should hold at least 500 bytes, got {small}");
    assert!(large > 2500, "v40 L should hold ~2900 bytes, got {large}");
    assert!(payload_capacity(10, Ecc::L) < payload_capacity(20, Ecc::L));
}

#[test]
fn oversized_payload_is_reported() {
    let payload = vec![0u8; 5000];
    let opts = QrOptions {
        ecc: Ecc::L,
        max_version: 10,
        module_px: 2,
        quiet: 4,
    };
    assert!(render(&payload, &opts).is_err());
}

#[test]
fn rejects_invalid_options() {
    let opts = QrOptions {
        ecc: Ecc::L,
        max_version: 0,
        module_px: 2,
        quiet: 4,
    };
    assert!(render(b"x", &opts).is_err());
}

#[test]
fn quirc_fast_path_handles_full_capacity_frames() {
    let capacity = ct_qr::payload_capacity(30, ct_qr::Ecc::L);
    let payload: Vec<u8> = (0..capacity).map(|i| ((i * 131 + 17) % 256) as u8).collect();
    let opts = ct_qr::QrOptions { ecc: ct_qr::Ecc::L, max_version: 30, module_px: 3, quiet: 4 };
    let img = ct_qr::render(&payload, &opts).expect("render");
    let fast = ct_qr::decode_fast(&img);
    assert!(fast.iter().any(|p| p == &payload), "quirc failed on a clean render");
    let all = ct_qr::decode_all(&img);
    assert!(all.iter().any(|p| p == &payload));
}

#[test]
fn random_noise_never_panics() {
    let mut state = 0x1234_5678u32;
    for _ in 0..3 {
        let mut img = image::GrayImage::new(320, 240);
        for pixel in img.pixels_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            pixel.0[0] = (state >> 24) as u8;
        }
        let _ = ct_qr::decode_all(&img);
        let _ = ct_qr::decode_fast(&img);
        let _ = ct_qr::decode_thorough(&img);
    }
}

#[test]
fn tiny_and_blank_images_are_safe() {
    let blank = image::GrayImage::from_pixel(8, 8, image::Luma([255u8]));
    assert!(ct_qr::decode_all(&blank).is_empty());
    let one = image::GrayImage::from_pixel(1, 1, image::Luma([0u8]));
    assert!(ct_qr::decode_all(&one).is_empty());
}
