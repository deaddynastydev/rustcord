//! Identity, Noise handshake, transport records, safety numbers, trust store.

use rustcord_crypto::{
    Identity, NoiseSession, Transport, TrustStatus, TrustStore, network_id, random_network_secret,
    safety_number,
};
use rustcord_proto::{NetworkId, NodeId};

fn test_network() -> NetworkId {
    NetworkId::from_bytes([5; 16])
}

#[test]
fn identity_sign_verify_roundtrip() {
    let identity = Identity::from_seed(&[1; 32]);
    let message = b"attack at dawn";
    let signature = identity.sign(message);
    assert_eq!(signature.as_bytes().len(), 64);
    assert!(identity.verify(&identity.node_id(), message, &signature));

    // Wrong message is rejected.
    assert!(!identity.verify(&identity.node_id(), b"attack at dusk", &signature));
    // Wrong key is rejected.
    let other = Identity::from_seed(&[2; 32]);
    assert!(!identity.verify(&other.node_id(), message, &signature));
    // Tampered signature is rejected.
    let mut bytes = *signature.as_bytes();
    bytes[0] ^= 0x80;
    assert!(!identity.verify(
        &identity.node_id(),
        message,
        &rustcord_crypto::Signature::from_bytes(bytes)
    ));
}

#[test]
fn identity_seed_roundtrip_via_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("identity.key");
    let identity = Identity::from_seed(&[42; 32]);
    identity.save(&path).unwrap();
    let restored = Identity::from_file(&path).unwrap();
    assert_eq!(restored.node_id(), identity.node_id());
    // Restored identity produces identical signatures.
    assert_eq!(
        restored.sign(b"x").as_bytes(),
        identity.sign(b"x").as_bytes()
    );
}

#[test]
fn identity_file_rejects_wrong_length() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("short.key");
    std::fs::write(&path, [0u8; 31]).unwrap();
    assert!(Identity::from_file(&path).is_err());
}

#[test]
fn x25519_public_key_matches_libsodium_clamp_golden() {
    // Golden vector: seed [9u8; 32] -> SHA-512 clamp -> X25519 public key.
    // Captured once and frozen here; a change means the derivation drifted
    // from the libsodium-compatible contract (PROTOCOL.md §3).
    let identity = Identity::from_seed(&[9u8; 32]);
    let expected: [u8; 32] = [
        0xed, 0xe2, 0x39, 0x3f, 0xe2, 0xde, 0xfd, 0x0f, 0xf7, 0x03, 0x79, 0x98, 0x41, 0xc6, 0x99,
        0xb0, 0x3f, 0xd6, 0x34, 0xa9, 0xb9, 0xc4, 0x11, 0xed, 0x76, 0x0d, 0xf7, 0xbc, 0xe5, 0xd5,
        0xc2, 0x67,
    ];
    assert_eq!(
        identity.x25519_public().as_bytes(),
        &expected,
        "x25519 derivation drifted from golden vector"
    );
    // Deterministic across calls.
    assert_eq!(
        identity.x25519_public().as_bytes(),
        identity.x25519_public().as_bytes()
    );
}

#[test]
fn ed25519_to_x25519_matches_seed_derivation() {
    // The converted public key must equal the public key derived from the
    // clamped seed: both paths describe the same keypair.
    let identity = Identity::from_seed(&[7; 32]);
    let converted = rustcord_crypto::ed25519_pub_to_x25519(&identity.node_id()).unwrap();
    assert_eq!(converted.as_bytes(), identity.x25519_public().as_bytes());
}

#[test]
fn ed25519_to_x25519_rejects_invalid_points() {
    // Non-canonical y encodings (y >= p) must be rejected by the round-trip
    // check even though dalek weakly reduces them.
    let mut non_canonical = [0xffu8; 32];
    non_canonical[31] = 0x7f; // y = 2^255 - 1 >= p
    assert!(rustcord_crypto::ed25519_pub_to_x25519(&NodeId::from_bytes(non_canonical)).is_err());
    let sign_bit_set = [0xffu8; 32]; // top bit = x sign flag, y still >= p
    assert!(rustcord_crypto::ed25519_pub_to_x25519(&NodeId::from_bytes(sign_bit_set)).is_err());

    // Scan for an encoding whose y has no curve point (x² not a square):
    // the conversion must reject it.
    let mut uncompressible = None;
    for y_low in 2u8..64 {
        let mut candidate = [0u8; 32];
        candidate[0] = y_low;
        let compressed =
            curve25519_dalek::edwards::CompressedEdwardsY::from_slice(&candidate).unwrap();
        if compressed.decompress().is_none() {
            uncompressible = Some(candidate);
            break;
        }
    }
    assert!(
        rustcord_crypto::ed25519_pub_to_x25519(&NodeId::from_bytes(uncompressible.unwrap()))
            .is_err()
    );
}

#[test]
fn full_noise_handshake_exchanges_payloads_both_ways() {
    let network = test_network();
    let alice = Identity::from_seed(&[1; 32]);
    let bob = Identity::from_seed(&[2; 32]);

    let mut initiator = NoiseSession::initiator(&alice, &network, &bob.node_id()).unwrap();
    let mut responder = NoiseSession::responder(&bob, &network).unwrap();
    assert!(!initiator.is_finished());
    assert!(!responder.is_finished());

    // -> e, es, s, ss (payload 1)
    let message1 = initiator.write_handshake(b"alice->bob").unwrap();
    assert!(message1.len() <= rustcord_crypto::MAX_HANDSHAKE_LEN);
    assert_eq!(responder.read_handshake(&message1).unwrap(), b"alice->bob");
    // <- (empty pattern, payload 2)
    let message2 = responder.write_handshake(b"bob->alice").unwrap();
    assert_eq!(initiator.read_handshake(&message2).unwrap(), b"bob->alice");

    assert!(initiator.is_finished());
    assert!(responder.is_finished());

    // Transport works in both directions with independent counters.
    let mut ti = initiator.into_transport().unwrap();
    let mut tr = responder.into_transport().unwrap();

    let record = ti.seal(b"frame-aad", b"secret one").unwrap();
    assert_eq!(tr.open(b"frame-aad", &record).unwrap(), b"secret one");
    let reply = tr.seal(b"frame-aad", b"secret two").unwrap();
    assert_eq!(ti.open(b"frame-aad", &reply).unwrap(), b"secret two");
}

#[test]
fn noise_handshake_rejects_wrong_network_prologue() {
    let net_a = NetworkId::from_bytes([1; 16]);
    let net_b = NetworkId::from_bytes([2; 16]);
    let alice = Identity::from_seed(&[1; 32]);
    let bob = Identity::from_seed(&[2; 32]);

    let mut initiator = NoiseSession::initiator(&alice, &net_a, &bob.node_id()).unwrap();
    // Responder bound to a different network: prologue mismatch.
    let mut responder = NoiseSession::responder(&bob, &net_b).unwrap();
    let message1 = initiator.write_handshake(b"payload").unwrap();
    assert!(responder.read_handshake(&message1).is_err());
}

#[test]
fn noise_handshake_rejects_wrong_remote_static() {
    let network = test_network();
    let alice = Identity::from_seed(&[1; 32]);
    let bob = Identity::from_seed(&[2; 32]);
    let eve = Identity::from_seed(&[3; 32]);

    // Initiator dials bob's node id; "bob" is actually eve: IK authentication
    // must fail the handshake.
    let mut initiator = NoiseSession::initiator(&alice, &network, &bob.node_id()).unwrap();
    let mut impostor = NoiseSession::responder(&eve, &network).unwrap();
    let message1 = initiator.write_handshake(b"payload").unwrap();
    assert!(impostor.read_handshake(&message1).is_err());
}

#[test]
fn prologue_binds_network_id() {
    let net_a = test_network();
    let net_b = NetworkId::from_bytes([9; 16]);
    assert_ne!(
        rustcord_crypto::prologue(&net_a),
        rustcord_crypto::prologue(&net_b)
    );
    let mut expected = b"rustcord-v1".to_vec();
    expected.extend_from_slice(net_a.as_bytes());
    assert_eq!(rustcord_crypto::prologue(&net_a), expected);
}

#[test]
fn transport_records_carry_monotonic_counters() {
    let mut transport = Transport::new([1; 32], [2; 32]);
    let first = transport.seal(&[], b"one").unwrap();
    let second = transport.seal(&[], b"two").unwrap();
    assert_eq!(&first[..8], &0u64.to_le_bytes());
    assert_eq!(&second[..8], &1u64.to_le_bytes());

    // Records from one session do not disturb another's counters.
    let mut other = Transport::new([3; 32], [4; 32]);
    let other_first = other.seal(&[], b"x").unwrap();
    assert_eq!(&other_first[..8], &0u64.to_le_bytes());
    assert_eq!(
        transport.seal(&[], b"three").unwrap()[..8],
        2u64.to_le_bytes()
    );
}

#[test]
fn transport_detects_tampering() {
    let mut sender = Transport::new([1; 32], [2; 32]);
    let mut receiver = Transport::new([2; 32], [1; 32]);
    let record = sender.seal(b"aad", b"authenticate me").unwrap();

    // Flip one ciphertext byte.
    let mut tampered = record.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    assert!(receiver.open(b"aad", &tampered).is_err());

    // Flip one AAD-relevant byte: mismatched AAD must also fail.
    assert!(receiver.open(b"other-aad", &record).is_err());
}

#[test]
fn transport_rejects_replay_and_truncation() {
    let mut sender = Transport::new([1; 32], [2; 32]);
    let mut receiver = Transport::new([2; 32], [1; 32]);
    let record = sender.seal(b"", b"payload").unwrap();

    assert_eq!(receiver.open(b"", &record).unwrap(), b"payload");
    // Exact resend: replay window rejects it.
    match receiver.open(b"", &record) {
        Err(rustcord_crypto::CryptoError::Replay) => {}
        other => panic!("expected Replay, got {other:?}"),
    }

    // Shorter than counter + tag: truncated.
    assert!(receiver.open(b"", &record[..12]).is_err());
    assert!(receiver.open(b"", &[]).is_err());
}

#[test]
fn transport_is_dirichlet_between_sessions() {
    // Two independent session pairs do not interfere: each keeps its own
    // counters and keys.
    let mut a = Transport::new([1; 32], [2; 32]);
    let mut b = Transport::new([2; 32], [1; 32]);
    for round in 0..10u64 {
        let out = a.seal(b"", format!("msg {round}").as_bytes()).unwrap();
        assert_eq!(&out[..8], &round.to_le_bytes());
        assert_eq!(
            b.open(b"", &out).unwrap(),
            format!("msg {round}").into_bytes()
        );
    }
}

#[test]
fn safety_number_is_order_independent_and_stable() {
    let alice = Identity::from_seed(&[9; 32]).node_id();
    let bob = NodeId::from_bytes([3; 32]);

    let ab = safety_number(&alice, &bob);
    let ba = safety_number(&bob, &alice);
    assert_eq!(ab, ba, "safety number must not depend on argument order");

    // Golden string captured once; frozen to detect derivation drift.
    assert_eq!(
        ab,
        "43160 60027 18058 56863 64084 30103 29904 37053 41659 12262 28215 33329"
    );

    // Shape: 12 groups of 5 digits, space separated.
    let groups: Vec<&str> = ab.split(' ').collect();
    assert_eq!(groups.len(), 12);
    assert!(
        groups
            .iter()
            .all(|g| g.len() == 5 && g.bytes().all(|b| b.is_ascii_digit()))
    );
}

#[test]
fn network_id_matches_proto_derivation() {
    let secret = random_network_secret();
    assert_eq!(
        network_id(&secret),
        rustcord_proto::derive_network_id(&secret)
    );
    // Deterministic.
    assert_eq!(network_id(&secret), network_id(&secret));
    assert_eq!(network_id(&[0; 32]), network_id(&[0; 32]));
    assert_ne!(network_id(&[0; 32]), network_id(&[1; 32]));
}

#[test]
fn trust_store_tofu_lifecycle_and_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trust.json");
    let alice = NodeId::from_bytes([1; 32]);
    let bob = NodeId::from_bytes([2; 32]);

    let mut store = TrustStore::new();
    assert_eq!(store.pin(&alice), TrustStatus::New);
    assert_eq!(store.pin(&alice), TrustStatus::Known);
    assert_eq!(store.check(&alice, alice.as_bytes()), TrustStatus::Known);
    // Presenting different key material under a known node id: Changed.
    assert_eq!(store.check(&alice, bob.as_bytes()), TrustStatus::Changed);
    // Unknown node: New.
    assert_eq!(store.check(&bob, bob.as_bytes()), TrustStatus::New);

    assert!(store.mark_verified(&alice));
    assert!(!store.mark_verified(&bob)); // never pinned
    assert!(store.record(&alice).unwrap().verified);

    let first_seen = store.record(&alice).unwrap().first_seen_ms;
    store.save(&path).unwrap();

    let reloaded = TrustStore::load(&path).unwrap();
    assert_eq!(reloaded.len(), 1);
    let record = reloaded.record(&alice).unwrap();
    assert!(record.verified);
    assert_eq!(record.first_seen_ms, first_seen);
    assert_eq!(reloaded.check(&alice, alice.as_bytes()), TrustStatus::Known);
}
