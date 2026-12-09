//! Data models exchanged inside [`crate::Frame`] payloads (PROTOCOL.md §5).
//!
//! `Message`, `BlobMeta`, `BlobKind`, and `PresenceStatus` are fixed by the
//! protocol document. The remaining structs (`MemberInfo`, `ChannelInfo`,
//! `ChannelKind`, `GuildInfo`) are referenced by `Frame` variants and defined
//! here; their fields are stable from version 1 onward.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ids::{BlobId, ChannelId, GuildId, MessageId, NodeId, VirtualIp};

/// A chat message (PROTOCOL.md §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// UUID v4 identifier.
    pub id: MessageId,
    /// Channel the message belongs to.
    pub channel: ChannelId,
    /// Author's node public key.
    pub author: NodeId,
    /// Creation timestamp in unix milliseconds.
    pub ts_unix_ms: i64,
    /// Text body.
    pub body: String,
    /// Attached blob identifiers.
    pub attachments: Vec<BlobId>,
    /// Message this one replies to.
    pub reply_to: Option<MessageId>,
    /// Timestamp of the most recent edit, if any.
    pub edited_at: Option<i64>,
}

impl Message {
    /// Creates a fresh message: new UUID v4 [`MessageId`], current wall-clock
    /// timestamp, no attachments, no reply target, not edited.
    #[must_use]
    pub fn new(channel: ChannelId, author: NodeId, body: impl Into<String>) -> Self {
        Self {
            id: MessageId::from_bytes(*uuid::Uuid::new_v4().as_bytes()),
            channel,
            author,
            ts_unix_ms: now_unix_ms(),
            body: body.into(),
            attachments: Vec::new(),
            reply_to: None,
            edited_at: None,
        }
    }
}

/// Blob metadata, exchanged with [`crate::Frame::BlobOffer`] (PROTOCOL.md §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMeta {
    /// Content-addressed id: `blake3(content)`.
    pub id: BlobId,
    /// Original file name.
    pub name: String,
    /// MIME type.
    pub mime: String,
    /// Total size in bytes.
    pub size: u64,
    /// Pixel width (0 for non-image blobs).
    pub width: u32,
    /// Pixel height (0 for non-image blobs).
    pub height: u32,
    /// Image / GIF / file classification.
    pub kind: BlobKind,
    /// Playback duration in milliseconds for media, if known.
    pub duration_ms: Option<u32>,
}

/// Classification of a blob (PROTOCOL.md §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlobKind {
    /// Static raster image.
    Image,
    /// Animated image.
    Gif,
    /// Anything else.
    File,
}

/// User presence state (PROTOCOL.md §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PresenceStatus {
    /// Available.
    Online,
    /// Away from keyboard.
    Idle,
    /// Do not disturb.
    Dnd,
    /// Not connected or timed out.
    Offline,
}

/// A guild member as seen by peers (fields are a crate-level contract; the
/// protocol document does not fix them beyond serde stability).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    /// Member's node public key.
    pub node: NodeId,
    /// Display name.
    pub name: String,
    /// Deterministic overlay address (see `VirtualIp::from_pubkey`).
    pub virtual_ip: VirtualIp,
    /// Last advertised presence.
    pub status: PresenceStatus,
    /// Unix milliseconds of the last packet received from this member.
    pub last_seen_unix_ms: i64,
}

/// Voice or text channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelKind {
    /// Text chat.
    Text,
    /// Voice room.
    Voice,
}

/// A channel as advertised in [`crate::Frame::GuildSync`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelInfo {
    /// Channel identifier.
    pub id: ChannelId,
    /// Owning guild, if this is not a direct channel.
    pub guild: Option<GuildId>,
    /// Display name.
    pub name: String,
    /// Text or voice.
    pub kind: ChannelKind,
    /// Optional channel topic.
    pub topic: Option<String>,
}

/// A guild as advertised in [`crate::Frame::GuildSync`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildInfo {
    /// Guild identifier.
    pub id: GuildId,
    /// Display name.
    pub name: String,
    /// Owner's node public key.
    pub owner: NodeId,
}

/// Current wall-clock time as unix milliseconds. Saturates to 0 when the clock
/// is set before the epoch instead of panicking.
#[must_use]
pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
