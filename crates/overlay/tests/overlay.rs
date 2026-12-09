//! Integration tests over real UDP on 127.0.0.1 (multicast disabled; CI
//! multicast is unreliable). Every wait is bounded with
//! `tokio::time::timeout` so a failure cannot hang the suite.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use rand::RngExt;
use rustcord_crypto::Identity;
use rustcord_overlay::{DownReason, Overlay, OverlayConfig, OverlayEvent};
use rustcord_proto::{BlobId, ChannelId, Frame};
use tokio::sync::mpsc;

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("debug")),
        )
        .with_test_writer()
        .without_time()
        .try_init();
}

/// Happy-path network secret shared by all cooperating test nodes.
const SECRET: [u8; 32] = [0xA5; 32];

/// Call-signature session id used by the fragmentation test.
const CALL_SESSION: [u8; 16] = [9; 16];

/// Default (doc) session timeout for tests that never hit it.
const TIMEOUT: Duration = Duration::from_secs(45);

fn cfg(secret: [u8; 32], name: &str, bootstrap: Vec<SocketAddr>) -> OverlayConfig {
    OverlayConfig {
        secret,
        bind: SocketAddr::from(([127, 0, 0, 1], 0)),
        display_name: name.to_string(),
        enable_multicast: false,
        bootstrap,
        relay: None,
        session_timeout: TIMEOUT,
    }
}

fn cfg_with_timeout(
    secret: [u8; 32],
    name: &str,
    bootstrap: Vec<SocketAddr>,
    session_timeout: Duration,
) -> OverlayConfig {
    OverlayConfig {
        session_timeout,
        ..cfg(secret, name, bootstrap)
    }
}

async fn spawn_node(
    config: OverlayConfig,
) -> (
    rustcord_overlay::OverlayHandle,
    mpsc::Receiver<OverlayEvent>,
) {
    let (tx, rx) = mpsc::channel(1024);
    let identity = std::sync::Arc::new(Identity::generate());
    let handle = Overlay::start(config, identity, tx)
        .await
        .expect("overlay start");
    (handle, rx)
}

/// Waits for the first event matching `pred`, bounded by `secs`.
async fn wait_event(
    rx: &mut mpsc::Receiver<OverlayEvent>,
    secs: u64,
    pred: impl Fn(&OverlayEvent) -> bool,
) -> OverlayEvent {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            match rx.recv().await {
                Some(ev) if pred(&ev) => return ev,
                Some(_) => {}
                None => panic!("event channel closed before the expected event"),
            }
        }
    })
    .await
    .expect("event did not arrive in time")
}

/// Like [`wait_event`] but returns `Err` on timeout instead of panicking.
async fn try_wait_event(
    rx: &mut mpsc::Receiver<OverlayEvent>,
    secs: u64,
    pred: impl Fn(&OverlayEvent) -> bool,
) -> Result<OverlayEvent, tokio::time::error::Elapsed> {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            match rx.recv().await {
                Some(ev) if pred(&ev) => return ev,
                Some(_) => {}
                None => panic!("event channel closed before the expected event"),
            }
        }
    })
    .await
}

fn is_peer_up(ev: &OverlayEvent) -> bool {
    matches!(ev, OverlayEvent::PeerUp { .. })
}

fn peer_down(ev: &OverlayEvent) -> bool {
    matches!(ev, OverlayEvent::PeerDown { .. })
}

/// Brings up A (bootstrapped to B's endpoint) and B, and waits for `PeerUp`
/// on both sides. Returns `(handle_a, handle_b, node_a, node_b, rx_a, rx_b)`.
async fn spawn_pair() -> (
    rustcord_overlay::OverlayHandle,
    rustcord_overlay::OverlayHandle,
    rustcord_proto::NodeId,
    rustcord_proto::NodeId,
    mpsc::Receiver<OverlayEvent>,
    mpsc::Receiver<OverlayEvent>,
) {
    let (b, mut b_rx) = spawn_node(cfg(SECRET, "bob", vec![])).await;
    let b_addr = b.local_addr();
    let (a, mut a_rx) = spawn_node(cfg(SECRET, "alice", vec![b_addr])).await;
    let up_on_a = wait_event(&mut a_rx, 5, is_peer_up).await;
    let up_on_b = wait_event(&mut b_rx, 5, is_peer_up).await;
    let OverlayEvent::PeerUp { node: node_b, .. } = up_on_a else {
        panic!("expected PeerUp on a");
    };
    let OverlayEvent::PeerUp { node: node_a, .. } = up_on_b else {
        panic!("expected PeerUp on b");
    };
    (a, b, node_a, node_b, a_rx, b_rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_nodes_exchange_frames() {
    init_tracing();
    let (a, b, node_a, node_b, mut a_rx, mut b_rx) = spawn_pair().await;

    // Wire-level keepalive is internal; application-level Ping must round-trip.
    a.send(node_b, Frame::Ping { nonce: 0x1234 })
        .await
        .expect("send ping");
    let ev = wait_event(&mut b_rx, 5, |ev| {
        matches!(
            ev,
            OverlayEvent::Frame {
                frame: Frame::Ping { nonce: 0x1234 },
                ..
            }
        )
    })
    .await;
    let OverlayEvent::Frame { from, frame } = ev else {
        panic!("expected Frame event");
    };
    assert_eq!(from, node_a, "ping must carry the sender's node id");
    assert!(matches!(frame, Frame::Ping { nonce: 0x1234 }));

    b.send(
        node_a,
        Frame::Typing {
            channel: ChannelId::from_bytes([7; 16]),
            until_unix_ms: 9_999_999_999_999,
        },
    )
    .await
    .expect("send typing");
    wait_event(&mut a_rx, 5, |ev| {
        matches!(
            ev,
            OverlayEvent::Frame {
                frame: Frame::Typing { .. },
                ..
            }
        )
    })
    .await;

    // Both sides know each other in the snapshot.
    assert_eq!(a.peers().len(), 1);
    assert_eq!(b.peers().len(), 1);
    assert_eq!(a.peers()[0].node, node_b);
    assert_eq!(b.peers()[0].node, node_a);

    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blob_roundtrip() {
    let (a, b, _node_a, node_b, mut _a_rx, mut b_rx) = spawn_pair().await;

    let mut data = vec![0u8; 300 * 1024];
    rand::rng().fill(&mut data[..]);
    let blob = BlobId::from_bytes(*blake3::hash(&data).as_bytes());

    a.send_blob(node_b, blob, &data).await.expect("send blob");

    // Collect chunks keyed by offset until the verified eof arrives.
    let mut parts: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let ev = tokio::time::timeout(remaining, b_rx.recv())
            .await
            .expect("blob transfer timed out")
            .expect("event channel closed");
        let OverlayEvent::BlobChunk {
            from: _,
            blob: chunk_blob,
            offset,
            data: chunk,
            eof,
        } = ev
        else {
            continue;
        };
        assert_eq!(chunk_blob, blob);
        parts.insert(offset, chunk);
        if eof {
            break;
        }
    }

    let mut assembled = Vec::with_capacity(data.len());
    for part in parts.values() {
        assembled.extend_from_slice(part);
    }
    assert_eq!(assembled.len(), data.len());
    assert_eq!(
        blake3::hash(&assembled).as_bytes(),
        blob.as_bytes(),
        "reassembled blob must match the advertised BlobId"
    );
    assert_eq!(assembled, data);

    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_network_rejected() {
    let (a, mut a_rx) = spawn_node(cfg([0x11; 32], "a", vec![])).await;
    let a_addr = a.local_addr();
    let (b, mut b_rx) = spawn_node(cfg([0x22; 32], "b", vec![a_addr])).await;

    // Neither side may come up: different secrets mean different network
    // ids, so every packet is dropped at the header check.
    let up_a = try_wait_event(&mut a_rx, 3, is_peer_up).await;
    assert!(up_a.is_err(), "node a must not peer with a foreign network");
    let up_b = try_wait_event(&mut b_rx, 3, is_peer_up).await;
    assert!(up_b.is_err(), "node b must not peer with a foreign network");

    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_timeout() {
    let (a, mut a_rx) = spawn_node(cfg_with_timeout(
        SECRET,
        "a",
        vec![],
        Duration::from_secs(2),
    ))
    .await;
    let a_addr = a.local_addr();
    let (b, mut b_rx) = spawn_node(cfg_with_timeout(
        SECRET,
        "b",
        vec![a_addr],
        Duration::from_secs(2),
    ))
    .await;

    wait_event(&mut a_rx, 5, is_peer_up).await;
    wait_event(&mut b_rx, 5, is_peer_up).await;

    b.shutdown().await;
    // B stops responding; A must drop it after the (shortened) idle timeout.
    let ev = wait_event(&mut a_rx, 10, peer_down).await;
    let OverlayEvent::PeerDown { node, reason } = ev else {
        panic!("expected PeerDown");
    };
    assert_eq!(
        a.peers().len(),
        0,
        "the timed-out peer must leave the snapshot"
    );
    assert!(
        matches!(reason, DownReason::Timeout | DownReason::Closed),
        "unexpected down reason: {reason:?}"
    );
    let _ = node;
    a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fragmentation() {
    let (a, b, _node_a, node_b, mut _a_rx, mut b_rx) = spawn_pair().await;

    // 30 KiB payload: ~28 fragments at the 1100-byte plaintext cap.
    let payload: Vec<u8> = (0..30 * 1024)
        .map(|i| b'a' + u8::try_from(i % 26).unwrap_or(0))
        .collect();
    let sent = Frame::CallSignal {
        session: CALL_SESSION,
        payload: payload.clone(),
    };
    a.send(node_b, sent).await.expect("send large frame");

    let ev = wait_event(&mut b_rx, 10, |ev| {
        matches!(
            ev,
            OverlayEvent::Frame {
                frame: Frame::CallSignal {
                    session: CALL_SESSION,
                    ..
                },
                ..
            }
        )
    })
    .await;
    let OverlayEvent::Frame {
        frame: Frame::CallSignal { payload: got, .. },
        ..
    } = ev
    else {
        panic!("expected CallSignal frame");
    };
    assert_eq!(got, payload, "fragmented frame must round-trip exactly");

    a.shutdown().await;
    b.shutdown().await;
}
