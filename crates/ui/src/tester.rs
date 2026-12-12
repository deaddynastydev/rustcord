//! Live microphone/ speaker check for the settings window.
//!
//! The tester opens its own [`AudioEngine`] (the same one calls use), exposes a
//! peak level meter for the microphone and can push a test tone through the
//! playback buffer. It is dropped when the settings window closes so the device
//! is free again for calls.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rustcord_voice::engine::{AudioConfig, AudioEngine};

/// A running audio check.
pub struct AudioTester {
    engine: Arc<AudioEngine>,
    peak: Arc<AtomicU32>,
    frames: Arc<AtomicU32>,
    /// Smoothed level for the meter, 0.0..=1.0.
    level: f32,
}

impl AudioTester {
    /// Opens the configured devices and starts measuring the microphone.
    ///
    /// # Errors
    /// Returns a message when the microphone or speaker cannot be opened.
    pub fn start(config: AudioConfig) -> Result<Self, String> {
        let peak = Arc::new(AtomicU32::new(0));
        let frames = Arc::new(AtomicU32::new(0));
        let peak_cb = Arc::clone(&peak);
        let frames_cb = Arc::clone(&frames);
        let engine = AudioEngine::start_with(config, move |pcm| {
            frames_cb.fetch_add(1, Ordering::Relaxed);
            let level = pcm
                .iter()
                .map(|sample| u32::from(sample.unsigned_abs()))
                .max()
                .unwrap_or(0);
            peak_cb.fetch_max(level, Ordering::Relaxed);
        })
        .map_err(|err| err.to_string())?;
        Ok(Self {
            engine: Arc::new(engine),
            peak,
            frames,
            level: 0.0,
        })
    }

    /// Refreshes and returns the smoothed microphone level (0.0..=1.0).
    pub fn level(&mut self) -> f32 {
        let peak = self.peak.swap(0, Ordering::Relaxed);
        let instant = f32::from(u16::try_from(peak).unwrap_or(u16::MAX)) / 32_768.0;
        // Fast attack, slow release, so speech is visible instead of flickering.
        if instant > self.level {
            self.level = instant;
        } else {
            self.level = (self.level * 0.80).max(instant);
        }
        self.level
    }

    /// Number of 20 ms microphone frames captured so far.
    #[must_use]
    pub fn frames(&self) -> u32 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Plays a short sine tone through the voice playback path.
    pub fn tone(&self, frequency: f64, millis: u64) {
        let engine = Arc::clone(&self.engine);
        std::thread::spawn(move || {
            let step = std::f64::consts::TAU * frequency / 16_000.0;
            let mut phase = 0.0_f64;
            let chunks = millis / 20;
            for _ in 0..chunks {
                let mut chunk = Vec::with_capacity(320);
                for _ in 0..320 {
                    phase += step;
                    chunk.push((phase.sin() * 7_000.0) as i16);
                }
                engine.mix(&chunk);
                std::thread::sleep(Duration::from_millis(20));
            }
        });
    }
}
