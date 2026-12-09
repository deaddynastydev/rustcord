//! GIF passthrough: animation must be preserved byte-for-byte.

use std::io::Cursor;

fn animated_gif() -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(Cursor::new(&mut buf));
        for color in [[255u8, 0, 0], [0, 0, 255u8]] {
            let frame = image::Frame::new(image::RgbaImage::from_pixel(
                64,
                64,
                image::Rgba([color[0], color[1], color[2], 255]),
            ));
            encoder.encode_frame(frame).expect("encode frame");
        }
    }
    buf
}

#[test]
fn animated_gif_passes_through_untouched() {
    let original = animated_gif();
    assert_eq!(rustcord_media::sniff_mime(&original), Some("image/gif"));

    let norm = rustcord_media::normalize_image(&original, 4096, 10_000_000).expect("normalize gif");
    assert_eq!(
        norm.bytes, original,
        "gif bytes must be preserved for animation"
    );
    assert_eq!(norm.mime, "image/gif");
    assert_eq!((norm.width, norm.height), (64, 64));
}

#[test]
fn oversized_gif_is_rejected_not_resized() {
    let original = animated_gif();
    let dims_err =
        rustcord_media::normalize_image(&original, 32, 10_000_000).expect_err("too many pixels");
    assert!(matches!(
        dims_err,
        rustcord_media::MediaError::DimensionsTooLarge { .. }
    ));

    let size_err = rustcord_media::normalize_image(&original, 4096, 10).expect_err("too big");
    assert!(matches!(
        size_err,
        rustcord_media::MediaError::TooLarge { .. }
    ));
}
