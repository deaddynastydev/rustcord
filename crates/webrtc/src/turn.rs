//! Minimal TURN (RFC 5766) client: allocate, permissions, channel binding and
//! `ChannelData` framing over UDP.
//!
//! Media keeps flowing through `str0m`; this module only provides the relayed
//! candidate address and the wire framing, so the session can send every
//! non-local datagram through the TURN server instead of directly.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::net::UdpSocket;

use crate::stun::{
    self, ALLOCATE_REQUEST, ALLOCATE_SUCCESS, CHANNEL_BIND_REQUEST, CREATE_PERMISSION_REQUEST,
    Message, REFRESH_REQUEST,
};

const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
const ATTR_LIFETIME: u16 = 0x000D;
const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;

/// Permission lifetime recommended by RFC 5766 (5 minutes, refresh earlier).
const PERMISSION_REFRESH: Duration = Duration::from_secs(240);
/// Channel lifetime.
const CHANNEL_REFRESH: Duration = Duration::from_secs(280);

/// TURN client errors.
#[derive(Debug, Error)]
pub enum TurnError {
    /// Socket or timeout failure.
    #[error("turn io: {0}")]
    Io(String),
    /// The server rejected the allocation.
    #[error("turn rejected allocation: {0}")]
    Rejected(String),
    /// A response was malformed.
    #[error("turn protocol: {0}")]
    Protocol(String),
}

/// An active TURN allocation.
pub struct TurnClient {
    server: SocketAddr,
    relay: SocketAddr,
    username: String,
    realm: String,
    nonce: String,
    key: [u8; 16],
    channel: u16,
    peer: Option<SocketAddr>,
    permission_at: Option<Instant>,
    channel_at: Option<Instant>,
    expires_at: Instant,
}

impl TurnClient {
    /// Allocates a relay address on `server` using long-term credentials.
    ///
    /// # Errors
    /// Network failures, a rejected allocation, or a malformed response.
    pub async fn allocate(
        socket: &UdpSocket,
        server: SocketAddr,
        username: &str,
        password: &str,
    ) -> Result<Self, TurnError> {
        let mut realm = String::new();
        let mut nonce = String::new();

        for _attempt in 0..3 {
            let mut request = Message::new(ALLOCATE_REQUEST);
            request.push(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]);
            if !realm.is_empty() {
                request
                    .push(0x0006, username.as_bytes().to_vec())
                    .push(0x0014, realm.as_bytes().to_vec())
                    .push(0x0015, nonce.as_bytes().to_vec());
            }
            let key = if realm.is_empty() {
                None
            } else {
                Some(stun::long_term_key(username, &realm, password))
            };
            let response = exchange(socket, server, &request, key.as_ref()).await?;

            if response.kind == ALLOCATE_SUCCESS {
                let relay = response
                    .xor_relayed_address()
                    .ok_or_else(|| TurnError::Protocol("no relayed address".to_owned()))?;
                let lifetime = response.lifetime().unwrap_or(600);
                let key = key.ok_or_else(|| TurnError::Protocol("unauthenticated".to_owned()))?;
                return Ok(Self {
                    server,
                    relay,
                    username: username.to_owned(),
                    realm,
                    nonce,
                    key,
                    channel: 0x4001,
                    peer: None,
                    permission_at: None,
                    channel_at: None,
                    expires_at: Instant::now() + Duration::from_secs(u64::from(lifetime.max(60))),
                });
            }

            match response.error_code() {
                Some(401) => {
                    realm = response
                        .realm()
                        .ok_or_else(|| TurnError::Protocol("401 without realm".to_owned()))?;
                    nonce = response
                        .nonce()
                        .ok_or_else(|| TurnError::Protocol("401 without nonce".to_owned()))?;
                }
                Some(438) => {
                    // Stale nonce: retry with the fresh one.
                    nonce = response
                        .nonce()
                        .ok_or_else(|| TurnError::Protocol("438 without nonce".to_owned()))?;
                }
                Some(code) => {
                    return Err(TurnError::Rejected(format!("error {code}")));
                }
                None => {
                    return Err(TurnError::Protocol("unexpected response".to_owned()));
                }
            }
        }

        Err(TurnError::Rejected(
            "allocation retries exhausted".to_owned(),
        ))
    }

    /// The relayed address advertised as an ICE candidate.
    #[must_use]
    pub fn relay_addr(&self) -> SocketAddr {
        self.relay
    }

    /// TURN server address.
    #[must_use]
    pub fn server(&self) -> SocketAddr {
        self.server
    }

    /// Sends media to `peer` through the allocation, binding permission and
    /// channel on first use (and refreshing them as they age out).
    ///
    /// # Errors
    /// The TURN server did not confirm the permission/channel.
    pub async fn send(
        &mut self,
        socket: &UdpSocket,
        peer: SocketAddr,
        payload: &[u8],
    ) -> Result<(), TurnError> {
        if self.peer != Some(peer) || self.permission_expired() {
            self.create_permission(socket, peer).await?;
            self.bind_channel(socket, peer).await?;
            self.peer = Some(peer);
        }

        let length = u16::try_from(payload.len())
            .map_err(|_| TurnError::Protocol("payload too large".to_owned()))?;
        let mut frame = Vec::with_capacity(4 + payload.len() + 3);
        frame.extend_from_slice(&self.channel.to_be_bytes());
        frame.extend_from_slice(&length.to_be_bytes());
        frame.extend_from_slice(payload);
        while frame.len() % 4 != 0 {
            frame.push(0);
        }
        socket
            .send_to(&frame, self.server)
            .await
            .map_err(|err| TurnError::Io(err.to_string()))?;
        Ok(())
    }

    /// Refreshes the allocation when half of its lifetime has passed.
    ///
    /// # Errors
    /// The refresh request failed.
    pub async fn refresh_if_needed(&mut self, socket: &UdpSocket) -> Result<(), TurnError> {
        if Instant::now() + Duration::from_secs(60) < self.expires_at {
            return Ok(());
        }
        let mut request = Message::new(REFRESH_REQUEST);
        request
            .push(0x0006, self.username.as_bytes().to_vec())
            .push(0x0014, self.realm.as_bytes().to_vec())
            .push(0x0015, self.nonce.as_bytes().to_vec())
            .push(ATTR_LIFETIME, 600u32.to_be_bytes().to_vec());
        let response = exchange(socket, self.server, &request, Some(&self.key)).await?;
        if let Some(lifetime) = response.lifetime() {
            self.expires_at = Instant::now() + Duration::from_secs(u64::from(lifetime.max(60)));
        }
        Ok(())
    }

    /// Decodes a datagram received from the TURN server into `(peer, payload)`.
    #[must_use]
    pub fn receive(&self, datagram: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        if datagram.len() >= 4 && datagram[0] & 0xC0 == 0x40 {
            let channel = u16::from_be_bytes([datagram[0], datagram[1]]);
            if channel != self.channel {
                return None;
            }
            let length = usize::from(u16::from_be_bytes([datagram[2], datagram[3]]));
            let end = (4 + length).min(datagram.len());
            let peer = self.peer?;
            return Some((peer, datagram[4..end].to_vec()));
        }

        let message = Message::decode(datagram)?;
        if message.kind != stun::DATA_INDICATION {
            return None;
        }
        let peer = message.xor_peer_address()?;
        Some((peer, message.data()?.to_vec()))
    }

    fn permission_expired(&self) -> bool {
        self.permission_at
            .is_none_or(|at| at.elapsed() >= PERMISSION_REFRESH)
    }

    async fn create_permission(
        &mut self,
        socket: &UdpSocket,
        peer: SocketAddr,
    ) -> Result<(), TurnError> {
        let mut request = Message::new(CREATE_PERMISSION_REQUEST);
        let transaction = request.transaction;
        request
            .push(0x0006, self.username.as_bytes().to_vec())
            .push(0x0014, self.realm.as_bytes().to_vec())
            .push(0x0015, self.nonce.as_bytes().to_vec())
            .push(
                ATTR_XOR_PEER_ADDRESS,
                stun::encode_xor_address(peer, &transaction, true),
            );
        let response = exchange(socket, self.server, &request, Some(&self.key)).await?;
        if response.kind & 0x0110 != 0x0100 {
            let code = response.error_code().unwrap_or(0);
            return Err(TurnError::Rejected(format!("permission error {code}")));
        }
        self.permission_at = Some(Instant::now());
        Ok(())
    }

    async fn bind_channel(
        &mut self,
        socket: &UdpSocket,
        peer: SocketAddr,
    ) -> Result<(), TurnError> {
        let fresh = self
            .channel_at
            .is_some_and(|at| at.elapsed() >= CHANNEL_REFRESH);
        if !fresh && self.channel_at.is_some() {
            return Ok(());
        }
        let mut request = Message::new(CHANNEL_BIND_REQUEST);
        let transaction = request.transaction;
        request
            .push(0x0006, self.username.as_bytes().to_vec())
            .push(0x0014, self.realm.as_bytes().to_vec())
            .push(0x0015, self.nonce.as_bytes().to_vec())
            .push(ATTR_CHANNEL_NUMBER, {
                let mut value = self.channel.to_be_bytes().to_vec();
                value.extend_from_slice(&[0, 0]);
                value
            })
            .push(
                ATTR_XOR_PEER_ADDRESS,
                stun::encode_xor_address(peer, &transaction, true),
            );
        let response = exchange(socket, self.server, &request, Some(&self.key)).await?;
        if response.kind & 0x0110 != 0x0100 {
            let code = response.error_code().unwrap_or(0);
            return Err(TurnError::Rejected(format!("channel error {code}")));
        }
        self.channel_at = Some(Instant::now());
        Ok(())
    }
}

async fn exchange(
    socket: &UdpSocket,
    server: SocketAddr,
    request: &Message,
    key: Option<&[u8; 16]>,
) -> Result<Message, TurnError> {
    let bytes = request.encode(key);
    socket
        .send_to(&bytes, server)
        .await
        .map_err(|err| TurnError::Io(err.to_string()))?;

    let mut buf = vec![0u8; 2048];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(TurnError::Io("timeout waiting for TURN".to_owned()));
        }
        let received = tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await;
        let Ok(Ok((len, from))) = received else {
            return Err(TurnError::Io("TURN read failed".to_owned()));
        };
        if from != server {
            continue;
        }
        let Some(message) = Message::decode(&buf[..len]) else {
            continue;
        };
        if message.transaction != request.transaction {
            continue;
        }
        return Ok(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ATTR_ERROR_CODE: u16 = 0x0009;
    const ATTR_REALM: u16 = 0x0014;
    const ATTR_NONCE: u16 = 0x0015;
    const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;

    /// Tiny TURN server: 401 without credentials, allocation and channel echo.
    fn mock_server(socket: UdpSocket) -> SocketAddr {
        let addr = socket.local_addr().expect("addr");
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut channel: Option<u16> = None;
            loop {
                let Ok((len, from)) = socket.recv_from(&mut buf).await else {
                    return;
                };
                let datagram = &buf[..len];
                if datagram.len() >= 4 && datagram[0] & 0xC0 == 0x40 {
                    if let Some(channel) = channel {
                        let length = usize::from(u16::from_be_bytes([datagram[2], datagram[3]]));
                        let mut reply = Vec::new();
                        reply.extend_from_slice(&channel.to_be_bytes());
                        reply.extend_from_slice(&u16::try_from(length).unwrap_or(0).to_be_bytes());
                        reply.extend_from_slice(&datagram[4..4 + length]);
                        let _ = socket.send_to(&reply, from).await;
                    }
                    continue;
                }
                let Some(request) = Message::decode(datagram) else {
                    continue;
                };
                let mut response = Message {
                    kind: request.kind | 0x0100,
                    transaction: request.transaction,
                    attributes: Vec::new(),
                };
                let authenticated = request.get(0x0006).is_some();
                if authenticated {
                    match request.kind {
                        ALLOCATE_REQUEST | REFRESH_REQUEST => {
                            response
                                .push(ATTR_LIFETIME, 600u32.to_be_bytes().to_vec())
                                .push(
                                    ATTR_XOR_RELAYED_ADDRESS,
                                    stun::encode_xor_address(
                                        "192.0.2.77:50000".parse().expect("addr"),
                                        &request.transaction,
                                        true,
                                    ),
                                );
                        }
                        CHANNEL_BIND_REQUEST => {
                            channel = request.channel_number();
                        }
                        _ => {}
                    }
                } else {
                    response.kind = request.kind | 0x0110;
                    response
                        .push(ATTR_ERROR_CODE, vec![0, 0, 4, 1, b'n', b'o'])
                        .push(ATTR_REALM, b"example.org".to_vec())
                        .push(ATTR_NONCE, b"nonce-1".to_vec());
                }
                let _ = socket.send_to(&response.encode(None), from).await;
            }
        });
        addr
    }

    #[tokio::test]
    async fn allocates_and_relays_channel_data() {
        let server = UdpSocket::bind("127.0.0.1:0").await.expect("server");
        let server_addr = mock_server(server);

        let client = UdpSocket::bind("127.0.0.1:0").await.expect("client");
        let mut turn = TurnClient::allocate(&client, server_addr, "user", "pass")
            .await
            .expect("allocate");
        assert_eq!(
            turn.relay_addr(),
            "192.0.2.77:50000".parse::<SocketAddr>().expect("addr")
        );

        let peer: SocketAddr = "198.51.100.9:62000".parse().expect("peer");
        turn.send(&client, peer, b"hello").await.expect("send");

        let mut buf = vec![0u8; 2048];
        let (len, from) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut buf))
            .await
            .expect("timeout")
            .expect("recv");
        assert_eq!(from, server_addr);
        let (decoded_peer, payload) = turn.receive(&buf[..len]).expect("channel data");
        assert_eq!(decoded_peer, peer);
        assert_eq!(payload, b"hello");
    }
}
