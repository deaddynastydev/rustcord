//! Invite URIs (PROTOCOL.md §6).
//!
//! Format:
//!
//! ```text
//! rustcord://<network_id_b32>@<host>:<port>#<owner_pubkey_b32>?s=<network_secret_b32>
//! ```
//!
//! base32 is lowercase without padding; parsing tolerates uppercase and ASCII
//! whitespace. `network_id = blake3(secret)[0..16]` is re-derived on parse and
//! compared, which doubles as the URI's integrity check for typos.

use serde::{Deserialize, Serialize};

use crate::{
    derive_network_id,
    error::ProtoError,
    ids::{NetworkId, NodeId, base32_decode},
};

/// A self-contained, shareable network invitation (PROTOCOL.md §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    /// Must equal `blake3(network_secret)[0..16]`.
    pub network_id: NetworkId,
    /// The secret that joins peers to the network.
    pub network_secret: [u8; 32],
    /// Host to reach the network at (hostname or IP literal).
    pub host: String,
    /// Overlay UDP port.
    pub port: u16,
    /// Inviting node's public key.
    pub owner: NodeId,
}

impl Invite {
    /// URI scheme prefix.
    const SCHEME: &'static str = "rustcord://";
    /// Query separator introducing the secret.
    const SECRET_QUERY: &'static str = "?s=";

    /// Serializes to the canonical lowercase form:
    /// `rustcord://<netid>@<host>:<port>#<owner>?s=<secret>`.
    #[must_use]
    pub fn to_uri(&self) -> String {
        format!(
            "rustcord://{}@{}:{}#{}?s={}",
            crate::ids::base32_encode(self.network_id.as_bytes()),
            self.host,
            self.port,
            self.owner.to_base32(),
            crate::ids::base32_encode(&self.network_secret),
        )
    }

    /// Parses an invite URI. Tolerates uppercase and embedded ASCII
    /// whitespace. Validates the base32 payloads and re-derives
    /// `network_id = blake3(secret)[0..16]`, rejecting mismatches.
    pub fn parse(uri: &str) -> Result<Self, ProtoError> {
        let stripped: String = uri
            .chars()
            .filter(|c: &char| !c.is_ascii_whitespace())
            .collect();
        let lowered = stripped.to_ascii_lowercase();

        let rest = lowered
            .strip_prefix(Self::SCHEME)
            .ok_or(ProtoError::Invite("missing `rustcord://` scheme"))?;
        let (main, tail) = rest
            .split_once('#')
            .ok_or(ProtoError::Invite("missing `#owner` fragment"))?;
        let (owner_b32, secret_b32) = tail
            .split_once(Self::SECRET_QUERY)
            .ok_or(ProtoError::Invite("missing `?s=` secret query"))?;

        let (netid_b32, host_port) = main
            .split_once('@')
            .ok_or(ProtoError::Invite("missing `@host`"))?;
        let (host, port_str) = host_port
            .rsplit_once(':')
            .ok_or(ProtoError::Invite("missing `:port`"))?;
        if host.is_empty() {
            return Err(ProtoError::Invite("empty host"));
        }
        let port: u16 = port_str
            .parse()
            .map_err(|_| ProtoError::Invite("invalid port"))?;
        if port == 0 {
            return Err(ProtoError::Invite("invalid port"));
        }

        let secret_bytes = base32_decode(secret_b32)
            .map_err(|_| ProtoError::Invite("secret is not valid base32"))?;
        let secret: [u8; 32] = secret_bytes
            .try_into()
            .map_err(|_| ProtoError::Invite("secret must decode to 32 bytes"))?;
        let network_id = NetworkId::from_base32(netid_b32)
            .map_err(|_| ProtoError::Invite("network id must decode to 16 bytes"))?;
        let owner = NodeId::from_base32(owner_b32)?;

        let derived = derive_network_id(&secret);
        if derived != network_id {
            return Err(ProtoError::NetworkIdMismatch);
        }

        Ok(Self {
            network_id,
            network_secret: secret,
            host: host.to_string(),
            port,
            owner,
        })
    }
}
