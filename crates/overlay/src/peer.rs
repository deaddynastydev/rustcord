//! Peer table: node, endpoint, and VIP routing maps (`docs/OVERLAY-CLIENT.md`
//! §1.4 demultiplexer).

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::time::Duration;

use rustcord_proto::{Frame, NodeId, VirtualIp};

use crate::session::Session;

/// Outbound frames buffered per peer while its session is still handshaking
/// (`docs/OVERLAY-CLIENT.md` §1.4: up to 32, drop oldest).
pub(crate) const PENDING_QUEUE_MAX: usize = 32;

/// One peer's mutable state.
#[derive(Debug)]
pub(crate) struct PeerEntry {
    /// Peer node id.
    pub(crate) node: NodeId,
    /// Last observed UDP endpoint.
    pub(crate) endpoint: SocketAddr,
    /// Advertised overlay address.
    pub(crate) vip: VirtualIp,
    /// Display name from `HELLO`/`HELLO_ACK`, also updated by
    /// `Frame::Presence`.
    pub(crate) display_name: String,
    /// Noise session state machine.
    pub(crate) session: Session,
    /// Frames queued while handshaking.
    pub(crate) pending: VecDeque<Frame>,
    /// Unix milliseconds of the last packet received from this peer.
    pub(crate) last_seen_unix_ms: i64,
    /// Smoothed keepalive RTT estimate in milliseconds.
    pub(crate) rtt_ms: Option<u32>,
    /// True when frames flow through the relay (relay MVP: always false).
    pub(crate) via_relay: bool,
    /// Wire keepalive: nonce and unix-ms send time of the pending ping.
    pub(crate) ping_in_flight: Option<(u64, i64)>,
    /// Unix milliseconds of the last wire ping we sent.
    pub(crate) last_ping_unix_ms: i64,
    /// Outgoing message-sequence counter for DATA fragmentation.
    pub(crate) msg_seq: u32,
}

impl PeerEntry {
    pub(crate) fn new(node: NodeId, endpoint: SocketAddr, vip: VirtualIp) -> Self {
        Self {
            node,
            endpoint,
            vip,
            display_name: String::new(),
            session: Session::new(),
            pending: VecDeque::new(),
            last_seen_unix_ms: rustcord_proto::now_unix_ms(),
            rtt_ms: None,
            via_relay: false,
            ping_in_flight: None,
            last_ping_unix_ms: rustcord_proto::now_unix_ms(),
            msg_seq: 0,
        }
    }

    /// True when the session has transport keys.
    pub(crate) fn is_up(&self) -> bool {
        self.session.state == crate::session::SessionState::Up
    }

    /// Queues a frame while handshaking, dropping the oldest past the cap
    /// (`docs/OVERLAY-CLIENT.md` §1.4) with a log line.
    pub(crate) fn queue_frame(&mut self, frame: Frame) {
        if self.pending.len() >= PENDING_QUEUE_MAX {
            self.pending.pop_front();
            tracing::warn!(node = %self.node, "pending frame queue overflow, dropped oldest");
        }
        self.pending.push_back(frame);
    }
}

/// Routing tables for all known peers.
#[derive(Debug, Default)]
pub(crate) struct PeerTable {
    node: HashMap<NodeId, PeerEntry>,
    endpoint: HashMap<SocketAddr, NodeId>,
    vip: HashMap<[u8; 4], NodeId>,
}

impl PeerTable {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Looks a peer up by node id.
    pub(crate) fn get(&self, node: &NodeId) -> Option<&PeerEntry> {
        self.node.get(node)
    }

    /// Looks a peer up by node id for mutation.
    pub(crate) fn get_mut(&mut self, node: &NodeId) -> Option<&mut PeerEntry> {
        self.node.get_mut(node)
    }

    /// Resolves the node id for an endpoint observed in a packet.
    pub(crate) fn endpoint_node(&self, addr: SocketAddr) -> Option<NodeId> {
        self.endpoint.get(&addr).copied()
    }

    /// Resolves the node id for a header `src_vip`.
    pub(crate) fn vip_node(&self, vip: VirtualIp) -> Option<NodeId> {
        self.vip.get(vip.as_bytes()).copied()
    }

    /// All known node ids.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.node.keys().copied().collect::<Vec<_>>().into_iter()
    }

    /// Number of peers whose session is up.
    pub(crate) fn up_count(&self) -> usize {
        self.node.values().filter(|p| p.is_up()).count()
    }

    /// Node ids of every up peer.
    pub(crate) fn up_nodes(&self) -> Vec<NodeId> {
        self.node
            .values()
            .filter(|p| p.is_up())
            .map(|p| p.node)
            .collect()
    }

    /// Iterates entries for maintenance sweeps.
    pub(crate) fn entries_mut(&mut self) -> impl Iterator<Item = &mut PeerEntry> {
        self.node.values_mut()
    }

    /// Collects every currently occupied VIP (for collision resolution).
    pub(crate) fn occupied_vips(&self) -> HashSet<[u8; 4]> {
        self.node.values().map(|p| p.vip.to_bytes()).collect()
    }

    /// Inserts or updates the peer seen at `endpoint` advertising `vip`,
    /// maintaining the endpoint/VIP routing maps. Returns the entry for
    /// further mutation.
    pub(crate) fn ensure(
        &mut self,
        node: NodeId,
        endpoint: SocketAddr,
        vip: VirtualIp,
    ) -> &mut PeerEntry {
        if let Some(entry) = self.node.get(&node) {
            let (old_endpoint, old_vip) = (entry.endpoint, entry.vip);
            if old_endpoint != endpoint
                && self.endpoint.get(&old_endpoint).is_some_and(|n| *n == node)
            {
                self.endpoint.remove(&old_endpoint);
            }
            if old_vip != vip {
                self.vip.remove(old_vip.as_bytes());
            }
        }
        self.endpoint.insert(endpoint, node);
        self.vip.insert(vip.to_bytes(), node);
        let entry = self
            .node
            .entry(node)
            .or_insert_with(|| PeerEntry::new(node, endpoint, vip));
        // The routing maps above now point at the new endpoint/vip; keep the
        // entry itself consistent with them.
        entry.endpoint = endpoint;
        entry.vip = vip;
        entry
    }

    /// Removes a peer and its routing entries; returns the removed entry.
    pub(crate) fn remove(&mut self, node: &NodeId) -> Option<PeerEntry> {
        let removed = self.node.remove(node)?;
        if self
            .endpoint
            .get(&removed.endpoint)
            .is_some_and(|n| *n == *node)
        {
            self.endpoint.remove(&removed.endpoint);
        }
        if self
            .vip
            .get(removed.vip.as_bytes())
            .is_some_and(|n| *n == *node)
        {
            self.vip.remove(removed.vip.as_bytes());
        }
        Some(removed)
    }

    /// Resolves the node id for an arriving packet: endpoint first, then the
    /// header `src_vip` (`docs/OVERLAY-CLIENT.md` §1.4).
    pub(crate) fn route(&self, addr: SocketAddr, src_vip: VirtualIp) -> Option<NodeId> {
        self.endpoint_node(addr).or_else(|| self.vip_node(src_vip))
    }
}

/// Keepalive interval re-exported for the core loop.
pub(crate) const KEEPALIVE: Duration = Duration::from_secs(rustcord_proto::KEEPALIVE_SECS);
