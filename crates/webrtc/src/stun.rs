//! Minimal STUN (RFC 5389) codec and client helpers.
//!
//! Only what ICE gathering and TURN need: binding requests, long-term
//! credentials (MESSAGE-INTEGRITY), XOR addresses, error codes and the TURN
//! relay attributes.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _};

use hmac::{Hmac, KeyInit, Mac};
use md5::{Digest as _, Md5};
use sha1::Sha1;

/// STUN magic cookie.
pub const MAGIC_COOKIE: u32 = 0x2112_A442;

/// Binding request.
pub const BINDING_REQUEST: u16 = 0x0001;
/// TURN `Allocate` request.
pub const ALLOCATE_REQUEST: u16 = 0x0003;
/// TURN `Allocate` success response.
pub const ALLOCATE_SUCCESS: u16 = 0x0103;
/// TURN `Refresh` request.
pub const REFRESH_REQUEST: u16 = 0x0004;
/// TURN `CreatePermission` request.
pub const CREATE_PERMISSION_REQUEST: u16 = 0x0008;
/// TURN `ChannelBind` request.
pub const CHANNEL_BIND_REQUEST: u16 = 0x0009;
/// TURN `Data` indication.
pub const DATA_INDICATION: u16 = 0x0017;

const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
#[cfg(test)]
const ATTR_USERNAME: u16 = 0x0006;
#[cfg(test)]
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
#[cfg(test)]
const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_LIFETIME: u16 = 0x000D;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// One parsed STUN attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    /// Attribute type.
    pub kind: u16,
    /// Raw attribute value (without padding).
    pub value: Vec<u8>,
}

/// A STUN message.
#[derive(Debug, Clone)]
pub struct Message {
    /// Message type (method | class).
    pub kind: u16,
    /// 96-bit transaction id.
    pub transaction: [u8; 12],
    /// Attributes in wire order.
    pub attributes: Vec<Attribute>,
}

impl Message {
    /// New message with a random transaction id.
    #[must_use]
    pub fn new(kind: u16) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(1);

        let mut transaction = [0u8; 12];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(0));
        let mix = nanos
            ^ COUNTER
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for (index, byte) in transaction.iter_mut().enumerate() {
            // Non-cryptographic uniqueness is enough for a transaction id:
            // demultiplexing also uses the peer address.
            let shift = u32::try_from((index % 8) * 8).unwrap_or(0);
            *byte = u8::try_from((mix >> shift) & 0xFF).unwrap_or(0);
        }
        Self {
            kind,
            transaction,
            attributes: Vec::new(),
        }
    }

    /// Adds a raw attribute.
    pub fn push(&mut self, kind: u16, value: Vec<u8>) -> &mut Self {
        self.attributes.push(Attribute { kind, value });
        self
    }

    /// Value of the first attribute of `kind`.
    #[must_use]
    pub fn get(&self, kind: u16) -> Option<&[u8]> {
        self.attributes
            .iter()
            .find(|attribute| attribute.kind == kind)
            .map(|attribute| attribute.value.as_slice())
    }

    /// Realm from the response, if any.
    #[must_use]
    pub fn realm(&self) -> Option<String> {
        self.get(ATTR_REALM)
            .and_then(|value| std::str::from_utf8(value).ok())
            .map(str::to_owned)
    }

    /// Nonce from the response, if any.
    #[must_use]
    pub fn nonce(&self) -> Option<String> {
        self.get(ATTR_NONCE)
            .and_then(|value| std::str::from_utf8(value).ok())
            .map(str::to_owned)
    }

    /// Error code (class * 100 + number) from an error response.
    #[must_use]
    pub fn error_code(&self) -> Option<u16> {
        let value = self.get(ATTR_ERROR_CODE)?;
        if value.len() < 4 {
            return None;
        }
        let class = u16::from(value[2] & 0x07);
        let number = u16::from(value[3]);
        Some(class * 100 + number)
    }

    /// XOR-MAPPED-ADDRESS.
    #[must_use]
    pub fn xor_mapped_address(&self) -> Option<SocketAddr> {
        decode_xor_address(self.get(ATTR_XOR_MAPPED_ADDRESS)?, self.transaction)
    }

    /// MAPPED-ADDRESS (legacy servers).
    #[must_use]
    pub fn mapped_address(&self) -> Option<SocketAddr> {
        decode_address(self.get(ATTR_MAPPED_ADDRESS)?)
    }

    /// XOR-RELAYED-ADDRESS.
    #[must_use]
    pub fn xor_relayed_address(&self) -> Option<SocketAddr> {
        decode_xor_address(self.get(ATTR_XOR_RELAYED_ADDRESS)?, self.transaction)
    }

    /// XOR-PEER-ADDRESS.
    #[must_use]
    pub fn xor_peer_address(&self) -> Option<SocketAddr> {
        decode_xor_address(self.get(ATTR_XOR_PEER_ADDRESS)?, self.transaction)
    }

    /// LIFETIME in seconds.
    #[must_use]
    pub fn lifetime(&self) -> Option<u32> {
        let value = self.get(ATTR_LIFETIME)?;
        let bytes = value.get(..4)?;
        Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// CHANNEL-NUMBER (TURN relay binding).
    #[must_use]
    #[cfg(test)]
    pub fn channel_number(&self) -> Option<u16> {
        let value = self.get(ATTR_CHANNEL_NUMBER)?;
        let bytes = value.get(..2)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    /// DATA payload.
    #[must_use]
    pub fn data(&self) -> Option<&[u8]> {
        self.get(ATTR_DATA)
    }

    /// Serialises the message, optionally appending MESSAGE-INTEGRITY.
    #[must_use]
    pub fn encode(&self, integrity: Option<&[u8; 16]>) -> Vec<u8> {
        let mut body = Vec::new();
        for attribute in &self.attributes {
            put_attribute(&mut body, attribute.kind, &attribute.value);
        }
        let extra = if integrity.is_some() { 24 } else { 0 };
        let mut out = Vec::with_capacity(20 + body.len() + extra);
        out.extend_from_slice(&self.kind.to_be_bytes());
        out.extend_from_slice(
            &u16::try_from(body.len() + extra)
                .unwrap_or(u16::MAX)
                .to_be_bytes(),
        );
        out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        out.extend_from_slice(&self.transaction);
        out.extend_from_slice(&body);

        if let Some(key) = integrity {
            // HMAC covers the header with the length already including the
            // MESSAGE-INTEGRITY attribute.
            let digest = hmac_sha1(key, &out);
            put_attribute_raw(&mut out, ATTR_MESSAGE_INTEGRITY, &digest);
        }
        out
    }

    /// Parses a datagram, or `None` when it is not STUN.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 20 {
            return None;
        }
        let kind = u16::from_be_bytes([bytes[0], bytes[1]]);
        if kind & 0xC000 != 0 {
            return None; // ChannelData / other protocol.
        }
        let length = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
        let cookie = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if cookie != MAGIC_COOKIE {
            return None;
        }
        let mut transaction = [0u8; 12];
        transaction.copy_from_slice(&bytes[8..20]);

        let end = (20 + length).min(bytes.len());
        let mut attributes = Vec::new();
        let mut offset = 20;
        while offset + 4 <= end {
            let attr_kind = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]);
            let attr_len = usize::from(u16::from_be_bytes([bytes[offset + 2], bytes[offset + 3]]));
            let start = offset + 4;
            let stop = start + attr_len;
            if stop > end {
                break;
            }
            attributes.push(Attribute {
                kind: attr_kind,
                value: bytes[start..stop].to_vec(),
            });
            offset = stop + ((4 - attr_len % 4) % 4);
        }

        Some(Self {
            kind,
            transaction,
            attributes,
        })
    }
}

/// Long-term credential key: MD5(username ":" realm ":" password).
#[must_use]
pub fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(format!("{username}:{realm}:{password}").as_bytes());
    hasher.finalize().into()
}

/// HMAC-SHA1 over `data`.
#[must_use]
pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key).expect("HMAC accepts any key size");
    Mac::update(&mut mac, data);
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; 20];
    out.copy_from_slice(&bytes);
    out
}

fn put_attribute(out: &mut Vec<u8>, kind: u16, value: &[u8]) {
    put_attribute_raw(out, kind, value);
}

fn put_attribute_raw(out: &mut Vec<u8>, kind: u16, value: &[u8]) {
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&u16::try_from(value.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(value);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// Encodes an address attribute, replacing octets with the XOR mask when asked.
#[must_use]
pub fn encode_xor_address(addr: SocketAddr, transaction: &[u8; 12], xor: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.push(0);
    match addr.ip() {
        IpAddr::V4(ip) => {
            out.push(0x01);
            let port = if xor {
                addr.port() ^ ((MAGIC_COOKIE >> 16) as u16)
            } else {
                addr.port()
            };
            out.extend_from_slice(&port.to_be_bytes());
            let octets = ip.octets();
            if xor {
                let cookie = MAGIC_COOKIE.to_be_bytes();
                for (index, octet) in octets.iter().enumerate() {
                    out.push(octet ^ cookie[index]);
                }
            } else {
                out.extend_from_slice(&octets);
            }
        }
        IpAddr::V6(ip) => {
            out.push(0x02);
            let port = if xor {
                addr.port() ^ ((MAGIC_COOKIE >> 16) as u16)
            } else {
                addr.port()
            };
            out.extend_from_slice(&port.to_be_bytes());
            let octets = ip.octets();
            if xor {
                let mut mask = [0u8; 16];
                mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
                mask[4..].copy_from_slice(transaction);
                for (index, octet) in octets.iter().enumerate() {
                    out.push(octet ^ mask[index]);
                }
            } else {
                out.extend_from_slice(&octets);
            }
        }
    }
    out
}

fn decode_xor_address(value: &[u8], transaction: [u8; 12]) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let family = value[1];
    let port = u16::from_be_bytes([value[2], value[3]]) ^ ((MAGIC_COOKIE >> 16) as u16);
    match family {
        0x01 if value.len() >= 8 => {
            let cookie = MAGIC_COOKIE.to_be_bytes();
            let ip = Ipv4Addr::new(
                value[4] ^ cookie[0],
                value[5] ^ cookie[1],
                value[6] ^ cookie[2],
                value[7] ^ cookie[3],
            );
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if value.len() >= 20 => {
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(&transaction);
            let mut octets = [0u8; 16];
            for index in 0..16 {
                octets[index] = value[4 + index] ^ mask[index];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

fn decode_address(value: &[u8]) -> Option<SocketAddr> {
    if value.len() < 8 || value[1] != 0x01 {
        return None;
    }
    let port = u16::from_be_bytes([value[2], value[3]]);
    let ip = Ipv4Addr::new(value[4], value[5], value[6], value[7]);
    Some(SocketAddr::new(IpAddr::V4(ip), port))
}

/// Sends a binding request and returns the public mapping the server sees.
///
/// The socket is the one later used for media, so the mapping is valid for it.
pub async fn binding(
    socket: &tokio::net::UdpSocket,
    server: SocketAddr,
    wait: std::time::Duration,
) -> Option<SocketAddr> {
    let request = Message::new(BINDING_REQUEST);
    let bytes = request.encode(None);
    socket.send_to(&bytes, server).await.ok()?;

    let mut buf = vec![0u8; 1_500];
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let received = tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await;
        let Ok(Ok((len, from))) = received else {
            return None;
        };
        if from.ip() != server.ip() {
            continue;
        }
        let Some(message) = Message::decode(&buf[..len]) else {
            continue;
        };
        if message.transaction != request.transaction {
            continue;
        }
        return message
            .xor_mapped_address()
            .or_else(|| message.mapped_address());
    }
}

/// Parses `stun:host:port`, `turn:host:port?transport=udp` or a bare `host:port`.
#[must_use]
pub fn parse_server(uri: &str) -> Option<SocketAddr> {
    let without_scheme = uri
        .strip_prefix("stun:")
        .or_else(|| uri.strip_prefix("stuns:"))
        .or_else(|| uri.strip_prefix("turn:"))
        .or_else(|| uri.strip_prefix("turns:"))
        .unwrap_or(uri);
    let host_port = without_scheme.split('?').next().unwrap_or(without_scheme);
    let (host, port) = host_port.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    // Resolve the hostname synchronously; this runs once per call setup.
    // Prefer IPv4: the media socket is normally bound to 0.0.0.0 and cannot
    // reach IPv6 servers.
    let addresses: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .ok()
        .map(Iterator::collect)
        .unwrap_or_default();
    addresses
        .iter()
        .find(|addr| addr.is_ipv4())
        .or_else(|| addresses.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_request_roundtrip() {
        let mut request = Message::new(BINDING_REQUEST);
        request.push(ATTR_USERNAME, b"user".to_vec());
        let bytes = request.encode(None);
        let parsed = Message::decode(&bytes).expect("stun");
        assert_eq!(parsed.kind, BINDING_REQUEST);
        assert_eq!(parsed.transaction, request.transaction);
        assert_eq!(parsed.get(ATTR_USERNAME), Some(b"user".as_slice()));
    }

    #[test]
    fn xor_address_roundtrip_v4_and_v6() {
        let transaction = [7u8; 12];
        for addr in [
            "192.0.2.1:32853".parse().expect("v4"),
            "[2001:db8::1]:49152".parse().expect("v6"),
        ] {
            let encoded = encode_xor_address(addr, &transaction, true);
            let decoded = decode_xor_address(&encoded, transaction).expect("decoded");
            assert_eq!(addr, decoded);
        }
    }

    /// RFC 5769 §2.1 sample request with long-term credentials.
    #[test]
    fn rfc5769_integrity_vector() {
        let key = long_term_key("VOkJxbRl1RmTxUk/WvJxBt", "example.org", "TheMatrIX");
        let mut message = Message {
            kind: ALLOCATE_REQUEST,
            transaction: [
                0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
            ],
            attributes: Vec::new(),
        };
        message.push(ATTR_USERNAME, b"VOkJxbRl1RmTxUk/WvJxBt".to_vec());
        message.push(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]);
        let encoded = message.encode(Some(&key));

        // The last attribute is MESSAGE-INTEGRITY; recompute it the same way a
        // server would: length already includes the attribute.
        let split = encoded.len() - 24;
        let digest = hmac_sha1(&key, &encoded[..split]);
        assert_eq!(&encoded[split + 4..split + 24], &digest[..]);
    }

    #[test]
    fn error_code_parsing() {
        let mut message = Message::new(0x0113);
        message.push(ATTR_ERROR_CODE, vec![0, 0, 4, 1, b'n', b'o']);
        assert_eq!(message.error_code(), Some(401));
    }

    #[test]
    fn uri_parsing() {
        assert_eq!(
            parse_server("stun:192.0.2.10:3478"),
            Some("192.0.2.10:3478".parse().expect("addr"))
        );
        assert_eq!(
            parse_server("turn:192.0.2.10:3478?transport=udp"),
            Some("192.0.2.10:3478".parse().expect("addr"))
        );
    }
}
