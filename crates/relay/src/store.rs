//! Persistent offline mailbox on `redb`.
//!
//! Items are stored exactly as received — opaque, end-to-end-encrypted
//! payload bytes. The relay never holds plaintext mail, so a compromised or
//! malicious relay learns nothing beyond metadata (sizes, timestamps, ids).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use postcard::{from_bytes, to_allocvec};
use redb::{Database, ReadableTable, TableDefinition};
use rustcord_proto::NodeId;

use crate::error::RelayError;
use crate::wire::MailboxItem;

/// The single table: key = dst node id (32 bytes) || item id (u64 BE),
/// value = postcard(`MailboxItem`). Ordering by id within a node prefix gives
/// FIFO drain order.
const MAILBOX: TableDefinition<&[u8], &[u8]> = TableDefinition::new("mailbox");

/// Limits applied to the mailbox store.
#[derive(Debug, Clone, Copy)]
pub struct MailboxPolicy {
    /// Item time-to-live in hours (`0` expires items immediately).
    pub ttl_hours: u64,
    /// Maximum live items across all nodes.
    pub max_items: u64,
    /// Maximum live items per destination node.
    pub per_node_cap: u32,
}

fn db_err<E: std::fmt::Display>(err: E) -> RelayError {
    RelayError::Store(err.to_string())
}

fn enc_err<E: std::fmt::Display>(err: E) -> RelayError {
    RelayError::Encoding(err.to_string())
}

fn mailbox_key(dst: &NodeId, id: u64) -> [u8; NodeId::LEN + 8] {
    let mut key = [0u8; NodeId::LEN + 8];
    key[..NodeId::LEN].copy_from_slice(dst.as_bytes());
    key[NodeId::LEN..].copy_from_slice(&id.to_be_bytes());
    key
}

fn ttl_ms(policy: &MailboxPolicy) -> i64 {
    let hours = i64::try_from(policy.ttl_hours).unwrap_or(i64::MAX / 3_600_000);
    hours.saturating_mul(3_600_000)
}

fn is_expired(item: &MailboxItem, policy: &MailboxPolicy, now_ms: i64) -> bool {
    now_ms >= item.queued_at_ms.saturating_add(ttl_ms(policy))
}

/// `redb`-backed offline mailbox.
pub struct MailboxStore {
    db: Database,
    next_item_id: AtomicU64,
}

impl MailboxStore {
    /// Opens (creating if needed) the mailbox database at `path`.
    ///
    /// # Errors
    /// Fails on filesystem or `redb` errors.
    pub fn open(path: &Path) -> Result<Self, RelayError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(path).map_err(db_err)?;
        let store = Self {
            db,
            next_item_id: AtomicU64::new(0),
        };
        store.init_id_counter()?;
        Ok(store)
    }

    /// Seeds the id counter above the highest id already in the table so ids
    /// stay unique across restarts.
    fn init_id_counter(&self) -> Result<(), RelayError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let mut max_id = 0u64;
        match txn.open_table(MAILBOX) {
            Ok(table) => {
                for entry in table.iter().map_err(db_err)? {
                    let (key, _) = entry.map_err(db_err)?;
                    let raw = key.value();
                    if raw.len() == NodeId::LEN + 8 {
                        let mut id = [0u8; 8];
                        id.copy_from_slice(&raw[NodeId::LEN..]);
                        max_id = max_id.max(u64::from_be_bytes(id));
                    }
                }
            }
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(err) => return Err(db_err(err)),
        }
        self.next_item_id.store(max_id, Ordering::Relaxed);
        Ok(())
    }

    /// Stores an opaque item for `dst` and returns its assigned id.
    ///
    /// Expired items anywhere in the store are purged first. When the node's
    /// mailbox is at its per-node cap the oldest item is evicted; when the
    /// global cap is reached the insert is refused.
    ///
    /// # Errors
    /// [`RelayError::MailboxFull`] when the global cap is reached; storage or
    /// encoding errors otherwise.
    pub fn enqueue(
        &self,
        dst: NodeId,
        from: NodeId,
        payload: Vec<u8>,
        policy: &MailboxPolicy,
        now_ms: i64,
    ) -> Result<u64, RelayError> {
        let id = self.next_item_id.fetch_add(1, Ordering::Relaxed) + 1;
        let item = MailboxItem {
            id,
            from,
            payload,
            queued_at_ms: now_ms,
        };
        let value = to_allocvec(&item).map_err(enc_err)?;
        let key = mailbox_key(&dst, id);
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            let mut table = txn.open_table(MAILBOX).map_err(db_err)?;
            let mut total = 0u64;
            let mut expired: Vec<Vec<u8>> = Vec::new();
            let mut dst_live = 0u64;
            let mut dst_oldest: Option<Vec<u8>> = None;
            for entry in table.iter().map_err(db_err)? {
                let (key_ref, value_ref) = entry.map_err(db_err)?;
                total += 1;
                let key = key_ref.value().to_vec();
                let stored: MailboxItem = from_bytes(value_ref.value()).map_err(enc_err)?;
                if is_expired(&stored, policy, now_ms) {
                    expired.push(key);
                } else if key[..NodeId::LEN] == *dst.as_bytes() {
                    dst_live += 1;
                    if dst_oldest.is_none() {
                        dst_oldest = Some(key);
                    }
                }
            }
            for key in &expired {
                table.remove(key.as_slice()).map_err(db_err)?;
            }
            let expired_len = u64::try_from(expired.len()).unwrap_or(total);
            if total.saturating_sub(expired_len) >= policy.max_items {
                // The transaction is dropped uncommitted; the purge is retried
                // on the next enqueue.
                return Err(RelayError::MailboxFull);
            }
            if dst_live >= u64::from(policy.per_node_cap)
                && let Some(oldest) = dst_oldest
            {
                table.remove(oldest.as_slice()).map_err(db_err)?;
            }
            table
                .insert(key.as_slice(), value.as_slice())
                .map_err(db_err)?;
        }
        txn.commit().map_err(db_err)?;
        Ok(id)
    }

    /// Drains up to `limit` live items queued for `dst`, oldest first.
    /// Delivered and expired items are deleted.
    ///
    /// # Errors
    /// Fails on storage or encoding errors.
    pub fn fetch(
        &self,
        dst: NodeId,
        limit: usize,
        policy: &MailboxPolicy,
        now_ms: i64,
    ) -> Result<Vec<MailboxItem>, RelayError> {
        let lo = mailbox_key(&dst, 0);
        let hi = mailbox_key(&dst, u64::MAX);
        let txn = self.db.begin_write().map_err(db_err)?;
        let mut taken: Vec<MailboxItem> = Vec::new();
        {
            let mut table = txn.open_table(MAILBOX).map_err(db_err)?;
            let mut remove_keys: Vec<Vec<u8>> = Vec::new();
            for entry in table.range(lo.as_slice()..hi.as_slice()).map_err(db_err)? {
                if taken.len() >= limit {
                    break;
                }
                let (key_ref, value_ref) = entry.map_err(db_err)?;
                let key = key_ref.value().to_vec();
                let item: MailboxItem = from_bytes(value_ref.value()).map_err(enc_err)?;
                remove_keys.push(key);
                if !is_expired(&item, policy, now_ms) {
                    taken.push(item);
                }
            }
            for key in &remove_keys {
                table.remove(key.as_slice()).map_err(db_err)?;
            }
        }
        txn.commit().map_err(db_err)?;
        Ok(taken)
    }

    /// Number of live items queued for `dst`; expired items for the node are
    /// purged in the same transaction.
    ///
    /// # Errors
    /// Fails on storage or encoding errors.
    pub fn count(
        &self,
        dst: NodeId,
        policy: &MailboxPolicy,
        now_ms: i64,
    ) -> Result<u32, RelayError> {
        let lo = mailbox_key(&dst, 0);
        let hi = mailbox_key(&dst, u64::MAX);
        let txn = self.db.begin_write().map_err(db_err)?;
        let mut live = 0u64;
        {
            let mut table = txn.open_table(MAILBOX).map_err(db_err)?;
            let mut expired: Vec<Vec<u8>> = Vec::new();
            for entry in table.range(lo.as_slice()..hi.as_slice()).map_err(db_err)? {
                let (key_ref, value_ref) = entry.map_err(db_err)?;
                let key = key_ref.value().to_vec();
                let item: MailboxItem = from_bytes(value_ref.value()).map_err(enc_err)?;
                if is_expired(&item, policy, now_ms) {
                    expired.push(key);
                } else {
                    live += 1;
                }
            }
            for key in &expired {
                table.remove(key.as_slice()).map_err(db_err)?;
            }
        }
        txn.commit().map_err(db_err)?;
        Ok(u32::try_from(live).unwrap_or(u32::MAX))
    }

    /// Deletes every expired item in the store; returns how many were removed.
    ///
    /// # Errors
    /// Fails on storage or encoding errors.
    pub fn purge_expired(&self, policy: &MailboxPolicy, now_ms: i64) -> Result<u64, RelayError> {
        let txn = self.db.begin_write().map_err(db_err)?;
        let mut removed = 0u64;
        {
            let mut table = txn.open_table(MAILBOX).map_err(db_err)?;
            let mut expired: Vec<Vec<u8>> = Vec::new();
            for entry in table.iter().map_err(db_err)? {
                let (key_ref, value_ref) = entry.map_err(db_err)?;
                let key = key_ref.value().to_vec();
                let item: MailboxItem = from_bytes(value_ref.value()).map_err(enc_err)?;
                if is_expired(&item, policy, now_ms) {
                    expired.push(key);
                }
            }
            for key in &expired {
                table.remove(key.as_slice()).map_err(db_err)?;
                removed += 1;
            }
        }
        txn.commit().map_err(db_err)?;
        Ok(removed)
    }
}
