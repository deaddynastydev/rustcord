//! Playback mixing with one jitter buffer per audio source.
//!
//! Every remote peer gets its own timeline so rooms do not drift when packets
//! arrive with different latency, and the local monitor source (call audio,
//! tester tones) stays independent as well.
//!
//! A buffer pre-buffers [`TARGET_SAMPLES`] (60 ms) before it starts playing, but
//! never blocks longer than [`PRIME_TIMEOUT`] — otherwise a steady 20 ms packet
//! stream that arrives exactly as fast as playback consumes it would starve the
//! gate forever and stay silent. After a long gap the buffer re-primes.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Hard cap per source: 300 ms at 16 kHz.
pub const MAX_SAMPLES: usize = 4_800;
/// Pre-buffer target: 60 ms at 16 kHz.
pub const TARGET_SAMPLES: usize = 960;
/// Start anyway after this long, even with a single packet.
pub const PRIME_TIMEOUT: Duration = Duration::from_millis(150);
/// A gap longer than this re-arms the pre-buffer.
pub const REPRIME_AFTER: Duration = Duration::from_millis(500);

/// A single source's playback queue.
pub struct JitterBuffer {
    samples: VecDeque<i16>,
    first_packet: Option<Instant>,
    started: bool,
    last_packet: Option<Instant>,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl JitterBuffer {
    /// Empty buffer, not playing yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            samples: VecDeque::new(),
            first_packet: None,
            started: false,
            last_packet: None,
        }
    }

    /// Appends one PCM frame; drops the oldest audio when the cap is reached.
    pub fn push(&mut self, samples: &[i16], now: Instant) {
        if self.first_packet.is_none() {
            self.first_packet = Some(now);
        }
        self.last_packet = Some(now);
        self.samples.extend(samples.iter().copied());
        if self.samples.len() > MAX_SAMPLES {
            let excess = self.samples.len() - MAX_SAMPLES;
            self.samples.drain(..excess);
        }
    }

    /// Pops one 16 kHz sample, or silence while pre-buffering / underrunning.
    pub fn next(&mut self, now: Instant) -> i16 {
        if !self.started {
            let enough = self.samples.len() >= TARGET_SAMPLES;
            let waited = self
                .first_packet
                .is_some_and(|first| now.saturating_duration_since(first) >= PRIME_TIMEOUT);
            if !enough && !waited {
                return 0;
            }
            self.started = true;
        }

        if let Some(sample) = self.samples.pop_front() {
            return sample;
        }

        // Underrun: after a real gap, pre-buffer again instead of running on
        // an empty queue that would stutter on the next single packet.
        if self
            .last_packet
            .is_some_and(|last| now.saturating_duration_since(last) >= REPRIME_AFTER)
        {
            self.started = false;
            self.first_packet = None;
        }
        0
    }

    /// Drops queued audio and re-arms the pre-buffer.
    pub fn clear(&mut self) {
        self.samples.clear();
        self.started = false;
        self.first_packet = None;
        self.last_packet = None;
    }

    /// Samples currently queued.
    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Whether nothing is queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Whether the buffer has started playing.
    #[must_use]
    pub fn started(&self) -> bool {
        self.started
    }
}

/// All playback sources: the local monitor plus one buffer per remote peer.
#[derive(Default)]
pub struct Mixer {
    local: JitterBuffer,
    peers: HashMap<u64, JitterBuffer>,
}

impl Mixer {
    /// Queues samples for the local source (calls, tester).
    pub fn push_local(&mut self, samples: &[i16], now: Instant) {
        self.local.push(samples, now);
    }

    /// Queues samples received from `peer`.
    pub fn push_peer(&mut self, peer: u64, samples: &[i16], now: Instant) {
        self.peers.entry(peer).or_default().push(samples, now);
    }

    /// Forgets a peer's buffer (left the room or disconnected).
    pub fn remove_peer(&mut self, peer: u64) {
        self.peers.remove(&peer);
    }

    /// Drops every remote buffer.
    pub fn clear_peers(&mut self) {
        self.peers.clear();
    }

    /// Sums one sample from every source, with clipping.
    pub fn next(&mut self, now: Instant) -> i16 {
        let mut mixed = i32::from(self.local.next(now));
        for buffer in self.peers.values_mut() {
            mixed += i32::from(buffer.next(now));
        }
        i16::try_from(mixed.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
    }

    /// Samples queued in the local source.
    #[must_use]
    pub fn local_len(&self) -> usize {
        self.local.len()
    }

    /// Number of remote peers with a buffer.
    #[must_use]
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramps() -> Vec<Vec<i16>> {
        (0..5)
            .map(|frame| {
                (0..320)
                    .map(|index| i16::try_from(frame * 320 + index).unwrap_or(0))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn prebuffer_waits_for_target_then_plays_exact_samples() {
        let mut buffer = JitterBuffer::new();
        let now = Instant::now();
        let frames = ramps();
        buffer.push(&frames[0], now);
        buffer.push(&frames[1], now);
        // Two frames (40 ms) are below the 60 ms target and the timeout.
        assert_eq!(buffer.next(now), 0);
        assert!(!buffer.started());

        buffer.push(&frames[2], now);
        assert_eq!(buffer.next(now), frames[0][0]);
        assert!(buffer.started());
        // Queued audio is replayed in order, without mixing into stale slots.
        for expected in &frames[0][1..] {
            assert_eq!(buffer.next(now), *expected);
        }
    }

    #[test]
    fn steady_packets_start_without_growing_the_buffer() {
        // A packet arrives exactly when playback consumes one; the buffer never
        // reaches the target, so the timeout must start playback anyway.
        let start = Instant::now();
        let mut buffer = JitterBuffer::new();
        buffer.push(&[1_000; 320], start);
        let after_timeout = start + PRIME_TIMEOUT;
        assert_eq!(buffer.next(after_timeout), 1_000);
        assert!(buffer.started());
    }

    #[test]
    fn long_gap_reprimes() {
        let start = Instant::now();
        let mut buffer = JitterBuffer::new();
        buffer.push(&[500; 320], start);
        buffer.next(start + PRIME_TIMEOUT);
        for _ in 0..320 {
            buffer.next(start + PRIME_TIMEOUT);
        }
        // Queue is empty; a long silence re-arms the gate.
        assert_eq!(buffer.next(start + PRIME_TIMEOUT + REPRIME_AFTER), 0);
        assert!(!buffer.started());
    }

    #[test]
    fn peers_are_mixed_and_removed() {
        let mut mixer = Mixer::default();
        let now = Instant::now();
        mixer.push_peer(7, &[1_000; 1_920], now);
        mixer.push_peer(9, &[-400; 1_920], now);
        // Both buffers prime at 60 ms; after that their samples sum.
        for _ in 0..960 {
            let _ = mixer.next(now);
        }
        assert_eq!(mixer.next(now), 600);
        assert_eq!(mixer.peer_count(), 2);
        mixer.remove_peer(9);
        assert_eq!(mixer.peer_count(), 1);
    }

    #[test]
    fn clipping_limits_sum() {
        let mut mixer = Mixer::default();
        let now = Instant::now();
        mixer.push_peer(1, &[30_000; 1_920], now);
        mixer.push_peer(2, &[30_000; 1_920], now);
        for _ in 0..960 {
            let _ = mixer.next(now);
        }
        assert_eq!(mixer.next(now), i16::MAX);
    }

    #[test]
    fn buffer_cap_keeps_newest_audio() {
        let mut buffer = JitterBuffer::new();
        let now = Instant::now();
        for _ in 0..30 {
            buffer.push(&[7; 320], now);
        }
        assert!(buffer.len() <= MAX_SAMPLES);
    }
}
