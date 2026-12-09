//! Integration tests for the relay: real TCP on 127.0.0.1:0, real Noise
//! handshakes, real `redb` storage. All waits are bounded by 10 s.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rustcord_crypto::Identity;
use rustcord_proto::{NetworkId, NodeId, base32_encode, derive_network_id};
use rustcord_relay::{
    MAX_FRAME_BYTES, RelayClient, RelayConfigFile, RelayError, RelayEvent, RelayMsg, RelayServer,
    decode_record, handshake_initiator, read_frame_body, read_frame_header, write_record,
};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);
const SECRET_A: [u8; 32] = [7u8; 32];
const SECRET_B: [u8; 32] = [9u8; 32];

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rustcord-relay-test-{tag}-{}-{}",
        std::process::id(),
        DIR_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn network_a() -> NetworkId {
    derive_network_id(&SECRET_A)
}

struct TestServer {
    addr: SocketAddr,
    node: NodeId,
    #[allow(dead_code)]
    dir: PathBuf,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<Result<(), RelayError>>,
}

impl TestServer {
    async fn spawn_in(dir: PathBuf, tweak: impl FnOnce(&mut RelayConfigFile)) -> Self {
        let mut file = RelayConfigFile {
            listen: "127.0.0.1:0".to_owned(),
            network_secret: base32_encode(&SECRET_A),
            identity_path: dir.join("identity.key").to_string_lossy().into_owned(),
            mailbox_path: dir.join("mailbox.redb").to_string_lossy().into_owned(),
            mailbox_ttl_hours: 720,
            max_mailbox_items: 10_000,
            max_frame_bytes: MAX_FRAME_BYTES,
            rate_limit_per_sec: 100,
        };
        tweak(&mut file);
        let config = file.into_config().expect("valid config");
        let server = RelayServer::bind(config).await.expect("bind server");
        let addr = server.local_addr();
        let node = server.node_id();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(server.run_with_shutdown(shutdown_rx));
        Self {
            addr,
            node,
            dir,
            shutdown_tx,
            task,
        }
    }

    async fn spawn(tag: &str, tweak: impl FnOnce(&mut RelayConfigFile)) -> Self {
        Self::spawn_in(test_dir(tag), tweak).await
    }

    async fn stop(self) {
        let _ = self.shutdown_tx.send(true);
        let result = timeout(WAIT, self.task)
            .await
            .expect("server task to stop in time")
            .expect("server task not panicked");
        result.expect("server run result");
        // The directory is deliberately kept: tests may reopen the identity
        // and mailbox files on a restarted server (OS temp cleanup applies).
    }
}

/// Connects with a fresh identity and completes `Hello`.
async fn new_peer(server: &TestServer, display: &str) -> (RelayClient, NodeId) {
    let identity = Arc::new(Identity::generate());
    let client = RelayClient::connect(server.addr, Arc::clone(&identity), network_a(), server.node)
        .await
        .expect("connect");
    client.hello(display).await.expect("hello");
    (client, identity.node_id())
}

/// Waits (≤ 10 s) for the next event matching `pred`, skipping others.
async fn next_event(client: &RelayClient, pred: impl Fn(&RelayEvent) -> bool) -> RelayEvent {
    loop {
        let event = timeout(WAIT, client.recv())
            .await
            .expect("event within 10 s")
            .expect("connection not closed");
        if pred(&event) {
            return event;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_between_two_clients() {
    let server = TestServer::spawn("forward", |_| {}).await;
    let (a, a_id) = new_peer(&server, "alice").await;
    let (b, b_id) = new_peer(&server, "bob").await;

    a.forward(b_id, b"hi".to_vec()).await.expect("forward");

    let event = next_event(&b, |ev| matches!(ev, RelayEvent::Incoming { .. })).await;
    match event {
        RelayEvent::Incoming { from, payload } => {
            assert_eq!(from, a_id, "incoming sender");
            assert_eq!(payload, b"hi", "incoming payload");
        }
        other => panic!("expected Incoming, got {other:?}"),
    }
    assert_ne!(a_id, b_id);

    a.shutdown();
    b.shutdown();
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_mailbox() {
    let server = TestServer::spawn("offline", |_| {}).await;
    let (a, a_id) = new_peer(&server, "alice").await;
    let b_identity = Arc::new(Identity::generate());
    let b_id = b_identity.node_id();

    let queued_id = a
        .put_mailbox(b_id, b"sealed-mail".to_vec())
        .await
        .expect("put_mailbox returns queued id");

    // B was never connected; now it comes online and drains the mailbox.
    let b = RelayClient::connect(
        server.addr,
        Arc::clone(&b_identity),
        network_a(),
        server.node,
    )
    .await
    .expect("connect b");
    b.hello("bob").await.expect("hello b");
    let items = b.fetch_mailbox().await.expect("fetch");
    assert_eq!(items.len(), 1, "one queued item");
    assert_eq!(items[0].payload, b"sealed-mail");
    assert_eq!(items[0].from, a_id);
    assert_eq!(items[0].id, queued_id);
    assert!(items[0].queued_at_ms > 0);

    let again = b.fetch_mailbox().await.expect("second fetch");
    assert!(again.is_empty(), "delivered items are deleted");

    a.shutdown();
    b.shutdown();
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_network_rejected() {
    let server = TestServer::spawn("wrongnet", |_| {}).await;
    let identity = Arc::new(Identity::generate());
    let other = derive_network_id(&SECRET_B);
    let result = timeout(
        WAIT,
        RelayClient::connect(server.addr, identity, other, server.node),
    )
    .await
    .expect("connect attempt resolves within 10 s");
    assert!(result.is_err(), "handshake on the wrong network must fail");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_frame_rejected() {
    let server = TestServer::spawn("oversize", |_| {}).await;
    let (a, _a_id) = new_peer(&server, "alice").await;

    // Raw, handshake-authenticated client that sends an oversized length
    // prefix without a body.
    let mut stream = TcpStream::connect(server.addr).await.expect("tcp connect");
    let identity = Arc::new(Identity::generate());
    let mut transport = handshake_initiator(&mut stream, &identity, &network_a(), &server.node)
        .await
        .expect("handshake");
    let (mut rd, mut wr) = stream.into_split();
    write_record(
        &mut wr,
        &vec![0u8; usize::try_from(MAX_FRAME_BYTES + 1).unwrap()],
    )
    .await
    .expect("write oversized frame");

    let reply_len = timeout(WAIT, read_frame_header(&mut rd, u32::MAX))
        .await
        .expect("reply within 10 s")
        .expect("server replied before closing")
        .expect("nonzero reply length");
    let record = read_frame_body(&mut rd, reply_len)
        .await
        .expect("reply body");
    let msg = decode_record(&mut transport, &record).expect("reply decodes");
    assert!(
        matches!(msg, RelayMsg::Error { code: 413, .. }),
        "got {msg:?}"
    );
    // The relay closes the offending connection.
    let closed = timeout(WAIT, read_frame_header(&mut rd, u32::MAX))
        .await
        .expect("close within 10 s");
    assert!(
        matches!(closed, Ok(None)) || closed.is_err(),
        "connection closed after oversized frame"
    );

    // The server survives and still serves other clients.
    let peers = a.peers().await.expect("server alive");
    assert!(!peers.is_empty(), "roster still works");

    a.shutdown();
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn presence_list() {
    let server = TestServer::spawn("presence", |_| {}).await;
    let (a, a_id) = new_peer(&server, "alice").await;
    let (b, b_id) = new_peer(&server, "bob").await;

    let peers = a.peers().await.expect("peers");
    let nodes: Vec<NodeId> = peers.iter().map(|peer| peer.node).collect();
    assert!(nodes.contains(&a_id), "roster contains a");
    assert!(nodes.contains(&b_id), "roster contains b");

    a.shutdown();
    b.shutdown();
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_node_last_wins() {
    let server = TestServer::spawn("duplicate", |_| {}).await;
    let identity = Arc::new(Identity::generate());
    let first = RelayClient::connect(server.addr, Arc::clone(&identity), network_a(), server.node)
        .await
        .expect("first connect");
    first.hello("first").await.expect("first hello");

    let second = RelayClient::connect(server.addr, Arc::clone(&identity), network_a(), server.node)
        .await
        .expect("second connect");
    second.hello("second").await.expect("second hello");

    // The first connection gets closed by the displacement.
    timeout(WAIT, async {
        loop {
            match first.recv().await {
                Some(RelayEvent::Disconnected) | None => break,
                Some(_) => {}
            }
        }
    })
    .await
    .expect("first connection closed within 10 s");

    // The second connection keeps working and owns the node id.
    let peers = second.peers().await.expect("second connection alive");
    assert!(peers.iter().any(|peer| peer.node == identity.node_id()));

    first.shutdown();
    second.shutdown();
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_survives_restart() {
    let dir = test_dir("restart");
    let server1 = TestServer::spawn_in(dir.clone(), |_| {}).await;
    let (a, a_id) = new_peer(&server1, "alice").await;
    let b_identity = Arc::new(Identity::generate());
    let b_id = b_identity.node_id();

    let queued_id = a
        .put_mailbox(b_id, b"persist-mail".to_vec())
        .await
        .expect("put_mailbox");
    a.shutdown();
    server1.stop().await;

    // Fresh server process state over the same files.
    let server2 = TestServer::spawn_in(dir, |_| {}).await;
    let b = RelayClient::connect(
        server2.addr,
        Arc::clone(&b_identity),
        network_a(),
        server2.node,
    )
    .await
    .expect("connect to restarted server");
    b.hello("bob").await.expect("hello");
    let items = b.fetch_mailbox().await.expect("fetch after restart");
    assert_eq!(items.len(), 1, "item persisted across restart");
    assert_eq!(items[0].payload, b"persist-mail");
    assert_eq!(items[0].from, a_id);
    assert_eq!(items[0].id, queued_id);

    b.shutdown();
    server2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_ttl_expiry() {
    let server = TestServer::spawn("ttl", |config| {
        config.mailbox_ttl_hours = 0; // everything expires immediately
    })
    .await;
    let (a, _a_id) = new_peer(&server, "alice").await;
    let b_identity = Arc::new(Identity::generate());
    let b_id = b_identity.node_id();

    let _ = a
        .put_mailbox(b_id, b"expiring".to_vec())
        .await
        .expect("put_mailbox with ttl 0 still queues");

    let b = RelayClient::connect(
        server.addr,
        Arc::clone(&b_identity),
        network_a(),
        server.node,
    )
    .await
    .expect("connect b");
    b.hello("bob").await.expect("hello b");
    let items = b.fetch_mailbox().await.expect("fetch");
    assert!(items.is_empty(), "expired items are removed");

    a.shutdown();
    b.shutdown();
    server.stop().await;
}
