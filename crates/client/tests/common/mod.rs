//! Shared helpers for the client integration tests.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use rustcord_client::{Client, ClientConfig, ClientEvent};
use rustcord_crypto::random_network_secret;
use rustcord_proto::{ChannelId, derive_network_id};
use tokio::sync::mpsc;

/// Capacity of the event channels used by the tests.
pub const EVENT_CAPACITY: usize = 1024;
/// How long to wait for a peer connection on both sides.
pub const PEER_UP_TIMEOUT: Duration = Duration::from_secs(8);

/// A connected pair of clients over one shared network.
pub struct Pair {
    /// First client (the bootstrap endpoint).
    pub a: Client,
    /// Events of `a`.
    pub rx_a: mpsc::Receiver<ClientEvent>,
    /// Second client.
    pub b: Client,
    /// Events of `b`.
    pub rx_b: mpsc::Receiver<ClientEvent>,
    /// The deterministic `general` channel id.
    pub general: ChannelId,
    dirs: Option<(tempfile::TempDir, tempfile::TempDir)>,
}

impl Pair {
    /// Shuts both clients down and removes the temporary data dirs.
    pub async fn shutdown(mut self) {
        self.a.shutdown().await;
        self.b.shutdown().await;
        if let Some((dir_a, dir_b)) = self.dirs.take() {
            let _ = dir_a.close();
            let _ = dir_b.close();
        }
    }
}

/// Builds a client config bound to `127.0.0.1:0` with the given secret.
#[must_use]
pub fn config(
    data_dir: &Path,
    display_name: &str,
    secret: [u8; 32],
    bootstrap: Vec<SocketAddr>,
) -> ClientConfig {
    ClientConfig {
        data_dir: data_dir.to_path_buf(),
        display_name: display_name.to_string(),
        secret: Some(secret),
        bootstrap,
        tenor_key: None,
        bind: Some("127.0.0.1:0".parse().expect("valid bind address")),
        audio_input: None,
        audio_output: None,
    }
}

/// The deterministic `general` channel id for a network secret.
#[must_use]
pub fn general_id(secret: &[u8; 32]) -> ChannelId {
    let network_id = derive_network_id(secret);
    let mut hasher = blake3::Hasher::new();
    hasher.update(network_id.as_bytes());
    hasher.update(b"general");
    let digest = hasher.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest.as_bytes()[..16]);
    ChannelId::from_bytes(id)
}

/// Spawns two clients in temp dirs that bootstrap into each other.
pub async fn spawn_pair() -> Pair {
    let secret = random_network_secret();
    let dir_a = tempfile::tempdir().expect("temp dir for client a");
    let dir_b = tempfile::tempdir().expect("temp dir for client b");

    let (tx_a, rx_a) = mpsc::channel(EVENT_CAPACITY);
    let a = Client::start(config(dir_a.path(), "Alice", secret, Vec::new()), tx_a)
        .await
        .expect("client a starts");
    let (tx_b, rx_b) = mpsc::channel(EVENT_CAPACITY);
    let b = Client::start(
        config(dir_b.path(), "Bob", secret, vec![a.local_addr()]),
        tx_b,
    )
    .await
    .expect("client b starts");

    Pair {
        a,
        rx_a,
        b,
        rx_b,
        general: general_id(&secret),
        dirs: Some((dir_a, dir_b)),
    }
}

/// Waits for both sides to report a `PeerUp` event.
pub async fn wait_peer_up(pair: &mut Pair) {
    wait_for(&mut pair.rx_a, PEER_UP_TIMEOUT, |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;
    wait_for(&mut pair.rx_b, PEER_UP_TIMEOUT, |event| {
        matches!(event, ClientEvent::PeerUp { .. })
    })
    .await;
}

/// Collects events until one matches `predicate`, panicking with the events
/// seen so far when `timeout` elapses first. Returns every event seen,
/// including the matching one.
pub async fn wait_for<F>(
    rx: &mut mpsc::Receiver<ClientEvent>,
    timeout: Duration,
    mut predicate: F,
) -> Vec<ClientEvent>
where
    F: FnMut(&ClientEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let mut seen = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(event)) => {
                let matched = predicate(&event);
                seen.push(event);
                if matched {
                    return seen;
                }
            }
            Ok(None) => panic!("event channel closed; events seen: {seen:?}"),
            Err(elapsed) => panic!("timed out after {elapsed}; events seen: {seen:?}"),
        }
    }
}
