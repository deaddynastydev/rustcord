//! WebRTC audio sessions on top of `str0m`.
//!
//! Host ICE candidates only (the virtual LAN already provides reachability),
//! DTLS/SRTP are handled by str0m, and audio is G.711 µ-law at 8 kHz carried
//! in RTP. SDP offer/answer strings are exchanged by the caller.

#![forbid(unsafe_code)]
#![allow(clippy::large_futures)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer};
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

mod stun;
mod turn;

pub use stun::binding as stun_probe;
pub use stun::parse_server;
pub use turn::{TurnClient, TurnError};

use rustcord_voice::ulaw;

type Pt = str0m::media::Pt;

/// WebRTC session errors.
#[derive(Debug, Error)]
pub enum WebRtcError {
    /// SDP parsing or negotiation failed.
    #[error("sdp error: {0}")]
    Sdp(String),
    /// The RTC engine rejected an operation.
    #[error("rtc error: {0}")]
    Rtc(String),
    /// Socket failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Negotiation was attempted in the wrong order.
    #[error("no pending offer")]
    NoPendingOffer,
}

/// Result alias.
pub type Result<T, E = WebRtcError> = std::result::Result<T, E>;

/// Events emitted to the application.
#[derive(Debug, Clone)]
pub enum WebRtcEvent {
    /// ICE + DTLS + SRTP are up.
    Connected,
    /// 16 kHz PCM received from the peer.
    Audio(Vec<i16>),
    /// The connection dropped.
    Disconnected,
}

/// ICE servers for NAT traversal.
#[derive(Debug, Clone, Default)]
pub struct IceConfig {
    /// `stun:host:port` entries used to discover the public mapping.
    pub stun_servers: Vec<String>,
    /// Optional TURN relay with long-term credentials.
    pub turn: Option<TurnServer>,
}

/// TURN credentials (`turn:host:port`).
#[derive(Debug, Clone)]
pub struct TurnServer {
    /// Server URI.
    pub url: String,
    /// Long-term credential username.
    pub username: String,
    /// Long-term credential password.
    pub password: String,
}

/// A WebRTC audio session.
pub struct WebRtcSession {
    rtc: Rtc,
    socket: UdpSocket,
    turn: Option<TurnClient>,
    pending: Option<str0m::change::SdpPendingOffer>,
    mid: Option<Mid>,
    pt: Option<Pt>,
    rtp_time: u64,
    connected: bool,
    events: Option<mpsc::Sender<WebRtcEvent>>,
}

impl WebRtcSession {
    /// Creates the caller side and returns the SDP offer.
    ///
    /// # Errors
    /// Binding the UDP socket or creating the offer failed.
    pub async fn caller(bind: SocketAddr, ice: &IceConfig) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(bind).await?;
        let addr = socket.local_addr()?;
        let mut rtc = Rtc::builder()
            .enable_pcmu(true, false)
            .enable_opus(false, false)
            .build(Instant::now());
        add_host_candidate(&mut rtc, addr)?;
        let turn = gather_ice(&mut rtc, &socket, addr, ice).await;

        let mut api = rtc.sdp_api();
        let mid = api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let (offer, pending) = api
            .apply()
            .ok_or_else(|| WebRtcError::Rtc("sdp offer rejected".to_owned()))?;
        let sdp = offer.to_sdp_string();
        Ok((
            Self {
                rtc,
                socket,
                turn,
                pending: Some(pending),
                mid: Some(mid),
                pt: None,
                rtp_time: 0,
                connected: false,
                events: None,
            },
            sdp,
        ))
    }

    /// Creates the callee side; call [`Self::accept_offer`] next.
    ///
    /// # Errors
    /// Binding the UDP socket failed.
    pub async fn callee(bind: SocketAddr, ice: &IceConfig) -> Result<Self> {
        let socket = UdpSocket::bind(bind).await?;
        let addr = socket.local_addr()?;
        let mut rtc = Rtc::builder()
            .enable_pcmu(true, false)
            .enable_opus(false, false)
            .build(Instant::now());
        add_host_candidate(&mut rtc, addr)?;
        let turn = gather_ice(&mut rtc, &socket, addr, ice).await;
        Ok(Self {
            rtc,
            socket,
            turn,
            pending: None,
            mid: None,
            pt: None,
            rtp_time: 0,
            connected: false,
            events: None,
        })
    }

    /// Local UDP address.
    ///
    /// # Errors
    /// The socket has no local address.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }

    /// Callee: accepts the offer and returns the answer SDP.
    ///
    /// # Errors
    /// Malformed SDP or negotiation rejection.
    pub fn accept_offer(&mut self, sdp: &str) -> Result<String> {
        let offer =
            SdpOffer::from_sdp_string(sdp).map_err(|err| WebRtcError::Sdp(err.to_string()))?;
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|err| WebRtcError::Sdp(err.to_string()))?;
        Ok(answer.to_sdp_string())
    }

    /// Caller: applies the answer SDP.
    ///
    /// # Errors
    /// Malformed SDP, or no pending offer.
    pub fn accept_answer(&mut self, sdp: &str) -> Result<()> {
        let answer =
            SdpAnswer::from_sdp_string(sdp).map_err(|err| WebRtcError::Sdp(err.to_string()))?;
        let pending = self.pending.take().ok_or(WebRtcError::NoPendingOffer)?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|err| WebRtcError::Sdp(err.to_string()))?;
        Ok(())
    }

    /// Drives the session: ICE, DTLS, SRTP, and audio.
    pub async fn run(self, audio_in: mpsc::Receiver<Vec<i16>>, events: mpsc::Sender<WebRtcEvent>) {
        self.run_with_stop(audio_in, events, Arc::new(AtomicBool::new(false)))
            .await;
    }

    /// Like [`Self::run`], but stops when `stop` is set. The client uses this to
    /// tear a silent session down instead of leaving the microphone routed to a
    /// dead transport.
    pub async fn run_with_stop(
        mut self,
        mut audio_in: mpsc::Receiver<Vec<i16>>,
        events: mpsc::Sender<WebRtcEvent>,
        stop: Arc<AtomicBool>,
    ) {
        self.events = Some(events.clone());
        let mut buf = vec![0u8; 2048];
        let mut turn = self.turn.take();
        let turn_server = turn.as_ref().map(TurnClient::server);
        let turn_active = turn_server.is_some();
        let mut turn_tick = tokio::time::interval(Duration::from_secs(60));
        turn_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if stop.load(Ordering::Relaxed) {
                let _ = events.send(WebRtcEvent::Disconnected).await;
                return;
            }
            let timeout;
            loop {
                match self.rtc.poll_output() {
                    Ok(Output::Transmit(transmit)) => {
                        if turn.is_some() && should_relay(transmit.destination) {
                            let destination = transmit.destination;
                            let payload = transmit.contents.to_vec();
                            if let Some(turn) = turn.as_mut()
                                && let Err(err) =
                                    turn.send(&self.socket, destination, &payload).await
                            {
                                tracing::debug!(%err, "TURN send failed");
                            }
                        } else {
                            let _ = self
                                .socket
                                .send_to(&transmit.contents, transmit.destination)
                                .await;
                        }
                    }
                    Ok(Output::Timeout(at)) => {
                        timeout = at;
                        break;
                    }
                    Ok(Output::Event(event)) => {
                        self.on_event(event).await;
                    }
                    Err(err) => {
                        tracing::debug!(%err, "webrtc poll ended");
                        let _ = events.send(WebRtcEvent::Disconnected).await;
                        return;
                    }
                }
            }

            let mut refresh_turn = false;
            let deadline = tokio::time::Instant::from_std(timeout);
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => {
                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                }
                Some(pcm) = audio_in.recv() => {
                    self.send_audio(&pcm);
                }
                received = self.socket.recv_from(&mut buf) => {
                    if let Ok((len, from)) = received {
                        let local = self.socket.local_addr().unwrap_or(from);
                        if turn_server == Some(from) {
                            // Media relayed by TURN: attribute it to the peer,
                            // not to the relay server.
                            if let Some((peer, payload)) =
                                turn.as_ref().and_then(|turn| turn.receive(&buf[..len]))
                                && let Ok(receive) =
                                    Receive::new(Protocol::Udp, peer, local, &payload)
                            {
                                let _ = self
                                    .rtc
                                    .handle_input(Input::Receive(Instant::now(), receive));
                            }
                        } else if let Ok(receive) =
                            Receive::new(Protocol::Udp, from, local, &buf[..len])
                        {
                            let _ = self.rtc.handle_input(Input::Receive(Instant::now(), receive));
                        }
                    }
                }
                _ = turn_tick.tick(), if turn_active => {
                    refresh_turn = true;
                }
            }

            if refresh_turn
                && let Some(turn) = turn.as_mut()
                && let Err(err) = turn.refresh_if_needed(&self.socket).await
            {
                tracing::debug!(%err, "TURN refresh failed");
            }

            if self.rtc.is_connected() && !self.connected {
                self.connected = true;
                let _ = events.send(WebRtcEvent::Connected).await;
            }
        }
    }

    async fn on_event(&mut self, event: Event) {
        match event {
            Event::MediaAdded(added) => {
                self.mid = Some(added.mid);
                if let Some(writer) = self.rtc.writer(added.mid) {
                    self.pt = writer
                        .payload_params()
                        .find(|params| params.spec().codec == Codec::PCMU)
                        .map(str0m::format::PayloadParams::pt);
                }
            }
            Event::MediaData(data) => {
                if Some(data.pt) == self.pt {
                    let pcm8 = ulaw::decode(&data.data);
                    let pcm16: Vec<i16> =
                        pcm8.iter().flat_map(|sample| [*sample, *sample]).collect();
                    if let Some(events) = &self.events {
                        let _ = events.send(WebRtcEvent::Audio(pcm16)).await;
                    }
                }
            }
            Event::IceConnectionStateChange(state) => {
                if matches!(state, IceConnectionState::Disconnected)
                    && let Some(events) = &self.events
                {
                    let _ = events.send(WebRtcEvent::Disconnected).await;
                }
            }
            _ => {}
        }
    }

    fn send_audio(&mut self, pcm16k: &[i16]) {
        let Some(mid) = self.mid else {
            return;
        };
        let pcm8: Vec<i16> = pcm16k.iter().step_by(2).copied().collect();
        let payload = ulaw::encode(&pcm8);
        let Some(writer) = self.rtc.writer(mid) else {
            return;
        };
        let Some(params) = writer
            .payload_params()
            .find(|params| params.spec().codec == Codec::PCMU)
            .copied()
        else {
            return;
        };
        let pt = params.pt();
        if self.pt.is_none() {
            self.pt = Some(pt);
        }
        let time = MediaTime::new(self.rtp_time, params.spec().clock_rate);
        match writer.write(pt, Instant::now(), time, payload) {
            Ok(()) => {
                self.rtp_time = self.rtp_time.wrapping_add(160);
            }
            Err(err) => tracing::debug!(%err, "webrtc write failed"),
        }
    }
}

/// Discovers NAT mappings and allocates a TURN relay when configured.
async fn gather_ice(
    rtc: &mut Rtc,
    socket: &UdpSocket,
    local: SocketAddr,
    ice: &IceConfig,
) -> Option<TurnClient> {
    for uri in &ice.stun_servers {
        let Some(server) = stun::parse_server(uri) else {
            tracing::debug!(%uri, "unparsable STUN server");
            continue;
        };
        let public = stun::binding(socket, server, Duration::from_millis(500)).await;
        if let Some(public) = public {
            tracing::info!(%public, %server, "STUN server-reflexive candidate");
            if let Ok(candidate) = Candidate::server_reflexive(public, local, "udp") {
                let _ = rtc.add_local_candidate(candidate);
            }
            break;
        }
        tracing::debug!(%server, "STUN binding timed out");
    }

    let Some(turn_cfg) = &ice.turn else {
        return None;
    };
    let Some(server) = stun::parse_server(&turn_cfg.url) else {
        tracing::warn!(url = %turn_cfg.url, "unparsable TURN url");
        return None;
    };
    match TurnClient::allocate(socket, server, &turn_cfg.username, &turn_cfg.password).await {
        Ok(turn) => {
            let relay = turn.relay_addr();
            tracing::info!(%server, %relay, "TURN relay allocated");
            if let Ok(candidate) = Candidate::relayed(relay, local, "udp") {
                let _ = rtc.add_local_candidate(candidate);
            }
            Some(turn)
        }
        Err(err) => {
            tracing::warn!(%err, "TURN allocation failed; direct media only");
            None
        }
    }
}

/// Sends through TURN only when the destination is not on the local network:
/// private and loopback addresses are reachable directly, public ones are more
/// likely to need the relay.
fn should_relay(destination: SocketAddr) -> bool {
    match destination.ip() {
        std::net::IpAddr::V4(ip) => !(ip.is_private() || ip.is_loopback() || ip.is_link_local()),
        std::net::IpAddr::V6(ip) => !ip.is_loopback(),
    }
}

fn add_host_candidate(rtc: &mut Rtc, addr: SocketAddr) -> Result<()> {
    let candidate =
        Candidate::host(addr, "udp").map_err(|err| WebRtcError::Sdp(err.to_string()))?;
    rtc.add_local_candidate(candidate)
        .ok_or_else(|| WebRtcError::Sdp("host candidate rejected".to_owned()))?;
    Ok(())
}
