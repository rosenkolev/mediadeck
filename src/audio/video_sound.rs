//! The sound of the screen's player while a video with sound plays (plan, "Sharing one HDMI
//! port"): the video takes it like any source, the phone it replaced pauses, and the sound
//! cards close at once so the video player can open the HDMI device.

use crate::application::bluetooth::Command;
use crate::application::screen::SoundHold;
use crate::audio::app::{App, Source};
use crate::audio::player::{resume_network, Lease};
use crate::audio::players::Player;
use crate::domain::playback::{network_takes_over, phone_to_resume, Takeover};
use crate::domain::players;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the sources that played wait to let go of the cards.
const FREE_WITHIN: Duration = Duration::from_millis(1500);

struct VideoSound {
    app: Arc<App>,
    player: Arc<Player>,
    lease: Lease,
    /// The phone the video paused: it plays again afterwards.
    resume: Option<String>,
    /// The network music the video stopped (URL, where it was): it plays again afterwards.
    music: Option<(String, u64)>,
}

impl SoundHold for VideoSound {
    fn lost(&self) -> bool {
        self.lease.stopped()
    }
}

impl Drop for VideoSound {
    fn drop(&mut self) {
        self.player.output.release(&self.lease);
        self.app.notify();
        if let Some((uri, at)) = self.music.take().filter(|_| self.player.output.current() == Source::Idle) {
            return resume_network(&self.app, &self.player, uri, at);
        }
        if let Some(phone) = phone_to_resume(self.player.output.current(), self.resume.take()) {
            self.app.bluetooth.send(Command::Resume(phone));
        }
    }
}

/// The player the output `device` plays in.
pub fn player_of(app: &App, device: &str) -> Option<String> {
    players::players(&app.cfg().audio).into_iter().find(|p| p.outputs.iter().any(|o| o == device)).map(|p| p.id)
}

/// Take the sound of the player that `device` plays in. Blocks until its cards are closed, at
/// most `FREE_WITHIN`.
pub fn take(app: &Arc<App>, device: &str) -> Box<dyn SoundHold> {
    let player = app.player(&player_of(app, device).unwrap_or_default());
    let net = &player.net;
    let music = (!net.paused.load(Ordering::Relaxed))
        .then(|| (net.uri.lock().unwrap().clone(), net.position_ms.load(Ordering::Relaxed)));
    let (lease, previous) = player.output.claim(Source::Video, None);
    let music = music.filter(|_| previous.as_ref().is_some_and(|p| p.source == Source::Network));
    let mut resume = None;
    if let Takeover::PausePhone { phone, resume: again } =
        network_takes_over(previous.as_ref(), app.cfg().audio.resume_bluetooth)
    {
        app.preempt_phone(&phone);
        resume = again.then_some(phone);
    }
    // The stream that played stops on its own and keeps its cards open for what comes next:
    // here the video player needs them now.
    let since = Instant::now();
    loop {
        player.evict_parked();
        let playing = player.status.lock().unwrap().stream.is_some();
        if (!playing && !player.parked()) || since.elapsed() >= FREE_WITHIN {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Let the cards close (eviction closes them in the background).
    std::thread::sleep(Duration::from_millis(100));
    app.notify();
    Box::new(VideoSound { app: app.clone(), player, lease, resume, music })
}

/// The volume of the player that `device` plays in, capped by the highest volume.
pub fn volume(app: &App, device: &str) -> u8 {
    let cfg = app.cfg();
    let id = player_of(app, device).unwrap_or_default();
    players::volume(&cfg.audio, &id).unwrap_or(50).min(cfg.audio.max_volume)
}
