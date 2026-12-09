//! End-to-end latency guard: RTT and message delivery on loopback.

mod common;

use std::time::{Duration, Instant};

use common::{EVENT_CAPACITY, wait_for};
use rustcord_client::{Client, ClientEvent};
use rustcord_crypto::random_network_secret;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtt_and_message_latency_are_low() {
    let secret = random_network_secret();
    let dir_a = tempfile::tempdir().expect("temp dir a");
    let dir_b = tempfile::tempdir().expect("temp dir b");

    let (tx_a, mut rx_a) = mpsc::channel(EVENT_CAPACITY);
    let a = Client::start(
        common::config(dir_a.path(), "Ping A", secret, Vec::new()),
        tx_a,
    )
    .await
    .expect("client a starts");
    let (tx_b, mut rx_b) = mpsc::channel(EVENT_CAPACITY);
    let b = Client::start(
        common::config(dir_b.path(), "Ping B", secret, vec![a.local_addr()]),
        tx_b,
    )
    .await
    .expect("client b starts");

    wait_for(&mut rx_a, Duration::from_secs(8), |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;
    wait_for(&mut rx_b, Duration::from_secs(8), |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;

    // Force a keepalive round and give the PONG time to arrive.
    a.refresh_rtt().await;
    let mut rtt = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(peer) = a.peers().await.into_iter().next()
            && let Some(value) = peer.rtt_ms
        {
            rtt = Some(value);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let rtt = rtt.expect("RTT must be measured");
    assert!(rtt < 1000, "loopback RTT too high: {rtt} ms");

    let general = common::general_id(&secret);
    let started = Instant::now();
    let sent = a
        .send_message(general, "latency probe".to_string(), Vec::new())
        .await
        .expect("send");
    wait_for(
        &mut rx_b,
        Duration::from_secs(5),
        |event| matches!(event, ClientEvent::Message { message, .. } if message.id == sent.id),
    )
    .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "message delivery took {elapsed:?}"
    );

    a.shutdown().await;
    b.shutdown().await;
}
