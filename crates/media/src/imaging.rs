//! Image sniffing, classification, normalization and thumbnails
//! (ARCHITECTURE.md §5.2: `bytes → sniff → normalize → thumbnail`).

use std::io::Cursor;

use rustcord_proto::BlobKind;

use crate::error::{MediaError, Result};

/// A normalized image payload: encoded bytes plus metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageData {
    /// Encoded image bytes (original input bytes when passed through).
    pub bytes: Vec<u8>,
    /// MIME type of `bytes` (`image/png`, `image/gif`, ...).
    pub mime: String,
    /// Pixel width of `bytes`.
    pub width: u32,
    /// Pixel height of `bytes`.
    pub height: u32,
}

/// Sniff the MIME type of a payload from its magic bytes.
///
/// Recognizes `image/png`, `image/jpeg`, `image/gif` and `image/webp`.
/// Returns [`None`] for anything else.
pub fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    const JPEG: [u8; 3] = [0xFF, 0xD8, 0xFF];
    if bytes.len() >= 8 && bytes[..8] == PNG {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[..3] == JPEG {
        Some("image/jpeg")
    } else if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && (&bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// Classify a blob from its MIME type (and, as a fallback for generic
/// MIME types, the file extension) into a protocol [`BlobKind`].
///
/// GIFs get their own kind so the UI can animate them; any other
/// `image/*` is a static [`BlobKind::Image`]; everything else is a
/// [`BlobKind::File`].
pub fn classify(mime: &str, file_name: &str) -> BlobKind {
    let normalized = mime.to_ascii_lowercase();
    if normalized == "image/gif" {
        return BlobKind::Gif;
    }
    if normalized.starts_with("image/") {
        return BlobKind::Image;
    }
    if normalized.is_empty() || normalized == "application/octet-stream" {
        let ext = file_name
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "gif" => return BlobKind::Gif,
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "avif" => return BlobKind::Image,
            _ => {}
        }
    }
    BlobKind::File
}

/// Normalize an image for upload (ARCHITECTURE.md §5.2).
///
/// * GIFs pass through **untouched** so the animation is preserved; they
///   are only validated against `max_dim` / `max_bytes` and rejected if
///   they exceed them (a GIF cannot be downscaled without losing its
///   animation).
/// * Other formats are downscaled (aspect preserved) to fit inside
///   `max_dim` and re-encoded as PNG when the original exceeds
///   `max_bytes` or `max_dim`; otherwise the original bytes are returned
///   unchanged.
/// * `width` / `height` / `mime` always describe the returned bytes.
pub fn normalize_image(bytes: &[u8], max_dim: u32, max_bytes: usize) -> Result<ImageData> {
    let mime = sniff_mime(bytes).ok_or(MediaError::UnknownFormat)?;

    if mime == "image/gif" {
        // Decode only to read the canvas size of the first frame.
        let img = image::load_from_memory(bytes)?;
        let (width, height) = (img.width(), img.height());
        if width > max_dim || height > max_dim {
            return Err(MediaError::DimensionsTooLarge {
                width,
                height,
                max: max_dim,
            });
        }
        if bytes.len() > max_bytes {
            return Err(MediaError::TooLarge {
                size: bytes.len(),
                max: max_bytes,
            });
        }
        return Ok(ImageData {
            bytes: bytes.to_vec(),
            mime: mime.to_string(),
            width,
            height,
        });
    }

    let img = image::load_from_memory(bytes)?;
    let (width, height) = (img.width(), img.height());
    let oversized = width > max_dim || height > max_dim;
    if !oversized && bytes.len() <= max_bytes {
        // Within limits: return the original bytes untouched.
        return Ok(ImageData {
            bytes: bytes.to_vec(),
            mime: mime.to_string(),
            width,
            height,
        });
    }

    let (new_w, new_h) = if oversized {
        fit_inside(width, height, max_dim)
    } else {
        (width, height)
    };
    let resized = if oversized {
        img.resize_exact(new_w, new_h, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let mut png = Vec::new();
    resized.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;
    Ok(ImageData {
        bytes: png,
        mime: "image/png".to_string(),
        width: new_w,
        height: new_h,
    })
}

/// Build a PNG thumbnail that fits inside `max_dim x max_dim`, preserving
/// the aspect ratio. Animated GIFs are reduced to their first frame.
/// Smaller-than-limit images are returned at their original size.
pub fn thumbnail(bytes: &[u8], max_dim: u32) -> Result<Vec<u8>> {
    let img = image::load_from_memory(bytes)?;
    let (width, height) = (img.width(), img.height());
    let (new_w, new_h) = fit_inside(width, height, max_dim);
    let thumb = if (new_w, new_h) == (width, height) {
        img
    } else {
        img.resize_exact(new_w, new_h, image::imageops::FilterType::Lanczos3)
    };
    let mut png = Vec::new();
    thumb.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;
    Ok(png)
}

/// Compute the largest `w x h` that fits inside `max_dim x max_dim` while
/// preserving the aspect ratio. Never scales up.
fn fit_inside(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_dim || longest == 0 {
        return (width, height);
    }
    let scale = f64::from(max_dim) / f64::from(longest);
    let new_w = ((f64::from(width) * scale).floor() as u32).max(1);
    let new_h = ((f64::from(height) * scale).floor() as u32).max(1);
    (new_w, new_h)
}
