//! Call signaling: ring, incoming notification, decline, end.

mod common;

use std::time::Duration;

use common::{EVENT_CAPACITY, wait_for};
use rustcord_client::{CallStatus, Client, ClientEvent};
use rustcord_crypto::random_network_secret;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn call_ring_and_decline() {
    let secret = random_network_secret();
    let dir_a = tempfile::tempdir().expect("temp dir a");
    let dir_b = tempfile::tempdir().expect("temp dir b");

    let (tx_a, mut rx_a) = mpsc::channel(EVENT_CAPACITY);
    let a = Client::start(
        common::config(dir_a.path(), "Caller", secret, Vec::new()),
        tx_a,
    )
    .await
    .expect("client a starts");
    let (tx_b, mut rx_b) = mpsc::channel(EVENT_CAPACITY);
    let b = Client::start(
        common::config(dir_b.path(), "Callee", secret, vec![a.local_addr()]),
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

    let snapshot = a.call(b.identity().node_id()).await.expect("call starts");
    assert_eq!(snapshot.status, CallStatus::Ringing);

    let events = wait_for(&mut rx_b, Duration::from_secs(5), |event| {
        matches!(event, ClientEvent::IncomingCall { .. })
    })
    .await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ClientEvent::IncomingCall { peer } if *peer == a.identity().node_id())),
        "callee must see the caller: {events:?}"
    );
    assert_eq!(
        b.call_snapshot().await.map(|call| call.status),
        Some(CallStatus::Incoming)
    );

    b.decline_call().await;

    let ended = wait_for(&mut rx_a, Duration::from_secs(5), |event| {
        matches!(event, ClientEvent::CallEnded { .. })
    })
    .await;
    assert!(
        ended
            .iter()
            .any(|event| matches!(event, ClientEvent::CallEnded { peer } if *peer == b.identity().node_id())),
        "caller must learn the call ended: {ended:?}"
    );
    assert!(a.call_snapshot().await.is_none());
    assert!(b.call_snapshot().await.is_none());

    a.shutdown().await;
    b.shutdown().await;
}
