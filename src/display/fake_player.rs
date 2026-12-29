//! A player without GStreamer, for the whole-app tests and the demo: it answers like the real
//! one and keeps what it was told.

use crate::application::screen::{PlayerLink, PlayerProcess, VideoOutput};
use crate::domain::screen::{PlayerCommand, PlayerEvent};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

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
        let inner = self.0.clone();
        tokio::spawn(async move {
            let mut position_ms = 0;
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
        });
        Ok(PlayerLink { commands, events })
    }
}
