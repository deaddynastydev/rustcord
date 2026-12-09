//! Magic-byte sniffing and blob classification.

#[test]
fn sniffs_all_supported_magics() {
    let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
    assert_eq!(rustcord_media::sniff_mime(&png), Some("image/png"));

    let jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0, 0];
    assert_eq!(rustcord_media::sniff_mime(&jpeg), Some("image/jpeg"));

    let gif = b"GIF89a\x01\x00\x01\x00";
    assert_eq!(rustcord_media::sniff_mime(gif), Some("image/gif"));
    let gif87 = b"GIF87a\x01\x00\x01\x00";
    assert_eq!(rustcord_media::sniff_mime(gif87), Some("image/gif"));

    let mut webp = Vec::new();
    webp.extend_from_slice(b"RIFF");
    webp.extend_from_slice(&[0, 0, 0, 0]);
    webp.extend_from_slice(b"WEBPVP8 ");
    assert_eq!(rustcord_media::sniff_mime(&webp), Some("image/webp"));

    assert_eq!(rustcord_media::sniff_mime(b"plain text"), None);
    assert_eq!(rustcord_media::sniff_mime(&[]), None);
}

#[test]
fn classify_maps_mime_to_blob_kind() {
    use rustcord_proto::BlobKind;

    assert_eq!(
        rustcord_media::classify("image/gif", "cat.gif"),
        BlobKind::Gif
    );
    assert_eq!(
        rustcord_media::classify("image/png", "shot.png"),
        BlobKind::Image
    );
    assert_eq!(
        rustcord_media::classify("image/jpeg", "photo.jpg"),
        BlobKind::Image
    );
    assert_eq!(
        rustcord_media::classify("image/webp", "pic.webp"),
        BlobKind::Image
    );
    assert_eq!(
        rustcord_media::classify("application/pdf", "doc.pdf"),
        BlobKind::File
    );
    assert_eq!(
        rustcord_media::classify("video/mp4", "clip.mp4"),
        BlobKind::File
    );
    assert_eq!(
        rustcord_media::classify("application/octet-stream", "unknown.xyz"),
        BlobKind::File
    );
}

#[test]
fn classify_falls_back_to_extension_for_generic_mime() {
    use rustcord_proto::BlobKind;

    assert_eq!(
        rustcord_media::classify("application/octet-stream", "cat.gif"),
        BlobKind::Gif
    );
    assert_eq!(rustcord_media::classify("", "photo.jpeg"), BlobKind::Image);
}
