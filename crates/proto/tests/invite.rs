//! Invite URI contract (PROTOCOL.md §6): canonical form, parse tolerance,
//! and malformed rejection.

use rustcord_proto::{Invite, NetworkId, NodeId, ProtoError, VirtualIp, derive_network_id};

fn sample() -> Invite {
    Invite {
        network_id: derive_network_id(&[2u8; 32]),
        network_secret: [2u8; 32],
        host: "example.org".to_string(),
        port: 47811,
        owner: NodeId::from_bytes([3u8; 32]),
    }
}

#[test]
fn invite_roundtrip_through_uri() {
    let invite = sample();
    let uri = invite.to_uri();
    assert!(
        uri.starts_with("rustcord://"),
        "uri must use the rustcord scheme: {uri}"
    );
    assert!(uri.contains("@example.org:47811#"));
    assert!(uri.contains("?s="));
    let parsed = Invite::parse(&uri).unwrap();
    assert_eq!(parsed, invite);
}

#[test]
fn canonical_uri_is_lowercase_base32_without_padding() {
    let uri = sample().to_uri();
    let payload = uri.strip_prefix("rustcord://").unwrap();
    for ch in payload.chars() {
        assert!(
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || "!@:#.?-=./".contains(ch),
            "unexpected character {ch:?} in canonical uri"
        );
    }
    assert!(!uri.contains("=="), "no base32 padding allowed");
    // The only '=' in the URI is the one in the `?s=` separator.
    assert_eq!(uri.matches('=').count(), 1);
}

#[test]
fn parse_accepts_uppercase_and_whitespace() {
    let invite = sample();
    let uri = invite.to_uri();

    let shouted = uri.to_ascii_uppercase();
    // Scheme and separators uppercase fine; base32 decodes case-insensitively.
    let parsed = Invite::parse(&shouted).unwrap();
    assert_eq!(parsed.network_id, invite.network_id);
    assert_eq!(parsed.network_secret, invite.network_secret);
    assert_eq!(parsed.owner, invite.owner);
    assert_eq!(parsed.host, invite.host.to_ascii_lowercase());
    assert_eq!(parsed.port, invite.port);

    // Embedded whitespace anywhere is stripped before parsing.
    let messy = format!("  {uri}\n\t ");
    assert_eq!(Invite::parse(&messy).unwrap(), invite);
}

#[test]
fn derive_network_id_binds_secret() {
    // The documented relation: network_id = blake3(secret)[0..16].
    let secret = [7u8; 32];
    let netid = derive_network_id(&secret);
    assert_ne!(*netid.as_bytes(), [0u8; 16]);
    // Deterministic and secret-sensitive.
    assert_eq!(derive_network_id(&secret), netid);
    assert_ne!(derive_network_id(&[8u8; 32]), netid);
}

#[test]
fn rejects_wrong_scheme() {
    let err = Invite::parse("https://example.org:47811#x?s=y").unwrap_err();
    assert!(matches!(err, ProtoError::Invite(_)));
    assert!(Invite::parse("rustcord:/example.org:47811#x?s=y").is_err());
    assert!(Invite::parse("").is_err());
}

#[test]
fn rejects_truncated_and_structurally_broken_uris() {
    let good = sample().to_uri();
    // Truncations at various points.
    assert!(Invite::parse("").is_err());
    assert!(Invite::parse("rustcord://").is_err());
    assert!(Invite::parse(&good[..good.len() / 2]).is_err());
    // Missing fragment / query / host / port pieces.
    assert!(Invite::parse("rustcord://netid@example.org:47811").is_err());
    assert!(Invite::parse("rustcord://netid@example.org:47811#owner").is_err());
    assert!(Invite::parse("rustcord://@example.org:47811#owner?s=secret").is_err());
    assert!(Invite::parse("rustcord://netid@example.org:#owner?s=secret").is_err());
}

#[test]
fn rejects_bad_base32_and_wrong_lengths() {
    // Secret is not valid base32.
    let err = Invite::parse("rustcord://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaba@example.org:47811#ambqgaydambqgaydambqgaydambqgaydambqgaydambqgaydambq?s=!!!!").unwrap_err();
    assert!(matches!(err, ProtoError::Invite(_) | ProtoError::Base32(_)));
    // Owner does not decode to 32 bytes.
    let uri = format!(
        "rustcord://{}@example.org:47811#too-short?s={}",
        crate_b32(derive_network_id(&[2u8; 32]).as_bytes()),
        crate_b32(&[2u8; 32])
    );
    assert!(Invite::parse(&uri).is_err());
}

#[test]
fn rejects_netid_mismatch_with_secret() {
    let secret = [2u8; 32];
    let real_netid = derive_network_id(&secret);
    // Tamper one bit of the network id: still valid base32, wrong value.
    let mut tampered = *real_netid.as_bytes();
    tampered[0] ^= 0x01;
    let uri = format!(
        "rustcord://{}@example.org:47811#{}?s={}",
        crate_b32(&tampered),
        crate_b32(&NodeId::from_bytes([3u8; 32]).to_bytes()),
        crate_b32(&secret)
    );
    let err = Invite::parse(&uri).unwrap_err();
    assert!(
        matches!(err, ProtoError::NetworkIdMismatch),
        "expected NetworkIdMismatch, got {err:?}"
    );
}

#[test]
fn rejects_bad_port_and_zero_port() {
    let secret = [2u8; 32];
    let mk = |port: &str| {
        format!(
            "rustcord://{}@example.org:{}#{}?s={}",
            crate_b32(derive_network_id(&secret).as_bytes()),
            port,
            crate_b32(&NodeId::from_bytes([3u8; 32]).to_bytes()),
            crate_b32(&secret)
        )
    };
    assert!(Invite::parse(&mk("notaport")).is_err());
    assert!(Invite::parse(&mk("0")).is_err());
    assert!(Invite::parse(&mk("99999")).is_err());
    // Port 65535 is the boundary and must be accepted.
    let parsed = Invite::parse(&mk("65535")).unwrap();
    assert_eq!(parsed.port, 65535);
}

#[test]
fn virtual_ip_known_vector_and_determinism() {
    // Golden vector: blake3([7u8;32])[0..2] as u16 -> 10.144.(h>>8).(h&0xff).
    let node = NodeId::from_bytes([7u8; 32]);
    let vip = VirtualIp::from_pubkey(&node);
    assert_eq!(
        vip.as_bytes(),
        &[10, 144, 235, 175],
        "VIP derivation drifted from golden vector"
    );
    assert_eq!(vip.to_string(), "10.144.235.175");
    // Deterministic.
    assert_eq!(VirtualIp::from_pubkey(&node), vip);
    // Always inside 10.144.0.0/16.
    for byte in 0u8..=255 {
        let ip = VirtualIp::from_pubkey(&NodeId::from_bytes([byte; 32]));
        assert_eq!(ip.as_bytes()[0], 10);
        assert_eq!(ip.as_bytes()[1], 144);
    }
}

#[test]
fn virtual_ip_loopback_detection() {
    assert!(VirtualIp::from_bytes([127, 0, 0, 1]).is_loopback());
    assert!(VirtualIp::from_bytes([127, 200, 1, 2]).is_loopback());
    assert!(!VirtualIp::from_pubkey(&NodeId::from_bytes([1; 32])).is_loopback());
    assert!(!VirtualIp::from_bytes([10, 144, 0, 1]).is_loopback());
}

#[test]
fn identifier_displays_and_bytes() {
    let node = NodeId::from_bytes([0xAB; 32]);
    assert_eq!(node.to_string(), "ab".repeat(32));
    assert_eq!(node.as_bytes(), &[0xAB; 32]);
    let net = NetworkId::from_bytes([0; 16]);
    assert_eq!(net.to_string(), "a".repeat(26)); // 16 bytes -> 26 base32 chars
    let id = rustcord_proto::MessageId::from_bytes([1; 16]);
    assert_eq!(id.to_string(), "01".repeat(16));
    let blob = rustcord_proto::BlobId::from_bytes([2; 32]);
    assert_eq!(blob.to_string(), "02".repeat(32));
}

/// Local base32 helper mirroring the crate's canonical encoding for building
/// test URIs.
fn crate_b32(bytes: &[u8]) -> String {
    rustcord_proto::base32_encode(bytes)
}
