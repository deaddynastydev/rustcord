//! Call sound effects: ringtone, ringback, accept clink and glass shatter.
//!
//! Custom MP3/WAV/OGG files can replace any sound; defaults are synthesized in
//! [`defaults`] so the bundle stays license-clean.

use std::io::Cursor;
use std::sync::mpsc::{self, Sender};
use std::thread;

use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player, Source as _};

mod defaults;

/// One of the four call sounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallSound {
    /// Incoming ringtone (looped).
    Ringtone,
    /// Outgoing ringback — paper cup with a shuffling cube (looped).
    Ringback,
    /// Call accepted — two champagne glasses.
    Accept,
    /// Call dropped — a full glass shatters.
    Hangup,
}

impl CallSound {
    /// Default synthesized WAV for this sound.
    #[must_use]
    pub fn default_wav(self) -> Vec<u8> {
        match self {
            Self::Ringtone => defaults::ringtone(),
            Self::Ringback => defaults::ringback(),
            Self::Accept => defaults::accept_clink(),
            Self::Hangup => defaults::hangup_shatter(),
        }
    }

    /// Whether the sound loops while the state lasts.
    #[must_use]
    pub fn looped(self) -> bool {
        matches!(self, Self::Ringtone | Self::Ringback)
    }
}

enum Command {
    Play { bytes: Vec<u8>, looped: bool },
    Stop,
}

/// Plays call sounds on a dedicated thread (cpal streams are not `Send`).
pub struct SoundPlayer {
    commands: Option<Sender<Command>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl SoundPlayer {
    /// Starts the sound thread; `None` when no output device is available.
    #[must_use]
    pub fn new() -> Option<Self> {
        let (commands, receiver) = mpsc::channel::<Command>();
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        let thread = thread::Builder::new()
            .name("cup-sounds".to_owned())
            .spawn(move || {
                let Ok(sink) = DeviceSinkBuilder::open_default_sink() else {
                    let _ = ready_tx.send(false);
                    return;
                };
                let player = Player::connect_new(sink.mixer());
                let _ = ready_tx.send(true);
                run(&receiver, &player, &sink);
            })
            .ok()?;
        if ready_rx.recv().ok()? {
            Some(Self {
                commands: Some(commands),
                thread: Some(thread),
            })
        } else {
            None
        }
    }

    /// Plays a sound, preferring `custom` (MP3/WAV/OGG path) over the default.
    pub fn play(&self, sound: CallSound, custom: Option<&str>) {
        if let Some(commands) = self.commands.as_ref() {
            let _ = commands.send(Command::Play {
                bytes: resolve(sound, custom),
                looped: sound.looped(),
            });
        }
    }

    /// Plays a one-shot preview (never loops).
    pub fn preview(&self, sound: CallSound, custom: Option<&str>) {
        if let Some(commands) = self.commands.as_ref() {
            let _ = commands.send(Command::Play {
                bytes: resolve(sound, custom),
                looped: false,
            });
        }
    }

    /// Plays a generated sine tone (speaker check, independent of the mic).
    pub fn tone(&self, frequency: f32, millis: u64) {
        if let Some(commands) = self.commands.as_ref() {
            let _ = commands.send(Command::Play {
                bytes: defaults::tone(frequency, millis),
                looped: false,
            });
        }
    }

    /// Stops whatever is playing.
    pub fn stop(&self) {
        if let Some(commands) = self.commands.as_ref() {
            let _ = commands.send(Command::Stop);
        }
    }
}

impl Drop for SoundPlayer {
    fn drop(&mut self) {
        if let Some(commands) = self.commands.as_ref() {
            let _ = commands.send(Command::Stop);
        }
        // Closing the channel ends the loop; otherwise `recv` would block and
        // the join below would hang the whole app on exit.
        drop(self.commands.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn resolve(sound: CallSound, custom: Option<&str>) -> Vec<u8> {
    custom
        .and_then(|path| std::fs::read(path).ok())
        .filter(|bytes| !bytes.is_empty())
        .unwrap_or_else(|| sound.default_wav())
}

fn run(receiver: &mpsc::Receiver<Command>, player: &Player, _sink: &MixerDeviceSink) {
    while let Ok(command) = receiver.recv() {
        match command {
            Command::Play { bytes, looped } => {
                player.stop();
                if let Ok(decoder) = rodio::Decoder::try_from(Cursor::new(bytes)) {
                    if looped {
                        player.append(decoder.repeat_infinite());
                    } else {
                        player.append(decoder);
                    }
                    player.play();
                }
            }
            Command::Stop => player.stop(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_device_available() {
        match SoundPlayer::new() {
            Some(player) => {
                player.preview(CallSound::Accept, None);
                thread::sleep(std::time::Duration::from_millis(600));
                player.stop();
                println!("SOUND: output device opened and preview played");
            }
            None => println!("SOUND: no output device on this machine"),
        }
    }

    #[test]
    fn custom_path_is_used_when_readable() {
        let dir = std::env::temp_dir().join("cup-sound-test");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("x.wav");
        std::fs::write(&path, CallSound::Ringtone.default_wav()).expect("write");
        let bytes = resolve(CallSound::Ringtone, Some(&path.display().to_string()));
        assert_eq!(bytes.len(), CallSound::Ringtone.default_wav().len());
        let fallback = resolve(CallSound::Ringtone, Some("Z:/nope.mp3"));
        assert!(fallback.len() > 1000);
    }
}
