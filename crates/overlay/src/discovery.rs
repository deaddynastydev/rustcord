//! HELLO / `HELLO_ACK` discovery bodies and scheduling
//! (`docs/PROTOCOL.md` §2, `docs/OVERLAY-CLIENT.md` §1.4).

use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use rand::RngExt;
use rustcord_proto::{Hello, HelloAck, MULTICAST_ADDR, OVERLAY_PORT, PROTO_VERSION, VirtualIp};

/// Discovery probe interval while fewer than 2 peers are up
/// (`docs/OVERLAY-CLIENT.md` §1.4).
pub(crate) const DISCOVERY_INTERVAL: Duration = Duration::from_secs(1);

/// Keep probing until this many peers are up (`docs/OVERLAY-CLIENT.md` §1.4).
pub(crate) const DISCOVERY_PEER_TARGET: usize = 2;

/// The LAN multicast discovery endpoint: `239.144.7.11:47811`
/// (`docs/PROTOCOL.md` §7). Built from parts so construction can never fail.
#[must_use]
pub(crate) fn multicast_endpoint() -> SocketAddr {
    SocketAddr::from(([239, 144, 7, 11], OVERLAY_PORT))
}

/// The group address joined when multicast is enabled.
#[must_use]
pub(crate) fn multicast_group() -> Ipv4Addr {
    MULTICAST_ADDR
        .parse()
        .unwrap_or(Ipv4Addr::new(239, 144, 7, 11))
}

/// Builds a HELLO body: `postcard(Hello)` with a fresh 16-byte nonce
/// (`docs/PROTOCOL.md` §2).
#[must_use]
pub(crate) fn hello_body(
    pubkey: &[u8; 32],
    virtual_ip_hint: VirtualIp,
    display_name: &str,
) -> Vec<u8> {
    let nonce: [u8; 16] = rand::rng().random();
    let hello = Hello {
        pubkey: *pubkey,
        nonce,
        virtual_ip_hint: virtual_ip_hint.to_bytes(),
        proto_version: PROTO_VERSION,
        display_name: display_name.to_owned(),
    };
    postcard::to_allocvec(&hello).unwrap_or_default()
}

/// Builds a `HELLO_ACK` body echoing `nonce` (`docs/PROTOCOL.md` §2).
#[must_use]
pub(crate) fn hello_ack_body(
    pubkey: &[u8; 32],
    nonce: &[u8; 16],
    virtual_ip: VirtualIp,
    display_name: &str,
) -> Vec<u8> {
    let ack = HelloAck {
        pubkey: *pubkey,
        nonce: *nonce,
        virtual_ip: virtual_ip.to_bytes(),
        proto_version: PROTO_VERSION,
        display_name: display_name.to_owned(),
    };
    postcard::to_allocvec(&ack).unwrap_or_default()
}

/// Parses a HELLO body.
///
/// # Errors
/// [`crate::OverlayError::Codec`] on a malformed body.
pub(crate) fn parse_hello(
    body: &[u8],
) -> Result<rustcord_proto::Hello, crate::error::OverlayError> {
    Ok(postcard::from_bytes(body)?)
}

/// Parses a `HELLO_ACK` body.
///
/// # Errors
/// [`crate::OverlayError::Codec`] on a malformed body.
pub(crate) fn parse_hello_ack(
    body: &[u8],
) -> Result<rustcord_proto::HelloAck, crate::error::OverlayError> {
    Ok(postcard::from_bytes(body)?)
}

/// True when it is time to probe again (`docs/OVERLAY-CLIENT.md` §1.4: every
/// 3 s while fewer than 2 peers are up).
#[must_use]
pub(crate) fn discovery_due(last: Instant, now: Instant, up_count: usize) -> bool {
    up_count < DISCOVERY_PEER_TARGET && now.duration_since(last) >= DISCOVERY_INTERVAL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multicast_endpoint_matches_protocol() {
        assert_eq!(multicast_endpoint().to_string(), "239.144.7.11:47811");
        assert_eq!(multicast_group(), Ipv4Addr::new(239, 144, 7, 11));
    }

    #[test]
    fn hello_bodies_roundtrip() {
        let pubkey = [7u8; 32];
        let vip = VirtualIp::from_bytes([10, 144, 1, 2]);
        let body = hello_body(&pubkey, vip, "tester");
        let parsed = parse_hello(&body).expect("valid hello");
        assert_eq!(parsed.pubkey, pubkey);
        assert_eq!(parsed.proto_version, rustcord_proto::PROTO_VERSION);
        assert_eq!(parsed.display_name, "tester");
        let ack = hello_ack_body(&pubkey, &parsed.nonce, vip, "responder");
        let parsed_ack = parse_hello_ack(&ack).expect("valid ack");
        assert_eq!(parsed_ack.nonce, parsed.nonce);
        assert_eq!(parsed_ack.virtual_ip, vip.to_bytes());
        assert_eq!(parsed_ack.display_name, "responder");
    }

    #[test]
    fn discovery_scheduling() {
        let now = Instant::now();
        assert!(!discovery_due(now, now, 2));
        assert!(!discovery_due(now, now, 0));
        let past = now
            .checked_sub(Duration::from_secs(4))
            .expect("4 s before now");
        assert!(discovery_due(past, now, 0));
    }
}
