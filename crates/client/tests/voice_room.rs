//! Voice room membership: join, roster exchange, leave.

mod common;

use std::time::{Duration, Instant};

use common::EVENT_CAPACITY;
use rustcord_client::Client;
use rustcord_crypto::random_network_secret;
use rustcord_proto::ChannelId;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_room_membership() {
    let secret = random_network_secret();
    let dir_a = tempfile::tempdir().expect("temp dir a");
    let dir_b = tempfile::tempdir().expect("temp dir b");

    let (tx_a, _rx_a) = mpsc::channel(EVENT_CAPACITY);
    let a = Client::start(
        common::config(dir_a.path(), "Room Alice", secret, Vec::new()),
        tx_a,
    )
    .await
    .expect("client a starts");
    let (tx_b, _rx_b) = mpsc::channel(EVENT_CAPACITY);
    let b = Client::start(
        common::config(dir_b.path(), "Room Bob", secret, vec![a.local_addr()]),
        tx_b,
    )
    .await
    .expect("client b starts");

    // Wait for the overlay link before joining.
    let deadline = Instant::now() + Duration::from_secs(8);
    while a.peers().await.is_empty() || b.peers().await.is_empty() {
        assert!(Instant::now() < deadline, "overlay did not connect");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let channel = ChannelId::from_bytes([9u8; 16]);
    let room_a = a.join_voice(channel).await.expect("A joins the room");
    assert_eq!(room_a.channel, channel);
    assert!(room_a.kbps >= 32, "codec bitrate must be set");

    let room_b = b.join_voice(channel).await.expect("B joins the room");
    assert_eq!(room_b.channel, channel);

    let node_a = a.identity().node_id();
    let node_b = b.identity().node_id();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let seen_a = a.voice_room().await;
        let seen_b = b.voice_room().await;
        if seen_a
            .as_ref()
            .is_some_and(|room| room.peers.contains(&node_b))
            && seen_b
                .as_ref()
                .is_some_and(|room| room.peers.contains(&node_a))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "room roster did not sync: {seen_a:?} / {seen_b:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    a.leave_voice().await;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let seen_b = b.voice_room().await;
        if seen_b
            .as_ref()
            .is_some_and(|room| !room.peers.contains(&node_a))
        {
            break;
        }
        assert!(Instant::now() < deadline, "leave did not propagate");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    a.shutdown().await;
    b.shutdown().await;
}
