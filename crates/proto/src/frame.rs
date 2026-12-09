//! Application frames carried inside encrypted DATA packets (PROTOCOL.md §4).
//!
//! Frames are postcard-encoded. The variant order below is wire-relevant:
//! postcard encodes enum variants by discriminant, so appending new variants
//! at the end keeps older encodings valid (PROTOCOL.md §8).

use serde::{Deserialize, Serialize};

use crate::{
    error::ProtoError,
    ids::{BlobId, ChannelId, MessageId, NodeId},
    models::{BlobMeta, ChannelInfo, GuildInfo, MemberInfo, Message, PresenceStatus},
};

/// Application frame (PROTOCOL.md §4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Frame {
    /// Presence update for the sender.
    Presence {
        /// New presence status.
        status: PresenceStatus,
        /// Free-form activity line, if any.
        activity: Option<String>,
    },
    /// Full guild state push.
    GuildSync {
        /// Guild metadata.
        guild: GuildInfo,
        /// All channels of the guild.
        channels: Vec<ChannelInfo>,
        /// All members of the guild.
        members: Vec<MemberInfo>,
    },
    /// Server/peer pushes a batch of channel history.
    ChannelSync {
        /// Channel the messages belong to.
        channel: ChannelId,
        /// Messages in chronological order.
        messages: Vec<Message>,
    },
    /// Send a new message to a channel.
    SendMessage {
        /// Target channel.
        channel: ChannelId,
        /// The message.
        message: Message,
    },
    /// Acknowledge a channel up to a message id (read state sync).
    MessageAck {
        /// Channel the acknowledgement covers.
        channel: ChannelId,
        /// Newest acknowledged message.
        up_to: MessageId,
    },
    /// Typing indicator, active until the given unix timestamp.
    Typing {
        /// Channel being typed in.
        channel: ChannelId,
        /// Expiry of the indicator in unix milliseconds.
        until_unix_ms: i64,
    },
    /// Edit a message body.
    EditMessage {
        /// Channel of the message.
        channel: ChannelId,
        /// Message being edited.
        message_id: MessageId,
        /// New body.
        body: String,
    },
    /// Delete (tombstone) a message.
    DeleteMessage {
        /// Channel of the message.
        channel: ChannelId,
        /// Message being deleted.
        message_id: MessageId,
    },
    /// Request a slice of a blob.
    BlobRequest {
        /// Requested blob.
        blob: BlobId,
        /// Start offset in bytes.
        offset: u64,
        /// Requested length in bytes.
        len: u32,
    },
    /// Reply to a [`Frame::BlobRequest`]: one chunk of the blob.
    BlobChunk {
        /// Requested blob.
        blob: BlobId,
        /// Start offset of this chunk in bytes.
        offset: u64,
        /// Chunk payload.
        data: Vec<u8>,
        /// True when this chunk ends the blob.
        eof: bool,
    },
    /// Announce a blob with its metadata before transfer.
    BlobOffer {
        /// Content-addressed blob id.
        blob: BlobId,
        /// Blob metadata.
        meta: BlobMeta,
    },
    /// Encrypted call signaling payload (stage 6, defined for stability).
    CallSignal {
        /// Call session id.
        session: [u8; 16],
        /// Opaque signaling bytes.
        payload: Vec<u8>,
    },
    /// Application-level ping with an echo nonce.
    Ping {
        /// Echo value.
        nonce: u64,
    },
    /// Reply to [`Frame::Ping`], echoing the nonce.
    Pong {
        /// Echo value.
        nonce: u64,
    },
    /// A raw IPv4 datagram exchanged between TUN peers of the virtual LAN.
    IpPacket {
        /// Complete IPv4 packet (header + payload).
        data: Vec<u8>,
    },
    /// One 20 ms G.711 µ-law audio packet of an active call.
    CallAudio {
        /// Call session id (room channel id for voice rooms).
        session: [u8; 16],
        /// Monotonic packet sequence number.
        seq: u32,
        /// Codec id + encoded audio (adaptive ladder).
        payload: Vec<u8>,
    },
    /// A peer joined a voice room.
    VoiceJoin {
        /// Voice channel.
        channel: ChannelId,
    },
    /// A peer left a voice room.
    VoiceLeave {
        /// Voice channel.
        channel: ChannelId,
    },
    /// Current members of a voice room.
    VoiceRoster {
        /// Voice channel.
        channel: ChannelId,
        /// Nodes currently in the room.
        peers: Vec<NodeId>,
    },
    /// One JPEG frame of a screen share.
    ScreenFrame {
        /// Sharing session id.
        session: [u8; 16],
        /// Monotonic frame sequence.
        seq: u32,
        /// Frame width.
        width: u16,
        /// Frame height.
        height: u16,
        /// JPEG bytes.
        data: Vec<u8>,
    },
}

impl Frame {
    /// postcard-encodes the frame. Callers are responsible for respecting the
    /// transport size limits (`MAX_FRAME`, `MAX_UDP_PAYLOAD`) before sending.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        Ok(postcard::to_allocvec(self)?)
    }

    /// Decodes a postcard-encoded frame.
    pub fn decode(bytes: &[u8]) -> Result<Frame, ProtoError> {
        Ok(postcard::from_bytes(bytes)?)
    }
}
