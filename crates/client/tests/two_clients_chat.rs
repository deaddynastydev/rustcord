//! Two real clients exchange an encrypted chat message over the UDP overlay.

mod common;

use std::time::Duration;

use common::{EVENT_CAPACITY, wait_for};
use rustcord_client::{Client, ClientEvent};
use rustcord_crypto::random_network_secret;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_clients_chat() {
    let secret = random_network_secret();
    let dir_a = tempfile::tempdir().expect("temp dir a");
    let dir_b = tempfile::tempdir().expect("temp dir b");

    let (tx_a, mut rx_a) = mpsc::channel(EVENT_CAPACITY);
    let a = Client::start(
        common::config(dir_a.path(), "Alice", secret, Vec::new()),
        tx_a,
    )
    .await
    .expect("client a starts");
    let (tx_b, mut rx_b) = mpsc::channel(EVENT_CAPACITY);
    let b = Client::start(
        common::config(dir_b.path(), "Bob", secret, vec![a.local_addr()]),
        tx_b,
    )
    .await
    .expect("client b starts");

    // PeerUp on both sides within 8 s.
    wait_for(&mut rx_a, Duration::from_secs(8), |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;
    wait_for(&mut rx_b, Duration::from_secs(8), |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;

    let general = common::general_id(&secret);
    let sent = a
        .send_message(general, "привет 🦀".to_string(), Vec::new())
        .await
        .expect("send message");

    // B receives the very same message within 5 s.
    let events = wait_for(&mut rx_b, Duration::from_secs(5), |event| {
        matches!(
            event,
            ClientEvent::Message { message, .. } if message.id == sent.id
        )
    })
    .await;
    let Some(ClientEvent::Message { message, channel }) = events.last() else {
        panic!("expected a Message event, got {events:?}");
    };
    assert_eq!(*channel, general);
    assert_eq!(message.body, "привет 🦀");
    assert_eq!(message.author, a.identity().node_id());

    // B's history contains it.
    let history = b.history(general, None, 100).await.expect("history");
    assert!(
        history
            .iter()
            .any(|m| m.id == sent.id && m.body == "привет 🦀"),
        "message missing from B's history: {history:?}"
    );

    a.shutdown().await;
    b.shutdown().await;
}
