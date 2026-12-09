//! Normalization tests (ARCHITECTURE.md §5.2): downscale to max dim,
//! pass-through within limits, re-encode on oversize, reject garbage.

#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255])
    });
    let mut buf = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .expect("encode png");
    buf
}

#[test]
fn large_png_is_downscaled_preserving_aspect() {
    let original = png_bytes(5000, 3000);
    let norm = rustcord_media::normalize_image(&original, 4096, 100 * 1024 * 1024)
        .expect("normalize large png");
    assert_eq!(norm.mime, "image/png");
    assert_eq!((norm.width, norm.height), (4096, 2457));

    // The output must itself be a decodable PNG with those dims.
    let decoded = image::load_from_memory(&norm.bytes).expect("decode normalized png");
    assert_eq!((decoded.width(), decoded.height()), (4096, 2457));

    let original_ratio = f64::from(5000) / f64::from(3000);
    let normalized_ratio = f64::from(norm.width) / f64::from(norm.height);
    assert!(
        (original_ratio - normalized_ratio).abs() < 0.01,
        "aspect changed"
    );
}

#[test]
fn small_png_passes_through_byte_identical() {
    let original = png_bytes(64, 48);
    let norm =
        rustcord_media::normalize_image(&original, 4096, 1024 * 1024).expect("normalize small png");
    assert_eq!(norm.bytes, original, "within-limit image must be untouched");
    assert_eq!(norm.mime, "image/png");
    assert_eq!((norm.width, norm.height), (64, 48));
}

#[test]
fn png_over_byte_budget_is_reencoded_as_png() {
    let original = png_bytes(64, 48);
    // 64x48 PNG is ~3.6 KB, far above the 10-byte budget: the re-encode
    // branch must run (pass-through requires len <= max_bytes).
    let norm = rustcord_media::normalize_image(&original, 4096, 10).expect("normalize");
    assert_eq!(norm.mime, "image/png");
    assert_eq!((norm.width, norm.height), (64, 48));
    let decoded = image::load_from_memory(&norm.bytes).expect("decode re-encoded png");
    assert_eq!((decoded.width(), decoded.height()), (64, 48));
}

#[test]
fn jpeg_over_byte_budget_is_reencoded_to_png() {
    let img = image::RgbaImage::from_fn(64, 48, |x, y| {
        image::Rgba([(x * 4) as u8, (y * 5) as u8, 90, 255])
    });
    let mut jpeg = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
        .expect("encode jpeg");

    // Within limits: the original JPEG bytes pass through untouched.
    let passthrough = rustcord_media::normalize_image(&jpeg, 4096, 1024 * 1024).expect("normalize");
    assert_eq!(passthrough.mime, "image/jpeg");
    assert_eq!(passthrough.bytes, jpeg);

    // Over the byte budget: re-encoded as PNG.
    let reencoded = rustcord_media::normalize_image(&jpeg, 4096, 10).expect("normalize");
    assert_eq!(reencoded.mime, "image/png");
    assert_ne!(reencoded.bytes, jpeg, "jpeg must be re-encoded to png");
    assert_eq!((reencoded.width, reencoded.height), (64, 48));
    assert_eq!(
        rustcord_media::sniff_mime(&reencoded.bytes),
        Some("image/png")
    );
}

#[test]
fn invalid_bytes_error() {
    let err = rustcord_media::normalize_image(b"definitely not an image", 4096, 1024)
        .expect_err("garbage must fail");
    assert!(matches!(err, rustcord_media::MediaError::UnknownFormat));
}
