//! Shared client state: guild/channel persistence (store settings as JSON),
//! seen-message dedupe, blob metadata cache, and in-flight blob bookkeeping.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use rustcord_proto::{
    BlobId, BlobMeta, ChannelId, ChannelInfo, GuildId, GuildInfo, MessageId, NetworkId, NodeId,
    PresenceStatus,
};
use rustcord_store::Store;

use crate::error::ClientError;

/// Store settings key holding the JSON channel list.
pub(crate) const SETTINGS_CHANNELS: &str = "channels";
/// Store settings key holding the JSON guild info.
pub(crate) const SETTINGS_GUILD: &str = "guild";

/// Locks a mutex, adopting a poisoned guard instead of panicking (the client
/// never panics; a poisoned lock still holds valid data).
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Derives a deterministic 16-byte id from the network id and a tag
/// (`blake3(network_id || tag)[0..16]`), so every node agrees on the guild
/// and `general` channel ids.
#[must_use]
pub(crate) fn derived_id(network_id: &NetworkId, tag: &[u8]) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(network_id.as_bytes());
    hasher.update(tag);
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest.as_bytes()[..16]);
    out
}

/// An in-flight incoming blob.
#[derive(Debug)]
struct IncomingBlob {
    /// `.part` file the chunks are appended to.
    part: PathBuf,
    /// Bytes written so far (equals the next expected offset).
    written: u64,
}

/// State shared between the [`crate::Client`] handle and the event pump.
pub(crate) struct State {
    /// Network id derived from the network secret.
    pub network_id: NetworkId,
    /// The single guild of this network.
    pub guild: GuildInfo,
    /// Channel list, mirrored in the store's `channels` setting.
    pub channels: Mutex<Vec<ChannelInfo>>,
    /// Local display name.
    pub display_name: String,
    /// Local presence status (advertised in `Frame::Presence` and syncs).
    pub status: Mutex<PresenceStatus>,
    /// Message ids already inserted, deduplicating incoming `SendMessage`s.
    seen: Mutex<HashSet<MessageId>>,
    /// Metadata advertised by `BlobOffer` frames, keyed by blob id.
    meta_cache: Mutex<HashMap<BlobId, BlobMeta>>,
    /// Blobs currently being downloaded.
    incoming: Mutex<HashMap<BlobId, IncomingBlob>>,
}

impl State {
    /// Loads guild + channels from the store's settings, creating the
    /// deterministic defaults on first run and persisting them.
    pub fn load(
        store: &Store,
        network_id: NetworkId,
        display_name: String,
        owner: NodeId,
    ) -> Result<Self, ClientError> {
        let default_guild = GuildInfo {
            id: GuildId::from_bytes(derived_id(&network_id, b"guild")),
            name: network_id.to_string(),
            owner,
        };
        let guild = if let Some(json) = store.setting(SETTINGS_GUILD)? {
            serde_json::from_str::<GuildInfo>(&json).unwrap_or(default_guild)
        } else {
            store.set_setting(SETTINGS_GUILD, &serde_json::to_string(&default_guild)?)?;
            default_guild
        };

        let general = ChannelInfo {
            id: ChannelId::from_bytes(derived_id(&network_id, b"general")),
            guild: Some(guild.id),
            name: "general".to_string(),
            kind: rustcord_proto::ChannelKind::Text,
            topic: None,
        };
        let mut channels = match store.setting(SETTINGS_CHANNELS)? {
            Some(json) => serde_json::from_str::<Vec<ChannelInfo>>(&json).unwrap_or_default(),
            None => Vec::new(),
        };
        if !channels.iter().any(|c| c.id == general.id) {
            // The deterministic `general` channel always exists; keep any
            // stored list otherwise untouched.
            channels.insert(0, general);
        }
        // Older builds could persist a second "general" with a random id.
        let mut seen_names = std::collections::HashSet::new();
        channels.retain(|channel| seen_names.insert(channel.name.clone()));
        let state = Self {
            network_id,
            guild,
            channels: Mutex::new(channels),
            display_name,
            status: Mutex::new(PresenceStatus::Online),
            seen: Mutex::new(HashSet::new()),
            meta_cache: Mutex::new(HashMap::new()),
            incoming: Mutex::new(HashMap::new()),
        };
        state.save_channels(store)?;
        Ok(state)
    }

    /// Persists the channel list into the store.
    pub fn save_channels(&self, store: &Store) -> Result<(), ClientError> {
        let json = serde_json::to_string(&*lock(&self.channels))?;
        store.set_setting(SETTINGS_CHANNELS, &json)?;
        Ok(())
    }

    /// Snapshot of the channel list.
    #[must_use]
    pub fn channel_list(&self) -> Vec<ChannelInfo> {
        lock(&self.channels).clone()
    }

    /// Inserts a channel if its id is unknown, keeping the name/kind of
    /// known channels; returns `true` when the list changed.
    pub fn merge_channel(&self, info: ChannelInfo) -> bool {
        let mut channels = lock(&self.channels);
        if channels.iter().any(|c| c.id == info.id) {
            // Never overwrite a known channel's name.
            return false;
        }
        channels.push(info);
        true
    }

    /// Records a message id; returns `false` when it was already seen.
    pub fn note_seen(&self, id: MessageId) -> bool {
        lock(&self.seen).insert(id)
    }

    /// Caches blob metadata advertised by a `BlobOffer`.
    pub fn cache_meta(&self, meta: BlobMeta) {
        lock(&self.meta_cache).insert(meta.id, meta);
    }

    /// Looks up cached metadata for `id`.
    #[must_use]
    pub fn cached_meta(&self, id: &BlobId) -> Option<BlobMeta> {
        lock(&self.meta_cache).get(id).cloned()
    }

    /// Starts (or restarts) tracking an incoming blob download.
    pub fn incoming_start(&self, id: BlobId, part: PathBuf) {
        lock(&self.incoming).insert(id, IncomingBlob { part, written: 0 });
    }

    /// The next expected offset for an in-flight blob.
    #[must_use]
    pub fn incoming_expected(&self, id: &BlobId) -> Option<u64> {
        lock(&self.incoming).get(id).map(|b| b.written)
    }

    /// The `.part` path of an in-flight blob.
    #[must_use]
    pub fn incoming_part(&self, id: &BlobId) -> Option<PathBuf> {
        lock(&self.incoming).get(id).map(|b| b.part.clone())
    }

    /// Advances the expected offset after a chunk was written.
    pub fn incoming_advance(&self, id: &BlobId, len: u64) {
        if let Some(blob) = lock(&self.incoming).get_mut(id) {
            blob.written += len;
        }
    }

    /// Removes the in-flight entry, returning its `.part` path.
    pub fn incoming_finish(&self, id: &BlobId) -> Option<PathBuf> {
        lock(&self.incoming).remove(id).map(|b| b.part)
    }
}
