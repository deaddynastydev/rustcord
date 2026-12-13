//! [`Client`] implementation: the public API, the overlay event pump, and
//! the blob download pipeline.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustcord_crypto::{Identity, random_network_secret};
use rustcord_media::Screenshot;
use rustcord_overlay::{Overlay, OverlayConfig, OverlayEvent, OverlayHandle, PeerSnapshot};
use rustcord_proto::{
    BlobId, BlobKind, BlobMeta, ChannelId, ChannelInfo, ChannelKind, Frame, GuildId, Invite,
    MemberInfo, Message, MessageId, NodeId, PresenceStatus, SESSION_TIMEOUT_SECS, VirtualIp,
    derive_network_id, hex_encode, now_unix_ms,
};
use rustcord_store::Store;
use rustcord_voice::codec::{VoiceCodec, VoiceDecoder, VoiceEncoder, codec_for_network};
use rustcord_voice::{AudioConfig, AudioEngine};
use rustcord_vpn as vpn;
use rustcord_webrtc::{IceConfig, WebRtcEvent, WebRtcSession};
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

/// Events emitted by the client (`docs/OVERLAY-CLIENT.md` Р В РІР‚в„ўР вЂ™Р’В§2.2).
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
    pub audio: Mutex<AudioConfig>,
    /// STUN/TURN servers used by 1:1 calls.
    pub ice: Mutex<IceConfig>,
    pub shutdown_tx: watch::Sender<bool>,
    pub tasks: Mutex<Vec<JoinHandle<()>>>,
    /// The optional TUN tunnel: writer plus the reader task.
    pub vpn: tokio::sync::Mutex<Option<VpnHandle>>,
    /// The active call, if any.
    pub call: tokio::sync::Mutex<Option<ActiveCall>>,
    /// The voice room currently joined, if any.
    pub room: tokio::sync::Mutex<Option<VoiceRoom>>,
    /// Active outgoing screen share.
    pub screen: tokio::sync::Mutex<Option<ScreenShare>>,
    /// Last received screen frame.
    pub last_screen: Arc<Mutex<Option<ScreenFrame>>>,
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
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
enum CallSignal {
    Ring,
    Accept,
    Decline,
    Hangup,
    Busy,
    WebRtcOffer(String),
    WebRtcAnswer(String),
}

/// The single active call.
pub(crate) struct ActiveCall {
    peer: NodeId,
    session: [u8; 16],
    status: CallStatus,
    muted: bool,
    audio: Option<Arc<AudioEngine>>,
    task: Option<JoinHandle<()>>,
    decoder: VoiceDecoder,
    /// Capture sink to the WebRTC session once connected.
    slot: Arc<Mutex<Option<tokio::sync::mpsc::Sender<Vec<i16>>>>>,
    /// True while WebRTC audio is flowing; overlay audio is suppressed.
    webrtc_active: Arc<AtomicBool>,
    /// Monotonic millis of the last WebRTC audio frame (0 = none yet).
    last_webrtc_audio: Arc<AtomicU64>,
    webrtc: Option<WebRtcHandle>,
    pending_webrtc: Option<WebRtcSession>,
}

struct WebRtcHandle {
    tasks: Vec<JoinHandle<()>>,
}

fn call_snapshot(call: &ActiveCall) -> CallSnapshot {
    CallSnapshot {
        peer: call.peer,
        status: call.status,
        muted: call.muted,
    }
}

#[allow(clippy::needless_pass_by_value)]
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
    if let Some(webrtc) = call.webrtc {
        for task in webrtc.tasks {
            task.abort();
        }
    }
    if let Ok(mut slot) = call.slot.lock() {
        *slot = None;
    }
    call.webrtc_active.store(false, Ordering::Relaxed);
    drop(call.audio);
}

/// Snapshot of the active voice room.
#[derive(Debug, Clone)]
pub struct VoiceRoomSnapshot {
    /// Voice channel.
    pub channel: ChannelId,
    /// Nodes currently in the room.
    pub peers: Vec<NodeId>,
    /// Current codec name.
    pub codec: &'static str,
    /// Current bitrate in kbit/s.
    pub kbps: u32,
}

#[derive(Default)]
struct LossStats {
    expected: u32,
    received: u32,
}

/// Network diagnostics snapshot for the UI.
#[derive(Debug, Clone)]
pub struct Diagnostics {
    /// This node's overlay address.
    pub vip: VirtualIp,
    /// Bound UDP endpoint.
    pub local_addr: SocketAddr,
    /// Connected peers.
    pub peers: Vec<PeerSnapshot>,
    /// Wire protocol version.
    pub proto_version: u16,
    /// TUN tunnel state.
    pub vpn_active: bool,
    /// Voice room channel, if joined.
    pub voice_channel: Option<ChannelId>,
    /// Outgoing screen share state.
    pub screen_sharing: bool,
}

pub(crate) struct VoiceRoom {
    channel: ChannelId,
    peers: Arc<Mutex<HashSet<NodeId>>>,
    audio: AudioEngine,
    send_task: JoinHandle<()>,
    adapt_task: JoinHandle<()>,
    encoder: Arc<Mutex<VoiceEncoder>>,
    decoders: HashMap<NodeId, VoiceDecoder>,
    last_seq: HashMap<NodeId, u32>,
    loss: Arc<Mutex<LossStats>>,
}

fn room_snapshot(room: &VoiceRoom) -> VoiceRoomSnapshot {
    let peers = room
        .peers
        .lock()
        .map(|peers| {
            let mut nodes: Vec<NodeId> = peers.iter().copied().collect();
            nodes.sort_by_key(std::string::ToString::to_string);
            nodes
        })
        .unwrap_or_default();
    let (codec, kbps) = room.encoder.lock().map_or(("-", 0), |encoder| {
        (encoder.codec().name(), encoder.codec().bitrate_kbps())
    });
    VoiceRoomSnapshot {
        channel: room.channel,
        peers,
        codec,
        kbps,
    }
}

fn stop_room(room: VoiceRoom) {
    room.send_task.abort();
    room.adapt_task.abort();
    drop(room.audio);
}

pub(crate) struct ScreenShare {
    stop: Arc<AtomicBool>,
    capture_task: std::thread::JoinHandle<()>,
    send_task: JoinHandle<()>,
}

#[derive(Clone)]
pub(crate) struct ScreenFrame {
    from: NodeId,
    seq: u32,
    data: Vec<u8>,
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
            ice: Mutex::new(default_ice_config()),
            audio: Mutex::new(AudioConfig {
                input: cfg.audio_input.clone(),
                output: cfg.audio_output.clone(),
            }),
            shutdown_tx,
            tasks: Mutex::new(Vec::new()),
            vpn: tokio::sync::Mutex::new(None),
            call: tokio::sync::Mutex::new(None),
            room: tokio::sync::Mutex::new(None),
            screen: tokio::sync::Mutex::new(None),
            last_screen: Arc::new(Mutex::new(None)),
        });

        let pump = tokio::spawn(pump_loop(Arc::clone(&inner), overlay_rx, shutdown_rx));
        state::lock(&inner.tasks).push(pump);

        // UDP can drop the one-shot GuildSync; rebroadcast periodically so
        // channels created on one device appear on the others.
        let mut sync_stop = inner.shutdown_tx.subscribe();
        let sync_inner = Arc::clone(&inner);
        let sync_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(5)) => {
                        let _ = sync_inner
                            .overlay
                            .broadcast(guild_sync_frame(&sync_inner))
                            .await;
                    }
                    _ = sync_stop.changed() => {
                        if *sync_stop.borrow() {
                            break;
                        }
                    }
                }
            }
        });
        state::lock(&inner.tasks).push(sync_task);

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
        drop(guard);
        #[cfg(windows)]
        {
            if let Ok(exe) = std::env::current_exe() {
                match vpn::firewall::ensure_firewall(&exe) {
                    Ok(report) => tracing::info!(
                        applied = report.applied,
                        failed = report.failed.len(),
                        private_network = report.private_network,
                        "firewall configured"
                    ),
                    Err(err) => tracing::warn!(%err, "firewall setup failed"),
                }
            }
        }
        tracing::info!(%address, "VPN tunnel enabled");
        Ok(())
    }

    /// Applies Windows firewall rules for the app, UDP 47811 and the virtual
    /// subnet, and marks the adapter's network profile as Private.
    ///
    /// # Errors
    /// Fails without administrator rights.
    pub fn configure_firewall(&self) -> Result<(), ClientError> {
        #[cfg(windows)]
        {
            let exe =
                std::env::current_exe().map_err(|err| ClientError::Config(err.to_string()))?;
            vpn::firewall::ensure_firewall(&exe)
                .map_err(|err| ClientError::Vpn(err.to_string()))?;
            let _ = vpn::firewall::set_network_private("Cup-string-Cup");
        }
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
            decoder: VoiceDecoder::default(),
            slot: Arc::new(Mutex::new(None)),
            webrtc_active: Arc::new(AtomicBool::new(false)),
            last_webrtc_audio: Arc::new(AtomicU64::new(0)),
            webrtc: None,
            pending_webrtc: None,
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
            return Err(ClientError::Config(
                "Р Р…Р ВµРЎвЂљ Р Р†РЎвЂ¦Р С•Р Т‘РЎРЏРЎвЂ°Р ВµР С–Р С• Р В·Р Р†Р С•Р Р…Р С”Р В°"
                    .to_owned(),
            ));
        };
        if call.status != CallStatus::Incoming && call.status != CallStatus::Ringing {
            return Ok(());
        }
        let (engine, task, slot) = self.spawn_audio(call.peer, call.session, call.muted)?;
        call.audio = Some(engine);
        call.task = Some(task);
        call.slot = slot;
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

    /// Replaces the STUN/TURN configuration used by the next call.
    pub fn set_ice_servers(&self, config: IceConfig) {
        if let Ok(mut ice) = self.inner.ice.lock() {
            *ice = config;
        }
    }

    /// Current STUN/TURN configuration.
    #[must_use]
    pub fn ice_servers(&self) -> IceConfig {
        self.inner
            .ice
            .lock()
            .map(|ice| ice.clone())
            .unwrap_or_default()
    }

    /// Updates the preferred microphone/speaker for future calls and rooms.
    pub fn set_audio_devices(&self, input: Option<String>, output: Option<String>) {
        if let Ok(mut config) = self.inner.audio.lock() {
            config.input = input;
            config.output = output;
        }
    }

    /// Snapshot of the current call for the UI.
    pub async fn call_snapshot(&self) -> Option<CallSnapshot> {
        self.inner.call.lock().await.as_ref().map(call_snapshot)
    }

    /// Whether the active call is using the WebRTC transport (ICE/SRTP).
    pub async fn webrtc_active(&self) -> bool {
        self.inner
            .call
            .lock()
            .await
            .as_ref()
            .is_some_and(|call| call.webrtc_active.load(Ordering::Relaxed))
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

    /// Joins a voice room, leaving any call or previous room first.
    ///
    /// # Errors
    /// Returns [`ClientError::Audio`] when the microphone/speaker cannot open.
    #[allow(clippy::too_many_lines)]
    pub async fn join_voice(&self, channel: ChannelId) -> Result<VoiceRoomSnapshot, ClientError> {
        self.hangup().await;
        let mut guard = self.inner.room.lock().await;
        if let Some(room) = guard.as_ref()
            && room.channel == channel
        {
            return Ok(room_snapshot(room));
        }
        if let Some(old) = guard.take() {
            let old_channel = old.channel;
            stop_room(old);
            let _ = self
                .inner
                .overlay
                .broadcast(Frame::VoiceLeave {
                    channel: old_channel,
                })
                .await;
        }

        let session = *channel.as_bytes();
        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let encoder = Arc::new(Mutex::new(VoiceEncoder::new(VoiceCodec::Pcm256)));
        let capture_encoder = Arc::clone(&encoder);
        let mic_peak = Arc::new(AtomicU32::new(0));
        let callback_peak = Arc::clone(&mic_peak);
        let audio = AudioEngine::start_with(
            self.inner
                .audio
                .lock()
                .map(|config| config.clone())
                .unwrap_or_default(),
            move |pcm| {
                let peak = pcm
                    .iter()
                    .map(|sample| u32::from(sample.unsigned_abs()))
                    .max()
                    .unwrap_or(0);
                callback_peak.fetch_max(peak, Ordering::Relaxed);
                if let Ok(mut encoder) = capture_encoder.lock() {
                    let payload = encoder.encode(&pcm);
                    let _ = frame_tx.send(payload);
                }
            },
        )
        .map_err(|err| ClientError::Audio(err.to_string()))?;
        tracing::info!("voice room audio started");

        let peers = Arc::new(Mutex::new(HashSet::new()));
        let send_peers = Arc::clone(&peers);
        let overlay = self.inner.overlay.clone();
        let send_task = tokio::spawn(async move {
            let mut seq = 0u32;
            while let Some(payload) = frame_rx.recv().await {
                if seq.is_multiple_of(250) {
                    let peak = mic_peak.swap(0, Ordering::Relaxed);
                    tracing::info!(frames = seq, peak, "voice room microphone level");
                }
                let targets: Vec<NodeId> = send_peers
                    .lock()
                    .map(|peers| peers.iter().copied().collect())
                    .unwrap_or_default();
                for peer in targets {
                    let _ = overlay
                        .send(
                            peer,
                            Frame::CallAudio {
                                session,
                                seq,
                                payload: payload.clone(),
                            },
                        )
                        .await;
                }
                seq = seq.wrapping_add(1);
            }
        });

        let loss = Arc::new(Mutex::new(LossStats::default()));
        let adapt_encoder = Arc::clone(&encoder);
        let adapt_peers = Arc::clone(&peers);
        let adapt_loss = Arc::clone(&loss);
        let adapt_overlay = self.inner.overlay.clone();
        let adapt_task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let members: HashSet<NodeId> = adapt_peers
                    .lock()
                    .map(|peers| peers.clone())
                    .unwrap_or_default();
                let worst_rtt = adapt_overlay
                    .peers()
                    .into_iter()
                    .filter(|peer| members.contains(&peer.node))
                    .map(|peer| peer.rtt_ms.unwrap_or(250))
                    .max()
                    .unwrap_or(250);
                let loss_pct = {
                    let mut stats = adapt_loss
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let pct = if stats.expected == 0 {
                        0.0
                    } else {
                        f32::from(
                            u16::try_from(stats.expected.saturating_sub(stats.received))
                                .unwrap_or(u16::MAX),
                        ) / f32::from(u16::try_from(stats.expected).unwrap_or(u16::MAX))
                            * 100.0
                    };
                    stats.expected = 0;
                    stats.received = 0;
                    pct
                };
                let codec = codec_for_network(worst_rtt, loss_pct);
                if let Ok(mut encoder) = adapt_encoder.lock() {
                    encoder.set_codec(codec);
                }
            }
        });

        let room = VoiceRoom {
            channel,
            peers,
            audio,
            send_task,
            adapt_task,
            encoder,
            decoders: HashMap::new(),
            last_seq: HashMap::new(),
            loss,
        };
        let snapshot = room_snapshot(&room);
        *guard = Some(room);
        drop(guard);
        let _ = self
            .inner
            .overlay
            .broadcast(Frame::VoiceJoin { channel })
            .await;
        Ok(snapshot)
    }

    /// Leaves the current voice room.
    pub async fn leave_voice(&self) {
        let mut guard = self.inner.room.lock().await;
        if let Some(room) = guard.take() {
            let channel = room.channel;
            stop_room(room);
            drop(guard);
            let _ = self
                .inner
                .overlay
                .broadcast(Frame::VoiceLeave { channel })
                .await;
        }
    }

    /// Snapshot of the active voice room.
    pub async fn voice_room(&self) -> Option<VoiceRoomSnapshot> {
        self.inner.room.lock().await.as_ref().map(room_snapshot)
    }

    /// Mutes or unmutes the room microphone; returns the new state.
    pub async fn set_voice_muted(&self, muted: bool) -> bool {
        let mut guard = self.inner.room.lock().await;
        if let Some(room) = guard.as_mut() {
            room.audio.set_muted(muted);
            return muted;
        }
        false
    }

    /// Starts sharing the primary monitor (1280x720 JPEG, up to 60 fps).
    ///
    /// # Errors
    /// Fails when no monitor is available or the capture thread cannot start.
    pub async fn start_screen_share(&self) -> Result<(), ClientError> {
        let mut guard = self.inner.screen.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let monitor = Screenshot::monitors()
            .map_err(|err| ClientError::Config(err.to_string()))?
            .into_iter()
            .next()
            .ok_or_else(|| ClientError::Config("нет монитора для захвата".to_owned()))?;
        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let monitor_id = monitor.id;
        let capture_task = std::thread::Builder::new()
            .name("rustcord-screen".to_owned())
            .spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    let started = std::time::Instant::now();
                    if let Ok(jpeg) = Screenshot::capture_jpeg(monitor_id, 1280, 720, 45)
                        && jpeg.len() < 60_000
                    {
                        let _ = frame_tx.send(jpeg);
                    }
                    if let Some(rest) = Duration::from_millis(16).checked_sub(started.elapsed()) {
                        std::thread::sleep(rest);
                    }
                }
            })
            .map_err(|err| ClientError::Config(err.to_string()))?;

        let overlay = self.inner.overlay.clone();
        let room_peers = self
            .inner
            .room
            .lock()
            .await
            .as_ref()
            .map(|room| Arc::clone(&room.peers));
        let send_task = tokio::spawn(async move {
            let mut seq = 0u32;
            while let Some(data) = frame_rx.recv().await {
                let targets: Vec<NodeId> = room_peers.as_ref().map_or_else(
                    || overlay.peers().into_iter().map(|peer| peer.node).collect(),
                    |peers| {
                        peers
                            .lock()
                            .map(|peers| peers.iter().copied().collect())
                            .unwrap_or_default()
                    },
                );
                for peer in targets {
                    let _ = overlay
                        .send(
                            peer,
                            Frame::ScreenFrame {
                                session: [0u8; 16],
                                seq,
                                width: 1280,
                                height: 720,
                                data: data.clone(),
                            },
                        )
                        .await;
                }
                seq = seq.wrapping_add(1);
            }
        });
        *guard = Some(ScreenShare {
            stop,
            capture_task,
            send_task,
        });
        Ok(())
    }

    /// Stops the outgoing screen share.
    pub async fn stop_screen_share(&self) {
        let mut guard = self.inner.screen.lock().await;
        if let Some(share) = guard.take() {
            share.stop.store(true, Ordering::Relaxed);
            let _ = share.capture_task.join();
            share.send_task.abort();
        }
    }

    /// Whether this node is sharing its screen.
    #[must_use]
    pub async fn screen_sharing(&self) -> bool {
        self.inner.screen.lock().await.is_some()
    }

    /// Latest received screen frame `(from, seq, jpeg)`.
    #[must_use]
    pub fn last_screen_frame(&self) -> Option<(NodeId, u32, Vec<u8>)> {
        self.inner
            .last_screen
            .lock()
            .ok()
            .and_then(|frame| frame.clone())
            .map(|frame| (frame.from, frame.seq, frame.data))
    }

    fn spawn_audio(
        &self,
        peer: NodeId,
        session: [u8; 16],
        muted: bool,
    ) -> Result<(Arc<AudioEngine>, JoinHandle<()>, AudioSlot), ClientError> {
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
        self.create_channel_kind(name, ChannelKind::Text).await
    }

    /// Creates a voice channel (or returns the existing one).
    ///
    /// # Errors
    /// Fails when the name is empty or the store cannot persist it.
    pub async fn create_voice_channel(&self, name: String) -> Result<ChannelInfo, ClientError> {
        self.create_channel_kind(name, ChannelKind::Voice).await
    }

    async fn create_channel_kind(
        &self,
        name: String,
        kind: ChannelKind,
    ) -> Result<ChannelInfo, ClientError> {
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
            kind,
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

    /// Forces an immediate discovery round (after a network change, for
    /// example switching Wi-Fi or resuming from sleep).
    pub async fn rediscover(&self) {
        self.inner.overlay.rediscover().await;
    }

    /// Sends keepalive pings now so per-peer RTT refreshes.
    pub async fn refresh_rtt(&self) {
        self.inner.overlay.ping_all().await;
    }

    /// Collects connection diagnostics for the UI.
    #[must_use]
    pub async fn diagnostics(&self) -> Diagnostics {
        Diagnostics {
            vip: self.vip(),
            local_addr: self.local_addr(),
            peers: self.inner.overlay.peers(),
            proto_version: rustcord_proto::PROTO_VERSION,
            vpn_active: self.inner.vpn.lock().await.is_some(),
            voice_channel: self
                .inner
                .room
                .lock()
                .await
                .as_ref()
                .map(|room| room.channel),
            screen_sharing: self.inner.screen.lock().await.is_some(),
        }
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
type AudioSlot = Arc<Mutex<Option<tokio::sync::mpsc::Sender<Vec<i16>>>>>;

fn launch_webrtc(
    session: WebRtcSession,
    engine: Arc<AudioEngine>,
    slot: AudioSlot,
    active: Arc<AtomicBool>,
    last_audio: Arc<AtomicU64>,
) -> WebRtcHandle {
    let (audio_tx, audio_rx) = tokio::sync::mpsc::channel::<Vec<i16>>(64);
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<WebRtcEvent>(64);
    let stop = Arc::new(AtomicBool::new(false));
    let session_task = tokio::spawn(session.run_with_stop(audio_rx, event_tx, Arc::clone(&stop)));
    let forward_stop = Arc::clone(&stop);

    let forward = tokio::spawn(async move {
        let mut connected_at: Option<u64> = None;
        let mut ticker = tokio::time::interval(Duration::from_millis(500));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = event_rx.recv() => {
                    match event {
                        Some(WebRtcEvent::Connected) => {
                            connected_at = Some(monotonic_ms());
                            // Route the microphone into DTLS/SRTP right away so
                            // the peer has media to lock on to, but keep the
                            // transport "inactive" until real audio arrives.
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(audio_tx.clone());
                            }
                            tracing::info!("WebRTC transport connected");
                        }
                        Some(WebRtcEvent::Audio(pcm)) => {
                            last_audio.store(monotonic_ms(), Ordering::Relaxed);
                            if !active.swap(true, Ordering::Relaxed) {
                                tracing::info!("WebRTC audio flowing; switching from overlay");
                            }
                            engine.mix(&pcm);
                        }
                        Some(WebRtcEvent::Disconnected) | None => break,
                    }
                }
                _ = ticker.tick(), if connected_at.is_some() => {
                    let last = last_audio.load(Ordering::Relaxed);
                    let reference = if last == 0 {
                        connected_at.unwrap_or_else(monotonic_ms)
                    } else {
                        last
                    };
                    if monotonic_ms().saturating_sub(reference) > 2_000 {
                        tracing::warn!(
                            "WebRTC connected but no media for 2s; overlay audio takes over"
                        );
                        break;
                    }
                }
            }
        }

        // Whatever happened, the microphone must go back to the overlay encoder:
        // a stale slot would keep swallowing every captured frame.
        if let Ok(mut slot) = slot.lock() {
            *slot = None;
        }
        active.store(false, Ordering::Relaxed);
        forward_stop.store(true, Ordering::Relaxed);
        tracing::info!("WebRTC session closed; microphone back on overlay");
    });

    WebRtcHandle {
        tasks: vec![session_task, forward],
    }
}

/// Snapshot of the configured ICE servers.
fn ice_config(inner: &Inner) -> IceConfig {
    inner.ice.lock().map(|ice| ice.clone()).unwrap_or_default()
}

/// Public STUN by default; TURN stays opt-in because it needs credentials.
fn default_ice_config() -> IceConfig {
    IceConfig {
        stun_servers: vec![
            "stun:stun.cloudflare.com:3478".to_owned(),
            "stun:stun.nextcloud.com:3478".to_owned(),
            "stun:stun.l.google.com:19302".to_owned(),
        ],
        turn: None,
    }
}

/// Convenience for building a TURN entry from settings.
#[must_use]
/// Stable 64-bit key for per-peer playback buffers.
fn peer_key(node: NodeId) -> u64 {
    let bytes = node.as_bytes();
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

/// Monotonic milliseconds since process start.
fn monotonic_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn webrtc_bind() -> SocketAddr {
    let ip = local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    SocketAddr::new(ip, 0)
}

fn start_audio(
    inner: &Inner,
    peer: NodeId,
    session: [u8; 16],
    muted: bool,
) -> Result<(Arc<AudioEngine>, JoinHandle<()>, AudioSlot), ClientError> {
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let slot: AudioSlot = Arc::new(Mutex::new(None));
    let callback_slot = Arc::clone(&slot);
    let mic_peak = Arc::new(AtomicU32::new(0));
    let callback_peak = Arc::clone(&mic_peak);
    let mut encoder = VoiceEncoder::new(VoiceCodec::Pcm256);
    let engine = AudioEngine::start_with(
        inner
            .audio
            .lock()
            .map(|config| config.clone())
            .unwrap_or_default(),
        move |pcm| {
            let peak = pcm
                .iter()
                .map(|sample| u32::from(sample.unsigned_abs()))
                .max()
                .unwrap_or(0);
            callback_peak.fetch_max(peak, Ordering::Relaxed);
            if let Some(tx) = callback_slot.lock().ok().and_then(|slot| slot.clone()) {
                let _ = tx.try_send(pcm);
            } else {
                let payload = encoder.encode(&pcm);
                let _ = frame_tx.send(payload);
            }
        },
    )
    .map_err(|err| ClientError::Audio(err.to_string()))?;
    engine.set_muted(muted);
    let overlay = inner.overlay.clone();
    let task = tokio::spawn(async move {
        let mut seq = 0u32;
        let mut warned = false;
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
            if seq.is_multiple_of(250) {
                let peak = mic_peak.swap(0, Ordering::Relaxed);
                tracing::info!(frames = seq, peak, "call microphone level");
                if !warned && peak < 20 {
                    warned = true;
                    tracing::warn!(
                        "microphone captures silence: check Windows privacy, mute button and input level"
                    );
                }
            }
        }
    });
    Ok((Arc::new(engine), task, slot))
}

#[allow(clippy::too_many_lines, clippy::large_futures)]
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
                decoder: VoiceDecoder::default(),
                slot: Arc::new(Mutex::new(None)),
                webrtc_active: Arc::new(AtomicBool::new(false)),
                last_webrtc_audio: Arc::new(AtomicU64::new(0)),
                webrtc: None,
                pending_webrtc: None,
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
                let (engine, task, slot) = start_audio(inner, from, session, muted)?;
                let ice = inner.ice.lock().map(|ice| ice.clone()).unwrap_or_default();
                let webrtc_pair = match WebRtcSession::caller(webrtc_bind(), &ice).await {
                    Ok((webrtc, offer)) => Some((webrtc, offer)),
                    Err(err) => {
                        tracing::debug!(%err, "WebRTC caller setup failed; overlay audio only");
                        None
                    }
                };
                if let Some(call) = guard.as_mut() {
                    call.audio = Some(engine);
                    call.task = Some(task);
                    call.slot = slot;
                    call.status = CallStatus::Active;
                    if let Some((webrtc, offer)) = webrtc_pair {
                        call.pending_webrtc = Some(webrtc);
                        let _ = inner
                            .overlay
                            .send(
                                from,
                                Frame::CallSignal {
                                    session,
                                    payload: call_payload(CallSignal::WebRtcOffer(offer)),
                                },
                            )
                            .await;
                    }
                }
                drop(guard);
                let _ = inner
                    .events
                    .send(ClientEvent::CallActive { peer: from })
                    .await;
            }
        }
        CallSignal::WebRtcOffer(offer) => {
            let mut guard = inner.call.lock().await;
            if let Some(call) = guard.as_mut()
                && call.peer == from
                && let Ok(mut webrtc) =
                    WebRtcSession::callee(webrtc_bind(), &ice_config(inner)).await
                && let Ok(answer) = webrtc.accept_offer(&offer)
            {
                let _ = inner
                    .overlay
                    .send(
                        from,
                        Frame::CallSignal {
                            session,
                            payload: call_payload(CallSignal::WebRtcAnswer(answer)),
                        },
                    )
                    .await;
                if let Some(engine) = call.audio.clone() {
                    let slot = Arc::clone(&call.slot);
                    let active = Arc::clone(&call.webrtc_active);
                    let last_audio = Arc::clone(&call.last_webrtc_audio);
                    call.webrtc = Some(launch_webrtc(webrtc, engine, slot, active, last_audio));
                }
            }
        }
        CallSignal::WebRtcAnswer(answer) => {
            let mut guard = inner.call.lock().await;
            if let Some(call) = guard.as_mut()
                && call.peer == from
                && let Some(mut webrtc) = call.pending_webrtc.take()
                && webrtc.accept_answer(&answer).is_ok()
                && let Some(engine) = call.audio.clone()
            {
                let slot = Arc::clone(&call.slot);
                let active = Arc::clone(&call.webrtc_active);
                let last_audio = Arc::clone(&call.last_webrtc_audio);
                call.webrtc = Some(launch_webrtc(webrtc, engine, slot, active, last_audio));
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

#[allow(clippy::large_futures)]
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
#[allow(clippy::large_futures)]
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
            {
                let mut room_guard = inner.room.lock().await;
                if let Some(room) = room_guard.as_mut() {
                    room.audio.drop_peer(peer_key(node));
                    if let Ok(mut peers) = room.peers.lock() {
                        peers.remove(&node);
                    }
                    room.decoders.remove(&node);
                    room.last_seq.remove(&node);
                }
            }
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
#[allow(clippy::too_many_lines, clippy::large_futures)]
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
            let mut handled = false;
            {
                let mut room_guard = inner.room.lock().await;
                if let Some(room) = room_guard.as_mut()
                    && *room.channel.as_bytes() == session
                    && room.peers.lock().is_ok_and(|peers| peers.contains(&from))
                {
                    if let Some(last) = room.last_seq.get(&from).copied() {
                        let gap = seq.saturating_sub(last).saturating_sub(1);
                        if let Ok(mut stats) = room.loss.lock() {
                            stats.expected = stats.expected.saturating_add(1 + gap);
                            stats.received = stats.received.saturating_add(1);
                        }
                    }
                    room.last_seq.insert(from, seq);
                    let samples = room.decoders.entry(from).or_default().decode(&payload);
                    room.audio.mix_from(peer_key(from), &samples);
                    handled = true;
                }
            }
            if !handled {
                let mut guard = inner.call.lock().await;
                if let Some(call) = guard.as_mut()
                    && call.status == CallStatus::Active
                    && call.peer == from
                    && call.session == session
                    && {
                        // Keep overlay audio flowing until WebRTC really
                        // delivers media (a connected-but-silent session must
                        // not mute the call).
                        let last = call.last_webrtc_audio.load(Ordering::Relaxed);
                        last == 0 || monotonic_ms().saturating_sub(last) > 400
                    }
                {
                    let samples = call.decoder.decode(&payload);
                    if let Some(audio) = &call.audio {
                        audio.mix(&samples);
                    }
                }
            }
        }
        Frame::VoiceJoin { channel } => {
            let mut guard = inner.room.lock().await;
            if let Some(room) = guard.as_mut()
                && room.channel == channel
            {
                if let Ok(mut peers) = room.peers.lock() {
                    peers.insert(from);
                }
                let roster: Vec<NodeId> = room
                    .peers
                    .lock()
                    .map(|peers| peers.iter().copied().collect())
                    .unwrap_or_default();
                let _ = inner
                    .overlay
                    .send(
                        from,
                        Frame::VoiceRoster {
                            channel,
                            peers: roster,
                        },
                    )
                    .await;
            }
        }
        Frame::VoiceLeave { channel } => {
            let mut guard = inner.room.lock().await;
            if let Some(room) = guard.as_mut()
                && room.channel == channel
            {
                room.audio.drop_peer(peer_key(from));
                if let Ok(mut peers) = room.peers.lock() {
                    peers.remove(&from);
                }
                room.decoders.remove(&from);
                room.last_seq.remove(&from);
            }
        }
        Frame::VoiceRoster { channel, peers } => {
            let mut guard = inner.room.lock().await;
            if let Some(room) = guard.as_mut()
                && room.channel == channel
                && let Ok(mut set) = room.peers.lock()
            {
                for peer in peers {
                    if peer != inner.identity.node_id() {
                        set.insert(peer);
                    }
                }
                set.insert(from);
            }
        }
        Frame::ScreenFrame { seq, data, .. } => {
            if data.len() < 200_000
                && let Ok(mut slot) = inner.last_screen.lock()
            {
                *slot = Some(ScreenFrame { from, seq, data });
            }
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
