//! WebRTC audio sessions on top of `str0m`.
//!
//! Host ICE candidates only (the virtual LAN already provides reachability),
//! DTLS/SRTP are handled by str0m, and audio is G.711 µ-law at 8 kHz carried
//! in RTP. SDP offer/answer strings are exchanged by the caller.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::time::Instant;

use str0m::change::{SdpAnswer, SdpOffer};
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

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

/// A WebRTC audio session.
pub struct WebRtcSession {
    rtc: Rtc,
    socket: UdpSocket,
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
    pub async fn caller(bind: SocketAddr) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(bind).await?;
        let addr = socket.local_addr()?;
        let mut rtc = Rtc::builder()
            .enable_pcmu(true, false)
            .enable_opus(false, false)
            .build(Instant::now());
        add_host_candidate(&mut rtc, addr)?;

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
    pub async fn callee(bind: SocketAddr) -> Result<Self> {
        let socket = UdpSocket::bind(bind).await?;
        let addr = socket.local_addr()?;
        let mut rtc = Rtc::builder()
            .enable_pcmu(true, false)
            .enable_opus(false, false)
            .build(Instant::now());
        add_host_candidate(&mut rtc, addr)?;
        Ok(Self {
            rtc,
            socket,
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
    pub async fn run(
        mut self,
        mut audio_in: mpsc::Receiver<Vec<i16>>,
        events: mpsc::Sender<WebRtcEvent>,
    ) {
        self.events = Some(events.clone());
        let mut buf = vec![0u8; 2048];
        loop {
            let timeout;
            loop {
                match self.rtc.poll_output() {
                    Ok(Output::Transmit(transmit)) => {
                        let _ = self
                            .socket
                            .send_to(&transmit.contents, transmit.destination)
                            .await;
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
                        if let Ok(receive) = Receive::new(Protocol::Udp, from, local, &buf[..len]) {
                            let _ = self.rtc.handle_input(Input::Receive(Instant::now(), receive));
                        }
                    }
                }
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

fn add_host_candidate(rtc: &mut Rtc, addr: SocketAddr) -> Result<()> {
    let candidate =
        Candidate::host(addr, "udp").map_err(|err| WebRtcError::Sdp(err.to_string()))?;
    rtc.add_local_candidate(candidate)
        .ok_or_else(|| WebRtcError::Sdp("host candidate rejected".to_owned()))?;
    Ok(())
}
