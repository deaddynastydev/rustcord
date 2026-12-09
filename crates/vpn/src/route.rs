//! IPv4 helpers for routing TUN packets across the overlay.
//!
//! Windows' wintun prepends a 4-byte packet-information header to every
//! datagram; [`normalize`] accepts both prefixed and bare IPv4 packets so the
//! same routing code works on every platform.

use std::net::Ipv4Addr;

use rustcord_proto::{NodeId, VirtualIp};

/// The virtual LAN prefix (`10.144.0.0/16`).
pub const VIRTUAL_PREFIX: [u8; 2] = [10, 144];

/// Size of the Windows wintun packet-information header.
pub const WINTUN_HEADER_LEN: usize = 4;

/// Minimal IPv4 header length.
pub const IPV4_MIN_HEADER: usize = 20;

/// Returns the IPv4 datagram inside a TUN read, stripping a wintun header when
/// present. Returns `None` when the bytes are not IPv4.
#[must_use]
pub fn normalize(packet: &[u8]) -> Option<&[u8]> {
    if packet.first().is_some_and(|byte| byte >> 4 == 4) {
        return Some(packet);
    }
    if packet.len() > WINTUN_HEADER_LEN && packet[WINTUN_HEADER_LEN] >> 4 == 4 {
        return Some(&packet[WINTUN_HEADER_LEN..]);
    }
    None
}

/// Destination address of an IPv4 packet.
#[must_use]
pub fn dest_ip(packet: &[u8]) -> Option<Ipv4Addr> {
    let packet = normalize(packet)?;
    if packet.len() < IPV4_MIN_HEADER {
        return None;
    }
    Some(Ipv4Addr::new(
        packet[16], packet[17], packet[18], packet[19],
    ))
}

/// Source address of an IPv4 packet.
#[must_use]
pub fn src_ip(packet: &[u8]) -> Option<Ipv4Addr> {
    let packet = normalize(packet)?;
    if packet.len() < IPV4_MIN_HEADER {
        return None;
    }
    Some(Ipv4Addr::new(
        packet[12], packet[13], packet[14], packet[15],
    ))
}

/// Total length declared in the IPv4 header, if valid.
#[must_use]
pub fn packet_len(packet: &[u8]) -> Option<usize> {
    let packet = normalize(packet)?;
    if packet.len() < IPV4_MIN_HEADER {
        return None;
    }
    let declared = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    (declared >= IPV4_MIN_HEADER && declared <= packet.len()).then_some(declared)
}

/// True when the address belongs to the virtual LAN.
#[must_use]
pub fn is_virtual(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == VIRTUAL_PREFIX[0] && octets[1] == VIRTUAL_PREFIX[1]
}

/// The overlay address of a node as a plain [`Ipv4Addr`].
#[must_use]
pub fn virtual_ip(node: &NodeId) -> Ipv4Addr {
    Ipv4Addr::from(VirtualIp::from_pubkey(node).to_bytes())
}

/// Strips the wintun header, returning the packet to put on the wire.
#[must_use]
pub fn payload(packet: &[u8]) -> &[u8] {
    normalize(packet).unwrap_or(packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ipv4(src: [u8; 4], dst: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = 20 + payload.len();
        let mut packet = vec![
            0x45,
            0,
            u8::try_from(total >> 8).unwrap_or(0),
            u8::try_from(total & 0xff).unwrap_or(0),
            0,
            0,
            0,
            0,
            64,
            17,
            0,
            0,
        ];
        packet.extend_from_slice(&src);
        packet.extend_from_slice(&dst);
        packet.extend_from_slice(payload);
        packet
    }

    #[test]
    fn parses_addresses() {
        let packet = ipv4([10, 144, 1, 2], [10, 144, 3, 4], b"hi");
        assert_eq!(src_ip(&packet), Some(Ipv4Addr::new(10, 144, 1, 2)));
        assert_eq!(dest_ip(&packet), Some(Ipv4Addr::new(10, 144, 3, 4)));
        assert_eq!(packet_len(&packet), Some(22));
    }

    #[test]
    fn strips_wintun_header() {
        let mut framed = vec![0u8; WINTUN_HEADER_LEN];
        framed.extend_from_slice(&ipv4([10, 144, 0, 1], [10, 144, 0, 2], b"x"));
        assert_eq!(dest_ip(&framed), Some(Ipv4Addr::new(10, 144, 0, 2)));
        assert_eq!(payload(&framed)[0], 0x45);
    }

    #[test]
    fn rejects_non_ipv4() {
        assert_eq!(dest_ip(b""), None);
        assert_eq!(dest_ip(b"hello"), None);
        assert_eq!(dest_ip(&[0u8; 40]), None);
    }

    #[test]
    fn identifies_virtual_range() {
        assert!(is_virtual(Ipv4Addr::new(10, 144, 5, 6)));
        assert!(!is_virtual(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(!is_virtual(Ipv4Addr::new(192, 168, 1, 1)));
    }

    #[test]
    fn virtual_ip_is_deterministic() {
        let node = NodeId::from_bytes([7u8; 32]);
        assert_eq!(virtual_ip(&node), Ipv4Addr::new(10, 144, 235, 175));
        assert_eq!(virtual_ip(&node), virtual_ip(&node));
    }
}

