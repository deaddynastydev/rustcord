//! Nicknames must travel in `HELLO`/`HELLO_ACK` and be visible to the peer.

mod common;

use std::time::Duration;

use common::{EVENT_CAPACITY, wait_for};
use rustcord_client::{Client, ClientEvent};
use rustcord_crypto::random_network_secret;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nicknames_sync_over_overlay() {
    let secret = random_network_secret();
    let dir_a = tempfile::tempdir().expect("temp dir a");
    let dir_b = tempfile::tempdir().expect("temp dir b");

    let (tx_a, mut rx_a) = mpsc::channel(EVENT_CAPACITY);
    let a = Client::start(
        common::config(dir_a.path(), "Алиса 🦀", secret, Vec::new()),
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

    let events_b = wait_for(&mut rx_b, Duration::from_secs(8), |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;
    let peer_b = events_b
        .iter()
        .find_map(|event| match event {
            ClientEvent::PeerUp { peer } => Some(peer.clone()),
            _ => None,
        })
        .expect("B sees A join");
    assert_eq!(peer_b.name, "Алиса 🦀", "B must see A's nickname");

    let events_a = wait_for(&mut rx_a, Duration::from_secs(8), |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;
    let peer_a = events_a
        .iter()
        .find_map(|event| match event {
            ClientEvent::PeerUp { peer } => Some(peer.clone()),
            _ => None,
        })
        .expect("A sees B join");
    assert_eq!(peer_a.name, "Bob", "A must see B's nickname");

    // The overlay snapshot used by the UI must expose the same names.
    let snapshot = a.peers().await;
    assert!(
        snapshot.iter().any(|peer| peer.display_name == "Bob"),
        "overlay snapshot misses the peer name: {snapshot:?}"
    );

    a.shutdown().await;
    b.shutdown().await;
}
