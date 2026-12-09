//! Thumbnail tests: PNG output, aspect preserved, no upscaling.

#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
    });
    let mut buf = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .expect("encode png");
    buf
}

#[test]
fn thumbnail_1024x512_becomes_256x128_png() {
    let thumb = rustcord_media::thumbnail(&png_bytes(1024, 512), 256).expect("thumbnail");
    assert_eq!(rustcord_media::sniff_mime(&thumb), Some("image/png"));
    let decoded = image::load_from_memory(&thumb).expect("decode thumbnail");
    assert_eq!((decoded.width(), decoded.height()), (256, 128));
}

#[test]
fn thumbnail_never_upscales() {
    let thumb = rustcord_media::thumbnail(&png_bytes(100, 50), 256).expect("thumbnail");
    let decoded = image::load_from_memory(&thumb).expect("decode thumbnail");
    assert_eq!((decoded.width(), decoded.height()), (100, 50));
}

#[test]
fn thumbnail_reduces_gif_to_first_frame() {
    let mut buf = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(Cursor::new(&mut buf));
        for color in [[10u8, 200, 30], [200, 10, 30]] {
            let frame = image::Frame::new(image::RgbaImage::from_pixel(
                300,
                150,
                image::Rgba([color[0], color[1], color[2], 255]),
            ));
            encoder.encode_frame(frame).expect("encode frame");
        }
    }
    let thumb = rustcord_media::thumbnail(&buf, 128).expect("gif thumbnail");
    let decoded = image::load_from_memory(&thumb).expect("decode gif thumbnail");
    assert_eq!((decoded.width(), decoded.height()), (128, 64));
    assert_eq!(rustcord_media::sniff_mime(&thumb), Some("image/png"));
}
