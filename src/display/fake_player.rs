//! A player without GStreamer, for the whole-app tests and the demo: it answers like the real
//! one and keeps what it was told. A video with sound sends a tone on the sound pipe.

use crate::application::screen::{PlayerLink, PlayerProcess, VideoOutput};
use crate::domain::screen::{PlayerCommand, PlayerEvent, SOUND_CHANNELS, SOUND_RATE};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const TONE_HZ: f32 = 440.0;
const TONE_AMPLITUDE: f32 = 8000.0;
const CHUNK: Duration = Duration::from_millis(20);

#[derive(Clone, Default)]
pub struct FakePlayer(Arc<Inner>);

#[derive(Default)]
struct Inner {
    told: Mutex<Vec<String>>,
    silent_videos: AtomicBool,
    started: AtomicUsize,
    crash: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    inject: Mutex<Option<mpsc::UnboundedSender<PlayerEvent>>>,
}

impl FakePlayer {
    /// Every command so far, as the JSON line the real player would read.
    pub fn told(&self) -> Vec<String> {
        self.0.told.lock().unwrap().clone()
    }

    /// Videos from now on have no sound.
    pub fn silent_videos(&self, silent: bool) {
        self.0.silent_videos.store(silent, Ordering::Relaxed);
    }

    /// How many times the player was started.
    pub fn started(&self) -> usize {
        self.0.started.load(Ordering::Relaxed)
    }

    /// The process dies.
    pub fn crash(&self) {
        if let Some(crash) = self.0.crash.lock().unwrap().take() {
            let _ = crash.send(());
        }
    }

    /// The video that plays reaches its end.
    pub fn end_video(&self) {
        if let Some(inject) = self.0.inject.lock().unwrap().as_ref() {
            let _ = inject.send(PlayerEvent::Ended);
        }
    }
}

impl PlayerProcess for FakePlayer {
    fn missing(&self) -> Option<String> {
        None
    }

    fn spawn(&self, output: &VideoOutput) -> std::io::Result<PlayerLink> {
        self.0.started.fetch_add(1, Ordering::Relaxed);
        self.0.told.lock().unwrap().push(format!("start {}", output.device));
        let (commands, mut wanted) = mpsc::unbounded_channel::<PlayerCommand>();
        let (told, events) = mpsc::unbounded_channel();
        let (inject, mut injected) = mpsc::unbounded_channel();
        let (crash, mut crashed) = tokio::sync::oneshot::channel();
        *self.0.crash.lock().unwrap() = Some(crash);
        *self.0.inject.lock().unwrap() = Some(inject);
        let _ = told.send(PlayerEvent::Ready { decoders: vec!["fakedec".into()] });
        let (sound, sound_in) = super::process::pipe()?;
        let (sounding, alive) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(true)));
        let (tone_on, tone_alive) = (sounding.clone(), alive.clone());
        std::thread::spawn(move || send_tone(sound_in, &tone_on, &tone_alive));
        let inner = self.0.clone();
        tokio::spawn(async move {
            let mut position_ms = 0;
            let mut video_sound = false;
            loop {
                let command = tokio::select! {
                    c = wanted.recv() => match c { Some(c) => c, None => break },
                    Some(e) = injected.recv() => {
                        let _ = told.send(e);
                        continue;
                    }
                    _ = &mut crashed => break,
                };
                if command != PlayerCommand::Ping {
                    inner.told.lock().unwrap().push(serde_json::to_string(&command).unwrap_or_default());
                }
                match &command {
                    PlayerCommand::Video { sound, .. } => {
                        video_sound = *sound;
                        sounding.store(*sound, Ordering::Relaxed);
                    }
                    PlayerCommand::Resume => sounding.store(video_sound, Ordering::Relaxed),
                    PlayerCommand::Pause
                    | PlayerCommand::Suspend
                    | PlayerCommand::Black
                    | PlayerCommand::Photo { .. } => sounding.store(false, Ordering::Relaxed),
                    _ => {}
                }
                let reply = match command {
                    PlayerCommand::Probe { uri } => Some(PlayerEvent::Probed {
                        uri,
                        has_audio: !inner.silent_videos.load(Ordering::Relaxed),
                        has_video: true,
                        duration_ms: 90_000,
                    }),
                    PlayerCommand::Photo { .. } => Some(PlayerEvent::Showing),
                    PlayerCommand::Video { position_ms: at, .. } => {
                        position_ms = at;
                        Some(PlayerEvent::Playing { position_ms, duration_ms: 90_000 })
                    }
                    PlayerCommand::Pause => Some(PlayerEvent::Paused { position_ms }),
                    PlayerCommand::Resume => Some(PlayerEvent::Playing { position_ms, duration_ms: 90_000 }),
                    PlayerCommand::Ping => Some(PlayerEvent::Pong),
                    _ => None,
                };
                if let Some(reply) = reply {
                    let _ = told.send(reply);
                }
            }
            alive.store(false, Ordering::Relaxed);
        });
        Ok(PlayerLink { commands, events, sound: Arc::new(sound) })
    }
}

/// A 440 Hz tone as the real player sends a video's sound, in real time, while `sounding`.
/// Never blocks: what MediaDeck doesn't read in time is lost, as a full pipe would stall a
/// real player instead.
fn send_tone(mut pipe: std::fs::File, sounding: &AtomicBool, alive: &AtomicBool) {
    // SAFETY: sets a flag on a descriptor this function owns.
    unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    let frames = (SOUND_RATE as usize * CHUNK.as_millis() as usize) / 1000;
    let step = TONE_HZ * std::f32::consts::TAU / SOUND_RATE as f32;
    let mut phase = 0f32;
    while alive.load(Ordering::Relaxed) {
        if sounding.load(Ordering::Relaxed) {
            let mut bytes = Vec::with_capacity(frames * SOUND_CHANNELS as usize * 2);
            for _ in 0..frames {
                let value = ((phase.sin() * TONE_AMPLITUDE) as i16).to_le_bytes();
                for _ in 0..SOUND_CHANNELS {
                    bytes.extend(value);
                }
                phase = (phase + step) % std::f32::consts::TAU;
            }
            // 20 ms is less than PIPE_BUF: written whole or not at all.
            if let Err(e) = pipe.write(&bytes) {
                if e.kind() != std::io::ErrorKind::WouldBlock {
                    return; // MediaDeck stopped reading for good
                }
            }
        }
        std::thread::sleep(CHUNK);
    }
}
