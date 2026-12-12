//! Microphone capture and speaker playback (cpal), with device selection.
//!
//! Capture is resampled to 16 kHz mono and delivered as 320-sample PCM frames
//! every 20 ms. Playback mixes all incoming peers at 16 kHz, pre-buffers
//! 120 ms to absorb network jitter, and upsamples to the device rate.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thiserror::Error;

use crate::codec::FRAME_SAMPLES;
use crate::ulaw;

/// Preferred audio devices; empty means the OS default.
#[derive(Debug, Clone, Default)]
pub struct AudioConfig {
    /// Input (microphone) device name.
    pub input: Option<String>,
    /// Output (speaker) device name.
    pub output: Option<String>,
}

/// Voice engine errors.
#[derive(Debug, Error)]
pub enum VoiceError {
    /// The platform has no audio backend in this build.
    #[error("audio is not supported on this platform")]
    Unsupported,
    /// No input or output device is available.
    #[error("no audio device: {0}")]
    NoDevice(String),
    /// cpal or the OS refused the stream.
    #[error("audio backend error: {0}")]
    Backend(String),
}

/// Result alias for this crate.
pub type Result<T, E = VoiceError> = std::result::Result<T, E>;

/// Names of available microphones (empty on unsupported platforms).
#[must_use]
#[cfg(not(target_os = "android"))]
pub fn input_devices() -> Vec<String> {
    use cpal::traits::HostTrait as _;
    let host = cpal::default_host();
    let mut names: Vec<String> = host
        .input_devices()
        .map(|devices| devices.map(|device| device.to_string()).collect::<Vec<_>>())
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names
}

/// Names of available speakers.
#[must_use]
#[cfg(not(target_os = "android"))]
pub fn output_devices() -> Vec<String> {
    use cpal::traits::HostTrait as _;
    let host = cpal::default_host();
    let mut names: Vec<String> = host
        .output_devices()
        .map(|devices| devices.map(|device| device.to_string()).collect::<Vec<_>>())
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names
}

/// Android has no cpal backend here.
#[must_use]
#[cfg(target_os = "android")]
pub fn input_devices() -> Vec<String> {
    Vec::new()
}

/// Android has no cpal backend here.
#[must_use]
#[cfg(target_os = "android")]
pub fn output_devices() -> Vec<String> {
    Vec::new()
}

/// A running audio engine.
pub struct AudioEngine {
    stop: std::sync::mpsc::Sender<()>,
    muted: Arc<AtomicBool>,
    playback: Arc<Mutex<VecDeque<i32>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AudioEngine {
    /// Opens the default microphone and speaker.
    ///
    /// # Errors
    /// Returns [`VoiceError::NoDevice`] when the OS has no default device.
    #[cfg(not(target_os = "android"))]
    pub fn start<F>(on_frame: F) -> Result<Self>
    where
        F: FnMut(Vec<i16>) + Send + 'static,
    {
        Self::start_with(AudioConfig::default(), on_frame)
    }

    /// Opens the configured (or default) microphone and speaker.
    ///
    /// # Errors
    /// Returns [`VoiceError::NoDevice`] when the chosen device is missing.
    #[cfg(not(target_os = "android"))]
    pub fn start_with<F>(config: AudioConfig, on_frame: F) -> Result<Self>
    where
        F: FnMut(Vec<i16>) + Send + 'static,
    {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let muted = Arc::new(AtomicBool::new(false));
        let playback = Arc::new(Mutex::new(VecDeque::<i32>::new()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();

        let thread_muted = Arc::clone(&muted);
        let thread_playback = Arc::clone(&playback);
        let thread = std::thread::Builder::new()
            .name("cup-audio".to_owned())
            .spawn(move || {
                let streams = match run_streams(&config, &thread_muted, &thread_playback, on_frame)
                {
                    Ok(streams) => streams,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                while stop_rx.try_recv().is_err() {
                    std::thread::sleep(Duration::from_millis(50));
                }
                drop(streams);
            })
            .map_err(|err| VoiceError::Backend(err.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop: stop_tx,
                muted,
                playback,
                thread: Some(thread),
            }),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(VoiceError::Backend("audio thread died".to_owned())),
        }
    }

    /// Stub for platforms without cpal.
    ///
    /// # Errors
    /// Always [`VoiceError::Unsupported`].
    #[cfg(target_os = "android")]
    pub fn start<F>(_on_frame: F) -> Result<Self>
    where
        F: FnMut(Vec<i16>) + Send + 'static,
    {
        Err(VoiceError::Unsupported)
    }

    /// Stub for platforms without cpal.
    ///
    /// # Errors
    /// Always [`VoiceError::Unsupported`].
    #[cfg(target_os = "android")]
    pub fn start_with<F>(_config: AudioConfig, _on_frame: F) -> Result<Self>
    where
        F: FnMut(Vec<i16>) + Send + 'static,
    {
        Err(VoiceError::Unsupported)
    }

    /// Mixes received 16 kHz PCM into the playback buffer.
    pub fn mix(&self, samples: &[i16]) {
        let Ok(mut buffer) = self.playback.lock() else {
            return;
        };
        let max = 4_800usize; // 300 ms at 16 kHz
        let len = buffer.len();
        if len > max {
            buffer.drain(..len - max);
        }
        for (index, sample) in samples.iter().enumerate() {
            let value = i32::from(*sample);
            if index < buffer.len() {
                let current = buffer[index];
                buffer[index] = (current + value).clamp(-32768, 32767);
            } else {
                buffer.push_back(value);
            }
        }
    }

    /// Queues samples for playback (same as [`Self::mix`]).
    pub fn play(&self, samples: &[i16]) {
        self.mix(samples);
    }

    /// Queues a µ-law payload for playback.
    pub fn play_ulaw(&self, payload: &[u8]) {
        self.mix(&ulaw::decode(payload));
    }

    /// Samples still waiting in the playback buffer.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.playback.lock().map_or(0, |buffer| buffer.len())
    }

    /// Whether the microphone is muted.
    #[must_use]
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// Mutes or unmutes the microphone.
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(not(target_os = "android"))]
fn run_streams<F>(
    config: &AudioConfig,
    muted: &Arc<AtomicBool>,
    playback: &Arc<Mutex<VecDeque<i32>>>,
    mut on_frame: F,
) -> Result<(cpal::Stream, cpal::Stream)>
where
    F: FnMut(Vec<i16>) + Send + 'static,
{
    use cpal::traits::{DeviceTrait as _, StreamTrait as _};

    let host = cpal::default_host();
    let input = pick_input(&host, config.input.as_deref())?;
    let output = pick_output(&host, config.output.as_deref())?;

    let input_cfg = input
        .default_input_config()
        .map_err(|err| VoiceError::Backend(err.to_string()))?;
    let output_cfg = output
        .default_output_config()
        .map_err(|err| VoiceError::Backend(err.to_string()))?;

    let in_rate = input_cfg.sample_rate();
    let in_channels = usize::from(input_cfg.channels());
    let input_stream_cfg: cpal::StreamConfig = input_cfg.into();

    let mut pending: Vec<i16> = Vec::new();
    let capture_muted = Arc::clone(muted);
    let mut emit = move |pcm: &[i16]| {
        if capture_muted.load(Ordering::Relaxed) {
            return;
        }
        let mono = ulaw::resample(pcm, in_rate, 16_000);
        pending.extend_from_slice(&mono);
        while pending.len() >= FRAME_SAMPLES {
            let frame: Vec<i16> = pending.drain(..FRAME_SAMPLES).collect();
            on_frame(frame);
        }
    };

    let input_stream = input
        .build_input_stream(
            input_stream_cfg,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                if in_channels == 0 {
                    return;
                }
                let mono: Vec<i16> = data
                    .chunks(in_channels)
                    .map(|frame| {
                        let sum: f32 = frame.iter().sum();
                        let value = (sum / frame.len() as f32).clamp(-1.0, 1.0);
                        (value * f32::from(i16::MAX)) as i16
                    })
                    .collect();
                emit(&mono);
            },
            |err| tracing::warn!(%err, "audio input error"),
            None,
        )
        .map_err(|err| VoiceError::Backend(err.to_string()))?;

    let out_rate = output_cfg.sample_rate();
    let out_channels = usize::from(output_cfg.channels());
    let output_stream_cfg: cpal::StreamConfig = output_cfg.into();
    let playback_buffer = Arc::clone(playback);
    let mut position = 0.0f64;
    let mut current = 0.0f32;
    let mut started = false;
    let step = 16_000.0 / f64::from(out_rate);
    let output_stream = output
        .build_output_stream(
            output_stream_cfg,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let Ok(mut buffer) = playback_buffer.lock() else {
                    return;
                };
                for frame in data.chunks_mut(out_channels.max(1)) {
                    if !started {
                        // Pre-buffer 120 ms so network jitter does not starve
                        // the speaker with gaps.
                        if buffer.len() >= 1_920 {
                            started = true;
                        } else {
                            for sample in frame {
                                *sample = 0.0;
                            }
                            continue;
                        }
                    }
                    position += step;
                    if position >= 1.0 {
                        position -= 1.0;
                        current = buffer
                            .pop_front()
                            .map_or(current * 0.97, |sample| sample as f32 / 32768.0);
                    }
                    for sample in frame {
                        *sample = current;
                    }
                }
            },
            |err| tracing::warn!(%err, "audio output error"),
            None,
        )
        .map_err(|err| VoiceError::Backend(err.to_string()))?;

    input_stream
        .play()
        .map_err(|err| VoiceError::Backend(err.to_string()))?;
    output_stream
        .play()
        .map_err(|err| VoiceError::Backend(err.to_string()))?;

    Ok((input_stream, output_stream))
}

#[cfg(not(target_os = "android"))]
fn pick_input(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device> {
    use cpal::traits::HostTrait as _;
    if let Some(name) = name {
        if let Ok(devices) = host.input_devices() {
            for device in devices {
                if device.to_string() == name {
                    return Ok(device);
                }
            }
        }
        tracing::warn!(%name, "selected microphone missing; falling back to default");
    }
    host.default_input_device()
        .ok_or_else(|| VoiceError::NoDevice("microphone".to_owned()))
}

#[cfg(not(target_os = "android"))]
fn pick_output(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device> {
    use cpal::traits::HostTrait as _;
    if let Some(name) = name {
        if let Ok(devices) = host.output_devices() {
            for device in devices {
                if device.to_string() == name {
                    return Ok(device);
                }
            }
        }
        tracing::warn!(%name, "selected speaker missing; falling back to default");
    }
    host.default_output_device()
        .ok_or_else(|| VoiceError::NoDevice("speakers".to_owned()))
}
