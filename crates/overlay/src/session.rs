//! Per-peer Noise session state machine (`docs/PROTOCOL.md` §3,
//! `docs/OVERLAY-CLIENT.md` §1.4).

use std::time::{Duration, Instant};

use rustcord_crypto::{Identity, NoiseSession, Transport};
use rustcord_proto::{NetworkId, NodeId};

use crate::error::OverlayError;

/// Handshake message retransmit interval (UDP loss recovery).
pub(crate) const RETRANSMIT_INTERVAL: Duration = Duration::from_secs(1);

/// Give up on a handshake (reset to `Connecting`) after this long.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Lifecycle of a peer session (`docs/OVERLAY-CLIENT.md` §1.4:
/// `Connecting → Handshaking → Up → Closed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionState {
    /// Known endpoint, no handshake yet.
    Connecting,
    /// Noise handshake in flight.
    Handshaking,
    /// Transport keys established.
    Up,
    /// Terminal; the table entry is removed shortly after.
    Closed,
}

/// Noise handshake plus transport state for one peer.
#[derive(Debug)]
pub(crate) struct Session {
    /// Current lifecycle state.
    pub(crate) state: SessionState,
    /// True when this side drives the handshake (lexicographically smaller
    /// node id, `docs/OVERLAY-CLIENT.md` §1.4).
    pub(crate) initiator: bool,
    noise: Option<NoiseSession>,
    /// Set once the handshake completes.
    pub(crate) transport: Option<Transport>,
    /// Last handshake message sent, for retransmission.
    pub(crate) last_sent: Option<Vec<u8>>,
    handshake_started: Option<Instant>,
    last_send: Option<Instant>,
}

impl Session {
    pub(crate) fn new() -> Self {
        Self {
            state: SessionState::Connecting,
            initiator: false,
            noise: None,
            transport: None,
            last_sent: None,
            handshake_started: None,
            last_send: None,
        }
    }

    /// Starts an IK handshake as initiator; returns message 1 to send.
    ///
    /// # Errors
    /// Propagates [`rustcord_crypto::CryptoError`].
    pub(crate) fn start_initiator(
        &mut self,
        identity: &Identity,
        network_id: &NetworkId,
        remote: &NodeId,
    ) -> Result<Vec<u8>, OverlayError> {
        let mut hs = NoiseSession::initiator(identity, network_id, remote)?;
        let msg1 = hs.write_handshake(&[])?;
        self.noise = Some(hs);
        self.state = SessionState::Handshaking;
        self.initiator = true;
        self.last_sent = Some(msg1.clone());
        let now = Instant::now();
        self.handshake_started = Some(now);
        self.last_send = Some(now);
        Ok(msg1)
    }

    /// Arms the responder role; message 1 arrives later via [`Self::on_msg1`].
    ///
    /// # Errors
    /// Propagates [`rustcord_crypto::CryptoError`].
    pub(crate) fn start_responder(
        &mut self,
        identity: &Identity,
        network_id: &NetworkId,
    ) -> Result<(), OverlayError> {
        self.noise = Some(NoiseSession::responder(identity, network_id)?);
        self.state = SessionState::Handshaking;
        self.initiator = false;
        self.last_sent = None;
        let now = Instant::now();
        self.handshake_started = Some(now);
        self.last_send = None;
        Ok(())
    }

    /// Responder step: consumes message 1, returns message 2 to send, and
    /// derives transport keys — snow's IK handshake completes after message
    /// 2, so the responder is up as soon as the reply is on the wire.
    ///
    /// # Errors
    /// Propagates crypto errors; [`rustcord_crypto::CryptoError::KeysMissing`]
    /// when the session was never armed.
    pub(crate) fn on_msg1(&mut self, msg: &[u8]) -> Result<Vec<u8>, OverlayError> {
        let mut hs = self
            .noise
            .take()
            .ok_or(rustcord_crypto::CryptoError::KeysMissing)?;
        hs.read_handshake(msg)?;
        let msg2 = hs.write_handshake(&[])?;
        self.transport = Some(hs.into_transport()?);
        self.state = SessionState::Up;
        self.last_sent = Some(msg2.clone());
        self.last_send = Some(Instant::now());
        Ok(msg2)
    }

    /// Initiator step: consumes message 2 and derives transport keys. snow's
    /// IK handshake completes here; nothing further is sent on the handshake
    /// channel.
    ///
    /// # Errors
    /// Propagates crypto errors; [`rustcord_crypto::CryptoError::KeysMissing`]
    /// when no handshake was started.
    pub(crate) fn on_msg2(&mut self, msg: &[u8]) -> Result<(), OverlayError> {
        let mut hs = self
            .noise
            .take()
            .ok_or(rustcord_crypto::CryptoError::KeysMissing)?;
        hs.read_handshake(msg)?;
        self.transport = Some(hs.into_transport()?);
        self.state = SessionState::Up;
        self.last_sent = None;
        self.last_send = None;
        Ok(())
    }

    /// Retransmits the pending handshake message when due. Returns the bytes
    /// to resend, or `None` when nothing is due. Resets the session to
    /// [`SessionState::Connecting`] once [`HANDSHAKE_TIMEOUT`] elapses.
    pub(crate) fn retransmit(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.state != SessionState::Handshaking {
            return None;
        }
        let started = self.handshake_started?;
        if now.duration_since(started) > HANDSHAKE_TIMEOUT {
            tracing::debug!("handshake timed out, resetting to Connecting");
            *self = Session::new();
            return None;
        }
        if self.initiator && self.last_sent.is_none() {
            return None; // responder armed, nothing sent yet
        }
        let last_send = self.last_send?;
        if now.duration_since(last_send) < RETRANSMIT_INTERVAL {
            return None;
        }
        self.last_send = Some(now);
        self.last_sent.clone()
    }

    /// Aborts an in-flight handshake back to [`SessionState::Connecting`].
    pub(crate) fn reset(&mut self) {
        *self = Session::new();
    }
}
