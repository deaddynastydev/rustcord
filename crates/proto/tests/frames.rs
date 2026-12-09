//! Roundtrip coverage for every `Frame` variant, including edge-case payloads.

use rustcord_proto::{
    BlobId, BlobKind, BlobMeta, ChannelId, ChannelInfo, ChannelKind, Frame, GuildId, GuildInfo,
    MemberInfo, Message, MessageId, NodeId, PresenceStatus,
};

fn node(byte: u8) -> NodeId {
    NodeId::from_bytes([byte; 32])
}

fn channel(byte: u8) -> ChannelId {
    ChannelId::from_bytes([byte; 16])
}

fn message(channel_byte: u8, body: &str) -> Message {
    Message::new(channel(channel_byte), node(1), body)
}

fn blob_meta(byte: u8) -> BlobMeta {
    BlobMeta {
        id: BlobId::from_bytes([byte; 32]),
        name: "cat.png".to_string(),
        mime: "image/png".to_string(),
        size: 4096,
        width: 64,
        height: 64,
        kind: BlobKind::Image,
        duration_ms: None,
    }
}

fn all_frames() -> Vec<Frame> {
    vec![
        Frame::Presence {
            status: PresenceStatus::Dnd,
            activity: Some("porting crates".to_string()),
        },
        Frame::Presence {
            status: PresenceStatus::Offline,
            activity: None,
        },
        Frame::GuildSync {
            guild: GuildInfo {
                id: GuildId::from_bytes([9; 16]),
                name: "core".to_string(),
                owner: node(2),
            },
            channels: vec![ChannelInfo {
                id: channel(3),
                guild: Some(GuildId::from_bytes([9; 16])),
                name: "general".to_string(),
                kind: ChannelKind::Text,
                topic: Some("talk".to_string()),
            }],
            members: vec![MemberInfo {
                node: node(4),
                name: "alpha".to_string(),
                virtual_ip: rustcord_proto::VirtualIp::from_pubkey(&node(4)),
                status: PresenceStatus::Idle,
                last_seen_unix_ms: 172_000_000_000,
            }],
        },
        Frame::ChannelSync {
            channel: channel(5),
            messages: vec![message(5, "hello"), message(5, "world")],
        },
        Frame::SendMessage {
            channel: channel(5),
            message: message(5, "hey there"),
        },
        Frame::MessageAck {
            channel: channel(5),
            up_to: MessageId::from_bytes([6; 16]),
        },
        Frame::Typing {
            channel: channel(5),
            until_unix_ms: 1_800_000_000_000,
        },
        Frame::EditMessage {
            channel: channel(5),
            message_id: MessageId::from_bytes([7; 16]),
            body: "edited".to_string(),
        },
        Frame::DeleteMessage {
            channel: channel(5),
            message_id: MessageId::from_bytes([8; 16]),
        },
        Frame::BlobRequest {
            blob: BlobId::from_bytes([10; 32]),
            offset: 65536,
            len: 65536,
        },
        Frame::BlobChunk {
            blob: BlobId::from_bytes([10; 32]),
            offset: 0,
            data: vec![0u8; 4096],
            eof: true,
        },
        Frame::BlobOffer {
            blob: BlobId::from_bytes([10; 32]),
            meta: blob_meta(11),
        },
        Frame::CallSignal {
            session: [12; 16],
            payload: vec![1, 2, 3],
        },
        Frame::Ping { nonce: u64::MAX },
        Frame::Pong { nonce: u64::MAX },
    ]
}

#[test]
fn every_variant_roundtrips() {
    for frame in all_frames() {
        let encoded = frame.encode().expect("encode");
        let decoded = Frame::decode(&encoded).expect("decode");
        assert_eq!(decoded, frame, "roundtrip failed for {frame:?}");
    }
}

#[test]
fn empty_and_unicode_bodies_roundtrip() {
    for body in ["", "привет мир 🚀", "emoji 👍👍👍\n\t", "Ｕｎｉｃｏｄｅ"]
    {
        let frame = Frame::SendMessage {
            channel: channel(1),
            message: message(1, body),
        };
        let decoded = Frame::decode(&frame.encode().unwrap()).unwrap();
        assert_eq!(decoded, frame);
    }
}

#[test]
fn large_strings_roundtrip() {
    let body = "x".repeat(60_000);
    let frame = Frame::SendMessage {
        channel: channel(1),
        message: message(1, &body),
    };
    let decoded = Frame::decode(&frame.encode().unwrap()).unwrap();
    assert_eq!(decoded, frame);
    assert_eq!(body.len(), 60_000);
}

#[test]
fn oversized_binary_chunk_roundtrips() {
    let frame = Frame::BlobChunk {
        blob: BlobId::from_bytes([3; 32]),
        offset: 0,
        data: vec![0xABu8; 65_536],
        eof: false,
    };
    let decoded = Frame::decode(&frame.encode().unwrap()).unwrap();
    match decoded {
        Frame::BlobChunk { data, .. } => {
            assert_eq!(data.len(), 65_536);
            assert!(data.iter().all(|b| *b == 0xAB));
        }
        other => panic!("wrong variant: {other:?}"),
    }
}

#[test]
fn decode_rejects_garbage() {
    assert!(Frame::decode(&[0xFF, 0xFF, 0xFF]).is_err());
    assert!(Frame::decode(&[]).is_err());
}

#[test]
fn variant_encoding_is_stable() {
    // postcard enum discriminants must not shift when new variants are
    // appended (PROTOCOL.md §8).
    let encoded_ping = Frame::Ping { nonce: 1 }.encode().unwrap();
    assert_eq!(encoded_ping, vec![12, 1]); // 14 variants => Ping is discriminant 12
    let wire_pong = Frame::Pong { nonce: 1 }.encode().unwrap();
    assert_eq!(wire_pong, vec![13, 1]);
}
