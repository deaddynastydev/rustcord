//! Post-handshake transport records: AAD-capable ChaCha20-Poly1305 with a
//! monotonic nonce counter and a 64-entry sliding replay window
//! (PROTOCOL.md §2 DATA body, §3).

use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, KeyInit, Payload},
};

use crate::error::CryptoError;

/// Size of the little-endian nonce counter prefix on the wire.
pub const COUNTER_LEN: usize = 8;
/// Poly1305 tag size.
pub const TAG_LEN: usize = 16;
/// Smallest possible transport record.
pub const MIN_RECORD_LEN: usize = COUNTER_LEN + TAG_LEN;
/// Sliding replay window size (PROTOCOL.md §3).
pub const REPLAY_WINDOW: u64 = 64;

/// 64-entry sliding replay window over record counters.
///
/// Counters above the highest seen counter are always accepted; counters
/// inside the last `REPLAY_WINDOW` counters are accepted exactly once; older
/// counters are rejected.
#[derive(Debug, Clone)]
struct ReplayWindow {
    highest: u64,
    /// Bit `i` marks counter `highest - i` as received (only for `i < 64`).
    bits: u64,
    empty: bool,
}

impl ReplayWindow {
    const fn new() -> Self {
        Self {
            highest: 0,
            bits: 0,
            empty: true,
        }
    }

    /// Window membership check without mutation.
    fn allows(&self, counter: u64) -> bool {
        if self.empty || counter > self.highest {
            return true;
        }
        let offset = self.highest - counter;
        offset < REPLAY_WINDOW && (self.bits >> offset) & 1 == 0
    }

    /// Marks `counter` as received. Only call after [`Self::allows`].
    fn accept(&mut self, counter: u64) {
        if self.empty {
            self.empty = false;
            self.highest = counter;
            self.bits = 1;
            return;
        }
        if counter > self.highest {
            let shift = counter - self.highest;
            self.bits = if shift >= REPLAY_WINDOW {
                1
            } else {
                (self.bits << shift) | 1
            };
            self.highest = counter;
        } else {
            self.bits |= 1 << (self.highest - counter);
        }
    }
}

/// An established Noise session in transport mode.
///
/// `seal` produces self-describing records: an 8-byte little-endian nonce
/// counter followed by the ChaCha20-Poly1305 ciphertext of the plaintext with
/// the caller's AAD. The cipher nonce is the Noise convention — four zero
/// bytes followed by the 64-bit little-endian counter. `open` rejects
/// truncated, tampered, replayed, and too-old records.
pub struct Transport {
    send_cipher: ChaCha20Poly1305,
    recv_cipher: ChaCha20Poly1305,
    send_counter: u64,
    /// Set once the final nonce (`u64::MAX`) has been consumed.
    exhausted: bool,
    recv_window: ReplayWindow,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("send_counter", &self.send_counter)
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// Builds a transport directly from two 32-byte cipher keys.
    ///
    /// Normally produced via [`NoiseSession::into_transport`]; public so that
    /// a session's keys can be persisted and restored (rekey/resume flows).
    /// `send_key` encrypts outgoing records, `recv_key` verifies incoming
    /// records; both sides must pass mirrored keys.
    #[must_use]
    pub fn new(send_key: [u8; 32], recv_key: [u8; 32]) -> Self {
        let mut send_key_array = Key::default();
        send_key_array.copy_from_slice(&send_key);
        let mut recv_key_array = Key::default();
        recv_key_array.copy_from_slice(&recv_key);
        Self {
            send_cipher: ChaCha20Poly1305::new(&send_key_array),
            recv_cipher: ChaCha20Poly1305::new(&recv_key_array),
            send_counter: 0,
            exhausted: false,
            recv_window: ReplayWindow::new(),
        }
    }

    fn nonce(counter: u64) -> Nonce {
        let mut nonce = Nonce::default();
        nonce[4..].copy_from_slice(&counter.to_le_bytes());
        nonce
    }

    /// Encrypts `plaintext` under `aad` and prefixes the record with its
    /// nonce counter. Counters are strictly monotonic.
    ///
    /// # Errors
    /// Fails when the nonce counter is exhausted (`u64::MAX` is the last
    /// usable value per the Noise cipher rules).
    pub fn seal(&mut self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if self.exhausted {
            return Err(CryptoError::NonceExhausted);
        }
        let counter = self.send_counter;
        let ciphertext = self.send_cipher.encrypt(
            &Self::nonce(counter),
            Payload {
                msg: plaintext,
                aad,
            },
        )?;
        // `u64::MAX` is the final usable nonce per the Noise cipher rules;
        // consuming it poisons the sender.
        if counter == u64::MAX {
            self.exhausted = true;
        } else {
            self.send_counter = counter + 1;
        }
        let mut record = Vec::with_capacity(COUNTER_LEN + ciphertext.len());
        record.extend_from_slice(&counter.to_le_bytes());
        record.extend_from_slice(&ciphertext);
        Ok(record)
    }

    /// Verifies and decrypts a record produced by `seal` on the peer.
    ///
    /// # Errors
    /// [`CryptoError::Truncated`] for short records,
    /// [`CryptoError::Replay`] for counters that were replayed or fell out of
    /// the 64-entry window, and [`CryptoError::Decrypt`] for tag failures
    /// (tamper, wrong key, or wrong AAD).
    pub fn open(&mut self, aad: &[u8], record: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if record.len() < MIN_RECORD_LEN {
            return Err(CryptoError::Truncated);
        }
        let counter_bytes: [u8; COUNTER_LEN] = record[..COUNTER_LEN]
            .try_into()
            .map_err(|_| CryptoError::Truncated)?;
        let counter = u64::from_le_bytes(counter_bytes);
        if !self.recv_window.allows(counter) {
            return Err(CryptoError::Replay);
        }
        let plaintext = self.recv_cipher.decrypt(
            &Self::nonce(counter),
            Payload {
                msg: &record[COUNTER_LEN..],
                aad,
            },
        )?;
        self.recv_window.accept(counter);
        Ok(plaintext)
    }

    #[cfg(test)]
    pub(crate) fn with_counters(send_key: [u8; 32], recv_key: [u8; 32], send_counter: u64) -> Self {
        let transport = Self::new(send_key, recv_key);
        Self {
            send_cipher: transport.send_cipher,
            recv_cipher: transport.recv_cipher,
            send_counter,
            exhausted: false,
            recv_window: ReplayWindow::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_exhaustion_is_reported_cleanly() {
        let mut transport = Transport::with_counters([1u8; 32], [2u8; 32], u64::MAX - 1);
        let first = transport.seal(&[], b"a").unwrap();
        assert_eq!(&first[..8], &(u64::MAX - 1).to_le_bytes());
        let second = transport.seal(&[], b"b").unwrap();
        assert_eq!(&second[..8], &u64::MAX.to_le_bytes());
        match transport.seal(&[], b"c") {
            Err(CryptoError::NonceExhausted) => {}
            other => panic!("expected NonceExhausted, got {other:?}"),
        }
    }

    #[test]
    fn replay_window_rejects_replays_and_ancient_counters() {
        let mut window = ReplayWindow::new();
        for counter in [10u64, 8, 9, 73, 60] {
            assert!(window.allows(counter));
            window.accept(counter);
        }
        assert!(window.allows(74)); // newer than highest
        assert!(window.allows(72)); // in-window, unseen
        assert!(!window.allows(73)); // replay
        assert!(!window.allows(10)); // replay, still inside the window
        assert!(!window.allows(9)); // 64 behind the highest: too old
        assert!(window.allows(59)); // 14 behind: in-window, unseen
        window.accept(1000);
        // The window now covers 937..=1000; 936 and below are too old.
        assert!(window.allows(937));
        assert!(!window.allows(936));
    }

    #[test]
    fn window_shift_keeps_recent_counters() {
        let mut window = ReplayWindow::new();
        window.accept(0);
        window.accept(63);
        assert!(!window.allows(0)); // seen: replay
        assert!(!window.allows(63)); // seen: replay
        assert!(window.allows(30)); // in-window, unseen
        assert!(window.allows(64)); // newer than highest
        window.accept(64);
        assert!(!window.allows(63)); // seen
        assert!(!window.allows(0)); // now 64 behind the highest: too old
        assert!(window.allows(62)); // in-window, unseen
        assert!(window.allows(65)); // fresh
    }
}
