//! The application screens and the client↔UI bridge (ARCHITECTURE.md §7):
//! setup, invite sharing, and the Discord-like chat.
//!
//! [`ChatApp`] owns a private tokio runtime, the [`Client`] handle, and a
//! `std` channel that a bridge task feeds with [`ClientEvent`]s drained every
//! frame — the UI thread never awaits the network for longer than one
//! blocking call. Rendering lives in the private [`screens`] module.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use rustcord_client::{Client, ClientConfig, ClientEvent};
use rustcord_crypto::random_network_secret;
use rustcord_media::Screenshot;
use rustcord_proto::{
    BlobId, BlobMeta, ChannelId, Invite, MemberInfo, Message, NodeId, PresenceStatus,
    base32_decode, base32_encode,
};

use crate::config::{self, AppConfig, NetworkProfile};
use crate::helpers;
use crate::sound;
use crate::theme;

mod gif;
mod screens;

/// Attachment size cap, mirroring the client's 25 MiB blob limit.
const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
/// Minimum delay between two typing broadcasts, in milliseconds.
const TYPING_INTERVAL_MS: i64 = 3_000;
/// How long a toast stays on screen.
const TOAST_TTL: Duration = Duration::from_secs(6);
/// How often the UI wakes up to drain client events while idle.
const REPAINT_AFTER: Duration = Duration::from_millis(50);
/// How many history messages are loaded when a channel is opened.
const HISTORY_LIMIT: usize = 200;
/// Grace period for a clean client shutdown when the window closes.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Which screen is currently visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    /// No secret yet: create a network or join by invite.
    Setup,
    /// A network was just created: show the invite URI.
    Invite,
    /// The main chat.
    Chat,
}

/// An attachment queued in the composer, not yet uploaded.
#[derive(Clone)]
struct PendingAttachment {
    name: String,
    mime: String,
    bytes: Vec<u8>,
}

/// A transient notification shown in the bottom-right corner.
struct Toast {
    error: bool,
    text: String,
    born: Instant,
}

impl Toast {
    fn info(text: impl Into<String>) -> Self {
        Self {
            error: false,
            text: text.into(),
            born: Instant::now(),
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            error: true,
            text: text.into(),
            born: Instant::now(),
        }
    }
}

/// The egui application: state, client bridge, and screen flow.
pub struct ChatApp {
    /// Private single-threaded-user runtime driving the client's async API.
    runtime: Option<tokio::runtime::Runtime>,
    /// The live client handle, if a network was started.
    client: Option<Client>,
    /// The bridge task forwarding tokio events into the `std` channel.
    bridge: Option<tokio::task::JoinHandle<()>>,
    /// Sender half kept so the `std` channel never closes.
    events_tx: std_mpsc::Sender<ClientEvent>,
    /// Events drained every frame.
    rx: std_mpsc::Receiver<ClientEvent>,

    screen: Screen,
    splash: crate::splash::Splash,
    cfg: AppConfig,
    data_dir: PathBuf,
    ctx: egui::Context,
    theme: crate::theme::ThemeConfig,
    networks: Vec<NetworkProfile>,
    active_network: Option<String>,
    show_network_dialog: bool,
    network_name_input: String,
    network_invite_input: String,
    network_rename_id: Option<String>,
    network_rename_input: String,
    network_delete_id: Option<String>,

    channels: Vec<rustcord_proto::ChannelInfo>,
    messages: Vec<Message>,
    members: Vec<MemberInfo>,
    blob_meta: HashMap<BlobId, BlobMeta>,
    textures: HashMap<BlobId, egui::TextureHandle>,
    /// Blobs whose file is not (yet) on disk; retried on `AttachmentReady`.
    texture_missing: HashSet<BlobId>,
    /// Blobs that are not decodable images; shown as file chips.
    texture_failed: HashSet<BlobId>,

    display_name: String,
    invite_input: String,

    selected_channel: Option<ChannelId>,
    invite_uri: Option<String>,
    own_node: Option<NodeId>,
    draft: String,
    composer_focus: bool,
    pending: Vec<PendingAttachment>,
    last_typing_ms: i64,
    last_members_refresh: Instant,

    show_members: bool,
    show_settings: bool,
    incoming_call: Option<NodeId>,
    active_call: Option<NodeId>,
    call_muted: bool,
    call_webrtc: bool,
    call_outgoing: bool,
    call_local_end: bool,
    sound: Option<sound::SoundPlayer>,
    voice_room: Option<rustcord_client::VoiceRoomSnapshot>,
    voice_muted: bool,
    new_channel_kind: rustcord_proto::ChannelKind,
    screen_viewer: bool,
    screen_sharing: bool,
    screen_texture: Option<egui::TextureHandle>,
    screen_last_seq: u32,
    show_diagnostics: bool,
    diagnostics: Option<rustcord_client::Diagnostics>,
    last_error: Option<String>,
    settings_name: String,
    settings_tenor: String,
    settings_light: bool,
    settings_scale: u32,
    settings_input: String,
    settings_output: String,
    input_devices: Vec<String>,
    output_devices: Vec<String>,
    settings_theme: crate::theme::ThemeConfig,
    settings_sound_ringtone: String,
    settings_sound_ringback: String,
    settings_sound_accept: String,
    settings_sound_hangup: String,
    /// Live microphone/speaker check, only while the settings window is open.
    tester: Option<crate::tester::AudioTester>,
    tester_error: Option<String>,
    settings_stun: String,
    settings_turn_url: String,
    settings_turn_user: String,
    settings_turn_pass: String,
    /// `Some(draft)` while the inline new-channel field is open.
    new_channel: Option<String>,

    toasts: Vec<Toast>,

    gif_open: bool,
    gif_query: String,
    gif_key_input: String,
    gif_busy: bool,
    gif_error: Option<String>,
    gif_items: Vec<gif::GifItem>,
    gif_rx: Option<std_mpsc::Receiver<Result<Vec<gif::GifItemData>, String>>>,
    gif_download_rx: Option<std_mpsc::Receiver<Result<Vec<u8>, String>>>,
}

impl ChatApp {
    /// Builds the app: applies the theme, loads the config, and — when a
    /// network secret is already stored — starts the client immediately so a
    /// restart reuses identity and history.
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let data_dir = config::app_data_dir();
        let mut cfg = AppConfig::load(&data_dir);
        theme::apply_theme(&cc.egui_ctx, &cfg.theme);
        cc.egui_ctx.set_zoom_factor(
            f32::from(u16::try_from(cfg.ui_scale_percent.clamp(80, 140)).unwrap_or(100)) / 100.0,
        );
        let display_name = if cfg.display_name.trim().is_empty() {
            config::default_display_name()
        } else {
            cfg.display_name.clone()
        };
        if cfg.display_name.trim().is_empty() {
            cfg.display_name.clone_from(&display_name);
            let _ = cfg.save(&data_dir);
        }
        let theme_cfg = cfg.theme.clone();
        let networks = cfg.networks.clone();
        let active_network = cfg.active_network.clone();
        let (events_tx, rx) = std_mpsc::channel::<ClientEvent>();
        let mut app = Self {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .ok(),
            client: None,
            bridge: None,
            events_tx,
            rx,
            screen: Screen::Setup,
            splash: crate::splash::Splash::new(),
            ctx: cc.egui_ctx.clone(),
            theme: theme_cfg,
            networks,
            active_network,
            show_network_dialog: false,
            network_name_input: String::new(),
            network_invite_input: String::new(),
            network_rename_id: None,
            network_rename_input: String::new(),
            network_delete_id: None,
            cfg,
            data_dir,
            channels: Vec::new(),
            messages: Vec::new(),
            members: Vec::new(),
            blob_meta: HashMap::new(),
            textures: HashMap::new(),
            texture_missing: HashSet::new(),
            texture_failed: HashSet::new(),
            display_name,
            invite_input: String::new(),
            selected_channel: None,
            invite_uri: None,
            own_node: None,
            draft: String::new(),
            composer_focus: false,
            pending: Vec::new(),
            last_typing_ms: 0,
            last_members_refresh: Instant::now(),
            show_members: true,
            show_settings: false,
            incoming_call: None,
            active_call: None,
            call_muted: false,
            call_webrtc: false,
            call_outgoing: false,
            call_local_end: false,
            sound: sound::SoundPlayer::new(),
            voice_room: None,
            voice_muted: false,
            new_channel_kind: rustcord_proto::ChannelKind::Text,
            screen_viewer: false,
            screen_sharing: false,
            screen_texture: None,
            screen_last_seq: 0,
            show_diagnostics: false,
            diagnostics: None,
            last_error: None,
            settings_name: String::new(),
            settings_tenor: String::new(),
            settings_light: false,
            settings_scale: 100,
            settings_input: String::new(),
            settings_output: String::new(),
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            settings_theme: theme::ThemeConfig::default(),
            settings_sound_ringtone: String::new(),
            settings_sound_ringback: String::new(),
            settings_sound_accept: String::new(),
            settings_sound_hangup: String::new(),
            tester: None,
            tester_error: None,
            settings_stun: String::new(),
            settings_turn_url: String::new(),
            settings_turn_user: String::new(),
            settings_turn_pass: String::new(),
            new_channel: None,
            toasts: Vec::new(),
            gif_open: false,
            gif_query: String::new(),
            gif_key_input: String::new(),
            gif_busy: false,
            gif_error: None,
            gif_items: Vec::new(),
            gif_rx: None,
            gif_download_rx: None,
        };
        egui_extras::install_image_loaders(&cc.egui_ctx);
        if let Some(profile) = app.cfg.active().cloned() {
            match decode_secret(&profile.secret_b32) {
                Some(secret) => {
                    let bootstrap = parse_bootstrap(&profile.bootstrap);
                    app.start_client(
                        Some(secret),
                        bootstrap,
                        Screen::Chat,
                        Some(profile.id.as_str()),
                    );
                }
                None => {
                    app.toast_error("Сохранённый секрет сети повреждён — создайте сеть заново");
                }
            }
        }
        app
    }

    /// Starts the client on the private runtime and spawns the bridge task
    /// that forwards [`ClientEvent`]s into the `std` channel.
    fn start_client(
        &mut self,
        secret: Option<[u8; 32]>,
        bootstrap: Vec<SocketAddr>,
        landing: Screen,
        network_id: Option<&str>,
    ) {
        self.shutdown_client();
        if let Some(id) = network_id {
            self.active_network = Some(id.to_owned());
            self.cfg.active_network = Some(id.to_owned());
            let _ = self.cfg.save(&self.data_dir);
        }
        let data_dir = network_id.map_or_else(
            || self.data_dir.clone(),
            |id| AppConfig::network_dir(&self.data_dir, id),
        );
        let Some(runtime) = self.runtime.as_ref() else {
            self.toast_error("Не удалось запустить внутреннюю сетевую среду");
            return;
        };
        let cfg = ClientConfig {
            data_dir,
            display_name: self.display_name.trim().to_string(),
            secret,
            bootstrap,
            tenor_key: self.cfg.tenor_key.clone(),
            bind: None,
            audio_input: self.cfg.audio_input.clone(),
            audio_output: self.cfg.audio_output.clone(),
        };
        let (tokio_tx, mut tokio_rx) = tokio::sync::mpsc::channel::<ClientEvent>(256);
        let client = match runtime.block_on(Client::start(cfg, tokio_tx)) {
            Ok(client) => client,
            Err(err) => {
                let message = err.to_string();
                let hint = if message.to_lowercase().contains("bind")
                    || message.to_lowercase().contains("address")
                {
                    " — порт 47811 занят? закройте другие копии Rustcord"
                } else {
                    ""
                };
                self.toast_error(format!("Не удалось подключиться к сети: {message}{hint}"));
                return;
            }
        };
        self.own_node = Some(client.identity().node_id());
        self.invite_uri = Some(client.invite());
        let bridge_tx = self.events_tx.clone();
        let repaint = self.ctx.clone();
        let bridge = runtime.spawn(async move {
            while let Some(event) = tokio_rx.recv().await {
                if bridge_tx.send(event).is_err() {
                    break;
                }
                // Wake the UI immediately instead of waiting for the idle timer.
                repaint.request_repaint();
            }
        });
        if let Some(old) = self.bridge.take() {
            old.abort();
        }
        self.bridge = Some(bridge);
        let ice = self.ice_config();
        client.set_ice_servers(ice);
        self.client = Some(client);
        self.screen = landing;
        self.members = Vec::new();
        self.refresh_members();
        self.refresh_channels_and_select();
        self.toast_info("Сеть запущена");
    }

    /// Creates a fresh network: a random secret, persisted base32-encoded.
    fn create_network(&mut self) {
        self.create_network_named("");
    }

    /// Creates a named network profile and connects to it.
    fn create_network_named(&mut self, name: &str) {
        self.normalize_display_name();
        let secret = random_network_secret();
        let profile = self
            .cfg
            .add_network(name, base32_encode(&secret), Vec::new());
        if let Err(err) = self.cfg.save(&self.data_dir) {
            self.toast_error(format!("Конфигурация не сохранена: {err}"));
            return;
        }
        self.networks = self.cfg.networks.clone();
        self.active_network = Some(profile.id.clone());
        self.start_client(
            Some(secret),
            Vec::new(),
            Screen::Invite,
            Some(profile.id.as_str()),
        );
    }

    /// Joins an existing network via a pasted `rustcord://` invite.
    fn join_by_invite(&mut self) {
        let input = self.invite_input.clone();
        self.join_invite(&input);
    }

    /// Joins a network from an invite string, creating a profile.
    fn join_invite(&mut self, input: &str) {
        let Some(uri) = helpers::extract_invite(input) else {
            self.toast_error("Вставьте ссылку-инвайт вида rustcord://…");
            return;
        };
        let invite = match Invite::parse(&uri) {
            Ok(invite) => invite,
            Err(err) => {
                self.toast_error(format!("Инвайт не распознан: {err}"));
                return;
            }
        };
        self.normalize_display_name();
        let Some(endpoint) = resolve_host(&invite.host, invite.port) else {
            self.toast_error(format!(
                "Не удалось определить адрес {}:{}",
                invite.host, invite.port
            ));
            return;
        };
        let bootstrap = vec![format!("{}:{}", invite.host, invite.port)];
        let profile = self
            .cfg
            .add_network("", base32_encode(&invite.network_secret), bootstrap);
        if let Err(err) = self.cfg.save(&self.data_dir) {
            self.toast_error(format!("Конфигурация не сохранена: {err}"));
            return;
        }
        self.networks = self.cfg.networks.clone();
        self.active_network = Some(profile.id.clone());
        self.start_client(
            Some(invite.network_secret),
            vec![endpoint],
            Screen::Chat,
            Some(profile.id.as_str()),
        );
    }

    /// Stops the active client and its bridge.
    fn shutdown_client(&mut self) {
        if let Some(client) = self.client.take()
            && let Some(runtime) = self.runtime.as_ref()
        {
            let _ = runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(3), client.shutdown()).await
            });
        }
        if let Some(bridge) = self.bridge.take() {
            bridge.abort();
        }
    }

    /// Clears per-network UI state when switching networks.
    fn reset_chat_state(&mut self) {
        self.channels.clear();
        self.messages.clear();
        self.members.clear();
        self.blob_meta.clear();
        self.textures.clear();
        self.texture_missing.clear();
        self.texture_failed.clear();
        self.selected_channel = None;
        self.invite_uri = None;
        self.own_node = None;
        self.voice_room = None;
        self.active_call = None;
        self.incoming_call = None;
        self.screen_sharing = false;
        self.screen_texture = None;
        self.screen_viewer = false;
        self.diagnostics = None;
    }

    /// Connects to another configured network.
    fn switch_network(&mut self, id: &str) {
        if self.active_network.as_deref() == Some(id) && self.client.is_some() {
            return;
        }
        let Some(profile) = self
            .cfg
            .networks
            .iter()
            .find(|network| network.id == id)
            .cloned()
        else {
            return;
        };
        let Some(secret) = decode_secret(&profile.secret_b32) else {
            self.toast_error("Секрет сети повреждён");
            return;
        };
        self.shutdown_client();
        self.reset_chat_state();
        self.cfg.active_network = Some(id.to_owned());
        let _ = self.cfg.save(&self.data_dir);
        let bootstrap = parse_bootstrap(&profile.bootstrap);
        self.start_client(
            Some(secret),
            bootstrap,
            Screen::Chat,
            Some(profile.id.as_str()),
        );
    }

    /// Removes a network profile and its local data directory.
    fn delete_network(&mut self, id: &str) {
        let was_active = self.active_network.as_deref() == Some(id);
        if was_active {
            self.shutdown_client();
            self.reset_chat_state();
        }
        if let Some(profile) = self.cfg.remove_network(id) {
            let _ = self.cfg.save(&self.data_dir);
            let dir = AppConfig::network_dir(&self.data_dir, &profile.id);
            let _ = std::fs::remove_dir_all(dir);
            self.networks = self.cfg.networks.clone();
            self.active_network = self.cfg.active_network.clone();
        }
        if was_active {
            if let Some(next) = self.cfg.active().cloned() {
                if let Some(secret) = decode_secret(&next.secret_b32) {
                    let bootstrap = parse_bootstrap(&next.bootstrap);
                    self.start_client(
                        Some(secret),
                        bootstrap,
                        Screen::Chat,
                        Some(next.id.as_str()),
                    );
                }
            } else {
                self.screen = Screen::Setup;
            }
        }
    }

    /// Renames a network in place.
    fn rename_network(&mut self, id: &str, name: &str) {
        if let Some(profile) = self
            .cfg
            .networks
            .iter_mut()
            .find(|network| network.id == id)
        {
            name.trim().clone_into(&mut profile.name);
        }
        let _ = self.cfg.save(&self.data_dir);
        self.networks = self.cfg.networks.clone();
    }

    /// Trims the display name, falling back to a machine-derived default.
    fn normalize_display_name(&mut self) {
        self.display_name = self.display_name.trim().to_string();
        if self.display_name.is_empty() {
            self.display_name = config::default_display_name();
        }
        self.cfg.display_name.clone_from(&self.display_name);
    }

    fn play_call_sound(&mut self, kind: sound::CallSound) {
        let custom = match kind {
            sound::CallSound::Ringtone => self.cfg.sound_ringtone.clone(),
            sound::CallSound::Ringback => self.cfg.sound_ringback.clone(),
            sound::CallSound::Accept => self.cfg.sound_accept.clone(),
            sound::CallSound::Hangup => self.cfg.sound_hangup.clone(),
        };
        if let Some(player) = self.sound.as_ref() {
            player.play(kind, custom.as_deref());
        }
    }

    fn stop_sounds(&mut self) {
        if let Some(player) = self.sound.as_ref() {
            player.stop();
        }
    }

    fn preview_sound(&mut self, kind: sound::CallSound, value: &str) {
        if let Some(player) = self.sound.as_ref() {
            let custom = if value.is_empty() { None } else { Some(value) };
            player.preview(kind, custom);
        }
    }

    /// STUN/TURN configuration derived from the persisted settings.
    fn ice_config(&self) -> rustcord_client::IceConfig {
        let stun = self
            .cfg
            .stun_servers
            .iter()
            .map(|server| server.trim().to_owned())
            .filter(|server| !server.is_empty())
            .collect::<Vec<_>>();
        let turn = self
            .cfg
            .turn_url
            .as_ref()
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty())
            .map(|url| rustcord_client::TurnServer {
                url,
                username: self.cfg.turn_username.clone().unwrap_or_default(),
                password: self.cfg.turn_password.clone().unwrap_or_default(),
            });
        rustcord_client::IceConfig {
            stun_servers: stun,
            turn,
        }
    }

    /// Fills the settings form from the config and shows the window.
    fn open_settings(&mut self) {
        self.settings_name.clone_from(&self.cfg.display_name);
        self.settings_tenor = self.cfg.tenor_key.clone().unwrap_or_default();
        self.settings_light = self.cfg.light_theme;
        self.settings_scale = self.cfg.ui_scale_percent;
        self.settings_theme = self.cfg.theme.clone();
        self.settings_sound_ringtone = self.cfg.sound_ringtone.clone().unwrap_or_default();
        self.settings_sound_ringback = self.cfg.sound_ringback.clone().unwrap_or_default();
        self.settings_sound_accept = self.cfg.sound_accept.clone().unwrap_or_default();
        self.settings_sound_hangup = self.cfg.sound_hangup.clone().unwrap_or_default();
        self.settings_input = self.cfg.audio_input.clone().unwrap_or_default();
        self.settings_output = self.cfg.audio_output.clone().unwrap_or_default();
        self.settings_stun = self.cfg.stun_servers.join("\n");
        self.settings_turn_url = self.cfg.turn_url.clone().unwrap_or_default();
        self.settings_turn_user = self.cfg.turn_username.clone().unwrap_or_default();
        self.settings_turn_pass = self.cfg.turn_password.clone().unwrap_or_default();
        self.input_devices = rustcord_voice::input_devices();
        self.output_devices = rustcord_voice::output_devices();
        self.tester_error = None;
        self.show_settings = true;
        // Start the meter right away unless the microphone is busy with a call.
        if self.active_call.is_none() && self.incoming_call.is_none() && self.voice_room.is_none() {
            self.start_tester();
        }
    }

    /// Opens the microphone/speaker check with the currently selected devices.
    fn start_tester(&mut self) {
        self.tester = None;
        self.tester_error = None;
        let config = rustcord_voice::engine::AudioConfig {
            input: if self.settings_input.is_empty() {
                None
            } else {
                Some(self.settings_input.clone())
            },
            output: if self.settings_output.is_empty() {
                None
            } else {
                Some(self.settings_output.clone())
            },
        };
        match crate::tester::AudioTester::start(config) {
            Ok(tester) => self.tester = Some(tester),
            Err(err) => {
                self.tester_error = Some(err.clone());
                self.toast_error(format!("Проверка звука: {err}"));
            }
        }
    }

    fn stop_tester(&mut self) {
        self.tester = None;
    }

    /// Plays a tone through the call-sound output (rodio).
    fn test_ringtone_output(&mut self) {
        if let Some(player) = self.sound.as_ref() {
            player.tone(660.0, 700);
        }
    }

    /// Blocking bridge onto the private runtime; `None` when it never built.
    fn block_on<F: Future>(&self, future: F) -> Option<F::Output> {
        self.runtime
            .as_ref()
            .map(|runtime| runtime.block_on(future))
    }

    /// Like [`Self::block_on`], but flattens the future's `Result` into a
    /// toast-ready string error (also covers a missing runtime).
    fn run_ok<F, T, E>(&self, future: F) -> Result<T, String>
    where
        F: Future<Output = Result<T, E>>,
        E: std::fmt::Display,
    {
        match self.block_on(future) {
            Some(Ok(value)) => Ok(value),
            Some(Err(err)) => Err(err.to_string()),
            None => Err("внутренняя сетевая среда недоступна".to_string()),
        }
    }

    fn toast_info(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast::info(text));
    }

    fn toast_error(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast::error(text));
    }

    /// Drains client events queued by the bridge task since the last frame.
    fn pump_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.handle_event(event);
        }
    }

    fn handle_event(&mut self, event: ClientEvent) {
        match event {
            ClientEvent::Ready { invite, .. } => {
                self.invite_uri = Some(invite);
                self.refresh_members();
                self.refresh_channels_and_select();
            }
            ClientEvent::PeerUp { .. } | ClientEvent::PeerDown { .. } => self.refresh_members(),
            ClientEvent::Message { message, channel }
            | ClientEvent::MessageUpdated { message, channel } => {
                if self.selected_channel == Some(channel) {
                    self.upsert_message(message);
                }
            }
            ClientEvent::MessageDeleted { id, channel } => {
                if self.selected_channel == Some(channel) {
                    self.messages.retain(|message| message.id != id);
                }
            }
            ClientEvent::Typing { .. } => {}
            ClientEvent::IncomingCall { peer } => {
                self.incoming_call = Some(peer);
                self.play_call_sound(sound::CallSound::Ringtone);
                let name = self.display_name_for(peer);
                self.toast_info(format!("Входящий звонок: {name}"));
            }
            ClientEvent::CallActive { peer } => {
                self.stop_sounds();
                self.play_call_sound(sound::CallSound::Accept);
                self.incoming_call = None;
                self.active_call = Some(peer);
                self.call_muted = false;
                self.toast_info("Звонок начат");
            }
            ClientEvent::CallEnded { peer } => {
                self.stop_sounds();
                if self.call_outgoing && !self.call_local_end {
                    self.play_call_sound(sound::CallSound::Hangup);
                }
                self.call_outgoing = false;
                self.call_local_end = false;
                if self.incoming_call == Some(peer) || self.active_call == Some(peer) {
                    self.incoming_call = None;
                    self.active_call = None;
                    self.toast_info("Звонок завершён");
                }
            }
            ClientEvent::AttachmentReady { meta, .. } => {
                let id = meta.id;
                self.blob_meta.insert(id, meta);
                self.texture_missing.remove(&id);
            }
            ClientEvent::Error { context, message } => {
                self.last_error = Some(format!("{context}: {message}"));
                self.toast_error(format!("{context}: {message}"));
            }
        }
    }

    /// Reloads the member list from the overlay's peer snapshot.
    fn refresh_members(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(peers) = self.block_on(client.peers()) else {
            return;
        };
        let now = helpers::now_ms();
        let mut members: Vec<MemberInfo> = peers
            .into_iter()
            .map(|peer| MemberInfo {
                node: peer.node,
                name: if peer.display_name.trim().is_empty() {
                    "Участник".to_string()
                } else {
                    peer.display_name
                },
                virtual_ip: peer.vip,
                status: PresenceStatus::Online,
                last_seen_unix_ms: now - peer.last_seen_ms,
            })
            .collect();
        if let Some(node) = self.own_node
            && !members.iter().any(|member| member.node == node)
        {
            members.push(MemberInfo {
                node,
                name: self.display_name.clone(),
                virtual_ip: client.vip(),
                status: PresenceStatus::Online,
                last_seen_unix_ms: now,
            });
        }
        members.sort_by_key(|member| member.name.to_lowercase());
        self.members = members;
    }

    fn refresh_channels(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.channels = self.block_on(client.channels()).unwrap_or_default();
    }

    /// Reloads channels and selects `general` (or the first channel).
    fn refresh_channels_and_select(&mut self) {
        self.refresh_channels();
        if self.selected_channel.is_none() {
            let picked = self
                .channels
                .iter()
                .find(|channel| channel.name == "general")
                .or_else(|| self.channels.first())
                .map(|channel| channel.id);
            if let Some(id) = picked {
                self.select_channel(id);
            }
        }
    }

    /// Selects a channel and loads its recent history.
    fn select_channel(&mut self, id: ChannelId) {
        self.selected_channel = Some(id);
        self.messages.clear();
        let Some(client) = self.client.clone() else {
            return;
        };
        match self.run_ok(client.history(id, None, HISTORY_LIMIT)) {
            Ok(list) => self.messages = list,
            Err(err) => self.toast_error(format!("История недоступна: {err}")),
        }
    }

    /// Inserts or replaces a message by id, keeping chronological order.
    fn upsert_message(&mut self, message: Message) {
        if let Some(existing) = self.messages.iter_mut().find(|m| m.id == message.id) {
            *existing = message;
        } else {
            self.messages.push(message);
            self.messages.sort_by_key(|message| message.ts_unix_ms);
        }
    }

    /// The display name of a node: self, a known member, or a short id.
    fn display_name_for(&self, node: NodeId) -> String {
        if self.own_node == Some(node) {
            return self.display_name.clone();
        }
        self.members
            .iter()
            .find(|member| member.node == node)
            .map_or_else(|| short_node(node), |member| member.name.clone())
    }

    /// Sends the draft plus every queued attachment.
    fn send_draft(&mut self) {
        let Some(channel) = self.selected_channel else {
            return;
        };
        let body = std::mem::take(&mut self.draft);
        let pending = std::mem::take(&mut self.pending);
        if body.trim().is_empty() && pending.is_empty() {
            self.draft = body;
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast_error("Сеть ещё не запущена");
            self.draft = body;
            self.pending = pending;
            return;
        };
        let mut blob_ids = Vec::new();
        for attachment in pending {
            match self.run_ok(client.attach_bytes(
                attachment.name,
                attachment.mime,
                attachment.bytes,
            )) {
                Ok(meta) => {
                    self.blob_meta.insert(meta.id, meta.clone());
                    blob_ids.push(meta.id);
                }
                Err(err) => self.toast_error(format!("Вложение не отправлено: {err}")),
            }
        }
        if body.trim().is_empty() && blob_ids.is_empty() {
            return;
        }
        let backup = body.clone();
        match self.run_ok(client.send_message(channel, body, blob_ids)) {
            Ok(message) => self.upsert_message(message),
            Err(err) => {
                self.draft = backup;
                self.toast_error(format!("Сообщение не отправлено: {err}"));
            }
        }
    }

    /// Broadcasts a typing indicator, throttled to once per few seconds.
    fn note_typing(&mut self) {
        let now = helpers::now_ms();
        if now - self.last_typing_ms < TYPING_INTERVAL_MS {
            return;
        }
        let Some(channel) = self.selected_channel else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        self.last_typing_ms = now;
        let _ = self.block_on(client.send_typing(channel));
    }

    /// Queues an attachment, rejecting anything over the blob size cap.
    fn push_attachment(
        &mut self,
        name: impl Into<String>,
        mime: impl Into<String>,
        bytes: Vec<u8>,
    ) {
        let name = name.into();
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            self.toast_error(format!("Файл «{name}» больше 25 МиБ и не будет отправлен"));
            return;
        }
        self.pending.push(PendingAttachment {
            name,
            mime: mime.into(),
            bytes,
        });
    }

    /// Opens a file dialog and queues every picked file.
    fn attach_files(&mut self) {
        let Some(paths) = rfd::FileDialog::new().pick_files() else {
            return;
        };
        for path in paths {
            let Some(name) = path.file_name().map(|os| os.to_string_lossy().into_owned()) else {
                continue;
            };
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) => {
                    self.toast_error(format!("Не удалось прочитать {name}: {err}"));
                    continue;
                }
            };
            let mime = helpers::mime_for_name(&name).to_string();
            self.push_attachment(name, mime, bytes);
        }
    }

    /// Captures the primary monitor and queues the PNG.
    fn attach_screenshot(&mut self) {
        let monitors = match Screenshot::monitors() {
            Ok(monitors) => monitors,
            Err(err) => {
                self.toast_error(format!("Снимок экрана недоступен: {err}"));
                return;
            }
        };
        let Some(monitor) = monitors.into_iter().next() else {
            self.toast_error("Не найдено ни одного монитора");
            return;
        };
        match Screenshot::capture_monitor(monitor.id) {
            Ok(image) => {
                let name = format!("screenshot-{}.png", helpers::now_ms());
                self.push_attachment(name, image.mime, image.bytes);
            }
            Err(err) => self.toast_error(format!("Снимок экрана не удался: {err}")),
        }
    }

    /// Loads (and caches) a texture for a blob file, or records why not.
    fn texture_for(
        &mut self,
        ctx: &egui::Context,
        blob: BlobId,
        path: Option<PathBuf>,
    ) -> Option<egui::TextureHandle> {
        if let Some(handle) = self.textures.get(&blob) {
            return Some(handle.clone());
        }
        let path = path?;
        let Ok(bytes) = std::fs::read(&path) else {
            self.texture_missing.insert(blob);
            return None;
        };
        let Ok(decoded) = image::load_from_memory(&bytes) else {
            self.texture_failed.insert(blob);
            return None;
        };
        let rgba = decoded.to_rgba8();
        let size = [
            usize::try_from(rgba.width()).unwrap_or_default(),
            usize::try_from(rgba.height()).unwrap_or_default(),
        ];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        let handle = ctx.load_texture(
            format!("rustcord-blob-{blob}"),
            color,
            egui::TextureOptions::default(),
        );
        self.textures.insert(blob, handle.clone());
        Some(handle)
    }
}

/// Decodes a stored base32 secret back into 32 bytes.
/// Parses `host:port` bootstrap strings from a network profile.
fn parse_bootstrap(endpoints: &[String]) -> Vec<SocketAddr> {
    endpoints
        .iter()
        .filter_map(|endpoint| endpoint.parse().ok())
        .collect()
}

fn decode_secret(secret_b32: &str) -> Option<[u8; 32]> {
    let bytes = base32_decode(secret_b32).ok()?;
    bytes.try_into().ok()
}

/// Resolves an invite host (IP literal or hostname) into a socket address.
fn resolve_host(host: &str, port: u16) -> Option<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    use std::net::ToSocketAddrs as _;
    (host, port)
        .to_socket_addrs()
        .ok()?
        .find(SocketAddr::is_ipv4)
}

/// Short label for an unknown node: the first hex characters of its id.
fn short_node(node: NodeId) -> String {
    let text = node.to_string();
    format!("{}…", text.chars().take(8).collect::<String>())
}

impl Drop for ChatApp {
    fn drop(&mut self) {
        if let Some(bridge) = self.bridge.take() {
            bridge.abort();
        }
        let Some(client) = self.client.take() else {
            return;
        };
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        let _ = runtime.block_on(tokio::time::timeout(SHUTDOWN_TIMEOUT, client.shutdown()));
    }
}
