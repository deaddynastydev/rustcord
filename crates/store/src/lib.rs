#![forbid(unsafe_code)]
// redb's error types are large (160+ bytes); boxing them would complicate the
// `#[from]` conversions without measurable benefit for an embedded store.
#![allow(clippy::result_large_err)]
#![allow(clippy::missing_errors_doc, clippy::cast_possible_wrap)]
#![allow(clippy::cast_sign_loss)]

//! Embedded storage for Rustcord: a pure-Rust, synchronous `redb` database
//! holding messages (with tombstones), peers, read state, key/value settings,
//! and blob metadata.
//!
//! Message keys are self-ordering byte arrays:
//! `channel[16] || ts_order(ts)[8] || message_id[16]`, where `ts_order`
//! flips the sign bit of the two's-complement timestamp and encodes it
//! big-endian, so byte order equals time order and range scans give
//! newest-first or chronological order for free.

use std::{collections::HashSet, path::Path};

use redb::{Database, ReadableTable, TableDefinition};
use rustcord_proto::{
    BlobId, BlobMeta, ChannelId, MemberInfo, Message, MessageId, NodeId, now_unix_ms,
};
use thiserror::Error;

const MESSAGES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("messages");
const DELETED: TableDefinition<&[u8], &[u8]> = TableDefinition::new("deleted");
const PEERS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("peers");
const READ_STATE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("read_state");
const SETTINGS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("settings");
const BLOBS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("blobs");

/// Storage errors.
#[derive(Debug, Error)]
pub enum StoreError {
    /// redb database-level failure (open/create/corruption).
    #[error("database error: {0}")]
    Database(#[from] redb::DatabaseError),
    /// redb storage failure while reading.
    #[error("storage error: {0}")]
    Storage(#[from] redb::StorageError),
    /// redb table operation failure.
    #[error("table error: {0}")]
    Table(#[from] redb::TableError),
    /// redb transaction failure.
    #[error("transaction error: {0}")]
    Transaction(#[from] redb::TransactionError),
    /// redb commit failure.
    #[error("commit error: {0}")]
    Commit(#[from] redb::CommitError),
    /// postcard codec failure.
    #[error("codec error: {0}")]
    Codec(#[from] postcard::Error),
    /// The referenced message does not exist (or is tombstoned).
    #[error("message not found")]
    NotFound,
}

/// Order-preserving encoding of a signed timestamp: the two's-complement
/// pattern with the sign bit flipped, big-endian. For any `a < b` (as `i64`),
/// `ts_order(a) < ts_order(b)` byte-wise.
fn ts_order(ts: i64) -> [u8; 8] {
    (ts as u64 ^ 0x8000_0000_0000_0000).to_be_bytes()
}

/// Builds the 40-byte message key.
fn message_key(channel: &ChannelId, ts: i64, id: &MessageId) -> [u8; 40] {
    let mut key = [0u8; 40];
    key[..16].copy_from_slice(channel.as_bytes());
    key[16..24].copy_from_slice(&ts_order(ts));
    key[24..].copy_from_slice(id.as_bytes());
    key
}

/// Builds the 32-byte tombstone key: `channel[16] || message_id[16]`.
fn tombstone_key(channel: &ChannelId, id: &MessageId) -> [u8; 32] {
    let mut key = [0u8; 32];
    key[..16].copy_from_slice(channel.as_bytes());
    key[16..].copy_from_slice(id.as_bytes());
    key
}

/// Inclusive channel prefix bounds for a range scan: from the smallest key of
/// the channel to a key strictly past every key with `ts < before_ts`
/// (or every key of the channel when `before_ts` is `None`).
fn channel_bounds(channel: &ChannelId, before_ts: Option<i64>) -> (Vec<u8>, Vec<u8>) {
    let cap_ts = before_ts.unwrap_or(i64::MAX);
    let mut start = Vec::with_capacity(40);
    start.extend_from_slice(channel.as_bytes());
    start.extend_from_slice(&ts_order(i64::MIN));
    start.extend_from_slice(&[0u8; 16]);
    let mut end = Vec::with_capacity(40);
    end.extend_from_slice(channel.as_bytes());
    end.extend_from_slice(&ts_order(cap_ts));
    end.extend_from_slice(&[0u8; 16]);
    (start, end)
}

/// The embedded Rustcord store.
pub struct Store {
    db: Database,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("path", &"<redb>").finish()
    }
}

impl Store {
    /// Opens (or creates) the database file and ensures every table exists.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        let db = if path.exists() {
            Database::open(path)?
        } else {
            Database::create(path)?
        };
        let store = Self { db };
        store.create_tables()?;
        Ok(store)
    }

    fn create_tables(&self) -> Result<(), StoreError> {
        let txn = self.db.begin_write()?;
        for table in [&MESSAGES, &DELETED, &PEERS, &READ_STATE, &SETTINGS, &BLOBS] {
            txn.open_table::<&[u8], &[u8]>(*table)?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Inserts or overwrites a message.
    pub fn insert_message(&self, message: &Message) -> Result<(), StoreError> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(MESSAGES)?;
            let key = message_key(&message.channel, message.ts_unix_ms, &message.id);
            let value = postcard::to_allocvec(message)?;
            table.insert(key.as_slice(), value.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Loads a batch of messages for a channel.
    ///
    /// Returns up to `limit` newest messages first taken from the newest end
    /// of the range, reversed into chronological order — i.e. page 1 is the
    /// `limit` newest messages, and passing `before_ts` with the oldest
    /// timestamp of the current page walks backwards.
    pub fn messages(
        &self,
        channel: &ChannelId,
        before_ts: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Message>, StoreError> {
        let mut out = Vec::new();
        if limit == 0 {
            return Ok(out);
        }
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES)?;
        let (start, end) = channel_bounds(channel, before_ts);
        for entry in table.range(start.as_slice()..end.as_slice())?.rev() {
            let (_, value) = entry?;
            let message: Message = postcard::from_bytes(value.value())?;
            out.push(message);
            if out.len() == limit {
                break;
            }
        }
        out.reverse();
        Ok(out)
    }

    /// Case-insensitive substring search over a channel, newest first. An
    /// empty query returns nothing.
    pub fn search(
        &self,
        channel: &ChannelId,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Message>, StoreError> {
        let mut out = Vec::new();
        if query.is_empty() || limit == 0 {
            return Ok(out);
        }
        let needle = query.to_lowercase();
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES)?;
        let (start, end) = channel_bounds(channel, None);
        for entry in table.range(start.as_slice()..end.as_slice())?.rev() {
            let (_, value) = entry?;
            let message: Message = postcard::from_bytes(value.value())?;
            if message.body.to_lowercase().contains(&needle) {
                out.push(message);
                if out.len() == limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Updates a message's body and stamps `edited_at` with the current time.
    /// Editing a tombstoned message fails with [`StoreError::NotFound`].
    pub fn edit_message(
        &self,
        channel: &ChannelId,
        message_id: &MessageId,
        new_body: &str,
    ) -> Result<(), StoreError> {
        let key = self.find_message_key(channel, message_id)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(MESSAGES)?;
            let value = table
                .get(key.as_slice())?
                .ok_or(StoreError::NotFound)?
                .value()
                .to_vec();
            let mut message: Message = postcard::from_bytes(&value)?;
            message.body = new_body.to_string();
            message.edited_at = Some(now_unix_ms());
            let encoded = postcard::to_allocvec(&message)?;
            table.insert(key.as_slice(), encoded.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Tombstones a message: wipes its body and attachments and records the
    /// deletion in the `deleted` table. Tombstones remain listable via
    /// [`Store::messages`] (with an empty body) and are reported by
    /// [`Store::deleted`].
    pub fn delete_message(
        &self,
        channel: &ChannelId,
        message_id: &MessageId,
    ) -> Result<(), StoreError> {
        let key = self.find_message_key(channel, message_id)?;
        let txn = self.db.begin_write()?;
        {
            let mut messages = txn.open_table(MESSAGES)?;
            let value = messages
                .get(key.as_slice())?
                .ok_or(StoreError::NotFound)?
                .value()
                .to_vec();
            let mut message: Message = postcard::from_bytes(&value)?;
            message.body = String::new();
            message.attachments = Vec::new();
            let encoded = postcard::to_allocvec(&message)?;
            messages.insert(key.as_slice(), encoded.as_slice())?;

            let mut tombstones = txn.open_table(DELETED)?;
            let tomb_key = tombstone_key(channel, message_id);
            tombstones.insert(tomb_key.as_slice(), &[][..])?;
        }
        txn.commit()?;
        Ok(())
    }

    /// The set of tombstoned message ids for a channel.
    pub fn deleted(&self, channel: &ChannelId) -> Result<HashSet<MessageId>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(DELETED)?;
        let (start, end) = channel_bounds(channel, None);
        let mut out = HashSet::new();
        for entry in table.range(start.as_slice()..end.as_slice())? {
            let (key, _) = entry?;
            let key: &[u8] = key.value();
            let id: [u8; 16] = key[key.len() - 16..]
                .try_into()
                .map_err(|_| StoreError::NotFound)?;
            out.insert(MessageId::from_bytes(id));
        }
        Ok(out)
    }

    /// Number of stored messages for a channel.
    pub fn message_count(&self, channel: &ChannelId) -> Result<usize, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES)?;
        let (start, end) = channel_bounds(channel, None);
        let count = table.range(start.as_slice()..end.as_slice())?.count();
        Ok(count)
    }

    fn find_message_key(
        &self,
        channel: &ChannelId,
        message_id: &MessageId,
    ) -> Result<Vec<u8>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES)?;
        let (start, end) = channel_bounds(channel, None);
        for entry in table.range(start.as_slice()..end.as_slice())? {
            let (key, value) = entry?;
            let value: &[u8] = value.value();
            let message: Message = postcard::from_bytes(value)?;
            if &message.id == message_id {
                return Ok(key.value().to_vec());
            }
        }
        Err(StoreError::NotFound)
    }

    /// Inserts or overwrites a peer record.
    pub fn upsert_peer(&self, peer: &MemberInfo) -> Result<(), StoreError> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(PEERS)?;
            let value = postcard::to_allocvec(peer)?;
            table.insert(peer.node.as_bytes().as_slice(), value.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Loads one peer.
    pub fn peer(&self, node: &NodeId) -> Result<Option<MemberInfo>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(PEERS)?;
        let Some(value) = table.get(node.as_bytes().as_slice())? else {
            return Ok(None);
        };
        Ok(Some(postcard::from_bytes(value.value())?))
    }

    /// All peers, unordered.
    pub fn peers(&self) -> Result<Vec<MemberInfo>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(PEERS)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry?;
            out.push(postcard::from_bytes(value.value())?);
        }
        Ok(out)
    }

    /// Removes a peer record if present.
    pub fn remove_peer(&self, node: &NodeId) -> Result<(), StoreError> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(PEERS)?;
            table.remove(node.as_bytes().as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Records the newest-read message for a channel.
    pub fn set_read_state(
        &self,
        channel: &ChannelId,
        message: &MessageId,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(READ_STATE)?;
            table.insert(channel.as_bytes().as_slice(), message.as_bytes().as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Loads the newest-read message for a channel.
    pub fn read_state(&self, channel: &ChannelId) -> Result<Option<MessageId>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(READ_STATE)?;
        let Some(value) = table.get(channel.as_bytes().as_slice())? else {
            return Ok(None);
        };
        let id: [u8; 16] = value.value().try_into().map_err(|_| StoreError::NotFound)?;
        Ok(Some(MessageId::from_bytes(id)))
    }

    /// Reads a key/value setting.
    pub fn setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(SETTINGS)?;
        let Some(value) = table.get(key.as_bytes())? else {
            return Ok(None);
        };
        let value: &[u8] = value.value();
        Ok(Some(String::from_utf8_lossy(value).into_owned()))
    }

    /// Writes a key/value setting.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(SETTINGS)?;
            table.insert(key.as_bytes(), value.as_bytes())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Inserts or overwrites blob metadata.
    pub fn insert_blob(&self, meta: &BlobMeta) -> Result<(), StoreError> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(BLOBS)?;
            let value = postcard::to_allocvec(meta)?;
            table.insert(meta.id.as_bytes().as_slice(), value.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Loads blob metadata.
    pub fn blob(&self, id: &BlobId) -> Result<Option<BlobMeta>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(BLOBS)?;
        let Some(value) = table.get(id.as_bytes().as_slice())? else {
            return Ok(None);
        };
        Ok(Some(postcard::from_bytes(value.value())?))
    }

    /// All blob metadata, unordered.
    pub fn blobs(&self) -> Result<Vec<BlobMeta>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(BLOBS)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry?;
            out.push(postcard::from_bytes(value.value())?);
        }
        Ok(out)
    }
}
