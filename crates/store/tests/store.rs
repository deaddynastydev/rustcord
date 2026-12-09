//! Store behaviour: pagination, search, tombstones, peers, settings, blobs,
//! and persistence across close/reopen.

use std::collections::HashSet;

use rustcord_proto::{
    BlobId, BlobKind, BlobMeta, ChannelId, MemberInfo, Message, MessageId, NodeId, PresenceStatus,
    VirtualIp,
};
use rustcord_store::Store;

fn channel(byte: u8) -> ChannelId {
    ChannelId::from_bytes([byte; 16])
}

/// Deterministic message with an explicit timestamp (unlike `Message::new`,
/// whose clock can collide within the same millisecond).
fn msg(channel: ChannelId, ts: i64, n: u8) -> Message {
    Message {
        id: MessageId::from_bytes([n; 16]),
        channel,
        author: NodeId::from_bytes([1; 32]),
        ts_unix_ms: ts,
        body: format!("body number {n}"),
        attachments: Vec::new(),
        reply_to: None,
        edited_at: None,
    }
}

fn open_temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("rustcord.redb")).unwrap();
    (dir, store)
}

#[test]
fn pagination_is_newest_page_first_chronological_inside() {
    let (_dir, store) = open_temp_store();
    let ch = channel(1);
    for n in 1u8..=30 {
        store.insert_message(&msg(ch, i64::from(n), n)).unwrap();
    }

    // Newest page: the 10 newest messages, returned chronologically.
    let page1 = store.messages(&ch, None, 10).unwrap();
    assert_eq!(page1.len(), 10);
    assert_eq!(page1.first().unwrap().ts_unix_ms, 21);
    assert_eq!(page1.last().unwrap().ts_unix_ms, 30);
    let ts: Vec<i64> = page1.iter().map(|m| m.ts_unix_ms).collect();
    let mut sorted = ts.clone();
    sorted.sort_unstable();
    assert_eq!(ts, sorted, "inside a page order must be chronological");

    // Walking backwards with before_ts = oldest ts of the previous page.
    let page2 = store.messages(&ch, Some(21), 10).unwrap();
    assert_eq!(page2.len(), 10);
    assert_eq!(page2.first().unwrap().ts_unix_ms, 11);
    assert_eq!(page2.last().unwrap().ts_unix_ms, 20);

    // Everything, oldest to newest.
    let all = store.messages(&ch, None, 100).unwrap();
    assert_eq!(all.len(), 30);
    assert_eq!(all.first().unwrap().ts_unix_ms, 1);
    assert_eq!(all.last().unwrap().ts_unix_ms, 30);

    // Limit larger than the channel: all messages returned.
    let page3 = store.messages(&ch, Some(11), 50).unwrap();
    assert_eq!(page3.len(), 10);
    assert_eq!(page3.first().unwrap().ts_unix_ms, 1);
}

#[test]
fn fifty_messages_across_three_channels_stay_separated() {
    let (_dir, store) = open_temp_store();
    let channels = [channel(1), channel(2), channel(3)];
    let mut n = 0u8;
    for ch in &channels {
        for _ in 0..50 {
            n = n.wrapping_add(1);
            let mut message = msg(*ch, i64::from(n), n);
            message.body = format!("msg {n} in channel {:?}", ch.as_bytes()[0]);
            store.insert_message(&message).unwrap();
        }
    }
    for ch in &channels {
        assert_eq!(store.message_count(ch).unwrap(), 50);
        let all = store.messages(ch, None, 200).unwrap();
        assert_eq!(all.len(), 50);
        // Every message belongs to exactly the requested channel.
        assert!(all.iter().all(|m| m.channel == *ch));
        // Sorted ascending.
        for pair in all.windows(2) {
            assert!(pair[0].ts_unix_ms <= pair[1].ts_unix_ms);
        }
    }
}

#[test]
fn search_is_case_insensitive_across_ascii_and_cyrillic() {
    let (_dir, store) = open_temp_store();
    let ascii_ch = channel(1);
    let cyrillic_ch = channel(2);

    let mut hello = msg(ascii_ch, 100, 1);
    hello.body = "Hello World".to_string();
    store.insert_message(&hello).unwrap();

    let mut privet = msg(cyrillic_ch, 200, 2);
    privet.body = "Привет, как дела?".to_string();
    store.insert_message(&privet).unwrap();

    let mut mixed = msg(cyrillic_ch, 300, 3);
    mixed.body = "Дела идут хорошо".to_string();
    store.insert_message(&mixed).unwrap();

    // ASCII case-insensitivity.
    assert_eq!(store.search(&ascii_ch, "hello", 10).unwrap().len(), 1);
    assert_eq!(store.search(&ascii_ch, "HELLO", 10).unwrap().len(), 1);
    assert_eq!(store.search(&ascii_ch, "HeLLo WoRld", 10).unwrap().len(), 1);
    // Cyrillic case-insensitivity.
    assert_eq!(store.search(&cyrillic_ch, "привет", 10).unwrap().len(), 1);
    assert_eq!(store.search(&cyrillic_ch, "ПРИВЕТ", 10).unwrap().len(), 1);
    assert_eq!(store.search(&cyrillic_ch, "дела", 10).unwrap().len(), 2);
    // Results are newest first.
    let hits = store.search(&cyrillic_ch, "дела", 10).unwrap();
    assert_eq!(hits[0].ts_unix_ms, 300);
    // No match / empty query / other channel.
    assert_eq!(store.search(&ascii_ch, "привет", 10).unwrap().len(), 0);
    assert_eq!(store.search(&ascii_ch, "", 10).unwrap().len(), 0);
    // Limit is respected.
    assert_eq!(store.search(&cyrillic_ch, "дела", 1).unwrap().len(), 1);
}

#[test]
fn edit_updates_body_and_stamps_edited_at() {
    let (_dir, store) = open_temp_store();
    let ch = channel(1);
    let original = msg(ch, 10, 1);
    store.insert_message(&original).unwrap();

    store
        .edit_message(&ch, &original.id, "edited body")
        .unwrap();

    let fetched = store.messages(&ch, None, 10).unwrap();
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0].id, original.id, "edit must preserve the id");
    assert_eq!(fetched[0].body, "edited body");
    assert!(fetched[0].edited_at.is_some());
}

#[test]
fn edit_missing_message_is_not_found() {
    let (_dir, store) = open_temp_store();
    assert!(
        store
            .edit_message(&channel(1), &MessageId::from_bytes([9; 16]), "x")
            .is_err()
    );
}

#[test]
fn delete_tombstones_and_search_excludes_them() {
    let (_dir, store) = open_temp_store();
    let ch = channel(1);
    for n in 1u8..=5 {
        store
            .insert_message(&msg(ch, i64::from(n) * 10, n))
            .unwrap();
    }

    let victim = MessageId::from_bytes([3; 16]);
    store.delete_message(&ch, &victim).unwrap();

    // Tombstone recorded.
    let deleted: HashSet<MessageId> = store.deleted(&ch).unwrap();
    assert_eq!(deleted, HashSet::from([victim]));

    // Search no longer returns the deleted body.
    assert_eq!(store.search(&ch, "number 3", 10).unwrap().len(), 0);
    assert_eq!(store.search(&ch, "number", 10).unwrap().len(), 4);

    // Listing still yields the slot (empty body) and count is unchanged.
    assert_eq!(store.message_count(&ch).unwrap(), 5);
    let all = store.messages(&ch, None, 10).unwrap();
    let tombstoned = all.iter().find(|m| m.id == victim).unwrap();
    assert_eq!(tombstoned.body, "");
    assert_eq!(tombstoned.attachments, Vec::new());

    // Deleting twice is fine (idempotent tombstone).
    store.delete_message(&ch, &victim).unwrap();
    assert_eq!(store.deleted(&ch).unwrap().len(), 1);
}

#[test]
fn peers_upsert_get_list_remove() {
    let (_dir, store) = open_temp_store();
    let alice = NodeId::from_bytes([1; 32]);
    let bob = NodeId::from_bytes([2; 32]);

    let mut member = MemberInfo {
        node: alice,
        name: "alice".to_string(),
        virtual_ip: VirtualIp::from_pubkey(&alice),
        status: PresenceStatus::Online,
        last_seen_unix_ms: 1000,
    };
    store.upsert_peer(&member).unwrap();
    store
        .upsert_peer(&MemberInfo {
            node: bob,
            name: "bob".to_string(),
            virtual_ip: VirtualIp::from_pubkey(&bob),
            status: PresenceStatus::Idle,
            last_seen_unix_ms: 2000,
        })
        .unwrap();

    let fetched = store.peer(&alice).unwrap().unwrap();
    assert_eq!(fetched.name, "alice");

    // Upsert overwrites.
    member.name = "alice v2".to_string();
    member.status = PresenceStatus::Dnd;
    store.upsert_peer(&member).unwrap();
    let updated = store.peer(&alice).unwrap().unwrap();
    assert_eq!(updated.name, "alice v2");
    assert_eq!(updated.status, PresenceStatus::Dnd);
    assert_eq!(store.peers().unwrap().len(), 2);

    store.remove_peer(&alice).unwrap();
    assert!(store.peer(&alice).unwrap().is_none());
    assert_eq!(store.peers().unwrap().len(), 1);
    // Removing a missing peer is a no-op.
    store.remove_peer(&alice).unwrap();
}

#[test]
fn settings_roundtrip_and_overwrite() {
    let (_dir, store) = open_temp_store();
    assert_eq!(store.setting("theme").unwrap(), None);
    store.set_setting("theme", "dark").unwrap();
    assert_eq!(store.setting("theme").unwrap().as_deref(), Some("dark"));
    store.set_setting("theme", "light").unwrap();
    assert_eq!(store.setting("theme").unwrap().as_deref(), Some("light"));
    store.set_setting("lang", "ru").unwrap();
    assert_eq!(store.setting("lang").unwrap().as_deref(), Some("ru"));
    assert_eq!(store.setting("missing").unwrap(), None);
}

#[test]
fn blob_metadata_roundtrip() {
    let (_dir, store) = open_temp_store();
    let id = BlobId::from_bytes([7; 32]);
    let meta = BlobMeta {
        id,
        name: "котик.gif".to_string(),
        mime: "image/gif".to_string(),
        size: 123_456,
        width: 800,
        height: 600,
        kind: BlobKind::Gif,
        duration_ms: Some(2500),
    };
    assert!(store.blob(&id).unwrap().is_none());
    store.insert_blob(&meta).unwrap();
    let fetched = store.blob(&id).unwrap().unwrap();
    assert_eq!(fetched, meta);
    let all = store.blobs().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0], meta);
    // Overwrite by id.
    let mut meta2 = meta.clone();
    meta2.name = "renamed.gif".to_string();
    store.insert_blob(&meta2).unwrap();
    assert_eq!(store.blobs().unwrap().len(), 1);
    assert_eq!(store.blob(&id).unwrap().unwrap().name, "renamed.gif");
}

#[test]
fn data_persists_across_close_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rustcord.redb");
    let ch = channel(9);

    {
        let store = Store::open(&path).unwrap();
        store.insert_message(&msg(ch, 100, 1)).unwrap();
        store.insert_message(&msg(ch, 200, 2)).unwrap();
        store.set_setting("owner", "ara").unwrap();
        store
            .upsert_peer(&MemberInfo {
                node: NodeId::from_bytes([5; 32]),
                name: "peer".to_string(),
                virtual_ip: VirtualIp::from_pubkey(&NodeId::from_bytes([5; 32])),
                status: PresenceStatus::Online,
                last_seen_unix_ms: 1,
            })
            .unwrap();
        store
            .set_read_state(&ch, &MessageId::from_bytes([2; 16]))
            .unwrap();
    }
    // Store dropped = closed.

    let store = Store::open(&path).unwrap();
    let messages = store.messages(&ch, None, 10).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].body, "body number 1");
    assert_eq!(messages[1].ts_unix_ms, 200);
    assert_eq!(store.setting("owner").unwrap().as_deref(), Some("ara"));
    assert_eq!(store.peers().unwrap().len(), 1);
    assert_eq!(
        store.read_state(&ch).unwrap(),
        Some(MessageId::from_bytes([2; 16]))
    );
    // Reopening twice more is stable (tables already exist).
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.message_count(&ch).unwrap(), 2);
}

#[test]
fn read_state_roundtrip() {
    let (_dir, store) = open_temp_store();
    let ch = channel(1);
    assert_eq!(store.read_state(&ch).unwrap(), None);
    store
        .set_read_state(&ch, &MessageId::from_bytes([4; 16]))
        .unwrap();
    assert_eq!(
        store.read_state(&ch).unwrap(),
        Some(MessageId::from_bytes([4; 16]))
    );
    // Independent per channel.
    assert_eq!(store.read_state(&channel(2)).unwrap(), None);
}
