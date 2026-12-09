//! A 1:1 call must upgrade to WebRTC (ICE/DTLS/SRTP) on both sides.

mod common;

use std::time::{Duration, Instant};

use common::{EVENT_CAPACITY, wait_for};
use rustcord_client::{Client, ClientEvent};
use rustcord_crypto::random_network_secret;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn call_upgrades_to_webrtc() {
    let secret = random_network_secret();
    let dir_a = tempfile::tempdir().expect("temp dir a");
    let dir_b = tempfile::tempdir().expect("temp dir b");

    let (tx_a, mut rx_a) = mpsc::channel(EVENT_CAPACITY);
    let a = Client::start(
        common::config(dir_a.path(), "Rtc Caller", secret, Vec::new()),
        tx_a,
    )
    .await
    .expect("client a starts");
    let (tx_b, mut rx_b) = mpsc::channel(EVENT_CAPACITY);
    let b = Client::start(
        common::config(dir_b.path(), "Rtc Callee", secret, vec![a.local_addr()]),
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

    a.call(b.identity().node_id()).await.expect("call");
    wait_for(&mut rx_b, Duration::from_secs(5), |event| {
        matches!(event, ClientEvent::IncomingCall { .. })
    })
    .await;
    b.accept_call().await.expect("accept");

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let dialer_up = a.webrtc_active().await;
        let answerer_up = b.webrtc_active().await;
        if dialer_up && answerer_up {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "WebRTC did not activate in 15 s (caller={dialer_up}, callee={answerer_up})"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    a.hangup().await;
    b.hangup().await;
    a.shutdown().await;
    b.shutdown().await;
}
