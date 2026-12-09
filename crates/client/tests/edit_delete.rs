//! Edits and deletions propagate to a second client.

mod common;

use std::time::Duration;

use common::{wait_for, wait_peer_up};
use rustcord_client::ClientEvent;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edit_delete() {
    let mut pair = common::spawn_pair().await;
    wait_peer_up(&mut pair).await;

    let sent = pair
        .a
        .send_message(pair.general, "original".to_string(), Vec::new())
        .await
        .expect("send message");

    // Make sure B stored the message before it gets edited.
    wait_for(&mut pair.rx_b, Duration::from_secs(5), |event| {
        matches!(
            event,
            ClientEvent::Message { message, .. } if message.id == sent.id
        )
    })
    .await;

    pair.a
        .edit_message(pair.general, sent.id, "edited".to_string())
        .await
        .expect("edit message");
    wait_for(&mut pair.rx_b, Duration::from_secs(5), |event| {
        matches!(
            event,
            ClientEvent::MessageUpdated { message, .. }
                if message.id == sent.id && message.body == "edited"
        )
    })
    .await;

    pair.a
        .delete_message(pair.general, sent.id)
        .await
        .expect("delete message");
    wait_for(&mut pair.rx_b, Duration::from_secs(5), |event| {
        matches!(
            event,
            ClientEvent::MessageDeleted { id, .. } if *id == sent.id
        )
    })
    .await;

    // B's history shows the tombstone with an emptied body.
    let history = pair
        .b
        .history(pair.general, None, 100)
        .await
        .expect("history");
    let deleted = history
        .iter()
        .find(|m| m.id == sent.id)
        .expect("deleted message still listed as tombstone");
    assert_eq!(deleted.body, "");
    assert_eq!(deleted.attachments, Vec::<rustcord_proto::BlobId>::new());

    pair.shutdown().await;
}
