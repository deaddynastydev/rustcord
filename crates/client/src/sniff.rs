//! Content sniffing for blobs received without metadata: a minimal
//! magic-bytes recognizer (PNG/JPEG/GIF/WebP) plus a fallback
//! [`BlobMeta`] builder.

use rustcord_proto::{BlobId, BlobKind, BlobMeta, hex_encode};

/// Recognizes the mime type of `bytes` by magic prefix. Returns `None` for
/// unknown content (callers fall back to `application/octet-stream`).
#[must_use]
pub(crate) fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    const JPEG: [u8; 3] = [0xFF, 0xD8, 0xFF];
    if bytes.starts_with(&PNG) {
        Some("image/png")
    } else if bytes.starts_with(&JPEG) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Image dimensions of `bytes`, `None` when it does not decode.
fn image_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let img = image::load_from_memory(bytes).ok()?;
    Some((img.width(), img.height()))
}

/// Builds minimal metadata for a blob whose advertised meta is unknown:
/// mime from [`sniff_mime`], name = hex blob id, dimensions decoded for
/// images (`0`/`0` when decoding fails or the blob is not an image).
#[must_use]
pub(crate) fn fallback_meta(id: &BlobId, bytes: &[u8]) -> BlobMeta {
    let mime = sniff_mime(bytes);
    let (width, height, kind) = match mime {
        Some("image/gif") => {
            let (w, h) = image_dims(bytes).unwrap_or((0, 0));
            (w, h, BlobKind::Gif)
        }
        Some(_) => {
            let (w, h) = image_dims(bytes).unwrap_or((0, 0));
            (w, h, BlobKind::Image)
        }
        None => (0, 0, BlobKind::File),
    };
    BlobMeta {
        id: *id,
        name: hex_encode(id.as_bytes()),
        mime: mime.unwrap_or("application/octet-stream").to_string(),
        size: bytes.len() as u64,
        width,
        height,
        kind,
        duration_ms: None,
    }
}
