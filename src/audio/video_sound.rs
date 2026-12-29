//! The sound of the screen's player while a video with sound plays: the video takes it like
//! any source, and the phone it replaced pauses. The player sends the video's sound as PCM on
//! a pipe, and it plays here on every output of the player (an output or a group) that the
//! video output is in, with that player's volume and delays.

use crate::application::bluetooth::Command;
use crate::application::screen::{SoundHold, SoundPipe};
use crate::audio::app::{App, Source, Stream};
use crate::audio::group::OutputGroup;
use crate::audio::player::{resume_network, Lease};
use crate::audio::players::Player;
use crate::domain::playback::{network_takes_over, phone_to_resume, Takeover};
use crate::domain::players;
use crate::domain::screen::{SOUND_CHANNELS, SOUND_RATE};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// How much sound is read at a time: 20 ms.
const READ_BYTES: usize = (SOUND_RATE as usize / 50) * SOUND_CHANNELS as usize * 2;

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
        // The reading stops; what was read plays out.
        self.lease.stop.store(true, Ordering::Relaxed);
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

/// Take the sound of the player that `device` plays in, and play what comes from `sound`
/// there until the hold is dropped or another source takes the sound.
pub fn take(app: &Arc<App>, device: &str, sound: SoundPipe) -> Box<dyn SoundHold> {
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
    let (reader_app, reader_player, stop) = (app.clone(), player.clone(), lease.stop.clone());
    let started = std::thread::Builder::new().name("video-audio".into()).spawn(move || {
        crate::infrastructure::realtime::raise_priority();
        play(reader_app, reader_player, sound, stop)
    });
    if let Err(e) = started {
        log::error!("cannot start the video sound: {e}");
    }
    app.notify();
    Box::new(VideoSound { app: app.clone(), player, lease, resume, music })
}

/// The video's sound from the pipe to the player's outputs, until `stop` or the player ends.
fn play(app: Arc<App>, player: Arc<Player>, sound: SoundPipe, stop: Arc<AtomicBool>) {
    app.playback_starting();
    app.update_status(&player, |s| {
        s.stream = Some(Stream { codec: "Video".into(), sample_rate: SOUND_RATE, channels: SOUND_CHANNELS, bitpool: 0 })
    });
    let fd = sound.as_raw_fd();
    let mut bytes = vec![0u8; READ_BYTES];
    // A read may end within a frame: the rest comes with the next one.
    let mut pending: Vec<u8> = Vec::with_capacity(READ_BYTES * 2);
    let mut pcm: Vec<i16> = Vec::with_capacity(READ_BYTES / 2);
    let mut out: Option<OutputGroup> = None;
    let mut out_gen = 0u64;
    let frame_bytes = SOUND_CHANNELS as usize * 2;
    while !stop.load(Ordering::Relaxed) {
        // Paused, the player sends nothing: look at the stop flag now and then.
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd that lives for the call.
        let ready = unsafe { libc::poll(&mut pfd, 1, 200) };
        if ready == 0 || (ready < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted) {
            continue;
        }
        let n = match (&*sound).read(&mut bytes) {
            Ok(0) => break, // the player stopped
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                log::warn!("video sound: {e}");
                break;
            }
        };
        pending.extend_from_slice(&bytes[..n]);
        let whole = pending.len() - pending.len() % frame_bytes;
        pcm.clear();
        pcm.extend(pending[..whole].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        pending.drain(..whole);
        if pcm.is_empty() {
            continue;
        }
        let gen = app.players.generation();
        if out.is_none() || out_gen != gen {
            if let Some(old) = out.take() {
                old.close(false);
            }
            let outputs = app.player_outputs(&player.id);
            let latency_ms = app.cfg().audio.latency_ms;
            out = Some(OutputGroup::open(&app, &player, &outputs, SOUND_RATE, SOUND_CHANNELS, latency_ms, &stop));
            out_gen = gen;
        }
        if let Some(o) = &out {
            o.write(&pcm, false, &stop);
        }
    }
    // Keep the outputs open for what comes next (the music the video paused).
    if let Some(o) = out {
        player.park_outputs(o);
    }
    app.playback_stopped();
    if matches!(player.output.current(), Source::Idle | Source::Video) {
        app.update_status(&player, |s| s.stream = None);
    }
}
