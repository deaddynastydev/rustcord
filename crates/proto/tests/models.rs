//! Model-level contract tests: `Message::new` semantics and serde stability.

use rustcord_proto::{BlobKind, BlobMeta, ChannelId, Message, NodeId, PresenceStatus, now_unix_ms};

#[test]
fn message_new_assigns_unique_ids_and_current_time() {
    let channel = ChannelId::from_bytes([1; 16]);
    let author = NodeId::from_bytes([2; 32]);

    let before = now_unix_ms();
    let a = Message::new(channel, author, "first");
    let b = Message::new(channel, author, "second");
    let after = now_unix_ms();

    assert_ne!(a.id, b.id, "uuid v4 ids must be unique");
    assert_eq!(a.channel, channel);
    assert_eq!(a.author, author);
    assert_eq!(a.body, "first");
    assert!(
        a.ts_unix_ms >= before && a.ts_unix_ms <= after,
        "timestamp {} outside [{before}, {after}]",
        a.ts_unix_ms
    );
    // Fresh messages start clean.
    assert!(a.attachments.is_empty() && a.reply_to.is_none() && a.edited_at.is_none());
}

#[test]
fn message_new_from_unicode_body() {
    let message = Message::new(
        ChannelId::from_bytes([0; 16]),
        NodeId::from_bytes([1; 32]),
        "Привет 🚀",
    );
    assert_eq!(message.body, "Привет 🚀");
}

#[test]
fn models_roundtrip_through_postcard() {
    let meta = BlobMeta {
        id: rustcord_proto::BlobId::from_bytes([9; 32]),
        name: "photo.png".to_string(),
        mime: "image/png".to_string(),
        size: 12_345,
        width: 640,
        height: 480,
        kind: BlobKind::Image,
        duration_ms: None,
    };
    let bytes = postcard::to_allocvec(&meta).unwrap();
    let decoded: BlobMeta = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, meta);

    let bytes = postcard::to_allocvec(&PresenceStatus::Dnd).unwrap();
    let decoded: PresenceStatus = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, PresenceStatus::Dnd);

    let message = Message::new(
        ChannelId::from_bytes([3; 16]),
        NodeId::from_bytes([4; 32]),
        "x",
    );
    let bytes = postcard::to_allocvec(&message).unwrap();
    let decoded: Message = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, message);
}

#[test]
fn clock_helper_is_sane() {
    let now = now_unix_ms();
    // After 2025-01-01 and not absurdly in the future (satire-proofing).
    assert!(now > 1_735_689_600_000);
    assert!(now < 4_102_444_800_000);
}
