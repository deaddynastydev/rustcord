//! Noise handshake wrapper: `Noise_IK_25519_ChaChaPoly_BLAKE2s`
//! (PROTOCOL.md В§3).

use rustcord_proto::{NetworkId, NodeId};
use sha2::Sha256;
use snow::{Builder, HandshakeState, params::NoiseParams};
use x25519_dalek::PublicKey;

use crate::{error::CryptoError, identity::Identity, transport::Transport};

/// The negotiated Noise pattern string (PROTOCOL.md В§3).
pub const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

/// ASCII prefix of the handshake prologue.
pub const PROLOGUE_PREFIX: &[u8] = b"rustcord-v1";

/// Hard upper bound for a single handshake message in either direction
/// (PROTOCOL.md В§2, NOISE body limit).
pub const MAX_HANDSHAKE_LEN: usize = 1024;

/// HKDF info label for transport key derivation.
const TRANSPORT_INFO: &[u8] = b"rustcord-transport-v1";

/// Builds the handshake prologue: `b"rustcord-v1" || network_id`.
///
/// Binding the prologue to the network id means two peers only complete a
/// handshake when both sides agree on the network, and Noise transcripts
/// cannot be replayed across networks.
#[must_use]
pub fn prologue(network_id: &NetworkId) -> Vec<u8> {
    let mut prologue = Vec::with_capacity(PROLOGUE_PREFIX.len() + 16);
    prologue.extend_from_slice(PROLOGUE_PREFIX);
    prologue.extend_from_slice(network_id.as_bytes());
    prologue
}

/// One half of an in-progress Noise IK handshake.
///
/// The initiator knows the responder's static key in advance (it is the
/// responder's [`NodeId`]); the responder learns the initiator's static key
/// from the first handshake message.
///
/// Note: because the prologue binds the handshake to a network id, the
/// constructors take it explicitly.
pub struct NoiseSession {
    state: HandshakeState,
    /// Local X25519 static secret, kept for transport key derivation.
    local_static: x25519_dalek::StaticSecret,
    /// Initiator role.
    initiator: bool,
    /// Remote X25519 static public key: known upfront by the initiator,
    /// learned from `get_remote_static()` by the responder.
    remote_static: Option<PublicKey>,
}

impl std::fmt::Debug for NoiseSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoiseSession")
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

impl NoiseSession {
    fn build(
        identity: &Identity,
        network_id: &NetworkId,
        remote: Option<&NodeId>,
    ) -> Result<Self, CryptoError> {
        let params: NoiseParams = NOISE_PATTERN.parse()?;
        let local_static = identity.x25519_secret();
        let prologue_vec = prologue(network_id);
        let remote_public = remote.map(crate::ed25519_pub_to_x25519).transpose()?;
        let mut builder = Builder::new(params)
            .prologue(&prologue_vec)?
            .local_private_key(local_static.as_bytes())?;
        if let Some(public) = remote_public.as_ref() {
            builder = builder.remote_public_key(public.as_bytes())?;
        }
        let state = if remote.is_some() {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        Ok(Self {
            state,
            local_static,
            initiator: remote.is_some(),
            remote_static: remote_public,
        })
    }

    /// Creates the initiator role. `remote` is the responder's node id, whose
    /// X25519 static key is derived from its Ed25519 public key.
    pub fn initiator(
        identity: &Identity,
        network_id: &NetworkId,
        remote: &NodeId,
    ) -> Result<Self, CryptoError> {
        Self::build(identity, network_id, Some(remote))
    }

    /// Creates the responder role for `identity`.
    pub fn responder(identity: &Identity, network_id: &NetworkId) -> Result<Self, CryptoError> {
        Self::build(identity, network_id, None)
    }

    /// Sends the next handshake message carrying `payload`; returns the wire
    /// bytes. Errors if the handshake is already finished or the message would
    /// exceed [`MAX_HANDSHAKE_LEN`].
    pub fn write_handshake(&mut self, payload: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if self.is_finished() {
            return Err(CryptoError::HandshakeAlreadyFinished);
        }
        let mut buffer = [0u8; MAX_HANDSHAKE_LEN];
        let len = self.state.write_message(payload, &mut buffer)?;
        if len > MAX_HANDSHAKE_LEN {
            return Err(CryptoError::HandshakeTooLarge);
        }
        Ok(buffer[..len].to_vec())
    }

    /// Consumes the peer's handshake message and returns the plaintext payload
    /// it carried. Errors if the handshake is already finished or the message
    /// exceeds [`MAX_HANDSHAKE_LEN`].
    pub fn read_handshake(&mut self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if self.is_finished() {
            return Err(CryptoError::HandshakeAlreadyFinished);
        }
        if message.len() > MAX_HANDSHAKE_LEN {
            return Err(CryptoError::HandshakeTooLarge);
        }
        let mut buffer = [0u8; MAX_HANDSHAKE_LEN];
        let len = self.state.read_message(message, &mut buffer)?;
        Ok(buffer[..len].to_vec())
    }

    /// True once this side has sent and received every handshake message.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// Exits handshake mode and derives the transport cipher keys.
    ///
    /// `snow` 0.10 keeps its transport cipher state private and does not
    /// support AAD, so records are instead sealed/opened by this crate's
    /// [`Transport`]. The record keys are derived as
    /// `HKDF-SHA256(ikm = X25519(ss), salt = handshake_hash)`: the ikm is the
    /// static-static Diffie-Hellman secret вЂ” unknown to passive observers and
    /// only computable by the two peers that completed the authenticated IK
    /// handshake вЂ” and the public transcript hash salt binds the keys to this
    /// exact handshake, preventing cross-transcript key reuse.
    pub fn into_transport(self) -> Result<Transport, CryptoError> {
        let mut transcript = [0u8; 32];
        transcript.copy_from_slice(self.state.get_handshake_hash());
        let remote_static = if let Some(public) = self.remote_static {
            public
        } else {
            let bytes = self
                .state
                .get_remote_static()
                .ok_or(CryptoError::KeysMissing)?;
            let mut raw = [0u8; 32];
            raw.copy_from_slice(bytes);
            PublicKey::from(raw)
        };
        let shared = self.local_static.diffie_hellman(&remote_static);

        let hkdf = hkdf::Hkdf::<Sha256>::new(Some(&transcript), shared.as_bytes());
        let mut okm = [0u8; 64];
        hkdf.expand(TRANSPORT_INFO, &mut okm)
            .map_err(|_| CryptoError::KeyDerivation)?;
        let mut i2r = [0u8; 32];
        i2r.copy_from_slice(&okm[..32]);
        let mut r2i = [0u8; 32];
        r2i.copy_from_slice(&okm[32..]);

        let (send_key, recv_key) = if self.initiator {
            (i2r, r2i)
        } else {
            (r2i, i2r)
        };
        Ok(Transport::new(send_key, recv_key))
    }
}
