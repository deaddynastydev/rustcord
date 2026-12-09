//! [`Client`] implementation: the public API, the overlay event pump, and
//! the blob download pipeline.

use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustcord_crypto::{Identity, random_network_secret};
use rustcord_overlay::{Overlay, OverlayConfig, OverlayEvent, OverlayHandle, PeerSnapshot};
use rustcord_proto::{
    BlobId, BlobKind, BlobMeta, ChannelId, ChannelInfo, ChannelKind, Frame, GuildId, Invite,
    MemberInfo, Message, MessageId, NodeId, PresenceStatus, SESSION_TIMEOUT_SECS, VirtualIp,
    derive_network_id, hex_encode, now_unix_ms,
};
use rustcord_store::Store;
use rustcord_voice::{AudioEngine, ulaw};
use rustcord_vpn as vpn;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::config::ClientConfig;
use crate::error::ClientError;
use crate::sniff;
use crate::state::{self, State};

/// Maximum attachment size: 25 MiB.
const MAX_BLOB_BYTES: usize = 25 * 1024 * 1024;
/// Typing indicator time-to-live in milliseconds.
const TYPING_TTL_MS: i64 = 6_000;
/// Overlay event channel capacity.
const OVERLAY_CHANNEL: usize = 512;
/// Search result cap.
const SEARCH_LIMIT: usize = 100;
/// Grace period when awaiting a clean pump shutdown before aborting it.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Events emitted by the client (`docs/OVERLAY-CLIENT.md` Р’В§2.2).
#[derive(Debug, Clone)]
pub enum ClientEvent {
    /// The client finished starting up.
    Ready {
        /// This node's overlay address.
        vip: VirtualIp,
        /// An invite URI for the network.
        invite: String,
    },
    /// A peer joined the guild.
    PeerUp {
        /// Member snapshot for the peer.
        peer: MemberInfo,
    },
    /// A peer left the overlay.
    PeerDown {
        /// Peer node id.
        node: NodeId,
    },
    /// A message was stored in a channel (local or remote).
    Message {
        /// The stored message.
        message: Message,
        /// Channel it belongs to.
        channel: ChannelId,
    },
    /// A message body changed.
    MessageUpdated {
        /// The updated message.
        message: Message,
        /// Channel it belongs to.
        channel: ChannelId,
    },
    /// A message was deleted (tombstoned).
    MessageDeleted {
        /// Deleted message id.
        id: MessageId,
        /// Channel it belonged to.
        channel: ChannelId,
    },
    /// A remote peer is typing in a channel.
    Typing {
        /// Typing node.
        node: NodeId,
        /// Channel being typed in.
        channel: ChannelId,
        /// Expiry of the indicator in unix milliseconds.
        until_ms: i64,
    },
    /// An incoming call is ringing.
    IncomingCall {
        /// Caller.
        peer: NodeId,
    },
    /// A call became active and audio is flowing.
    CallActive {
        /// Remote peer.
        peer: NodeId,
    },
    /// A call ended (hangup, decline, or peer timeout).
    CallEnded {
        /// Remote peer.
        peer: NodeId,
    },
    /// A downloaded attachment finished and was verified.
    AttachmentReady {
        /// Blob metadata.
        meta: BlobMeta,
        /// Path of the verified blob file.
        path: PathBuf,
    },
    /// A background failure that could not be returned to a caller.
    Error {
        /// What operation failed.
        context: String,
        /// Failure description.
        message: String,
    },
}

/// State shared between the client handle and its event pump.
pub(crate) struct Inner {
    pub identity: Arc<Identity>,
    pub store: Arc<Store>,
    pub overlay: OverlayHandle,
    pub events: mpsc::Sender<ClientEvent>,
    pub state: State,
    pub blobs_dir: PathBuf,
    pub secret: [u8; 32],
    pub shutdown_tx: watch::Sender<bool>,
    pub tasks: Mutex<Vec<JoinHandle<()>>>,
    /// The optional TUN tunnel: writer plus the reader task.
    pub vpn: tokio::sync::Mutex<Option<VpnHandle>>,
    /// The active call, if any.
    pub call: tokio::sync::Mutex<Option<ActiveCall>>,
}

/// A running TUN tunnel.
pub(crate) struct VpnHandle {
    writer: vpn::TunWriter,
    reader_task: JoinHandle<()>,
}

/// Call lifecycle exposed to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallStatus {
    /// No call.
    Idle,
    /// An outgoing call is ringing.
    Ringing,
    /// An incoming call is waiting for an answer.
    Incoming,
    /// Audio is flowing.
    Active,
}

/// Snapshot of the current call.
#[derive(Debug, Clone, Copy)]
pub struct CallSnapshot {
    /// Remote peer.
    pub peer: NodeId,
    /// Current state.
    pub status: CallStatus,
    /// Microphone muted.
    pub muted: bool,
}

/// Signaling messages carried inside `Frame::CallSignal`.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
enum CallSignal {
    Ring,
    Accept,
    Decline,
    Hangup,
    Busy,
}

/// The single active call.
pub(crate) struct ActiveCall {
    peer: NodeId,
    session: [u8; 16],
    status: CallStatus,
    muted: bool,
    audio: Option<AudioEngine>,
    task: Option<JoinHandle<()>>,
}

fn call_snapshot(call: &ActiveCall) -> CallSnapshot {
    CallSnapshot {
        peer: call.peer,
        status: call.status,
        muted: call.muted,
    }
}

fn call_payload(signal: CallSignal) -> Vec<u8> {
    postcard::to_allocvec(&signal).unwrap_or_default()
}

fn new_call_session() -> [u8; 16] {
    let secret = random_network_secret();
    let mut session = [0u8; 16];
    session.copy_from_slice(&secret[..16]);
    session
}

fn stop_call(call: ActiveCall) {
    if let Some(task) = call.task {
        task.abort();
    }
    drop(call.audio);
}

/// The Rustcord client: identity + store + overlay orchestration.
///
/// Cloneable; all handles share one backing store and overlay. Call
/// [`Client::shutdown`] and drop the last handle to close the store before
/// reopening the same data directory.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    /// Starts a client: loads or creates the identity, opens the store,
    /// ensures the guild and `general` channel exist, spawns the overlay and
    /// the event pump, and emits [`ClientEvent::Ready`].
    ///
    /// # Errors
    /// Fails when the data directory, identity file, store, or overlay
    /// cannot be set up.
    pub async fn start(
        cfg: ClientConfig,
        events: mpsc::Sender<ClientEvent>,
    ) -> Result<Client, ClientError> {
        let data_dir = cfg.data_dir.clone();
        std::fs::create_dir_all(&data_dir)?;
        let blobs_dir = data_dir.join("blobs");
        std::fs::create_dir_all(&blobs_dir)?;

        let identity_path = data_dir.join("identity.key");
        let identity = Arc::new(if identity_path.exists() {
            Identity::from_file(&identity_path)?
        } else {
            let fresh = Identity::generate();
            fresh.save(&identity_path)?;
            fresh
        });

        let secret = cfg.secret.unwrap_or_else(random_network_secret);
        let network_id = derive_network_id(&secret);
        let store = Arc::new(Store::open(data_dir.join("store.db"))?);
        let state = State::load(
            &store,
            network_id,
            cfg.display_name.clone(),
            identity.node_id(),
        )?;

        let bind = cfg.bind_addr();
        let overlay_cfg = OverlayConfig {
            secret,
            bind,
            display_name: cfg.display_name.clone(),
            // Loopback binds (tests) skip multicast discovery; bootstrap
            // unicast probing is enough there.
            enable_multicast: !bind.ip().is_loopback(),
            bootstrap: cfg.bootstrap,
            relay: None,
            session_timeout: Duration::from_secs(SESSION_TIMEOUT_SECS),
        };
        let (overlay_tx, overlay_rx) = mpsc::channel(OVERLAY_CHANNEL);
        let overlay = Overlay::start(overlay_cfg, Arc::clone(&identity), overlay_tx).await?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let inner = Arc::new(Inner {
            identity,
            store,
            overlay,
            events,
            state,
            blobs_dir,
            secret,
            shutdown_tx,
            tasks: Mutex::new(Vec::new()),
            vpn: tokio::sync::Mutex::new(None),
            call: tokio::sync::Mutex::new(None),
        });

        let pump = tokio::spawn(pump_loop(Arc::clone(&inner), overlay_rx, shutdown_rx));
        state::lock(&inner.tasks).push(pump);

        let client = Client { inner };
        let _ = client
            .inner
            .events
            .send(ClientEvent::Ready {
                vip: client.vip(),
                invite: client.invite(),
            })
            .await;
        Ok(client)
    }

    /// The local identity.
    #[must_use]
    pub fn identity(&self) -> &Identity {
        &self.inner.identity
    }

    /// This node's overlay address.
    #[must_use]
    pub fn vip(&self) -> VirtualIp {
        self.inner.overlay.vip()
    }

    /// The bound overlay UDP endpoint (port resolved even for `:0` binds).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.inner.overlay.local_addr()
    }

    /// Whether the TUN/VPN tunnel is currently active.
    pub async fn vpn_active(&self) -> bool {
        self.inner.vpn.lock().await.is_some()
    }

    /// Enables the TUN tunnel: creates the virtual adapter, forwards local IP
    /// packets to peers by destination address, and writes peer packets back
    /// into the interface.
    ///
    /// Requires administrator rights (wintun driver on Windows, `CAP_NET_ADMIN`
    /// on Linux).
    ///
    /// # Errors
    /// Returns [`ClientError::Vpn`] when the adapter cannot be created.
    pub async fn enable_vpn(&self) -> Result<(), ClientError> {
        let mut guard = self.inner.vpn.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let address = Ipv4Addr::from(self.vip().to_bytes());
        let config = vpn::VpnConfig {
            address,
            ..vpn::VpnConfig::default()
        };
        let device =
            vpn::TunDevice::open(&config).map_err(|err| ClientError::Vpn(err.to_string()))?;
        let buffer_size = device.buffer_size().max(2048);
        let (mut reader, writer) = device.split();
        let overlay = self.inner.overlay.clone();
        let reader_task = tokio::spawn(async move {
            let mut buffer = vec![0u8; buffer_size];
            loop {
                let read = match reader.recv(&mut buffer).await {
                    Ok(read) => read,
                    Err(err) => {
                        tracing::warn!(%err, "TUN reader stopped");
                        break;
                    }
                };
                let packet = vpn::payload(&buffer[..read]);
                let Some(destination) = vpn::dest_ip(packet) else {
                    continue;
                };
                let target = overlay
                    .peers()
                    .into_iter()
                    .find(|peer| Ipv4Addr::from(peer.vip.to_bytes()) == destination)
                    .map(|peer| peer.node);
                if let Some(node) = target {
                    let data = packet.to_vec();
                    if let Err(err) = overlay.send(node, Frame::IpPacket { data }).await {
                        tracing::debug!(%err, %destination, "TUN: overlay send failed");
                    }
                }
            }
        });
        *guard = Some(VpnHandle {
            writer,
            reader_task,
        });
        tracing::info!(%address, "VPN tunnel enabled");
        Ok(())
    }

    /// Stops the TUN tunnel if it is running.
    pub async fn disable_vpn(&self) {
        let mut guard = self.inner.vpn.lock().await;
        if let Some(handle) = guard.take() {
            handle.reader_task.abort();
            tracing::info!("VPN tunnel disabled");
        }
    }

    /// Starts an outgoing call. No-op when a call is already in progress.
    ///
    /// # Errors
    /// Returns [`ClientError::Audio`] when the microphone/speaker cannot open.
    pub async fn call(&self, peer: NodeId) -> Result<CallSnapshot, ClientError> {
        let mut guard = self.inner.call.lock().await;
        if let Some(call) = guard.as_ref() {
            return Ok(call_snapshot(call));
        }
        let session = new_call_session();
        *guard = Some(ActiveCall {
            peer,
            session,
            status: CallStatus::Ringing,
            muted: false,
            audio: None,
            task: None,
        });
        let _ = self
            .inner
            .overlay
            .send(
                peer,
                Frame::CallSignal {
                    session,
                    payload: call_payload(CallSignal::Ring),
                },
            )
            .await;
        let snapshot = guard.as_ref().map_or(
            CallSnapshot {
                peer,
                status: CallStatus::Ringing,
                muted: false,
            },
            call_snapshot,
        );
        drop(guard);
        Ok(snapshot)
    }

    /// Answers an incoming call.
    ///
    /// # Errors
    /// Returns [`ClientError::Audio`] when the microphone/speaker cannot open.
    pub async fn accept_call(&self) -> Result<(), ClientError> {
        let mut guard = self.inner.call.lock().await;
        let Some(call) = guard.as_mut() else {
            return Err(ClientError::Config("нет входящего звонка".to_owned()));
        };
        if call.status != CallStatus::Incoming && call.status != CallStatus::Ringing {
            return Ok(());
        }
        let (engine, task) = self.spawn_audio(call.peer, call.session, call.muted)?;
        call.audio = Some(engine);
        call.task = Some(task);
        call.status = CallStatus::Active;
        let peer = call.peer;
        let session = call.session;
        let _ = self
            .inner
            .overlay
            .send(
                peer,
                Frame::CallSignal {
                    session,
                    payload: call_payload(CallSignal::Accept),
                },
            )
            .await;
        drop(guard);
        let _ = self
            .inner
            .events
            .send(ClientEvent::CallActive { peer })
            .await;
        Ok(())
    }

    /// Declines an incoming call.
    pub async fn decline_call(&self) {
        let mut guard = self.inner.call.lock().await;
        let Some(call) = guard.take() else {
            return;
        };
        let peer = call.peer;
        let session = call.session;
        stop_call(call);
        drop(guard);
        let _ = self
            .inner
            .overlay
            .send(
                peer,
                Frame::CallSignal {
                    session,
                    payload: call_payload(CallSignal::Decline),
                },
            )
            .await;
        let _ = self
            .inner
            .events
            .send(ClientEvent::CallEnded { peer })
            .await;
    }

    /// Ends the active call.
    pub async fn hangup(&self) {
        let mut guard = self.inner.call.lock().await;
        let Some(call) = guard.take() else {
            return;
        };
        let peer = call.peer;
        let session = call.session;
        stop_call(call);
        drop(guard);
        let _ = self
            .inner
            .overlay
            .send(
                peer,
                Frame::CallSignal {
                    session,
                    payload: call_payload(CallSignal::Hangup),
                },
            )
            .await;
        let _ = self
            .inner
            .events
            .send(ClientEvent::CallEnded { peer })
            .await;
    }

    /// Snapshot of the current call for the UI.
    pub async fn call_snapshot(&self) -> Option<CallSnapshot> {
        self.inner.call.lock().await.as_ref().map(call_snapshot)
    }

    /// Mutes or unmutes the microphone; returns the new state.
    pub async fn set_call_muted(&self, muted: bool) -> bool {
        let mut guard = self.inner.call.lock().await;
        if let Some(call) = guard.as_mut() {
            if let Some(audio) = &call.audio {
                audio.set_muted(muted);
            }
            call.muted = muted;
            return muted;
        }
        false
    }

    fn spawn_audio(
        &self,
        peer: NodeId,
        session: [u8; 16],
        muted: bool,
    ) -> Result<(AudioEngine, JoinHandle<()>), ClientError> {
        start_audio(self.inner.as_ref(), peer, session, muted)
    }

    /// The guild id of this network (deterministic across nodes).
    #[must_use]
    pub fn guild_id(&self) -> GuildId {
        self.inner.state.guild.id
    }

    /// Builds an invite URI: `rustcord://<net>@<host>:<port>#<owner>?s=<secret>`.
    /// The host is the best-effort LAN address, `127.0.0.1` as fallback.
    #[must_use]
    pub fn invite(&self) -> String {
        let host = local_ip().map_or_else(|| "127.0.0.1".to_string(), |ip| ip.to_string());
        Invite {
            network_id: self.inner.state.network_id,
            network_secret: self.inner.secret,
            host,
            port: self.inner.overlay.local_addr().port(),
            owner: self.inner.identity.node_id(),
        }
        .to_uri()
    }

    /// Creates a message, stores it (idempotent by id), emits
    /// [`ClientEvent::Message`], and broadcasts it to the network.
    ///
    /// # Errors
    /// Fails when the message cannot be stored.
    pub async fn send_message(
        &self,
        channel: ChannelId,
        body: String,
        attachments: Vec<BlobId>,
    ) -> Result<Message, ClientError> {
        let mut message = Message::new(channel, self.inner.identity.node_id(), body);
        message.attachments = attachments;
        self.inner.store.insert_message(&message)?;
        self.inner.state.note_seen(message.id);
        let _ = self
            .inner
            .overlay
            .broadcast(Frame::SendMessage {
                channel,
                message: message.clone(),
            })
            .await;
        let _ = self
            .inner
            .events
            .send(ClientEvent::Message {
                message: message.clone(),
                channel,
            })
            .await;
        Ok(message)
    }

    /// Validates and stores an attachment, then offers it to the network.
    ///
    /// Image mimes (`image/*`) are decoded with the `image` crate to
    /// validate the bytes and capture pixel dimensions; a decode failure is
    /// an error. The blob file lands at `<blobs>/<hex>` (written to a temp
    /// file first), metadata goes to the store, and the bytes are offered to
    /// all currently-up peers. No event is emitted for a local attach.
    ///
    /// # Errors
    /// Fails when the blob exceeds 25 MiB, an image does not decode, or the
    /// store/blob file cannot be written.
    pub async fn attach_bytes(
        &self,
        name: String,
        mime: String,
        bytes: Vec<u8>,
    ) -> Result<BlobMeta, ClientError> {
        if bytes.len() > MAX_BLOB_BYTES {
            return Err(ClientError::TooLarge);
        }
        let (width, height, kind) = if mime.starts_with("image/") {
            let img = image::load_from_memory(&bytes)
                .map_err(|err| ClientError::Image(err.to_string()))?;
            let kind = if mime == "image/gif" {
                BlobKind::Gif
            } else {
                BlobKind::Image
            };
            (img.width(), img.height(), kind)
        } else {
            (0, 0, BlobKind::File)
        };

        let id = BlobId::from_bytes(*blake3::hash(&bytes).as_bytes());
        let meta = BlobMeta {
            id,
            name,
            mime,
            size: bytes.len() as u64,
            width,
            height,
            kind,
            duration_ms: None,
        };
        self.inner.store.insert_blob(&meta)?;
        self.inner.state.cache_meta(meta.clone());
        self.write_blob_file(&id, &bytes)?;
        let _ = self.inner.overlay.broadcast_blob(id, &bytes).await;
        Ok(meta)
    }

    /// Broadcasts a typing indicator for `channel`, active for a few
    /// seconds. Local typing emits no event.
    pub async fn send_typing(&self, channel: ChannelId) {
        let until_unix_ms = now_unix_ms() + TYPING_TTL_MS;
        let _ = self
            .inner
            .overlay
            .broadcast(Frame::Typing {
                channel,
                until_unix_ms,
            })
            .await;
    }

    /// Edits a message body locally and broadcasts the edit.
    ///
    /// # Errors
    /// Fails when the message is unknown or the store rejects the update.
    pub async fn edit_message(
        &self,
        channel: ChannelId,
        id: MessageId,
        body: String,
    ) -> Result<(), ClientError> {
        self.inner.store.edit_message(&channel, &id, &body)?;
        let Some(updated) = load_message(&self.inner, channel, id)? else {
            return Err(ClientError::NotFound);
        };
        let _ = self
            .inner
            .overlay
            .broadcast(Frame::EditMessage {
                channel,
                message_id: id,
                body,
            })
            .await;
        let _ = self
            .inner
            .events
            .send(ClientEvent::MessageUpdated {
                message: updated,
                channel,
            })
            .await;
        Ok(())
    }

    /// Tombstones a message locally and broadcasts the deletion.
    ///
    /// # Errors
    /// Fails when the message is unknown or the store rejects the deletion.
    pub async fn delete_message(
        &self,
        channel: ChannelId,
        id: MessageId,
    ) -> Result<(), ClientError> {
        self.inner.store.delete_message(&channel, &id)?;
        let _ = self
            .inner
            .overlay
            .broadcast(Frame::DeleteMessage {
                channel,
                message_id: id,
            })
            .await;
        let _ = self
            .inner
            .events
            .send(ClientEvent::MessageDeleted { id, channel })
            .await;
        Ok(())
    }

    /// Loads a channel's history: the `limit` newest messages at or before
    /// `before`, in chronological order.
    ///
    /// # Errors
    /// Fails when the store cannot be read.
    pub async fn history(
        &self,
        channel: ChannelId,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Message>, ClientError> {
        Ok(self.inner.store.messages(&channel, before, limit)?)
    }

    /// Case-insensitive substring search over a channel, newest first.
    ///
    /// # Errors
    /// Fails when the store cannot be read.
    pub async fn search(&self, channel: ChannelId, q: &str) -> Result<Vec<Message>, ClientError> {
        Ok(self.inner.store.search(&channel, q, SEARCH_LIMIT)?)
    }

    /// The known channels of the guild.
    #[must_use]
    pub async fn channels(&self) -> Vec<ChannelInfo> {
        self.inner.state.channel_list()
    }

    /// Creates a text channel with a deterministic id
    /// (`blake3(network_id || "channel:" || name)`), persists it, broadcasts
    /// a guild sync, and returns its info. Creating an existing name is
    /// idempotent.
    ///
    /// # Errors
    /// Fails on an empty name or a persistence error.
    pub async fn create_channel(&self, name: String) -> Result<ChannelInfo, ClientError> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(ClientError::Config(
                "channel name must not be empty".to_string(),
            ));
        }
        if let Some(existing) = self
            .inner
            .state
            .channel_list()
            .into_iter()
            .find(|c| c.name == name)
        {
            return Ok(existing);
        }
        let id = ChannelId::from_bytes(state::derived_id(
            &self.inner.state.network_id,
            format!("channel:{name}").as_bytes(),
        ));
        let info = ChannelInfo {
            id,
            guild: Some(self.inner.state.guild.id),
            name,
            kind: ChannelKind::Text,
            topic: None,
        };
        self.inner.state.merge_channel(info.clone());
        self.inner.state.save_channels(&self.inner.store)?;
        let _ = self
            .inner
            .overlay
            .broadcast(guild_sync_frame(&self.inner))
            .await;
        Ok(info)
    }

    /// Updates the local presence and broadcasts it to the network.
    pub async fn set_presence(&self, status: PresenceStatus) {
        *state::lock(&self.inner.state.status) = status;
        let _ = self
            .inner
            .overlay
            .broadcast(Frame::Presence {
                status,
                activity: Some(self.inner.state.display_name.clone()),
            })
            .await;
    }

    /// Snapshot of the currently known overlay peers.
    #[must_use]
    pub async fn peers(&self) -> Vec<PeerSnapshot> {
        self.inner.overlay.peers()
    }

    /// The blob file path when the blob has been fully received (or sent).
    #[must_use]
    pub fn blob_path(&self, id: &BlobId) -> Option<PathBuf> {
        let path = self.inner.blobs_dir.join(hex_encode(id.as_bytes()));
        path.is_file().then_some(path)
    }

    /// Stops the overlay, waits for the event pump to exit (so the store is
    /// closed cleanly), and aborts it on timeout. Drop the last
    /// [`Client`] handle afterwards to release the store file.
    pub async fn shutdown(&self) {
        let _ = self.inner.shutdown_tx.send(true);
        self.inner.overlay.shutdown().await;
        let tasks = std::mem::take(&mut *state::lock(&self.inner.tasks));
        for mut handle in tasks {
            let _ = tokio::time::timeout(SHUTDOWN_GRACE, &mut handle).await;
            handle.abort();
        }
    }

    /// Writes blob bytes to `<blobs>/<hex>` via a temp file + rename
    /// (Windows-safe: an existing destination is removed first).
    fn write_blob_file(&self, id: &BlobId, bytes: &[u8]) -> Result<PathBuf, ClientError> {
        let path = self.inner.blobs_dir.join(hex_encode(id.as_bytes()));
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        let tmp = self.inner.blobs_dir.join(format!(
            "{}.tmp-{}",
            hex_encode(id.as_bytes()),
            now_unix_ms()
        ));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    }
}

/// Best-effort LAN address: `connect(8.8.8.8:80)` picks a route without
/// sending packets; `local_addr` then reports the chosen source address.
fn local_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    socket.local_addr().ok().map(|addr| addr.ip())
}

/// Loads one message by id by scanning the channel (the store indexes by
/// timestamp, not id).
fn load_message(
    inner: &Inner,
    channel: ChannelId,
    id: MessageId,
) -> Result<Option<Message>, ClientError> {
    let messages = inner.store.messages(&channel, None, usize::MAX)?;
    Ok(messages.into_iter().find(|message| message.id == id))
}

/// Merges a remote `GuildSync` payload: unknown channels are added (names
/// of known channels are never overwritten) and members are upserted.
fn merge_guild_sync(
    inner: &Inner,
    channels: Vec<ChannelInfo>,
    members: Vec<MemberInfo>,
) -> Result<(), ClientError> {
    let mut changed = false;
    for channel in channels {
        changed |= inner.state.merge_channel(channel);
    }
    if changed {
        inner.state.save_channels(&inner.store)?;
    }
    for member in members {
        let _ = inner.store.upsert_peer(&member);
    }
    Ok(())
}

/// Builds the current guild state frame (guild + channels + members).
fn guild_sync_frame(inner: &Inner) -> Frame {
    let mut members = vec![self_member(inner)];
    members.extend(inner.store.peers().unwrap_or_default());
    Frame::GuildSync {
        guild: inner.state.guild.clone(),
        channels: inner.state.channel_list(),
        members,
    }
}

/// The local member entry as advertised to peers.
fn self_member(inner: &Inner) -> MemberInfo {
    MemberInfo {
        node: inner.identity.node_id(),
        name: inner.state.display_name.clone(),
        virtual_ip: inner.overlay.vip(),
        status: *state::lock(&inner.state.status),
        last_seen_unix_ms: now_unix_ms(),
    }
}

/// Sends an event to the caller's channel; a closed receiver is ignored.
async fn emit(inner: &Inner, event: ClientEvent) {
    let _ = inner.events.send(event).await;
}

/// The event pump: translates overlay events into client events and applies
/// remote frames to the store. Exits on shutdown or when the overlay closes.
fn start_audio(
    inner: &Inner,
    peer: NodeId,
    session: [u8; 16],
    muted: bool,
) -> Result<(AudioEngine, JoinHandle<()>), ClientError> {
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let engine = AudioEngine::start(move |frame| {
        let _ = frame_tx.send(frame);
    })
    .map_err(|err| ClientError::Audio(err.to_string()))?;
    engine.set_muted(muted);
    let overlay = inner.overlay.clone();
    let task = tokio::spawn(async move {
        let mut seq = 0u32;
        while let Some(payload) = frame_rx.recv().await {
            if overlay
                .send(
                    peer,
                    Frame::CallAudio {
                        session,
                        seq,
                        payload,
                    },
                )
                .await
                .is_err()
            {
                break;
            }
            seq = seq.wrapping_add(1);
        }
    });
    Ok((engine, task))
}

#[allow(clippy::too_many_lines)]
async fn handle_call_signal(
    inner: &Inner,
    from: NodeId,
    session: [u8; 16],
    payload: &[u8],
) -> Result<(), ClientError> {
    let Ok(signal) = postcard::from_bytes::<CallSignal>(payload) else {
        return Ok(());
    };
    match signal {
        CallSignal::Ring => {
            let mut guard = inner.call.lock().await;
            if guard.is_some() {
                drop(guard);
                let _ = inner
                    .overlay
                    .send(
                        from,
                        Frame::CallSignal {
                            session,
                            payload: call_payload(CallSignal::Busy),
                        },
                    )
                    .await;
                return Ok(());
            }
            *guard = Some(ActiveCall {
                peer: from,
                session,
                status: CallStatus::Incoming,
                muted: false,
                audio: None,
                task: None,
            });
            drop(guard);
            let _ = inner
                .events
                .send(ClientEvent::IncomingCall { peer: from })
                .await;
        }
        CallSignal::Accept => {
            let mut guard = inner.call.lock().await;
            let start = guard
                .as_ref()
                .is_some_and(|call| call.peer == from && call.status == CallStatus::Ringing);
            if start {
                let muted = guard.as_ref().is_some_and(|call| call.muted);
                let (engine, task) = start_audio(inner, from, session, muted)?;
                if let Some(call) = guard.as_mut() {
                    call.audio = Some(engine);
                    call.task = Some(task);
                    call.status = CallStatus::Active;
                }
                drop(guard);
                let _ = inner
                    .events
                    .send(ClientEvent::CallActive { peer: from })
                    .await;
            }
        }
        CallSignal::Decline | CallSignal::Hangup | CallSignal::Busy => {
            let mut guard = inner.call.lock().await;
            if guard.as_ref().is_some_and(|call| call.peer == from) {
                if let Some(call) = guard.take() {
                    stop_call(call);
                }
                drop(guard);
                let _ = inner
                    .events
                    .send(ClientEvent::CallEnded { peer: from })
                    .await;
            }
        }
    }
    Ok(())
}

async fn pump_loop(
    inner: Arc<Inner>,
    mut overlay_rx: mpsc::Receiver<OverlayEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        let event = tokio::select! {
            _ = shutdown_rx.changed() => break,
            event = overlay_rx.recv() => match event {
                Some(event) => event,
                None => break,
            },
        };
        if let Err(err) = handle_overlay_event(&inner, event).await {
            emit(
                &inner,
                ClientEvent::Error {
                    context: "overlay event".to_string(),
                    message: err.to_string(),
                },
            )
            .await;
        }
    }
}

/// Handles one overlay event.
async fn handle_overlay_event(inner: &Inner, event: OverlayEvent) -> Result<(), ClientError> {
    match event {
        OverlayEvent::Started { .. }
        | OverlayEvent::PeerUpdated { .. }
        | OverlayEvent::TransportChanged { .. } => {}
        OverlayEvent::PeerUp {
            node,
            vip,
            display_name,
            ..
        } => {
            let peer = MemberInfo {
                node,
                name: display_name,
                virtual_ip: vip,
                status: PresenceStatus::Online,
                last_seen_unix_ms: now_unix_ms(),
            };
            inner.store.upsert_peer(&peer)?;
            emit(inner, ClientEvent::PeerUp { peer }).await;
            // Greet the new peer with our presence and guild state.
            let status = *state::lock(&inner.state.status);
            let _ = inner
                .overlay
                .send(
                    node,
                    Frame::Presence {
                        status,
                        activity: Some(inner.state.display_name.clone()),
                    },
                )
                .await;
            let _ = inner.overlay.send(node, guild_sync_frame(inner)).await;
        }
        OverlayEvent::PeerDown { node, .. } => {
            let _ = inner.store.remove_peer(&node);
            let mut guard = inner.call.lock().await;
            if guard.as_ref().is_some_and(|call| call.peer == node) {
                if let Some(call) = guard.take() {
                    stop_call(call);
                }
                drop(guard);
                let _ = inner
                    .events
                    .send(ClientEvent::CallEnded { peer: node })
                    .await;
            }
            emit(inner, ClientEvent::PeerDown { node }).await;
        }
        OverlayEvent::Frame { from, frame } => handle_frame(inner, from, frame).await?,
        OverlayEvent::BlobChunk {
            blob,
            offset,
            data,
            eof,
            ..
        } => handle_blob_chunk(inner, blob, offset, data, eof).await?,
    }
    Ok(())
}

/// Applies a remote `SendMessage`: dedupe, store, emit, acknowledge.
async fn receive_message(
    inner: &Inner,
    from: NodeId,
    channel: ChannelId,
    message: Message,
) -> Result<(), ClientError> {
    if !inner.state.note_seen(message.id) {
        return Ok(()); // duplicate delivery
    }
    inner.store.insert_message(&message)?;
    emit(
        inner,
        ClientEvent::Message {
            message: message.clone(),
            channel,
        },
    )
    .await;
    let _ = inner
        .overlay
        .send(
            from,
            Frame::MessageAck {
                channel,
                up_to: message.id,
            },
        )
        .await;
    Ok(())
}

/// Applies one remote frame to the store and mirrors it as client events.
#[allow(clippy::too_many_lines)]
async fn handle_frame(inner: &Inner, from: NodeId, frame: Frame) -> Result<(), ClientError> {
    match frame {
        Frame::SendMessage { channel, message } => {
            receive_message(inner, from, channel, message).await?;
        }
        Frame::MessageAck { channel, up_to } => {
            let _ = inner.store.set_read_state(&channel, &up_to);
        }
        Frame::EditMessage {
            channel,
            message_id,
            body,
        } => match inner.store.edit_message(&channel, &message_id, &body) {
            Ok(()) => {
                if let Some(updated) = load_message(inner, channel, message_id)? {
                    emit(
                        inner,
                        ClientEvent::MessageUpdated {
                            message: updated,
                            channel,
                        },
                    )
                    .await;
                }
            }
            // Unknown message: nothing to update locally.
            Err(rustcord_store::StoreError::NotFound) => {}
            Err(err) => return Err(err.into()),
        },
        Frame::DeleteMessage {
            channel,
            message_id,
        } => {
            // Deleting an unknown message is fine: still mirror the tombstone.
            let _ = inner.store.delete_message(&channel, &message_id);
            emit(
                inner,
                ClientEvent::MessageDeleted {
                    id: message_id,
                    channel,
                },
            )
            .await;
        }
        Frame::Typing {
            channel,
            until_unix_ms,
        } => {
            emit(
                inner,
                ClientEvent::Typing {
                    node: from,
                    channel,
                    until_ms: until_unix_ms,
                },
            )
            .await;
        }
        Frame::Presence { status, activity } => {
            if let Ok(Some(mut member)) = inner.store.peer(&from) {
                member.status = status;
                if let Some(name) = activity {
                    member.name = name;
                }
                let _ = inner.store.upsert_peer(&member);
            }
        }
        Frame::GuildSync {
            channels, members, ..
        } => {
            merge_guild_sync(inner, channels, members)?;
        }
        Frame::BlobOffer { meta, .. } => {
            // The overlay answers offers itself; cache the advertised meta so
            // the finished download can be labeled precisely.
            inner.state.cache_meta(meta.clone());
            let _ = inner.store.insert_blob(&meta);
        }
        Frame::IpPacket { data } => {
            let mut guard = inner.vpn.lock().await;
            if let Some(tunnel) = guard.as_mut()
                && let Err(err) = tunnel.writer.send(&data).await
            {
                tracing::debug!(%err, "TUN write failed");
            }
        }
        Frame::CallSignal { session, payload } => {
            handle_call_signal(inner, from, session, &payload).await?;
        }
        Frame::CallAudio {
            session,
            seq,
            payload,
        } => {
            let mut guard = inner.call.lock().await;
            if let Some(call) = guard.as_mut()
                && call.status == CallStatus::Active
                && call.peer == from
                && call.session == session
                && let Some(audio) = &call.audio
            {
                audio.play(&ulaw::decode(&payload));
            }
            let _ = seq;
        }
        Frame::BlobChunk { .. }
        | Frame::BlobRequest { .. }
        | Frame::ChannelSync { .. }
        | Frame::Ping { .. }
        | Frame::Pong { .. } => {}
    }
    Ok(())
}

/// Writes one received blob chunk to the `.part` file; on `eof` verifies the
/// hash, publishes the final file, and emits [`ClientEvent::AttachmentReady`].
async fn handle_blob_chunk(
    inner: &Inner,
    blob: BlobId,
    offset: u64,
    data: Vec<u8>,
    eof: bool,
) -> Result<(), ClientError> {
    if inner.state.incoming_expected(&blob).is_none() {
        if offset != 0 {
            // Chunk of a download we never started: ignore.
            return Ok(());
        }
        let part = inner
            .blobs_dir
            .join(format!("{}.part", hex_encode(blob.as_bytes())));
        let _ = std::fs::remove_file(&part);
        inner.state.incoming_start(blob, part);
    }
    let expected = inner.state.incoming_expected(&blob).unwrap_or(0);
    if offset != expected {
        return Err(ClientError::Protocol(format!(
            "blob chunk gap: expected offset {expected}, got {offset}"
        )));
    }
    let part = inner
        .state
        .incoming_part(&blob)
        .ok_or_else(|| ClientError::Protocol("blob download state vanished".to_string()))?;
    if expected == 0 {
        std::fs::write(&part, &data)?;
    } else {
        let mut file = std::fs::OpenOptions::new().append(true).open(&part)?;
        file.write_all(&data)?;
    }
    inner.state.incoming_advance(&blob, data.len() as u64);
    if !eof {
        return Ok(());
    }

    // eof: the overlay already hash-verified the reassembly; double-check
    // before publishing.
    let Some(part) = inner.state.incoming_finish(&blob) else {
        return Ok(());
    };
    let bytes = std::fs::read(&part)?;
    if blake3::hash(&bytes).as_bytes() != blob.as_bytes() {
        let _ = std::fs::remove_file(&part);
        return Err(ClientError::Protocol(format!(
            "blob {blob} failed hash verification"
        )));
    }
    let path = inner.blobs_dir.join(hex_encode(blob.as_bytes()));
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    std::fs::rename(&part, &path)?;
    let meta = inner
        .state
        .cached_meta(&blob)
        .or_else(|| inner.store.blob(&blob).ok().flatten())
        .unwrap_or_else(|| sniff::fallback_meta(&blob, &bytes));
    inner.store.insert_blob(&meta)?;
    emit(inner, ClientEvent::AttachmentReady { meta, path }).await;
    Ok(())
}
