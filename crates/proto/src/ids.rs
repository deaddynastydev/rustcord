//! Fixed-size identifier newtypes (PROTOCOL.md §1) and shared encodings.

use core::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ProtoError;

/// Lowercase, unpadded RFC 4648 base32 (`A`–`Z`, `2`–`7`) used for identifiers
/// in invite URIs.
#[must_use]
pub fn base32_encode(bytes: &[u8]) -> String {
    data_encoding::BASE32_NOPAD
        .encode(bytes)
        .to_ascii_lowercase()
}

/// Decodes base32, accepting mixed case (input is normalized before
/// decoding). Padding characters are not accepted.
pub fn base32_decode(text: &str) -> Result<Vec<u8>, ProtoError> {
    let canonical: String = text
        .chars()
        .filter(|c: &char| !c.is_ascii_whitespace())
        .map(|c: char| c.to_ascii_uppercase())
        .collect();
    data_encoding::BASE32_NOPAD
        .decode(canonical.as_bytes())
        .map_err(|err| ProtoError::Base32(err.to_string()))
}

/// Lowercase hex encoding, used by the `Display` impls of most identifiers.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

macro_rules! id_newtype {
    ($(#[$doc:meta])* $name:ident($len:literal) display $encode:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name([u8; $len]);

        impl $name {
            /// Byte length of this identifier.
            pub const LEN: usize = $len;

            /// Wraps raw identifier bytes.
            #[must_use]
            pub const fn from_bytes(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }

            /// Borrows the raw identifier bytes.
            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }

            /// Copies the raw identifier bytes.
            #[must_use]
            pub const fn to_bytes(&self) -> [u8; $len] {
                self.0
            }
        }

        impl From<[u8; $len]> for $name {
            fn from(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&$encode(&self.0))
            }
        }
    };
}

id_newtype! {
    /// Ed25519 public key of a node (PROTOCOL.md §1).
    NodeId(32) display hex_encode
}

id_newtype! {
    /// 16-byte network identifier: `blake3(network_secret)[0..16]`
    /// (PROTOCOL.md §1, §6). Displayed as lowercase unpadded base32 because
    /// invite URIs carry it in that form.
    NetworkId(16) display base32_encode
}

id_newtype! {
    /// UUID v4 message identifier (PROTOCOL.md §1).
    MessageId(16) display hex_encode
}

id_newtype! {
    /// Channel identifier (PROTOCOL.md §1).
    ChannelId(16) display hex_encode
}

id_newtype! {
    /// Guild identifier (PROTOCOL.md §1).
    GuildId(16) display hex_encode
}

id_newtype! {
    /// Content-addressed blob identifier: `blake3(content)` (PROTOCOL.md §1).
    BlobId(32) display hex_encode
}

/// Decodes a base32 string into an `N`-byte array, case-insensitively.
/// Fails with [`ProtoError::Invite`] when the decoded length differs.
fn base32_to_array<const N: usize>(
    text: &str,
    wrong_len: &'static str,
) -> Result<[u8; N], ProtoError> {
    let bytes = base32_decode(text)?;
    let array: [u8; N] = bytes
        .try_into()
        .map_err(|_| ProtoError::Invite(wrong_len))?;
    Ok(array)
}

impl NodeId {
    /// Base32 form used in invite URIs (lowercase, unpadded).
    #[must_use]
    pub fn to_base32(&self) -> String {
        base32_encode(&self.0)
    }

    /// Parses a base32-encoded node id (case-insensitive). Fails on decodes
    /// that do not yield exactly 32 bytes.
    pub fn from_base32(text: &str) -> Result<Self, ProtoError> {
        base32_to_array(text, "key must decode to 32 bytes").map(Self)
    }
}

impl NetworkId {
    /// Base32 form used in invite URIs (lowercase, unpadded).
    #[must_use]
    pub fn to_base32(&self) -> String {
        base32_encode(&self.0)
    }

    /// Parses a base32-encoded network id (case-insensitive). Fails on decodes
    /// that do not yield exactly 16 bytes.
    pub fn from_base32(text: &str) -> Result<Self, ProtoError> {
        base32_to_array(text, "network id must decode to 16 bytes").map(Self)
    }
}

/// Virtual overlay address, always of the form `10.144.x.y` (PROTOCOL.md §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VirtualIp([u8; 4]);

impl VirtualIp {
    /// Byte length of an overlay address.
    pub const LEN: usize = 4;

    /// Wraps raw address bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }

    /// Borrows the raw address bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 4] {
        &self.0
    }

    /// Copies the raw address bytes.
    #[must_use]
    pub const fn to_bytes(&self) -> [u8; 4] {
        self.0
    }

    /// Derives a node's deterministic overlay address:
    /// `10.144.(h >> 8).(h & 0xff)` where `h` is the first two bytes of
    /// `blake3(node_id)` interpreted big-endian.
    #[must_use]
    pub fn from_pubkey(node: &NodeId) -> Self {
        let hash = blake3::hash(node.as_bytes());
        let digest = hash.as_bytes();
        let h = u16::from_be_bytes([digest[0], digest[1]]);
        Self([10, 144, ((h >> 8) & 0xff) as u8, (h & 0xff) as u8])
    }

    /// True for IPv4 loopback addresses (`127.0.0.0/8`).
    #[must_use]
    pub const fn is_loopback(&self) -> bool {
        self.0[0] == 127
    }
}

impl fmt::Display for VirtualIp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}.{}", self.0[0], self.0[1], self.0[2], self.0[3])
    }
}
