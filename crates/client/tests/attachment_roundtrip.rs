//! A 200+ KiB PNG attachment is transferred between two real clients and
//! verified by hash.

// Pixel bytes are masked to 8 bits before the cast, so truncation is
// intentional; the workspace pedantic cast lint cannot see the mask.
#![allow(clippy::cast_possible_truncation)]

mod common;

use std::time::Duration;

use common::{wait_for, wait_peer_up};
use rustcord_client::ClientEvent;

/// Generates a noisy RGB PNG (noise defeats compression, keeping the file
/// well above 200 KiB) via the `image` crate.
fn test_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(width, height);
    let mut seed = 0x1234_5678_9abc_def0_u64;
    for pixel in img.pixels_mut() {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *pixel = image::Rgb([(seed >> 33) as u8, (seed >> 41) as u8, (seed >> 49) as u8]);
    }
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("png encodes");
    png
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attachment_roundtrip() {
    let mut pair = common::spawn_pair().await;
    wait_peer_up(&mut pair).await;

    let png = test_png(512, 512);
    assert!(
        png.len() >= 200 * 1024,
        "expected a >= 200 KiB png, got {} bytes",
        png.len()
    );

    let meta = pair
        .a
        .attach_bytes("shot.png".to_string(), "image/png".to_string(), png)
        .await
        .expect("attach bytes");
    assert_eq!((meta.width, meta.height), (512, 512));
    assert_eq!(meta.mime, "image/png");
    let expected_id = meta.id;

    pair.a
        .send_message(pair.general, "with attachment".to_string(), vec![meta.id])
        .await
        .expect("send message referencing blob");

    // B receives and verifies the attachment within 15 s.
    let events = wait_for(&mut pair.rx_b, Duration::from_secs(15), |event| {
        matches!(
            event,
            ClientEvent::AttachmentReady { meta, .. } if meta.id == expected_id
        )
    })
    .await;
    let Some(ClientEvent::AttachmentReady {
        meta: received,
        path,
    }) = events.last()
    else {
        panic!("expected AttachmentReady, got {events:?}");
    };
    assert_eq!((received.width, received.height), (512, 512));
    assert_eq!(received.mime, "image/png");

    let bytes = std::fs::read(path).expect("blob file readable");
    assert_eq!(
        blake3::hash(&bytes).as_bytes(),
        expected_id.as_bytes(),
        "downloaded blob hash mismatch"
    );
    assert_eq!(
        pair.b.blob_path(&expected_id).as_deref(),
        Some(path.as_path())
    );

    pair.shutdown().await;
}
