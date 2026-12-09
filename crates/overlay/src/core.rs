//! Overlay runtime: socket setup, reader task, and the core event loop that
//! owns the peer table (`docs/OVERLAY-CLIENT.md` §1.4).

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::RngExt;
use rustcord_crypto::{COUNTER_LEN, Identity, TAG_LEN};
use rustcord_proto::{
    BlobId, Frame, MAX_FRAME, NodeId, OVERLAY_HEADER_LEN, OverlayHeader, PacketKind,
    PresenceStatus, VirtualIp,
};
use tokio::sync::mpsc;

use crate::blob::{BlobState, OfferStart};
use crate::config::OverlayConfig;
use crate::discovery;
use crate::error::OverlayError;
use crate::packet::{self, Reassembler};
use crate::peer::{PeerEntry, PeerTable};
use crate::session::SessionState;
use crate::{DownReason, OverlayEvent, OverlayHandle, PeerSnapshot};

/// Core maintenance cadence: keepalive checks, timeouts, sweeps.
const TICK: Duration = Duration::from_secs(1);

/// Fixed non-ciphertext part of a DATA body (mirrors `packet.rs`).
const DATA_BODY_PREFIX: usize = 4 + 2 + 2 + 8;

/// Commands the [`OverlayHandle`] sends into the core loop.
pub(crate) enum Command {
    Send {
        to: NodeId,
        frame: Frame,
        reply: tokio::sync::oneshot::Sender<Result<(), OverlayError>>,
    },
    Broadcast {
        frame: Frame,
        reply: tokio::sync::oneshot::Sender<usize>,
    },
    SendBlob {
        to: NodeId,
        blob: BlobId,
        bytes: Vec<u8>,
        reply: tokio::sync::oneshot::Sender<Result<(), OverlayError>>,
    },
    BroadcastBlob {
        blob: BlobId,
        bytes: Vec<u8>,
        reply: tokio::sync::oneshot::Sender<usize>,
    },
    ConnectEndpoint {
        addr: SocketAddr,
        reply: tokio::sync::oneshot::Sender<Result<(), OverlayError>>,
    },
    Rediscover {
        reply: tokio::sync::oneshot::Sender<()>,
    },
    PingAll {
        reply: tokio::sync::oneshot::Sender<()>,
    },
    Shutdown {
        reply: tokio::sync::oneshot::Sender<()>,
    },
}

/// Live peer info mirrored out of the core loop for the synchronous
/// [`OverlayHandle::peers`] accessor.
pub(crate) struct PeerInfo {
    pub(crate) node: NodeId,
    pub(crate) vip: VirtualIp,
    pub(crate) display_name: String,
    pub(crate) rtt_ms: Option<u32>,
    pub(crate) via_relay: bool,
    pub(crate) last_seen_unix_ms: i64,
}

/// State shared between the core loop and the handle: VIP plus peer
/// snapshots, behind plain mutexes (no `.await` while held).
pub(crate) struct Shared {
    vip: std::sync::Mutex<VirtualIp>,
    peers: std::sync::Mutex<Vec<PeerInfo>>,
}

impl Shared {
    fn new(vip: VirtualIp) -> Self {
        Self {
            vip: std::sync::Mutex::new(vip),
            peers: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn lock<T>(guard: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn vip(&self) -> VirtualIp {
        *Self::lock(&self.vip)
    }

    fn set_vip(&self, vip: VirtualIp) {
        *Self::lock(&self.vip) = vip;
    }

    fn update_peer(&self, info: PeerInfo) {
        let mut peers = Self::lock(&self.peers);
        match peers.iter_mut().find(|p| p.node == info.node) {
            Some(slot) => *slot = info,
            None => peers.push(info),
        }
    }

    fn remove_peer(&self, node: &NodeId) {
        Self::lock(&self.peers).retain(|p| p.node != *node);
    }

    pub(crate) fn snapshot_peers(&self) -> Vec<PeerSnapshot> {
        let now = rustcord_proto::now_unix_ms();
        Self::lock(&self.peers)
            .iter()
            .map(|p| PeerSnapshot {
                node: p.node,
                vip: p.vip,
                display_name: p.display_name.clone(),
                rtt_ms: p.rtt_ms,
                via_relay: p.via_relay,
                last_seen_ms: (now - p.last_seen_unix_ms).max(0),
            })
            .collect()
    }
}

fn peer_info(peer: &PeerEntry) -> PeerInfo {
    PeerInfo {
        node: peer.node,
        vip: peer.vip,
        display_name: peer.display_name.clone(),
        rtt_ms: peer.rtt_ms,
        via_relay: peer.via_relay,
        last_seen_unix_ms: peer.last_seen_unix_ms,
    }
}

/// Result of running one Noise message against a peer's session.
enum NoiseStep {
    /// Nothing to do.
    Ignore,
    /// Send these handshake bytes back to the peer.
    Reply(Vec<u8>),
    /// The session reached transport mode; optionally send message 3 first.
    Established { reply: Option<Vec<u8>> },
}

/// Processes one NOISE message against a peer session. Free function so it
/// can run with only the peer entry (plus disjoint config fields) borrowed.
fn session_step(
    peer: &mut PeerEntry,
    identity: &Identity,
    net_id: &rustcord_proto::NetworkId,
    our_node: NodeId,
    body: &[u8],
) -> NoiseStep {
    match peer.session.state {
        SessionState::Up | SessionState::Closed => {
            // snow's IK completes for the responder once message 2 is sent;
            // a NOISE message arriving while we are up is almost certainly a
            // retransmitted message 1 from a peer that missed our reply.
            // Echo it until transport traffic confirms delivery.
            if let Some(echo) = peer.session.last_sent.clone() {
                NoiseStep::Reply(echo)
            } else {
                tracing::trace!(node = %peer.node, "unexpected NOISE message while up");
                NoiseStep::Ignore
            }
        }
        SessionState::Connecting => {
            if let Err(e) = peer.session.start_responder(identity, net_id) {
                tracing::warn!(node = %peer.node, error = %e, "failed to arm responder session");
                return NoiseStep::Ignore;
            }
            match peer.session.on_msg1(body) {
                Ok(msg2) => NoiseStep::Established { reply: Some(msg2) },
                Err(e) => {
                    tracing::debug!(node = %peer.node, error = %e, "invalid handshake message 1");
                    peer.session.reset();
                    NoiseStep::Ignore
                }
            }
        }
        SessionState::Handshaking if peer.session.initiator => match peer.session.on_msg2(body) {
            Ok(()) => NoiseStep::Established { reply: None },
            Err(e) => {
                if our_node < peer.node {
                    // We legitimately initiated (smaller node id); the message
                    // is not a valid message 2 for us — ignore it.
                    tracing::debug!(node = %peer.node, error = %e, "stray NOISE message on initiator session");
                    NoiseStep::Ignore
                } else {
                    // Both sides initiated (desync); the responder role wins —
                    // but only the larger node yields, or both sides would
                    // become responders and deadlock.
                    tracing::debug!(node = %peer.node, error = %e, "handshake desync: yielding to responder role");
                    peer.session.reset();
                    match peer
                        .session
                        .start_responder(identity, net_id)
                        .and_then(|()| peer.session.on_msg1(body))
                    {
                        Ok(msg2) => NoiseStep::Established { reply: Some(msg2) },
                        Err(e2) => {
                            tracing::debug!(node = %peer.node, error = %e2, "fallback responder rejected message 1");
                            peer.session.reset();
                            NoiseStep::Ignore
                        }
                    }
                }
            }
        },
        SessionState::Handshaking => {
            // The responder only rests in Handshaking between arming and the
            // first message 1; anything else here is bogus.
            tracing::debug!(node = %peer.node, "unexpected NOISE message on responder session");
            NoiseStep::Ignore
        }
    }
}

/// Binds and configures the overlay UDP socket
/// (`docs/OVERLAY-CLIENT.md` §1.4: `SO_REUSEADDR`, broadcast, multicast
/// group join best-effort). Must be called inside a tokio runtime.
fn bind_socket(cfg: &OverlayConfig) -> Result<tokio::net::UdpSocket, OverlayError> {
    let bind = |e: std::io::Error| OverlayError::Bind {
        addr: cfg.bind,
        source: e,
    };
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .map_err(bind)?;
    socket.set_reuse_address(true).map_err(bind)?;
    socket.set_nonblocking(true).map_err(bind)?;
    socket.bind(&cfg.bind.into()).map_err(bind)?;
    socket.set_broadcast(true).map_err(bind)?;
    if cfg.enable_multicast {
        let group = discovery::multicast_group();
        // Best-effort per doc §1.4: a failure here is not fatal.
        if let Err(e) = socket.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED) {
            tracing::debug!(group = %group, error = %e, "multicast join failed (best effort)");
        }
        if let Err(e) = socket.set_multicast_loop_v4(true) {
            tracing::debug!(error = %e, "multicast loopback setup failed (best effort)");
        }
    }
    let std_socket: std::net::UdpSocket = socket.into();
    Ok(tokio::net::UdpSocket::from_std(std_socket)?)
}

/// Creates the overlay runtime and returns the handle
/// (`docs/OVERLAY-CLIENT.md` §1.1).
pub(crate) async fn spawn(
    cfg: OverlayConfig,
    identity: Arc<Identity>,
    events: mpsc::Sender<OverlayEvent>,
) -> Result<OverlayHandle, OverlayError> {
    if cfg.relay.is_some() {
        tracing::warn!("relay transport is not implemented in this MVP; ignoring relay endpoint");
    }
    let net_id = rustcord_proto::derive_network_id(&cfg.secret);
    let our_node = identity.node_id();
    let our_vip = VirtualIp::from_pubkey(&our_node);
    let socket = Arc::new(bind_socket(&cfg)?);
    let local_addr = socket.local_addr()?;
    let shared = Arc::new(Shared::new(our_vip));
    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>(64);
    let (pkt_tx, pkt_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>(512);

    // Reader task: recv_from → core. Exits when the core (and thus pkt_rx)
    // is gone, or on a fatal socket error.
    let reader_sock = Arc::clone(&socket);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 1500];
        loop {
            match reader_sock.recv_from(&mut buf).await {
                Ok((n, addr)) => {
                    if pkt_tx.send((addr, buf[..n].to_vec())).await.is_err() {
                        break; // core gone
                    }
                }
                Err(e) => match e.kind() {
                    // Windows surfaces WSAECONNRESET on recv after sending to
                    // an unreachable port; tolerate and keep reading.
                    std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::Interrupted => {}
                    _ => {
                        tracing::warn!(error = %e, "overlay socket read failed");
                        break;
                    }
                },
            }
        }
    });

    let core = Core {
        cfg,
        net_id,
        identity,
        our_node,
        our_vip,
        socket,
        events: events.clone(),
        peers: PeerTable::new(),
        reassembler: Reassembler::default(),
        blobs: BlobState::default(),
        shared: Arc::clone(&shared),
        mismatch_logged: HashSet::new(),
        pending_noise: HashMap::new(),
        manual_endpoints: HashSet::new(),
        last_discovery: Instant::now()
            .checked_sub(discovery::DISCOVERY_INTERVAL)
            .unwrap_or_else(Instant::now),
    };
    tokio::spawn(core.run(cmd_rx, pkt_rx));

    let handle = OverlayHandle {
        cmd: cmd_tx,
        shared,
        local_addr,
    };
    let _ = events
        .send(OverlayEvent::Started {
            vip: handle.vip(),
            local_addr,
        })
        .await;
    Ok(handle)
}

struct Core {
    cfg: OverlayConfig,
    net_id: rustcord_proto::NetworkId,
    identity: Arc<Identity>,
    our_node: NodeId,
    our_vip: VirtualIp,
    socket: Arc<tokio::net::UdpSocket>,
    events: mpsc::Sender<OverlayEvent>,
    peers: PeerTable,
    reassembler: Reassembler,
    blobs: BlobState,
    shared: Arc<Shared>,
    /// Endpoints whose network-id mismatch was already logged (log once).
    mismatch_logged: HashSet<SocketAddr>,
    /// NOISE messages from endpoints we do not know yet; replayed once a
    /// `HELLO`/`HELLO_ACK` introduces the peer.
    pending_noise: HashMap<SocketAddr, VecDeque<(Vec<u8>, Instant)>>,
    /// Endpoints requested via `connect_endpoint`; probed during discovery.
    manual_endpoints: HashSet<SocketAddr>,
    last_discovery: Instant,
}

impl Core {
    async fn run(
        mut self,
        mut cmd_rx: mpsc::Receiver<Command>,
        mut pkt_rx: mpsc::Receiver<(SocketAddr, Vec<u8>)>,
    ) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(Command::Shutdown { reply }) => {
                        self.shutdown_all().await;
                        let _ = reply.send(());
                        break;
                    }
                    Some(cmd) => self.handle_command(cmd).await,
                    None => {
                        // All handles dropped: shut down cleanly.
                        self.shutdown_all().await;
                        break;
                    }
                },
                pkt = pkt_rx.recv() => {
                    if let Some((addr, data)) = pkt {
                        self.handle_packet(addr, &data).await;
                    } else {
                        // Reader task died (fatal socket error).
                        self.shutdown_all().await;
                        break;
                    }
                }
                _ = tick.tick() => self.tick().await,
            }
        }
        tracing::info!(node = %self.our_node, addr = %self.socket.local_addr().map_or_else(|_| "unknown".to_string(), |a| a.to_string()), "overlay stopped");
    }

    async fn shutdown_all(&mut self) {
        let nodes: Vec<NodeId> = self.peers.nodes().collect();
        for node in nodes {
            self.remove_peer(node, DownReason::Closed).await;
        }
        self.pending_noise.clear();
        self.manual_endpoints.clear();
    }

    async fn remove_peer(&mut self, node: NodeId, reason: DownReason) {
        if let Some(mut removed) = self.peers.remove(&node) {
            removed.session.state = SessionState::Closed;
            tracing::info!(node = %node, ?reason, "peer down");
            let _ = self
                .events
                .send(OverlayEvent::PeerDown { node, reason })
                .await;
            self.shared.remove_peer(&node);
        }
    }

    async fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::Send { to, frame, reply } => {
                let res = self.send_frame(&to, frame).await;
                let _ = reply.send(res);
            }
            Command::Broadcast { frame, reply } => {
                let n = self.broadcast_frame(frame).await;
                let _ = reply.send(n);
            }
            Command::SendBlob {
                to,
                blob,
                bytes,
                reply,
            } => {
                let res = self.send_blob(&to, blob, bytes).await;
                let _ = reply.send(res);
            }
            Command::BroadcastBlob { blob, bytes, reply } => {
                let n = self.broadcast_blob(blob, bytes).await;
                let _ = reply.send(n);
            }
            Command::ConnectEndpoint { addr, reply } => {
                let res = self.connect_endpoint(addr).await;
                let _ = reply.send(res);
            }
            Command::Rediscover { reply } => {
                self.last_discovery = Instant::now()
                    .checked_sub(discovery::DISCOVERY_INTERVAL)
                    .unwrap_or_else(Instant::now);
                self.run_discovery().await;
                let _ = reply.send(());
            }
            Command::PingAll { reply } => {
                let now_ms = rustcord_proto::now_unix_ms();
                for peer in self.peers.entries_mut() {
                    peer.last_ping_unix_ms = i64::MIN / 2;
                }
                self.keepalive_and_timeouts(now_ms).await;
                let _ = reply.send(());
            }
            Command::Shutdown { reply } => {
                // Defensive: the run loop handles Shutdown; reach this arm
                // only if the loop were refactored.
                self.shutdown_all().await;
                let _ = reply.send(());
            }
        }
    }

    async fn handle_packet(&mut self, addr: SocketAddr, raw: &[u8]) {
        if raw.len() < OVERLAY_HEADER_LEN {
            tracing::trace!(addr = %addr, "short datagram, ignoring");
            return;
        }
        let mut header_arr = [0u8; OVERLAY_HEADER_LEN];
        header_arr.copy_from_slice(&raw[..OVERLAY_HEADER_LEN]);
        let (header, body_len) = match OverlayHeader::decode_with_body_len(&header_arr) {
            Ok(parsed) => parsed,
            Err(e) => {
                tracing::trace!(addr = %addr, error = %e, "malformed header, ignoring");
                return;
            }
        };
        let rest = &raw[OVERLAY_HEADER_LEN..];
        if usize::from(body_len) > rest.len() {
            tracing::trace!(addr = %addr, declared = body_len, "body_len exceeds datagram, ignoring");
            return;
        }
        let body = &rest[..usize::from(body_len)];
        if header.network_id != self.net_id {
            self.log_mismatch(addr);
            return;
        }
        match header.kind {
            PacketKind::Hello => self.on_hello(addr, &header, body).await,
            PacketKind::HelloAck => self.on_hello_ack(addr, &header, body).await,
            PacketKind::Noise => self.on_noise(addr, &header, body).await,
            PacketKind::Data => self.on_data(addr, &header, body, &header_arr).await,
            PacketKind::Ping => self.on_ping(addr, &header, body).await,
            PacketKind::Pong => self.on_pong(addr, &header, body).await,
        }
    }

    fn log_mismatch(&mut self, addr: SocketAddr) {
        if self.mismatch_logged.insert(addr) {
            tracing::warn!(addr = %addr, "packet from a different network id, dropping (logged once per endpoint)");
        }
    }

    async fn on_hello(&mut self, addr: SocketAddr, header: &OverlayHeader, body: &[u8]) {
        let hello = match discovery::parse_hello(body) {
            Ok(hello) => hello,
            Err(e) => {
                tracing::debug!(addr = %addr, error = %e, "malformed HELLO body");
                return;
            }
        };
        if hello.proto_version != rustcord_proto::PROTO_VERSION {
            tracing::warn!(addr = %addr, version = hello.proto_version, "HELLO with mismatched protocol version, ignoring");
            return;
        }
        let node = NodeId::from_bytes(hello.pubkey);
        if node == self.our_node {
            return; // our own multicast loopback
        }
        let vip = effective_vip(header.src_vip, VirtualIp::from_bytes(hello.virtual_ip_hint));
        self.note_vip_collision(node, vip);
        let entry = self.peers.ensure(node, addr, vip);
        entry.display_name.clone_from(&hello.display_name);
        if let Some(peer) = self.peers.get(&node) {
            self.shared.update_peer(peer_info(peer));
        }
        self.drain_pending_noise(addr).await;
        let ack = discovery::hello_ack_body(
            self.our_node.as_bytes(),
            &hello.nonce,
            self.our_vip,
            &self.cfg.display_name,
        );
        if let Err(e) = self
            .send_packet(PacketKind::HelloAck, &ack, header.src_vip, addr)
            .await
        {
            tracing::debug!(addr = %addr, error = %e, "failed to send HELLO_ACK");
        }
        self.maybe_start_handshake(node).await;
    }

    async fn on_hello_ack(&mut self, addr: SocketAddr, header: &OverlayHeader, body: &[u8]) {
        let ack = match discovery::parse_hello_ack(body) {
            Ok(ack) => ack,
            Err(e) => {
                tracing::debug!(addr = %addr, error = %e, "malformed HELLO_ACK body");
                return;
            }
        };
        if ack.proto_version != rustcord_proto::PROTO_VERSION {
            tracing::warn!(addr = %addr, version = ack.proto_version, "HELLO_ACK with mismatched protocol version, ignoring");
            return;
        }
        let node = NodeId::from_bytes(ack.pubkey);
        if node == self.our_node {
            return;
        }
        let vip = effective_vip(header.src_vip, VirtualIp::from_bytes(ack.virtual_ip));
        self.note_vip_collision(node, vip);
        let entry = self.peers.ensure(node, addr, vip);
        entry.display_name.clone_from(&ack.display_name);
        if let Some(peer) = self.peers.get(&node) {
            self.shared.update_peer(peer_info(peer));
        }
        self.drain_pending_noise(addr).await;
        self.maybe_start_handshake(node).await;
    }

    async fn drain_pending_noise(&mut self, addr: SocketAddr) {
        let buffered: Vec<Vec<u8>> = self
            .pending_noise
            .remove(&addr)
            .map(|queue| queue.into_iter().map(|(msg, _)| msg).collect())
            .unwrap_or_default();
        for msg in buffered {
            self.on_noise(
                addr,
                &OverlayHeader::new(
                    PacketKind::Noise,
                    self.net_id,
                    self.our_vip,
                    VirtualIp::from_bytes([0; 4]),
                ),
                &msg,
            )
            .await;
        }
    }

    fn buffer_noise(&mut self, addr: SocketAddr, body: &[u8]) {
        let queue = self.pending_noise.entry(addr).or_default();
        if queue.len() >= 4 {
            queue.pop_front();
        }
        queue.push_back((body.to_vec(), Instant::now()));
        tracing::debug!(addr = %addr, "buffered NOISE message for a not-yet-known endpoint");
    }

    async fn on_noise(&mut self, addr: SocketAddr, header: &OverlayHeader, body: &[u8]) {
        if body.len() > rustcord_crypto::MAX_HANDSHAKE_LEN {
            tracing::debug!(addr = %addr, "oversized NOISE message, ignoring");
            return;
        }
        let Some(node) = self.peers.route(addr, header.src_vip) else {
            self.buffer_noise(addr, body);
            return;
        };
        let step = match self.peers.get_mut(&node) {
            Some(peer) => session_step(peer, &self.identity, &self.net_id, self.our_node, body),
            None => NoiseStep::Ignore,
        };
        match step {
            NoiseStep::Ignore => {}
            NoiseStep::Reply(msg) => {
                let (endpoint, vip) = match self.peers.get(&node) {
                    Some(peer) => (peer.endpoint, peer.vip),
                    None => return,
                };
                tracing::debug!(node = %node, addr = %endpoint, "sending handshake reply");
                if let Err(e) = self
                    .send_packet(PacketKind::Noise, &msg, vip, endpoint)
                    .await
                {
                    tracing::debug!(node = %node, error = %e, "failed to send handshake reply");
                }
            }
            NoiseStep::Established { reply } => {
                if let Some(msg) = reply {
                    let (endpoint, vip) = match self.peers.get(&node) {
                        Some(peer) => (peer.endpoint, peer.vip),
                        None => return,
                    };
                    if let Err(e) = self
                        .send_packet(PacketKind::Noise, &msg, vip, endpoint)
                        .await
                    {
                        tracing::debug!(node = %node, error = %e, "failed to send handshake message 3");
                    }
                }
                self.finish_session_up(node).await;
            }
        }
    }

    /// Marks a session up: resets liveness state, emits `PeerUp`, sends our
    /// `Frame::Presence`, then flushes queued frames.
    async fn finish_session_up(&mut self, node: NodeId) {
        let presence = Frame::Presence {
            status: PresenceStatus::Online,
            activity: Some(self.cfg.display_name.clone()),
        };
        let Some(peer) = self.peers.get_mut(&node) else {
            return;
        };
        peer.session.state = SessionState::Up;
        peer.last_seen_unix_ms = rustcord_proto::now_unix_ms();
        peer.last_ping_unix_ms = peer.last_seen_unix_ms;
        peer.ping_in_flight = None;
        let (vip, endpoint, display_name) = (peer.vip, peer.endpoint, peer.display_name.clone());
        self.shared.update_peer(peer_info(peer));
        tracing::info!(node = %node, vip = %vip, endpoint = %endpoint, "peer up");
        let _ = self
            .events
            .send(OverlayEvent::PeerUp {
                node,
                vip,
                endpoint,
                display_name,
            })
            .await;
        let frames: Vec<Frame> = std::iter::once(presence)
            .chain(peer.pending.drain(..))
            .collect();
        drop_frames_guarded(self, node, frames).await;
    }

    async fn on_data(
        &mut self,
        addr: SocketAddr,
        header: &OverlayHeader,
        body: &[u8],
        header_arr: &[u8; OVERLAY_HEADER_LEN],
    ) {
        let Some(node) = self.peers.route(addr, header.src_vip) else {
            tracing::debug!(addr = %addr, "DATA from unknown endpoint, ignoring");
            return;
        };
        let Some(parsed) = packet::parse_data_body(body) else {
            tracing::debug!(node = %node, "malformed DATA body, ignoring");
            return;
        };
        let nonce_counter = parsed.nonce_counter;
        let aad = packet::data_aad(
            header_arr,
            &self.net_id,
            parsed.msg_seq,
            parsed.frag_index,
            parsed.frag_count,
        );
        let opened = {
            let Some(peer) = self.peers.get_mut(&node) else {
                return;
            };
            let Some(transport) = peer.session.transport.as_mut() else {
                tracing::debug!(node = %node, "DATA before the session is up, ignoring");
                return;
            };
            peer.last_seen_unix_ms = rustcord_proto::now_unix_ms();
            transport.open(&aad, parsed.record)
        };
        let plaintext = match opened {
            Ok(plaintext) => {
                // Transport traffic confirms the peer has our handshake reply.
                if let Some(peer) = self.peers.get_mut(&node) {
                    peer.session.last_sent = None;
                }
                plaintext
            }
            Err(rustcord_crypto::CryptoError::Replay) => {
                tracing::debug!(node = %node, nonce_counter, "replayed DATA record, ignoring");
                return;
            }
            Err(e) => {
                tracing::warn!(node = %node, error = %e, "DATA record failed authentication, ignoring");
                return;
            }
        };
        if let Some(full) = self.reassembler.insert(
            node,
            parsed.msg_seq,
            parsed.frag_index,
            parsed.frag_count,
            plaintext,
        ) {
            match Frame::decode(&full) {
                Ok(frame) => self.handle_frame(node, frame).await,
                Err(e) => {
                    tracing::warn!(node = %node, error = %e, "reassembled bytes are not a valid Frame");
                }
            }
        }
    }

    async fn on_ping(&mut self, addr: SocketAddr, header: &OverlayHeader, body: &[u8]) {
        let Some(node) = self.peers.route(addr, header.src_vip) else {
            tracing::debug!(addr = %addr, "PING from unknown endpoint, ignoring");
            return;
        };
        if let Some(peer) = self.peers.get_mut(&node) {
            peer.last_seen_unix_ms = rustcord_proto::now_unix_ms();
            // Keepalives confirm the peer completed its handshake.
            peer.session.last_sent = None;
        }
        if let Err(e) = self
            .send_packet(PacketKind::Pong, body, header.src_vip, addr)
            .await
        {
            tracing::debug!(addr = %addr, error = %e, "failed to send PONG");
        }
    }

    async fn on_pong(&mut self, addr: SocketAddr, header: &OverlayHeader, body: &[u8]) {
        let Some(node) = self.peers.route(addr, header.src_vip) else {
            tracing::debug!(addr = %addr, "PONG from unknown endpoint, ignoring");
            return;
        };
        let Some(nonce_bytes) = body.first_chunk::<8>() else {
            tracing::debug!(node = %node, "malformed PONG body");
            return;
        };
        let nonce = u64::from_le_bytes(*nonce_bytes);
        let now_ms = rustcord_proto::now_unix_ms();
        let rtt = {
            let Some(peer) = self.peers.get_mut(&node) else {
                return;
            };
            peer.last_seen_unix_ms = now_ms;
            match peer.ping_in_flight.take() {
                Some((sent_nonce, sent_ms)) if sent_nonce == nonce => {
                    let sample = u32::try_from(now_ms.saturating_sub(sent_ms)).unwrap_or(u32::MAX);
                    let smoothed = match peer.rtt_ms {
                        None => sample,
                        Some(old) => ((3 * u64::from(old) + u64::from(sample)) / 4) as u32,
                    };
                    peer.rtt_ms = Some(smoothed);
                    Some(smoothed)
                }
                _ => None,
            }
        };
        if let Some(rtt_ms) = rtt {
            tracing::debug!(node = %node, rtt_ms, "rtt updated");
            let _ = self
                .events
                .send(OverlayEvent::PeerUpdated { node, rtt_ms })
                .await;
            if let Some(peer) = self.peers.get(&node) {
                self.shared.update_peer(peer_info(peer));
            }
        }
    }

    async fn handle_frame(&mut self, from: NodeId, frame: Frame) {
        match frame {
            Frame::Presence {
                status: _,
                activity,
            } => {
                if let Some(name) = activity {
                    let info = {
                        let Some(peer) = self.peers.get_mut(&from) else {
                            return;
                        };
                        peer.display_name = name;
                        peer_info(peer)
                    };
                    self.shared.update_peer(info);
                    tracing::debug!(node = %from, "peer presence received");
                }
            }
            Frame::BlobOffer { blob, meta } => {
                if let Some(request) = self.blobs.on_offer(from, blob, &meta)
                    && let Err(e) = self.send_frame(&from, request).await
                {
                    tracing::debug!(node = %from, error = %e, "failed to answer BlobOffer");
                }
            }
            Frame::BlobRequest { blob, offset, len } => {
                let frames = self.blobs.on_request(from, blob, offset, len);
                if frames.is_empty() {
                    tracing::debug!(node = %from, blob = %blob, "BlobRequest we cannot serve");
                    return;
                }
                let covers_end = matches!(frames.last(), Some(Frame::BlobChunk { eof: true, .. }));
                for chunk in frames {
                    if let Err(e) = self.send_frame(&from, chunk).await {
                        tracing::warn!(node = %from, error = %e, "failed to send BlobChunk");
                        return;
                    }
                    // 1 ms pause between chunks (docs/OVERLAY-CLIENT.md §1.5).
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                if covers_end {
                    self.blobs.finish_outgoing(from, blob);
                    if let Some(next) = self.blobs.pop_queued(from)
                        && let Err(e) = self.send_frame(&from, next).await
                    {
                        tracing::debug!(node = %from, error = %e, "failed to start queued blob");
                    }
                }
            }
            Frame::BlobChunk {
                blob,
                offset,
                data,
                eof,
            } => {
                let outcome = self.blobs.on_chunk(from, blob, offset, data.clone(), eof);
                if !eof {
                    let _ = self
                        .events
                        .send(OverlayEvent::BlobChunk {
                            from,
                            blob,
                            offset,
                            data,
                            eof: false,
                        })
                        .await;
                } else if outcome.verified {
                    tracing::info!(node = %from, blob = %blob, "blob transfer complete");
                    let _ = self
                        .events
                        .send(OverlayEvent::BlobChunk {
                            from,
                            blob,
                            offset,
                            data,
                            eof: true,
                        })
                        .await;
                }
            }
            other => {
                let _ = self
                    .events
                    .send(OverlayEvent::Frame { from, frame: other })
                    .await;
            }
        }
    }

    async fn send_frame(&mut self, to: &NodeId, frame: Frame) -> Result<(), OverlayError> {
        let Some(peer) = self.peers.get_mut(to) else {
            return Err(OverlayError::UnknownPeer(*to));
        };
        if !peer.is_up() {
            peer.queue_frame(frame);
            return Ok(());
        }
        let res = transmit_frame(peer, &self.socket, self.net_id, self.our_vip, &frame).await;
        match res {
            Ok(()) => Ok(()),
            Err(OverlayError::Crypto(e)) => {
                tracing::error!(node = %to, error = %e, "crypto failure, dropping peer session");
                self.remove_peer(*to, DownReason::Error).await;
                Err(OverlayError::Crypto(e))
            }
            Err(e) => {
                tracing::warn!(node = %to, error = %e, "frame send failed");
                Err(e)
            }
        }
    }

    async fn broadcast_frame(&mut self, frame: Frame) -> usize {
        let mut sent = 0;
        for node in self.peers.up_nodes() {
            if self.send_frame(&node, frame.clone()).await.is_ok() {
                sent += 1;
            }
        }
        sent
    }

    async fn send_blob(
        &mut self,
        to: &NodeId,
        blob: BlobId,
        bytes: Vec<u8>,
    ) -> Result<(), OverlayError> {
        if self.peers.get(to).is_none() {
            return Err(OverlayError::UnknownPeer(*to));
        }
        match self.blobs.start_outgoing(*to, blob, bytes)? {
            OfferStart::OfferNow(offer) => self.send_frame(to, offer).await?,
            OfferStart::Queued => {}
        }
        Ok(())
    }

    async fn broadcast_blob(&mut self, blob: BlobId, bytes: Vec<u8>) -> usize {
        let mut sent = 0;
        for node in self.peers.up_nodes() {
            if self.send_blob(&node, blob, bytes.clone()).await.is_ok() {
                sent += 1;
            }
        }
        sent
    }

    async fn connect_endpoint(&mut self, addr: SocketAddr) -> Result<(), OverlayError> {
        self.manual_endpoints.insert(addr);
        self.send_hello_to(addr).await
    }

    async fn send_hello_to(&self, addr: SocketAddr) -> Result<(), OverlayError> {
        let body = discovery::hello_body(
            self.our_node.as_bytes(),
            self.our_vip,
            &self.cfg.display_name,
        );
        self.send_packet(
            PacketKind::Hello,
            &body,
            VirtualIp::from_bytes([0; 4]),
            addr,
        )
        .await
    }

    async fn send_packet(
        &self,
        kind: PacketKind,
        body: &[u8],
        dst_vip: VirtualIp,
        addr: SocketAddr,
    ) -> Result<(), OverlayError> {
        let header = OverlayHeader::new(kind, self.net_id, self.our_vip, dst_vip);
        let header_arr = header.encode(u16::try_from(body.len()).unwrap_or(u16::MAX));
        let mut pkt = Vec::with_capacity(OVERLAY_HEADER_LEN + body.len());
        pkt.extend_from_slice(&header_arr);
        pkt.extend_from_slice(body);
        self.socket.send_to(&pkt, addr).await?;
        Ok(())
    }

    async fn maybe_start_handshake(&mut self, node: NodeId) {
        if self.our_node >= node {
            tracing::trace!(node = %node, "larger node id; waiting for the peer's handshake");
            return;
        }
        let attempt = match self.peers.get_mut(&node) {
            Some(peer) if peer.session.state == SessionState::Connecting => {
                let started = peer
                    .session
                    .start_initiator(&self.identity, &self.net_id, &node);
                Some((started, peer.endpoint, peer.vip))
            }
            _ => None,
        };
        let Some((started, endpoint, vip)) = attempt else {
            return;
        };
        match started {
            Ok(msg1) => {
                tracing::debug!(node = %node, addr = %endpoint, "initiating Noise IK handshake");
                if let Err(e) = self
                    .send_packet(PacketKind::Noise, &msg1, vip, endpoint)
                    .await
                {
                    tracing::debug!(node = %node, error = %e, "failed to send handshake message 1");
                }
            }
            Err(e) => {
                tracing::warn!(node = %node, error = %e, "failed to start handshake");
                if let Some(peer) = self.peers.get_mut(&node) {
                    peer.session.reset();
                }
            }
        }
    }

    fn note_vip_collision(&mut self, node: NodeId, vip: VirtualIp) {
        if vip != self.our_vip {
            return;
        }
        if self.our_node < node {
            // The smaller node keeps the address; the peer must move.
            tracing::debug!(node = %node, "vip collision; we are the smaller node, keeping ours");
            return;
        }
        let occupied = self.peers.occupied_vips();
        let mut bytes = self.our_vip.to_bytes();
        for _ in 0..256 {
            bytes[3] = bytes[3].wrapping_add(1);
            if !occupied.contains(&bytes) {
                let candidate = VirtualIp::from_bytes(bytes);
                tracing::warn!(vip = %candidate, "vip collision resolved by bumping our address");
                self.our_vip = candidate;
                self.shared.set_vip(candidate);
                return;
            }
        }
        tracing::error!("vip collision could not be resolved");
    }

    async fn tick(&mut self) {
        let now = Instant::now();
        let now_ms = rustcord_proto::now_unix_ms();
        let up = self.peers.up_count();
        if discovery::discovery_due(self.last_discovery, now, up) {
            self.last_discovery = now;
            self.run_discovery().await;
        }
        self.retransmit_handshakes(now).await;
        self.keepalive_and_timeouts(now_ms).await;
        self.reassembler.sweep(now);
        self.pending_noise.retain(|_, queue| {
            queue.retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(10));
            !queue.is_empty()
        });
        self.retry_blob_offers(now_ms).await;
        self.sync_shared_peers();
    }

    async fn run_discovery(&mut self) {
        tracing::debug!(up_peers = self.peers.up_count(), "discovery round");
        if self.cfg.enable_multicast {
            let addr = discovery::multicast_endpoint();
            if let Err(e) = self.send_hello_to(addr).await {
                tracing::debug!(error = %e, "multicast HELLO failed (best effort)");
            }
        }
        let targets: Vec<SocketAddr> = self
            .cfg
            .bootstrap
            .iter()
            .copied()
            .chain(self.manual_endpoints.iter().copied())
            .collect();
        for addr in targets {
            if let Err(e) = self.send_hello_to(addr).await {
                tracing::debug!(addr = %addr, error = %e, "bootstrap HELLO failed");
            }
        }
    }

    async fn retransmit_handshakes(&mut self, now: Instant) {
        let due: Vec<(NodeId, SocketAddr, VirtualIp, Vec<u8>)> = {
            let mut out = Vec::new();
            for peer in self.peers.entries_mut() {
                if let Some(msg) = peer.session.retransmit(now) {
                    out.push((peer.node, peer.endpoint, peer.vip, msg));
                }
            }
            out
        };
        for (node, endpoint, vip, msg) in due {
            tracing::debug!(node = %node, "retransmitting handshake message");
            if let Err(e) = self
                .send_packet(PacketKind::Noise, &msg, vip, endpoint)
                .await
            {
                tracing::debug!(node = %node, error = %e, "handshake retransmit failed");
            }
        }
    }

    async fn keepalive_and_timeouts(&mut self, now_ms: i64) {
        let keepalive_ms = crate::peer::KEEPALIVE.as_millis() as i64;
        let timeout_ms = self.cfg.session_timeout.as_millis() as i64;
        let mut down: Vec<(NodeId, DownReason)> = Vec::new();
        let mut pings: Vec<(NodeId, SocketAddr, VirtualIp, u64)> = Vec::new();
        for peer in self.peers.entries_mut() {
            if !peer.is_up() {
                continue;
            }
            if now_ms - peer.last_seen_unix_ms > timeout_ms {
                down.push((peer.node, DownReason::Timeout));
                continue;
            }
            if peer.ping_in_flight.is_none() && now_ms - peer.last_ping_unix_ms >= keepalive_ms {
                let nonce = rand::rng().random::<u64>();
                peer.last_ping_unix_ms = now_ms;
                peer.ping_in_flight = Some((nonce, now_ms));
                pings.push((peer.node, peer.endpoint, peer.vip, nonce));
            }
        }
        for (node, endpoint, vip, nonce) in pings {
            if let Err(e) = self
                .send_packet(PacketKind::Ping, &nonce.to_le_bytes(), vip, endpoint)
                .await
            {
                tracing::debug!(node = %node, error = %e, "keepalive ping failed");
            }
        }
        for (node, reason) in down {
            self.remove_peer(node, reason).await;
        }
    }

    async fn retry_blob_offers(&mut self, now_ms: i64) {
        let due = self.blobs.retries_due(now_ms);
        for (node, blob) in due {
            if let Some(frame) = self.blobs.reoffer_frame(node, blob)
                && let Err(e) = self.send_frame(&node, frame).await
            {
                tracing::debug!(node = %node, blob = %blob, error = %e, "blob re-offer failed");
            }
        }
    }

    fn sync_shared_peers(&mut self) {
        let infos: Vec<PeerInfo> = {
            let mut out = Vec::new();
            for peer in self.peers.entries_mut() {
                out.push(peer_info(peer));
            }
            out
        };
        for info in infos {
            self.shared.update_peer(info);
        }
    }
}

/// Sends each frame to `node`, dropping the peer on crypto failure.
async fn drop_frames_guarded(core: &mut Core, node: NodeId, frames: Vec<Frame>) {
    for frame in frames {
        let res = {
            let Some(peer) = core.peers.get_mut(&node) else {
                return;
            };
            transmit_frame(peer, &core.socket, core.net_id, core.our_vip, &frame).await
        };
        if let Err(e) = res {
            tracing::warn!(node = %node, error = %e, "failed to flush frame");
            if matches!(e, OverlayError::Crypto(_)) {
                core.remove_peer(node, DownReason::Error).await;
                return;
            }
        }
    }
}

/// Fragments and transmits one application frame as sealed DATA records
/// (`docs/PROTOCOL.md` §2). Free function so it can run with only the peer
/// entry and the socket borrowed.
async fn transmit_frame(
    peer: &mut PeerEntry,
    socket: &tokio::net::UdpSocket,
    net_id: rustcord_proto::NetworkId,
    our_vip: VirtualIp,
    frame: &Frame,
) -> Result<(), OverlayError> {
    let plaintext = frame.encode()?;
    if plaintext.len() > MAX_FRAME {
        return Err(OverlayError::FrameTooLarge {
            size: plaintext.len(),
            max: MAX_FRAME,
        });
    }
    let chunks = packet::fragment(&plaintext)?;
    let frag_count = u16::try_from(chunks.len()).unwrap_or(1);
    let msg_seq = peer.msg_seq;
    peer.msg_seq = peer.msg_seq.wrapping_add(1);
    let Some(transport) = peer.session.transport.as_mut() else {
        return Err(OverlayError::Crypto(
            rustcord_crypto::CryptoError::KeysMissing,
        ));
    };
    for (idx, chunk) in chunks.iter().enumerate() {
        let frag_index = u16::try_from(idx).unwrap_or(0);
        let record_len = chunk.len() + TAG_LEN + COUNTER_LEN;
        let body_len = DATA_BODY_PREFIX + record_len;
        let header = OverlayHeader::new(PacketKind::Data, net_id, our_vip, peer.vip);
        let header_arr = header.encode(u16::try_from(body_len).unwrap_or(u16::MAX));
        let aad = packet::data_aad(&header_arr, &net_id, msg_seq, frag_index, frag_count);
        let record = transport.seal(&aad, chunk)?;
        let body = packet::encode_data_body(msg_seq, frag_index, frag_count, &record);
        debug_assert_eq!(body.len(), body_len);
        let mut pkt = Vec::with_capacity(OVERLAY_HEADER_LEN + body.len());
        pkt.extend_from_slice(&header_arr);
        pkt.extend_from_slice(&body);
        socket.send_to(&pkt, peer.endpoint).await?;
    }
    Ok(())
}

/// Prefers the header `src_vip` unless it is the unspecified address.
fn effective_vip(src: VirtualIp, hint: VirtualIp) -> VirtualIp {
    if src.to_bytes() == [0; 4] { hint } else { src }
}
