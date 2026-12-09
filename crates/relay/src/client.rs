//! Relay client: used by tests and, later, by the overlay crate when a peer
//! cannot be reached directly.
//!
//! One task owns the sealed stream (reads + writes); requests are resolved
//! through pending-response slots, everything else surfaces as
//! [`RelayEvent`]s via [`RelayClient::recv`].

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rustcord_crypto::{Identity, Transport};
use rustcord_proto::{NetworkId, NodeId, PresenceStatus};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tracing::{debug, trace};

use crate::error::RelayError;
use crate::wire::{
    self, MAX_FRAME_BYTES, MailboxItem, PeerInfo, RECORD_OVERHEAD, RelayMsg, handshake_initiator,
};

/// How often the client pings the relay.
pub const PING_INTERVAL: Duration = Duration::from_secs(20);
/// How long a request waits for its reply before giving up.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Event buffer per client.
const EVENT_CAPACITY: usize = 1024;
/// Writer channel capacity (bodies awaiting sealing + write).
const WRITER_CHANNEL_CAPACITY: usize = 256;

/// Asynchronous events pushed by a relay connection.
#[derive(Debug, Clone)]
pub enum RelayEvent {
    /// Handshake + `Hello` accepted; the current roster is attached.
    Connected {
        /// Roster at join time.
        peers: Vec<PeerInfo>,
    },
    /// A forwarded payload arrived from another node.
    Incoming {
        /// Sender node id.
        from: NodeId,
        /// Opaque payload bytes.
        payload: Vec<u8>,
    },
    /// Drained mailbox items (reply to `fetch_mailbox`).
    MailboxBatch {
        /// Items in queue order (oldest first).
        items: Vec<MailboxItem>,
    },
    /// Roster update (peer joined, left, or changed presence).
    Peers {
        /// Current roster.
        peers: Vec<PeerInfo>,
    },
    /// The relay reported a protocol error.
    Error {
        /// Machine-readable code.
        code: u16,
        /// Human-readable explanation.
        message: String,
    },
    /// The connection ended; subsequent [`RelayClient::recv`] calls return
    /// `None`.
    Disconnected,
}

/// Pending request slots keyed by the reply type they expect.
struct Pendings {
    hello: Option<oneshot::Sender<Result<(), RelayError>>>,
    queued: Option<oneshot::Sender<Result<u64, RelayError>>>,
    fetch: Option<oneshot::Sender<Result<Vec<MailboxItem>, RelayError>>>,
    peers: Option<oneshot::Sender<Result<Vec<PeerInfo>, RelayError>>>,
}

impl Pendings {
    const fn new() -> Self {
        Self {
            hello: None,
            queued: None,
            fetch: None,
            peers: None,
        }
    }

    /// Resolves every pending request with `Disconnected` (connection ended).
    fn fail_all(&mut self) {
        if let Some(tx) = self.hello.take() {
            let _ = tx.send(Err(RelayError::Disconnected));
        }
        if let Some(tx) = self.queued.take() {
            let _ = tx.send(Err(RelayError::Disconnected));
        }
        if let Some(tx) = self.fetch.take() {
            let _ = tx.send(Err(RelayError::Disconnected));
        }
        if let Some(tx) = self.peers.take() {
            let _ = tx.send(Err(RelayError::Disconnected));
        }
    }
}

struct ClientInner {
    node: NodeId,
    tx: mpsc::Sender<Vec<u8>>,
    events: AsyncMutex<mpsc::Receiver<RelayEvent>>,
    pendings: Mutex<Pendings>,
    conn_task: Mutex<Option<JoinHandle<()>>>,
    ping_task: Mutex<Option<JoinHandle<()>>>,
    ping_nonce: AtomicU64,
}

/// Locks a `std` mutex, recovering from poisoning.
fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// A connection to a relay.
#[derive(Clone)]
pub struct RelayClient {
    inner: Arc<ClientInner>,
}

impl RelayClient {
    /// Connects to `addr` and completes the Noise IK handshake as initiator
    /// against the relay's pinned `relay_node` id.
    ///
    /// # Errors
    /// Fails on TCP or handshake errors, including a network-id mismatch.
    pub async fn connect(
        addr: SocketAddr,
        identity: Arc<Identity>,
        network: NetworkId,
        relay_node: NodeId,
    ) -> Result<Self, RelayError> {
        let mut stream = TcpStream::connect(addr).await?;
        let _ = stream.set_nodelay(true);
        let transport = handshake_initiator(&mut stream, &identity, &network, &relay_node).await?;
        let node = identity.node_id();
        let (rd, wr) = stream.into_split();
        let (tx, body_rx) = mpsc::channel(WRITER_CHANNEL_CAPACITY);
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let inner = Arc::new(ClientInner {
            node,
            tx,
            events: AsyncMutex::new(event_rx),
            pendings: Mutex::new(Pendings::new()),
            conn_task: Mutex::new(None),
            ping_task: Mutex::new(None),
            ping_nonce: AtomicU64::new(0),
        });
        {
            let task_inner = Arc::clone(&inner);
            let conn_task = tokio::spawn(connection_loop(
                rd, wr, transport, body_rx, event_tx, task_inner,
            ));
            *lock_recover(&inner.conn_task) = Some(conn_task);
        }
        {
            let ping_task = tokio::spawn(ping_loop(Arc::clone(&inner)));
            *lock_recover(&inner.ping_task) = Some(ping_task);
        }
        Ok(Self { inner })
    }

    /// This client's node id.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.inner.node
    }

    /// Registers with the relay under this identity's node id. The accepted
    /// roster is also delivered as [`RelayEvent::Connected`].
    ///
    /// # Errors
    /// Fails when the connection drops, the relay rejects the hello, or the
    /// reply times out.
    pub async fn hello(&self, display_name: &str) -> Result<(), RelayError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let mut pendings = self.lock_pendings();
            pendings.hello = Some(reply_tx);
        }
        self.request(
            RelayMsg::Hello {
                node: self.inner.node,
                display_name: display_name.to_owned(),
            },
            reply_rx,
        )
        .await
    }

    /// Realtime-forward an opaque payload to `dst`. If `dst` is offline the
    /// relay stores it in its mailbox instead; no reply is awaited.
    ///
    /// # Errors
    /// Fails when the connection drops or the payload would not fit in one
    /// frame.
    pub async fn forward(&self, dst: NodeId, payload: Vec<u8>) -> Result<(), RelayError> {
        self.send(RelayMsg::Forward { dst, payload }).await
    }

    /// Unconditionally queue an opaque offline message for `dst`; returns the
    /// relay-assigned item id.
    ///
    /// # Errors
    /// Fails when the connection drops, the payload is too large, the relay
    /// refuses the put, or the reply times out.
    pub async fn put_mailbox(&self, dst: NodeId, payload: Vec<u8>) -> Result<u64, RelayError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let mut pendings = self.lock_pendings();
            pendings.queued = Some(reply_tx);
        }
        self.request(RelayMsg::MailboxPut { dst, payload }, reply_rx)
            .await
    }

    /// Drains up to 200 queued mailbox items; delivered items are deleted on
    /// the relay.
    ///
    /// # Errors
    /// Fails when the connection drops or the reply times out.
    pub async fn fetch_mailbox(&self) -> Result<Vec<MailboxItem>, RelayError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let mut pendings = self.lock_pendings();
            pendings.fetch = Some(reply_tx);
        }
        self.request(RelayMsg::MailboxFetch, reply_rx).await
    }

    /// Fetches the current roster.
    ///
    /// # Errors
    /// Fails when the connection drops or the reply times out.
    pub async fn peers(&self) -> Result<Vec<PeerInfo>, RelayError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let mut pendings = self.lock_pendings();
            pendings.peers = Some(reply_tx);
        }
        self.request(RelayMsg::Peers, reply_rx).await
    }

    /// Advertises a presence change (fire-and-forget).
    ///
    /// # Errors
    /// Fails when the connection drops.
    pub async fn set_presence(&self, status: PresenceStatus) -> Result<(), RelayError> {
        self.send(RelayMsg::PresenceUpdate { status }).await
    }

    /// Waits for the next event. Returns `None` after the connection has
    /// closed (a final `RelayEvent::Disconnected` precedes that).
    pub async fn recv(&self) -> Option<RelayEvent> {
        self.inner.events.lock().await.recv().await
    }

    /// Tears the connection down: aborts the connection and keepalive tasks.
    pub fn shutdown(&self) {
        if let Some(task) = lock_recover(&self.inner.conn_task).take() {
            task.abort();
        }
        if let Some(task) = lock_recover(&self.inner.ping_task).take() {
            task.abort();
        }
    }

    fn lock_pendings(&self) -> MutexGuard<'_, Pendings> {
        lock_recover(&self.inner.pendings)
    }

    /// Sends one message body to the connection task for sealing.
    async fn send(&self, msg: RelayMsg) -> Result<(), RelayError> {
        let body = wire::encode_msg(&msg)?;
        let frame = body.len() + RECORD_OVERHEAD + 4;
        let max = usize::try_from(MAX_FRAME_BYTES).unwrap_or(usize::MAX);
        if frame > max {
            return Err(RelayError::PayloadTooLarge {
                len: body.len(),
                max: max.saturating_sub(RECORD_OVERHEAD + 4),
            });
        }
        self.inner
            .tx
            .send(body)
            .await
            .map_err(|_| RelayError::Disconnected)
    }

    /// Sends a request and awaits its typed reply slot.
    async fn request<T>(
        &self,
        msg: RelayMsg,
        reply_rx: oneshot::Receiver<Result<T, RelayError>>,
    ) -> Result<T, RelayError> {
        self.send(msg).await?;
        match timeout(REQUEST_TIMEOUT, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_sender_dropped)) => Err(RelayError::Disconnected),
            Err(_elapsed) => Err(RelayError::Timeout),
        }
    }
}

/// Owns the transport and both socket halves; demultiplexes inbound replies
/// into pending request slots and everything else into events.
async fn connection_loop(
    mut rd: OwnedReadHalf,
    mut wr: OwnedWriteHalf,
    mut transport: Transport,
    mut body_rx: mpsc::Receiver<Vec<u8>>,
    event_tx: mpsc::Sender<RelayEvent>,
    inner: Arc<ClientInner>,
) {
    let result: Result<(), RelayError> = loop {
        tokio::select! {
            frame = wire::read_frame_header(&mut rd, MAX_FRAME_BYTES) => {
                let len = match frame {
                    Ok(Some(len)) => len,
                    Ok(None) => break Ok(()),
                    Err(err) => break Err(err),
                };
                let record = match wire::read_frame_body(&mut rd, len).await {
                    Ok(record) => record,
                    Err(err) => break Err(err),
                };
                let msg = match wire::decode_record(&mut transport, &record) {
                    Ok(msg) => msg,
                    Err(err) => break Err(err),
                };
                route_msg(&inner, &event_tx, msg).await;
            }
            body = body_rx.recv() => {
                let Some(body) = body else { break Ok(()) };
                if let Err(err) = wire::write_body(&mut wr, &mut transport, &body).await {
                    break Err(err);
                }
            }
        }
    };
    if let Err(err) = result {
        debug!(%err, "relay connection ended");
    }
    let _ = event_tx.send(RelayEvent::Disconnected).await;
    inner.lock_pendings().fail_all();
    // `event_tx` drops here, closing the event channel.
}

impl ClientInner {
    fn lock_pendings(&self) -> MutexGuard<'_, Pendings> {
        lock_recover(&self.pendings)
    }
}

/// Routes one inbound message: typed replies complete pending request slots,
/// everything else becomes an event.
async fn route_msg(inner: &ClientInner, event_tx: &mpsc::Sender<RelayEvent>, msg: RelayMsg) {
    match msg {
        RelayMsg::HelloOk { peers, mailbox } => {
            if let Some(slot) = inner.lock_pendings().hello.take() {
                let _ = slot.send(Ok(()));
            }
            debug!(mailbox, "hello accepted");
            let _ = event_tx.send(RelayEvent::Connected { peers }).await;
        }
        RelayMsg::Queued { id } => {
            if let Some(slot) = inner.lock_pendings().queued.take() {
                let _ = slot.send(Ok(id));
            } else {
                debug!(id, "unsolicited Queued reply");
            }
        }
        RelayMsg::MailboxBatch { items } => {
            if let Some(slot) = inner.lock_pendings().fetch.take() {
                let _ = slot.send(Ok(items.clone()));
            } else {
                let _ = event_tx.send(RelayEvent::MailboxBatch { items }).await;
            }
        }
        RelayMsg::PeerList { peers } => {
            if let Some(slot) = inner.lock_pendings().peers.take() {
                let _ = slot.send(Ok(peers.clone()));
            } else {
                let _ = event_tx.send(RelayEvent::Peers { peers }).await;
            }
        }
        RelayMsg::RosterUpdate { peers } => {
            let _ = event_tx.send(RelayEvent::Peers { peers }).await;
        }
        RelayMsg::Incoming { from, payload } => {
            let _ = event_tx.send(RelayEvent::Incoming { from, payload }).await;
        }
        RelayMsg::Error { code, message } => {
            if !resolve_error_pending(inner, code, &message) {
                let _ = event_tx.send(RelayEvent::Error { code, message }).await;
            }
        }
        RelayMsg::Pong { nonce } => {
            trace!(nonce, "relay pong");
        }
        RelayMsg::Ping { nonce } => {
            // The relay never pings clients; reply defensively anyway.
            if let Ok(body) = wire::encode_msg(&RelayMsg::Pong { nonce }) {
                let _ = inner.tx.send(body).await;
            }
        }
        RelayMsg::Hello { .. }
        | RelayMsg::Forward { .. }
        | RelayMsg::MailboxPut { .. }
        | RelayMsg::MailboxFetch
        | RelayMsg::PresenceUpdate { .. }
        | RelayMsg::Peers => {
            debug!("received server-bound message from relay; ignoring");
        }
    }
}

/// Delivers a relay `Error` message to whichever request is pending. Returns
/// `true` when a pending request consumed it.
fn resolve_error_pending(inner: &ClientInner, code: u16, message: &str) -> bool {
    let mut pendings = inner.lock_pendings();
    if let Some(slot) = pendings.hello.take() {
        let _ = slot.send(Err(RelayError::Server {
            code,
            message: message.to_owned(),
        }));
        return true;
    }
    if let Some(slot) = pendings.queued.take() {
        let _ = slot.send(Err(RelayError::Server {
            code,
            message: message.to_owned(),
        }));
        return true;
    }
    if let Some(slot) = pendings.fetch.take() {
        let _ = slot.send(Err(RelayError::Server {
            code,
            message: message.to_owned(),
        }));
        return true;
    }
    if let Some(slot) = pendings.peers.take() {
        let _ = slot.send(Err(RelayError::Server {
            code,
            message: message.to_owned(),
        }));
        return true;
    }
    false
}

/// Sends a keepalive ping every [`PING_INTERVAL`] until the writer closes.
async fn ping_loop(inner: Arc<ClientInner>) {
    let mut timer = tokio::time::interval(PING_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer.tick().await; // the immediate first tick is not a keepalive
    loop {
        timer.tick().await;
        let nonce = inner.ping_nonce.fetch_add(1, Ordering::Relaxed);
        let Ok(body) = wire::encode_msg(&RelayMsg::Ping { nonce }) else {
            return;
        };
        if inner.tx.send(body).await.is_err() {
            return;
        }
    }
}
