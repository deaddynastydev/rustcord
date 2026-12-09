//! Relay wire protocol: message types, length-prefixed sealed framing, and
//! the client-side Noise IK handshake.
//!
//! After the handshake every frame is `u32 LE len || record`, where the
//! record is the `Transport::seal` output for the `postcard` encoding of a
//! `RelayMsg`, sealed with AAD `RELAY_FRAME_AAD`. The handshake itself is a
//! `u16 LE len || Noise message` exchange (IK pattern, two messages).

use std::time::Duration;

use rustcord_crypto::{Identity, MAX_HANDSHAKE_LEN, NoiseSession, Transport};
use rustcord_proto::{NetworkId, NodeId, PresenceStatus};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::error::RelayError;

/// AAD every transport record on a relay connection is sealed with.
pub const RELAY_FRAME_AAD: &[u8] = b"relay-frame";

/// Default bound on a sealed frame (the relay's `max_frame_bytes` default and
/// the client's outgoing limit).
pub const MAX_FRAME_BYTES: u32 = 65_536;

/// Hard cap of a single mailbox item payload.
pub const MAX_MAILBOX_ITEM_BYTES: usize = 32 * 1024;

/// Maximum items returned per `MailboxFetch`.
pub const MAX_MAILBOX_FETCH: usize = 200;

/// Maximum live mailbox items per destination node.
pub const PER_NODE_MAILBOX_CAP: u32 = 500;

/// Per-record overhead on the wire: nonce counter prefix + Poly1305 tag.
pub const RECORD_OVERHEAD: usize = rustcord_crypto::COUNTER_LEN + rustcord_crypto::TAG_LEN;

/// Upper bound for one handshake message.
pub const HANDSHAKE_MAX_LEN: usize = MAX_HANDSHAKE_LEN;

/// How long any single handshake IO step may take.
const HANDSHAKE_STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// Wire message exchanged between relay and client (both directions).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RelayMsg {
    /// Client identifies itself; the first message after the handshake.
    Hello {
        /// Claimed node id (the Ed25519 public key).
        node: NodeId,
        /// Display name shown in rosters.
        display_name: String,
    },
    /// Relay accepts the `Hello`.
    HelloOk {
        /// Roster at join time (including this node).
        peers: Vec<PeerInfo>,
        /// Live mailbox items already queued for this node.
        mailbox: u32,
    },
    /// Forward an opaque payload to another node in real time; if the
    /// destination is offline the relay stores it and replies `Queued`.
    Forward {
        /// Destination node id.
        dst: NodeId,
        /// Opaque bytes (end-to-end encrypted by the sender).
        payload: Vec<u8>,
    },
    /// Unconditionally store an offline message for `dst`.
    MailboxPut {
        /// Destination node id.
        dst: NodeId,
        /// Opaque bytes (end-to-end encrypted by the sender).
        payload: Vec<u8>,
    },
    /// Relay stored an item in the destination's mailbox.
    Queued {
        /// Assigned item id.
        id: u64,
    },
    /// A forwarded payload delivered to its destination.
    Incoming {
        /// Sender node id.
        from: NodeId,
        /// Opaque bytes.
        payload: Vec<u8>,
    },
    /// Drain up to [`MAX_MAILBOX_FETCH`] queued items (delivered ones are
    /// deleted).
    MailboxFetch,
    /// Reply to `MailboxFetch`.
    MailboxBatch {
        /// Items in queue order (oldest first).
        items: Vec<MailboxItem>,
    },
    /// Advertise the sender's presence.
    PresenceUpdate {
        /// New presence.
        status: PresenceStatus,
    },
    /// Ask for the current roster.
    Peers,
    /// Reply to `Peers`.
    PeerList {
        /// Current roster.
        peers: Vec<PeerInfo>,
    },
    /// Unsolicited roster update (peer joined, left, or changed presence).
    RosterUpdate {
        /// Current roster.
        peers: Vec<PeerInfo>,
    },
    /// Keepalive probe.
    Ping {
        /// Caller-chosen nonce echoed by `Pong`.
        nonce: u64,
    },
    /// Keepalive reply.
    Pong {
        /// Echoed nonce.
        nonce: u64,
    },
    /// Protocol-level error; depending on the code the connection follows.
    Error {
        /// Machine-readable code (4xx/5xx style).
        code: u16,
        /// Human-readable explanation.
        message: String,
    },
}

/// A connected peer as reported by the relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    /// Node id.
    pub node: NodeId,
    /// Claimed display name.
    pub display_name: String,
    /// Last advertised presence.
    pub presence: PresenceStatus,
}

/// One queued offline message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailboxItem {
    /// Sender node id.
    pub from: NodeId,
    /// Opaque payload bytes.
    pub payload: Vec<u8>,
    /// Unix timestamp (milliseconds) when the item was queued.
    pub queued_at_ms: i64,
    /// Relay-assigned item id (unique across the store's lifetime).
    pub id: u64,
}

/// Encodes a message body with `postcard`.
pub fn encode_msg(msg: &RelayMsg) -> Result<Vec<u8>, RelayError> {
    postcard::to_allocvec(msg).map_err(|err| RelayError::Encoding(err.to_string()))
}

/// Reads a `u16 LE` length prefix. `Ok(None)` on clean EOF at the boundary.
pub(crate) async fn read_len_u16(
    r: &mut (impl AsyncRead + Unpin),
) -> Result<Option<u16>, std::io::Error> {
    let mut buf = [0u8; 2];
    let mut filled = 0;
    while filled < buf.len() {
        let n = r.read(&mut buf[filled..]).await?;
        if n == 0 {
            return if filled == 0 {
                Ok(None)
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof))
            };
        }
        filled += n;
    }
    Ok(Some(u16::from_le_bytes(buf)))
}

/// Reads a frame's `u32 LE` length prefix. `Ok(None)` on clean EOF at the
/// boundary; fails if the frame exceeds `max`.
pub async fn read_frame_header(
    r: &mut (impl AsyncRead + Unpin),
    max: u32,
) -> Result<Option<u32>, RelayError> {
    let mut buf = [0u8; 4];
    let mut filled = 0;
    while filled < buf.len() {
        let n = r.read(&mut buf[filled..]).await?;
        if n == 0 {
            return if filled == 0 {
                Ok(None)
            } else {
                Err(RelayError::Io(std::io::ErrorKind::UnexpectedEof.into()))
            };
        }
        filled += n;
    }
    let len = u32::from_le_bytes(buf);
    if len > max {
        return Err(RelayError::FrameTooLarge { len, max });
    }
    Ok(Some(len))
}

/// Reads exactly `len` bytes (a sealed frame record).
///
/// # Errors
/// Fails on IO errors or if `len` does not fit in a `usize`.
pub async fn read_frame_body(
    r: &mut (impl AsyncRead + Unpin),
    len: u32,
) -> Result<Vec<u8>, RelayError> {
    let size = usize::try_from(len)
        .map_err(|_| RelayError::Encoding(format!("frame length {len} out of range")))?;
    let mut buf = vec![0u8; size];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Writes `u32 LE record.len() || record`.
///
/// # Errors
/// Fails on IO errors or if the record size does not fit in a `u32`.
pub async fn write_record(
    w: &mut (impl AsyncWrite + Unpin),
    record: &[u8],
) -> Result<(), RelayError> {
    let len = u32::try_from(record.len())
        .map_err(|_| RelayError::Encoding("record too large for u32 length".to_owned()))?;
    w.write_all(&len.to_le_bytes()).await?;
    w.write_all(record).await?;
    Ok(())
}

/// Seals a message and writes it as one frame.
///
/// # Errors
/// Fails on encoding, seal, or IO errors.
pub async fn write_msg(
    w: &mut (impl AsyncWrite + Unpin),
    transport: &mut Transport,
    msg: &RelayMsg,
) -> Result<(), RelayError> {
    let body = encode_msg(msg)?;
    let record = transport.seal(RELAY_FRAME_AAD, &body)?;
    write_record(w, &record).await
}

/// Seals an already-encoded body and writes it as one frame.
///
/// # Errors
/// Fails on seal or IO errors.
pub async fn write_body(
    w: &mut (impl AsyncWrite + Unpin),
    transport: &mut Transport,
    body: &[u8],
) -> Result<(), RelayError> {
    let record = transport.seal(RELAY_FRAME_AAD, body)?;
    write_record(w, &record).await
}

/// Opens and decodes one frame record into a [`RelayMsg`].
///
/// # Errors
/// Fails on decrypt or decode errors.
pub fn decode_record(transport: &mut Transport, record: &[u8]) -> Result<RelayMsg, RelayError> {
    let body = transport.open(RELAY_FRAME_AAD, record)?;
    postcard::from_bytes(&body).map_err(|err| RelayError::Encoding(err.to_string()))
}

/// Client side of the Noise IK handshake over TCP: the client is the
/// initiator and must know the relay's node id up front.
///
/// # Errors
/// Fails on IO timeouts, a closed or oversized peer message, or any Noise
/// failure (including a network-id/prologue mismatch).
pub async fn handshake_initiator(
    stream: &mut TcpStream,
    identity: &Identity,
    network: &NetworkId,
    relay_node: &NodeId,
) -> Result<Transport, RelayError> {
    let mut session = NoiseSession::initiator(identity, network, relay_node)?;
    let msg1 = session.write_handshake(&[])?;
    let len = u16::try_from(msg1.len())
        .map_err(|_| RelayError::Handshake("initiator message too large".to_owned()))?;
    timeout(HANDSHAKE_STEP_TIMEOUT, stream.write_all(&len.to_le_bytes()))
        .await
        .map_err(|_| RelayError::Timeout)??;
    timeout(HANDSHAKE_STEP_TIMEOUT, stream.write_all(&msg1))
        .await
        .map_err(|_| RelayError::Timeout)??;
    let reply = timeout(HANDSHAKE_STEP_TIMEOUT, read_len_u16(stream))
        .await
        .map_err(|_| RelayError::Timeout)??;
    let Some(reply_len) = reply else {
        return Err(RelayError::Handshake(
            "relay closed during handshake".to_owned(),
        ));
    };
    if usize::from(reply_len) > HANDSHAKE_MAX_LEN {
        return Err(RelayError::Handshake(format!(
            "relay handshake message too large: {reply_len} bytes"
        )));
    }
    let mut buf = vec![0u8; usize::from(reply_len)];
    timeout(HANDSHAKE_STEP_TIMEOUT, stream.read_exact(&mut buf))
        .await
        .map_err(|_| RelayError::Timeout)??;
    session.read_handshake(&buf)?;
    if !session.is_finished() {
        return Err(RelayError::Handshake(
            "handshake did not complete".to_owned(),
        ));
    }
    Ok(session.into_transport()?)
}
