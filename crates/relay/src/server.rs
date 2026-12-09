//! The relay server: TCP listener, Noise responder handshake, per-connection
//! session loop, presence registry, and mailbox plumbing.
//!
//! The relay is untrusted by design: it authenticates nodes with Noise IK,
//! forwards opaque bytes, and stores offline mail sealed. It never decrypts
//! application payloads.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rustcord_crypto::{Identity, MAX_HANDSHAKE_LEN, NoiseSession, Transport};
use rustcord_proto::{NetworkId, NodeId, PresenceStatus, now_unix_ms};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::config::RelayConfig;
use crate::error::RelayError;
use crate::store::{MailboxPolicy, MailboxStore};
use crate::wire::{
    self, MAX_MAILBOX_FETCH, MAX_MAILBOX_ITEM_BYTES, PER_NODE_MAILBOX_CAP, PeerInfo, RelayMsg,
};

/// How long a connection may stay silent before the relay closes it. Clients
/// ping every 20 s, so anything above that is a dead peer.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Each handshake IO step must complete within this window.
const HANDSHAKE_STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// How often expired mailbox items are swept.
const PURGE_INTERVAL: Duration = Duration::from_secs(60);
/// Display names are truncated to this many characters.
const MAX_DISPLAY_NAME_CHARS: usize = 64;
/// Bodies queued for a connection's writer before backpressure.
const WRITER_CHANNEL_CAPACITY: usize = 256;

/// Protocol error codes sent as `RelayMsg::Error`.
const CODE_BAD_REQUEST: u16 = 400;
const CODE_HELLO_REQUIRED: u16 = 401;
const CODE_PAYLOAD_TOO_LARGE: u16 = 413;
const CODE_RATE_LIMITED: u16 = 429;
const CODE_INTERNAL: u16 = 500;
const CODE_MAILBOX_FULL: u16 = 503;

/// Token-bucket rate limiter for inbound frames (1 second burst capacity).
struct RateLimiter {
    tokens: f64,
    rate: f64,
    last: Instant,
}

impl RateLimiter {
    fn new(rate_per_sec: u32) -> Self {
        let rate = f64::from(rate_per_sec);
        Self {
            tokens: rate,
            rate,
            last: Instant::now(),
        }
    }

    fn allow(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.rate);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// A registered connection's entry in the peer registry.
struct RegistrySlot {
    conn_id: u64,
    display_name: String,
    presence: PresenceStatus,
    /// Bodies to seal and write on this connection.
    tx: mpsc::Sender<Vec<u8>>,
}

/// State shared by all connections.
struct Shared {
    registry: Mutex<HashMap<NodeId, RegistrySlot>>,
    store: MailboxStore,
    identity: Arc<Identity>,
    network: NetworkId,
    policy: MailboxPolicy,
    max_frame_bytes: u32,
    rate_limit_per_sec: u32,
    next_conn_id: AtomicU64,
}

impl Shared {
    /// Locks the registry, recovering from poisoning (invariants are simple
    /// enough that a panic while locked cannot corrupt it meaningfully).
    fn registry(&self) -> MutexGuard<'_, HashMap<NodeId, RegistrySlot>> {
        match self.registry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// The current roster, including every registered node.
    fn roster(&self) -> Vec<PeerInfo> {
        self.registry()
            .iter()
            .map(|(node, slot)| PeerInfo {
                node: *node,
                display_name: slot.display_name.clone(),
                presence: slot.presence,
            })
            .collect()
    }

    /// Pushes a roster update to every connection except `exclude`.
    fn broadcast_roster(&self, exclude: Option<NodeId>) {
        let (peers, targets) = {
            let map = self.registry();
            let peers = map
                .iter()
                .map(|(node, slot)| PeerInfo {
                    node: *node,
                    display_name: slot.display_name.clone(),
                    presence: slot.presence,
                })
                .collect::<Vec<_>>();
            let targets = map
                .iter()
                .filter(|(node, _)| Some(**node) != exclude)
                .map(|(_, slot)| slot.tx.clone())
                .collect::<Vec<_>>();
            (peers, targets)
        };
        if targets.is_empty() {
            return;
        }
        let Ok(body) = wire::encode_msg(&RelayMsg::RosterUpdate { peers }) else {
            return;
        };
        for tx in targets {
            let _ = tx.try_send(body.clone());
        }
    }

    /// Best-effort realtime delivery of a pre-encoded body. `false` when the
    /// destination is offline or its writer is saturated.
    fn try_deliver(&self, dst: NodeId, body: &[u8]) -> bool {
        let tx = self.registry().get(&dst).map(|slot| slot.tx.clone());
        match tx {
            Some(tx) => tx.try_send(body.to_vec()).is_ok(),
            None => false,
        }
    }

    /// Updates a slot's presence and broadcasts the roster.
    fn set_presence(&self, node: NodeId, presence: PresenceStatus) {
        {
            let mut map = self.registry();
            match map.get_mut(&node) {
                Some(slot) => slot.presence = presence,
                None => return,
            }
        }
        self.broadcast_roster(Some(node));
    }
}

/// Drops when the connection ends: unregisters the node (unless already
/// displaced by a newer connection with the same id) and broadcasts the
/// roster. Runs on task abort too, since it is a plain drop guard.
struct Registration {
    shared: Arc<Shared>,
    node: NodeId,
    conn_id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut removed = false;
        {
            let mut map = self.shared.registry();
            if map
                .get(&self.node)
                .is_some_and(|slot| slot.conn_id == self.conn_id)
            {
                map.remove(&self.node);
                removed = true;
            }
        }
        if removed {
            debug!(node = %self.node, "peer disconnected");
            self.shared.broadcast_roster(None);
        }
    }
}

/// Per-connection context threaded through the session loop.
struct ConnCtx {
    shared: Arc<Shared>,
    registration: Option<Registration>,
    /// This connection's writer channel sender. Taken on registration so the
    /// registry holds the only remaining sender: a displaced connection sees
    /// its channel close and exits.
    body_tx: Option<mpsc::Sender<Vec<u8>>>,
}

impl ConnCtx {
    /// The registered node id, if the connection has completed `Hello`.
    fn node(&self) -> Option<NodeId> {
        self.registration.as_ref().map(|reg| reg.node)
    }
}

/// The relay server.
pub struct RelayServer {
    listener: TcpListener,
    addr: SocketAddr,
    shared: Arc<Shared>,
}

impl RelayServer {
    /// Binds the listener, opens the mailbox store, and loads or creates the
    /// relay identity file.
    ///
    /// # Errors
    /// Fails on config-path, filesystem, `redb`, or listener bind errors.
    pub async fn bind(config: RelayConfig) -> Result<Self, RelayError> {
        let identity: Arc<Identity> = if config.identity_path.exists() {
            Arc::new(Identity::from_file(&config.identity_path)?)
        } else {
            let identity = Identity::generate();
            identity.save(&config.identity_path)?;
            Arc::new(identity)
        };
        let store = MailboxStore::open(&config.mailbox_path)?;
        let listener = TcpListener::bind(config.listen).await?;
        let addr = listener.local_addr()?;
        let policy = MailboxPolicy {
            ttl_hours: config.mailbox_ttl_hours,
            max_items: config.max_mailbox_items,
            per_node_cap: PER_NODE_MAILBOX_CAP,
        };
        let shared = Arc::new(Shared {
            registry: Mutex::new(HashMap::new()),
            store,
            identity,
            network: config.network,
            policy,
            max_frame_bytes: config.max_frame_bytes,
            rate_limit_per_sec: config.rate_limit_per_sec,
            next_conn_id: AtomicU64::new(0),
        });
        Ok(Self {
            listener,
            addr,
            shared,
        })
    }

    /// The bound listen address (useful when configured with port `0`).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The relay's node id (its Ed25519 public key); clients need it for the
    /// Noise IK handshake.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.shared.identity.node_id()
    }

    /// The network id the relay authenticates against.
    #[must_use]
    pub fn network_id(&self) -> NetworkId {
        self.shared.network
    }

    /// Accepts connections until the process ends; see
    /// [`Self::run_with_shutdown`].
    ///
    /// # Errors
    /// Fails when the listener errors or a task join fails.
    pub async fn run(self) -> Result<(), RelayError> {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        self.run_with_shutdown(shutdown_rx).await
    }

    /// Accepts connections until `shutdown` flips to `true` (or closes), then
    /// aborts all connections and reaps them.
    ///
    /// # Errors
    /// Fails when the listener errors.
    pub async fn run_with_shutdown(
        self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), RelayError> {
        let RelayServer {
            listener,
            addr,
            shared,
        } = self;
        info!(
            %addr,
            node = %shared.identity.node_id(),
            "relay listening"
        );
        let mut connections: JoinSet<()> = JoinSet::new();
        let mut purge_timer = tokio::time::interval(PURGE_INTERVAL);
        purge_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, peer) = accepted?;
                    debug!(%peer, "connection accepted");
                    connections.spawn(handle_connection(Arc::clone(&shared), stream));
                }
                _ = purge_timer.tick() => {
                    match shared.store.purge_expired(&shared.policy, now_unix_ms()) {
                        Ok(0) => {}
                        Ok(removed) => debug!(removed, "expired mailbox items purged"),
                        Err(err) => warn!(%err, "mailbox purge failed"),
                    }
                }
                _ = shutdown.wait_for(|flag| *flag) => break,
            }
        }
        info!(%addr, "relay shutting down");
        connections.abort_all();
        while connections.join_next().await.is_some() {}
        Ok(())
    }
}

/// Full per-connection lifecycle: Noise responder handshake, then the
/// multiplexed session loop. Cleans up the registration on any exit path.
async fn handle_connection(shared: Arc<Shared>, mut stream: TcpStream) {
    let peer = stream
        .peer_addr()
        .map_or_else(|_| "unknown".to_owned(), |addr| addr.to_string());
    let _ = stream.set_nodelay(true);
    let mut transport = match responder_handshake(&shared, &mut stream).await {
        Ok(transport) => transport,
        Err(err) => {
            warn!(%peer, %err, "handshake failed");
            return;
        }
    };
    debug!(%peer, "handshake completed");
    let (mut rd, mut wr) = stream.into_split();
    let (body_tx, mut body_rx) = mpsc::channel(WRITER_CHANNEL_CAPACITY);
    let mut ctx = ConnCtx {
        shared,
        registration: None,
        body_tx: Some(body_tx),
    };
    let mut limiter = RateLimiter::new(ctx.shared.rate_limit_per_sec);
    let result = session_loop(
        &mut ctx,
        &mut transport,
        &mut rd,
        &mut wr,
        &mut body_rx,
        &mut limiter,
    )
    .await;
    if let Err(err) = result {
        debug!(%peer, %err, "connection closed");
    }
    // Dropping `ctx` drops the `Registration`, unregistering the node.
}

/// Relay side of the Noise IK handshake: read the initiator's first message,
/// reply with the responder's second, and enter transport mode.
async fn responder_handshake(
    shared: &Shared,
    stream: &mut TcpStream,
) -> Result<Transport, RelayError> {
    let mut session = NoiseSession::responder(&shared.identity, &shared.network)?;
    let read = timeout(HANDSHAKE_STEP_TIMEOUT, wire::read_len_u16(stream))
        .await
        .map_err(|_| RelayError::Timeout)??;
    let Some(len) = read else {
        return Err(RelayError::Handshake(
            "connection closed during handshake".to_owned(),
        ));
    };
    if usize::from(len) > MAX_HANDSHAKE_LEN {
        return Err(RelayError::Handshake(format!(
            "handshake message too large: {len} bytes"
        )));
    }
    let mut message = vec![0u8; usize::from(len)];
    timeout(HANDSHAKE_STEP_TIMEOUT, stream.read_exact(&mut message))
        .await
        .map_err(|_| RelayError::Timeout)??;
    session.read_handshake(&message)?;
    let reply = session.write_handshake(&[])?;
    let reply_len = u16::try_from(reply.len())
        .map_err(|_| RelayError::Handshake("responder message too large".to_owned()))?;
    timeout(HANDSHAKE_STEP_TIMEOUT, async {
        stream.write_all(&reply_len.to_le_bytes()).await?;
        stream.write_all(&reply).await
    })
    .await
    .map_err(|_| RelayError::Timeout)??;
    Ok(session.into_transport()?)
}

/// Whether to keep the connection open after handling a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// Keep the connection open.
    Continue,
    /// Close the connection after this message.
    Close,
}

/// Reads inbound frames (rate-limited, size-limited, idle-timed-out) and
/// outbound pre-encoded bodies, multiplexed on one task.
async fn session_loop(
    ctx: &mut ConnCtx,
    transport: &mut Transport,
    rd: &mut OwnedReadHalf,
    wr: &mut OwnedWriteHalf,
    body_rx: &mut mpsc::Receiver<Vec<u8>>,
    limiter: &mut RateLimiter,
) -> Result<(), RelayError> {
    loop {
        tokio::select! {
            frame = timeout(IDLE_TIMEOUT, wire::read_frame_header(rd, u32::MAX)) => {
                match frame {
                    Err(_elapsed) => return Err(RelayError::Timeout),
                    Ok(Err(err)) => return Err(err),
                    Ok(Ok(None)) => return Ok(()),
                    Ok(Ok(Some(len))) => {
                        if !limiter.allow() {
                            warn!(len, "rate limit exceeded; closing connection");
                            let _ = wire::write_msg(
                                wr,
                                transport,
                                &RelayMsg::Error {
                                    code: CODE_RATE_LIMITED,
                                    message: "rate limit exceeded".to_owned(),
                                },
                            )
                            .await;
                            return Ok(());
                        }
                        if len > ctx.shared.max_frame_bytes {
                            warn!(len, max = ctx.shared.max_frame_bytes, "oversized frame; closing connection");
                            let _ = wire::write_msg(
                                wr,
                                transport,
                                &RelayMsg::Error {
                                    code: CODE_PAYLOAD_TOO_LARGE,
                                    message: "frame too large".to_owned(),
                                },
                            )
                            .await;
                            return Ok(());
                        }
                        let record = timeout(IDLE_TIMEOUT, wire::read_frame_body(rd, len))
                            .await
                            .map_err(|_| RelayError::Timeout)??;
                        let msg = match wire::decode_record(transport, &record) {
                            Ok(msg) => msg,
                            Err(err) => {
                                let _ = wire::write_msg(
                                    wr,
                                    transport,
                                    &RelayMsg::Error {
                                        code: CODE_BAD_REQUEST,
                                        message: "undecodable frame".to_owned(),
                                    },
                                )
                                .await;
                                return Err(err);
                            }
                        };
                        match handle_msg(ctx, transport, wr, msg).await {
                            Ok(Flow::Continue) => {}
                            Ok(Flow::Close) => return Ok(()),
                            Err(err) => return Err(err),
                        }
                    }
                }
            }
            body = body_rx.recv() => {
                let Some(body) = body else {
                    // Channel closed: this connection was displaced by a newer
                    // connection with the same node id.
                    return Ok(());
                };
                wire::write_body(wr, transport, &body).await?;
            }
        }
    }
}

/// Dispatches one decoded message. Connections must `Hello` before anything
/// else; every arm is exhaustive so new `RelayMsg` variants fail to compile
/// here until handled deliberately.
async fn handle_msg(
    ctx: &mut ConnCtx,
    transport: &mut Transport,
    wr: &mut OwnedWriteHalf,
    msg: RelayMsg,
) -> Result<Flow, RelayError> {
    if ctx.registration.is_some() {
        match msg {
            RelayMsg::Hello { .. } => {
                close_with(wr, transport, CODE_BAD_REQUEST, "already greeted").await
            }
            RelayMsg::Forward { dst, payload } => forward(ctx, transport, wr, dst, payload).await,
            RelayMsg::MailboxPut { dst, payload } => {
                mailbox_put(ctx, transport, wr, dst, payload).await
            }
            RelayMsg::MailboxFetch => mailbox_fetch(ctx, transport, wr).await,
            RelayMsg::PresenceUpdate { status } => {
                if let Some(node) = ctx.node() {
                    ctx.shared.set_presence(node, status);
                }
                Ok(Flow::Continue)
            }
            RelayMsg::Peers => {
                let peers = ctx.shared.roster();
                wire::write_msg(wr, transport, &RelayMsg::PeerList { peers }).await?;
                Ok(Flow::Continue)
            }
            RelayMsg::Ping { nonce } => {
                wire::write_msg(wr, transport, &RelayMsg::Pong { nonce }).await?;
                Ok(Flow::Continue)
            }
            RelayMsg::Pong { nonce } => {
                trace_pong(nonce);
                Ok(Flow::Continue)
            }
            RelayMsg::Error { code, message } => {
                debug!(code, message, "client reported an error");
                Ok(Flow::Continue)
            }
            RelayMsg::HelloOk { .. }
            | RelayMsg::Queued { .. }
            | RelayMsg::Incoming { .. }
            | RelayMsg::MailboxBatch { .. }
            | RelayMsg::PeerList { .. }
            | RelayMsg::RosterUpdate { .. } => {
                close_with(wr, transport, CODE_BAD_REQUEST, "unexpected message").await
            }
        }
    } else {
        match msg {
            RelayMsg::Hello { node, display_name } => {
                register(ctx, transport, wr, node, display_name).await
            }
            RelayMsg::Forward { .. }
            | RelayMsg::MailboxPut { .. }
            | RelayMsg::MailboxFetch
            | RelayMsg::PresenceUpdate { .. }
            | RelayMsg::Peers
            | RelayMsg::Ping { .. }
            | RelayMsg::Pong { .. }
            | RelayMsg::Error { .. }
            | RelayMsg::HelloOk { .. }
            | RelayMsg::Queued { .. }
            | RelayMsg::Incoming { .. }
            | RelayMsg::MailboxBatch { .. }
            | RelayMsg::PeerList { .. }
            | RelayMsg::RosterUpdate { .. } => {
                close_with(wr, transport, CODE_HELLO_REQUIRED, "hello required").await
            }
        }
    }
}

/// Sends an `Error` message and marks the connection to be closed.
async fn close_with(
    wr: &mut OwnedWriteHalf,
    transport: &mut Transport,
    code: u16,
    message: &str,
) -> Result<Flow, RelayError> {
    wire::write_msg(
        wr,
        transport,
        &RelayMsg::Error {
            code,
            message: message.to_owned(),
        },
    )
    .await?;
    Ok(Flow::Close)
}

fn trace_pong(nonce: u64) {
    tracing::trace!(nonce, "client pong");
}

/// Handles the first `Hello`: claims the node id in the registry (closing any
/// previous connection with the same id, last-wins) and replies with the
/// roster plus the pending mailbox count.
async fn register(
    ctx: &mut ConnCtx,
    transport: &mut Transport,
    wr: &mut OwnedWriteHalf,
    node: NodeId,
    display_name: String,
) -> Result<Flow, RelayError> {
    let Some(body_tx) = ctx.body_tx.take() else {
        // Unreachable in practice: `register` only runs before registration.
        return close_with(wr, transport, CODE_BAD_REQUEST, "already greeted").await;
    };
    let display_name: String = display_name.chars().take(MAX_DISPLAY_NAME_CHARS).collect();
    let conn_id = ctx.shared.next_conn_id.fetch_add(1, Ordering::Relaxed) + 1;
    let slot = RegistrySlot {
        conn_id,
        display_name: display_name.clone(),
        presence: PresenceStatus::Online,
        tx: body_tx,
    };
    let displaced = ctx.shared.registry().insert(node, slot);
    if displaced.is_some() {
        info!(node = %node, "duplicate node id: previous connection closed (last-wins)");
    }
    ctx.registration = Some(Registration {
        shared: Arc::clone(&ctx.shared),
        node,
        conn_id,
    });
    let mailbox = match ctx
        .shared
        .store
        .count(node, &ctx.shared.policy, now_unix_ms())
    {
        Ok(count) => count,
        Err(err) => {
            warn!(%err, "mailbox count failed");
            return close_with(wr, transport, CODE_INTERNAL, "storage failure").await;
        }
    };
    let peers = ctx.shared.roster();
    wire::write_msg(wr, transport, &RelayMsg::HelloOk { peers, mailbox }).await?;
    ctx.shared.broadcast_roster(Some(node));
    info!(node = %node, name = %display_name, mailbox, "peer registered");
    Ok(Flow::Continue)
}

/// Realtime forward: deliver to the destination's writer when online,
/// otherwise queue as an offline mailbox item and reply `Queued`.
async fn forward(
    ctx: &mut ConnCtx,
    transport: &mut Transport,
    wr: &mut OwnedWriteHalf,
    dst: NodeId,
    payload: Vec<u8>,
) -> Result<Flow, RelayError> {
    if payload.len() > MAX_MAILBOX_ITEM_BYTES {
        return payload_too_large(wr, transport).await;
    }
    let Some(node) = ctx.node() else {
        return close_with(wr, transport, CODE_HELLO_REQUIRED, "hello required").await;
    };
    let body = wire::encode_msg(&RelayMsg::Incoming {
        from: node,
        payload: payload.clone(),
    })?;
    if !ctx.shared.try_deliver(dst, &body) {
        return queue_item(ctx, transport, wr, dst, node, payload).await;
    }
    Ok(Flow::Continue)
}

/// Unconditional offline storage; always replies `Queued`.
async fn mailbox_put(
    ctx: &mut ConnCtx,
    transport: &mut Transport,
    wr: &mut OwnedWriteHalf,
    dst: NodeId,
    payload: Vec<u8>,
) -> Result<Flow, RelayError> {
    if payload.len() > MAX_MAILBOX_ITEM_BYTES {
        return payload_too_large(wr, transport).await;
    }
    let Some(node) = ctx.node() else {
        return close_with(wr, transport, CODE_HELLO_REQUIRED, "hello required").await;
    };
    queue_item(ctx, transport, wr, dst, node, payload).await
}

async fn payload_too_large(
    wr: &mut OwnedWriteHalf,
    transport: &mut Transport,
) -> Result<Flow, RelayError> {
    wire::write_msg(
        wr,
        transport,
        &RelayMsg::Error {
            code: CODE_PAYLOAD_TOO_LARGE,
            message: "payload too large".to_owned(),
        },
    )
    .await?;
    Ok(Flow::Continue)
}

/// Stores an item and replies `Queued` / `Error`.
async fn queue_item(
    ctx: &ConnCtx,
    transport: &mut Transport,
    wr: &mut OwnedWriteHalf,
    dst: NodeId,
    from: NodeId,
    payload: Vec<u8>,
) -> Result<Flow, RelayError> {
    let reply =
        match ctx
            .shared
            .store
            .enqueue(dst, from, payload, &ctx.shared.policy, now_unix_ms())
        {
            Ok(id) => RelayMsg::Queued { id },
            Err(RelayError::MailboxFull) => RelayMsg::Error {
                code: CODE_MAILBOX_FULL,
                message: "mailbox is full".to_owned(),
            },
            Err(err) => {
                warn!(%err, "mailbox enqueue failed");
                RelayMsg::Error {
                    code: CODE_INTERNAL,
                    message: "storage failure".to_owned(),
                }
            }
        };
    wire::write_msg(wr, transport, &reply).await?;
    Ok(Flow::Continue)
}

/// Drains up to [`MAX_MAILBOX_FETCH`] items for this node.
async fn mailbox_fetch(
    ctx: &mut ConnCtx,
    transport: &mut Transport,
    wr: &mut OwnedWriteHalf,
) -> Result<Flow, RelayError> {
    let Some(node) = ctx.node() else {
        return close_with(wr, transport, CODE_HELLO_REQUIRED, "hello required").await;
    };
    match ctx
        .shared
        .store
        .fetch(node, MAX_MAILBOX_FETCH, &ctx.shared.policy, now_unix_ms())
    {
        Ok(items) => {
            wire::write_msg(wr, transport, &RelayMsg::MailboxBatch { items }).await?;
            Ok(Flow::Continue)
        }
        Err(err) => {
            warn!(%err, "mailbox fetch failed");
            wire::write_msg(
                wr,
                transport,
                &RelayMsg::Error {
                    code: CODE_INTERNAL,
                    message: "storage failure".to_owned(),
                },
            )
            .await?;
            Ok(Flow::Continue)
        }
    }
}
