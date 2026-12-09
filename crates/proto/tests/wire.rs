//! Overlay envelope header + handshake bodies, including golden bytes.

use rustcord_proto::{
    Hello, HelloAck, MAGIC, NetworkId, OVERLAY_HEADER_LEN, OverlayHeader, PROTO_VERSION,
    PacketKind, VirtualIp,
};

fn header() -> OverlayHeader {
    OverlayHeader::new(
        PacketKind::Data,
        NetworkId::from_bytes([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
        VirtualIp::from_bytes([10, 144, 1, 2]),
        VirtualIp::from_bytes([10, 144, 3, 4]),
    )
}

#[test]
fn packet_kind_values_match_protocol() {
    assert_eq!(u8::from(PacketKind::Hello), 1);
    assert_eq!(u8::from(PacketKind::HelloAck), 2);
    assert_eq!(u8::from(PacketKind::Noise), 3);
    assert_eq!(u8::from(PacketKind::Data), 4);
    assert_eq!(u8::from(PacketKind::Ping), 5);
    assert_eq!(u8::from(PacketKind::Pong), 6);
    for kind in 1u8..=6 {
        assert!(PacketKind::try_from(kind).is_ok());
    }
    assert!(PacketKind::try_from(0).is_err());
    assert!(PacketKind::try_from(7).is_err());
}

#[test]
fn header_roundtrips() {
    let original = header();
    let encoded = original.encode(1234);
    assert_eq!(encoded.len(), OVERLAY_HEADER_LEN);
    let (decoded, body_len) = OverlayHeader::decode_with_body_len(&encoded).unwrap();
    assert_eq!(decoded, original);
    assert_eq!(body_len, 1234);
    assert_eq!(OverlayHeader::decode(&encoded).unwrap(), original);
}

#[test]
fn header_magic_is_rcv1() {
    assert_eq!(MAGIC, *b"RCV1");
}

#[test]
fn header_decode_rejects_bad_magic() {
    let mut encoded = header().encode(0);
    encoded[0] = b'X';
    assert!(OverlayHeader::decode(&encoded).is_err());
}

#[test]
fn header_decode_rejects_bad_kind() {
    let mut encoded = header().encode(0);
    encoded[4] = 9;
    assert!(OverlayHeader::decode(&encoded).is_err());
}

#[test]
fn golden_header_bytes() {
    // Documented golden bytes for a fixed header (PROTOCOL.md §2 layout):
    // magic | kind=4 | network_id | src_vip | dst_vip | body_len=258 (LE).
    let encoded = header().encode(258);
    let hex = rustcord_proto::hex_encode(&encoded);
    let expected = "52435631040102030405060708090a0b0c0d0e0f100a9001020a9003040201";
    assert_eq!(hex.len(), 62, "31 bytes = 62 hex chars");
    assert_eq!(hex, expected, "header bytes drifted from golden contract");
}

#[test]
fn hello_and_helloack_roundtrip() {
    let hello = Hello {
        pubkey: [1; 32],
        nonce: [2; 16],
        virtual_ip_hint: [10, 144, 1, 2],
        proto_version: PROTO_VERSION,
        display_name: String::new(),
    };
    let bytes = postcard::to_allocvec(&hello).unwrap();
    let decoded: Hello = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, hello);

    let ack = HelloAck {
        pubkey: [3; 32],
        nonce: [2; 16],
        virtual_ip: [10, 144, 1, 2],
        proto_version: PROTO_VERSION,
        display_name: String::new(),
    };
    let bytes = postcard::to_allocvec(&ack).unwrap();
    let decoded: HelloAck = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, ack);
}

#[test]
fn hello_roundtrip_keeps_unicode_display_name() {
    let hello = Hello {
        pubkey: [9; 32],
        nonce: [8; 16],
        virtual_ip_hint: [10, 144, 7, 7],
        proto_version: PROTO_VERSION,
        display_name: "Ara ✓ 日本語 🦀".to_owned(),
    };
    let bytes = postcard::to_allocvec(&hello).unwrap();
    let decoded: Hello = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, hello);
    assert_eq!(decoded.display_name, "Ara ✓ 日本語 🦀");
}
