//! Ad-hoc decoder benchmark: how does rqrr detection cost scale with image size?
//!
//! Run with: cargo run --release -p ct-qr --example bench -- <image.png>

use std::time::Instant;

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "out/httpaudio/frame-00001.png".to_string());
    let image = image::open(&path).expect("open image").to_luma8();
    println!("source: {}x{}", image.width(), image.height());

    for target in [1160u32, 960, 840, 720, 600, 480, 360] {
        let scaled = if image.width() <= target {
            image.clone()
        } else {
            image::imageops::resize(
                &image,
                target,
                target,
                image::imageops::FilterType::Triangle,
            )
        };
        let mut decoded = 0usize;
        let iterations = 5;
        let start = Instant::now();
        for _ in 0..iterations {
            if !ct_qr::decode_all(&scaled).is_empty() {
                decoded += 1;
            }
        }
        let elapsed = start.elapsed().as_secs_f64() / iterations as f64;
        println!(
            "target {:>4}px: {:>7.1} ms/frame ({:>5.1} fps), decoded {}/{}",
            target,
            elapsed * 1000.0,
            1.0 / elapsed,
            decoded,
            iterations
        );
    }
}
