//! Outer UDP envelope and handshake bodies (PROTOCOL.md §2).
//!
//! All multi-byte integers in the envelope are little-endian. The fixed
//! header is 31 bytes:
//!
//! ```text
//! offset size  field
//! 0      4     magic = b"RCV1"
//! 4      1     packet_kind
//! 5      16    network_id
//! 21     4     src_vip
//! 25     4     dst_vip
//! 29     2     body_len
//! ```

use serde::{Deserialize, Serialize};

use crate::{
    MAGIC,
    error::ProtoError,
    ids::{NetworkId, VirtualIp},
};

/// Length of the fixed overlay header in bytes.
pub const OVERLAY_HEADER_LEN: usize = 31;

/// Kind byte of the outer UDP envelope (PROTOCOL.md §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PacketKind {
    /// Membership probe.
    Hello = 1,
    /// Membership confirmation.
    HelloAck = 2,
    /// Raw Noise handshake message.
    Noise = 3,
    /// Encrypted application frame.
    Data = 4,
    /// Liveness ping with echo value.
    Ping = 5,
    /// Liveness pong echoing the value.
    Pong = 6,
}

impl From<PacketKind> for u8 {
    fn from(kind: PacketKind) -> Self {
        kind as u8
    }
}

impl TryFrom<u8> for PacketKind {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Hello),
            2 => Ok(Self::HelloAck),
            3 => Ok(Self::Noise),
            4 => Ok(Self::Data),
            5 => Ok(Self::Ping),
            6 => Ok(Self::Pong),
            other => Err(ProtoError::BadPacketKind(other)),
        }
    }
}

/// The outer, pre-encryption envelope header of every overlay packet
/// (PROTOCOL.md §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OverlayHeader {
    /// Always [`crate::MAGIC`].
    pub magic: [u8; 4],
    /// Packet kind.
    pub kind: PacketKind,
    /// Network the packet belongs to.
    pub network_id: NetworkId,
    /// Sender's overlay address.
    pub src_vip: VirtualIp,
    /// Recipient's overlay address.
    pub dst_vip: VirtualIp,
}

impl OverlayHeader {
    /// Builds a header with the correct magic bytes.
    #[must_use]
    pub fn new(
        kind: PacketKind,
        network_id: NetworkId,
        src_vip: VirtualIp,
        dst_vip: VirtualIp,
    ) -> Self {
        Self {
            magic: MAGIC,
            kind,
            network_id,
            src_vip,
            dst_vip,
        }
    }

    /// Encodes the header, appending `body_len` (little-endian) in the last
    /// two bytes.
    #[must_use]
    pub fn encode(&self, body_len: u16) -> [u8; OVERLAY_HEADER_LEN] {
        let mut out = [0u8; OVERLAY_HEADER_LEN];
        out[0..4].copy_from_slice(&self.magic);
        out[4] = self.kind as u8;
        out[5..21].copy_from_slice(self.network_id.as_bytes());
        out[21..25].copy_from_slice(self.src_vip.as_bytes());
        out[25..29].copy_from_slice(self.dst_vip.as_bytes());
        out[29..31].copy_from_slice(&body_len.to_le_bytes());
        out
    }

    /// Decodes a header, validating magic and packet kind.
    pub fn decode(raw: &[u8; OVERLAY_HEADER_LEN]) -> Result<Self, ProtoError> {
        Self::decode_with_body_len(raw).map(|(header, _)| header)
    }

    /// Like [`OverlayHeader::decode`] but also returns the `body_len` field.
    pub fn decode_with_body_len(raw: &[u8; OVERLAY_HEADER_LEN]) -> Result<(Self, u16), ProtoError> {
        let mut magic = [0u8; 4];
        magic.copy_from_slice(&raw[0..4]);
        if magic != MAGIC {
            return Err(ProtoError::BadMagic);
        }
        let kind = PacketKind::try_from(raw[4])?;
        let mut network = [0u8; 16];
        network.copy_from_slice(&raw[5..21]);
        let mut src = [0u8; 4];
        src.copy_from_slice(&raw[21..25]);
        let mut dst = [0u8; 4];
        dst.copy_from_slice(&raw[25..29]);
        let mut len_bytes = [0u8; 2];
        len_bytes.copy_from_slice(&raw[29..31]);
        Ok((
            Self {
                magic,
                kind,
                network_id: NetworkId::from_bytes(network),
                src_vip: VirtualIp::from_bytes(src),
                dst_vip: VirtualIp::from_bytes(dst),
            },
            u16::from_le_bytes(len_bytes),
        ))
    }
}

/// HELLO body: a membership probe announcing a node (PROTOCOL.md §2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Ed25519 public key of the sender.
    pub pubkey: [u8; 32],
    /// Fresh random nonce, echoed in [`HelloAck`].
    pub nonce: [u8; 16],
    /// Sender's preferred overlay address hint.
    pub virtual_ip_hint: [u8; 4],
    /// Must equal [`crate::PROTO_VERSION`].
    pub proto_version: u16,
    /// Human-readable node name, advertised at discovery. Kept last so the
    /// wire prefix is byte-identical to the pre-`display_name` layout, and
    /// defaulted so decoders tolerate senders that omit it.
    #[serde(default)]
    pub display_name: String,
}

/// `HELLO_ACK` body: reply to [`Hello`] (PROTOCOL.md §2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    /// Ed25519 public key of the responder.
    pub pubkey: [u8; 32],
    /// Nonce echoed from the [`Hello`].
    pub nonce: [u8; 16],
    /// Responder-assigned overlay address for the sender.
    pub virtual_ip: [u8; 4],
    /// Must equal [`crate::PROTO_VERSION`].
    pub proto_version: u16,
    /// Human-readable node name, advertised at discovery. Kept last so the
    /// wire prefix is byte-identical to the pre-`display_name` layout, and
    /// defaulted so decoders tolerate senders that omit it.
    #[serde(default)]
    pub display_name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_roundtrip_with_unicode_display_name() {
        let hello = Hello {
            pubkey: [7; 32],
            nonce: [9; 16],
            virtual_ip_hint: [10, 144, 0, 1],
            proto_version: crate::PROTO_VERSION,
            display_name: "Ara ✓ 日本語 🦀".to_owned(),
        };
        let bytes = postcard::to_allocvec(&hello).expect("serialize HELLO");
        let parsed: Hello = postcard::from_bytes(&bytes).expect("parse HELLO");
        assert_eq!(parsed, hello);
    }

    #[test]
    fn hello_ack_roundtrip_with_unicode_display_name() {
        let ack = HelloAck {
            pubkey: [11; 32],
            nonce: [13; 16],
            virtual_ip: [10, 144, 0, 2],
            proto_version: crate::PROTO_VERSION,
            display_name: "grüß 🙂".to_owned(),
        };
        let bytes = postcard::to_allocvec(&ack).expect("serialize HELLO_ACK");
        let parsed: HelloAck = postcard::from_bytes(&bytes).expect("parse HELLO_ACK");
        assert_eq!(parsed, ack);
    }
}
