//! The screen workflow: one player process for the output set to "Video & Audio", the sound
//! rules of `domain::screen`, and the TV while something shows.
//!
//! The player is a child process: it decodes files from the network with large C libraries
//! and may crash or hang. A crash or a hang restarts it; the music, which never goes through
//! it, goes on.

use crate::domain::screen::{self, Kind, Media, PlayerCommand, PlayerEvent, ScreenView, State};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// The output that shows photos and video.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoOutput {
    /// ALSA device of its sound.
    pub device: String,
    pub name: String,
    /// DRM connector, such as "card0-HDMI-A-1", once learned. None: the first connected one.
    pub connector: Option<String>,
}

/// The sound of the screen's player, held while a video with sound plays. Dropping it gives
/// the sound back: the phone it paused plays again.
pub trait SoundHold: Send {
    /// Another source (a phone that started playing) took the sound.
    fn lost(&self) -> bool;
}

pub type Task = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// What the screen needs from the rest of MediaDeck.
pub trait ScreenHost: Send + Sync {
    /// The output set to "Video & Audio", if one is on.
    fn output(&self) -> Option<VideoOutput>;
    /// Take the sound of the output's player: stop what plays there, pause the phone, and free
    /// the sound device. Blocks for up to a few seconds.
    fn take_sound(&self) -> Box<dyn SoundHold>;
    /// The screen player's volume, 0–100.
    fn volume(&self) -> u8;
    /// How much later a video's sound plays than its picture (negative: earlier).
    fn lip_sync_ms(&self) -> i32 {
        0
    }
    /// Turn the TV on and show the board (`true`), or put the TV back as it was (`false`).
    fn tv(&self, on: bool) -> Task;
    /// The screen changed: tell the page and Home Assistant.
    fn changed(&self);
}

/// A running player process. Dropping the link stops it.
pub struct PlayerLink {
    pub commands: mpsc::UnboundedSender<PlayerCommand>,
    pub events: mpsc::UnboundedReceiver<PlayerEvent>,
}

/// Starts the player process.
pub trait PlayerProcess: Send + Sync {
    /// Why the player cannot run on this board, such as a missing program.
    fn missing(&self) -> Option<String>;
    fn spawn(&self, output: &VideoOutput) -> std::io::Result<PlayerLink>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScreenError {
    /// The Display Module is off.
    Off,
    /// No output is set to "Video & Audio".
    NoOutput,
    /// Not an http(s) URL of a photo or a video.
    NotPicture,
}

impl ScreenError {
    pub fn text(&self) -> &'static str {
        match self {
            ScreenError::Off => "the Display Module is off",
            ScreenError::NoOutput => "no output is set to \"Video & Audio\"",
            ScreenError::NotPicture => "not the URL of a photo or a video",
        }
    }
}

enum Request {
    Show(Media),
    Pause,
    Resume,
    Stop,
    Volume,
}

/// No word from the player for this long: it hangs, and is restarted. Longer than the player
/// can block on one command: a probe (10 s), then opening paused and playing (15 s each).
const HANG: Duration = Duration::from_secs(45);
const PING_EVERY: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(250);
/// Waits between restarts, after a crash or a hang.
const BACKOFF: [u64; 4] = [1, 2, 5, 15];

pub struct Screen {
    host: Arc<dyn ScreenHost>,
    process: Arc<dyn PlayerProcess>,
    requests: mpsc::UnboundedSender<Request>,
    inbox: tokio::sync::Mutex<mpsc::UnboundedReceiver<Request>>,
    view: Mutex<ScreenView>,
    running: AtomicBool,
}

impl Screen {
    pub fn new(host: Arc<dyn ScreenHost>, process: Arc<dyn PlayerProcess>) -> Arc<Screen> {
        let (requests, inbox) = mpsc::unbounded_channel();
        Arc::new(Screen {
            host,
            process,
            requests,
            inbox: tokio::sync::Mutex::new(inbox),
            view: Mutex::new(ScreenView::default()),
            running: AtomicBool::new(false),
        })
    }

    pub fn missing(&self) -> Option<String> {
        self.process.missing()
    }

    pub fn view(&self) -> ScreenView {
        self.view.lock().unwrap().clone()
    }

    /// Show a photo or play a video.
    pub fn show(&self, media: Media) -> Result<(), ScreenError> {
        if !screen::valid_uri(&media.uri) || media.kind == Kind::Audio {
            return Err(ScreenError::NotPicture);
        }
        self.ready()?;
        let _ = self.requests.send(Request::Show(media));
        Ok(())
    }

    pub fn pause(&self) -> Result<(), ScreenError> {
        self.ask(Request::Pause)
    }

    pub fn resume(&self) -> Result<(), ScreenError> {
        self.ask(Request::Resume)
    }

    /// Nothing to show: a black picture, and the TV goes back as it was.
    pub fn stop(&self) -> Result<(), ScreenError> {
        self.ask(Request::Stop)
    }

    /// The screen player's volume changed.
    pub fn volume_changed(&self) {
        if self.running.load(Ordering::Relaxed) {
            let _ = self.requests.send(Request::Volume);
        }
    }

    fn ask(&self, request: Request) -> Result<(), ScreenError> {
        self.ready()?;
        let _ = self.requests.send(request);
        Ok(())
    }

    fn ready(&self) -> Result<(), ScreenError> {
        if !self.running.load(Ordering::Relaxed) {
            return Err(ScreenError::Off);
        }
        if self.host.output().is_none() {
            return Err(ScreenError::NoOutput);
        }
        Ok(())
    }

    fn update(&self, change: impl FnOnce(&mut ScreenView)) {
        let changed = {
            let mut view = self.view.lock().unwrap();
            let before = view.clone();
            change(&mut view);
            *view != before
        };
        if changed {
            self.host.changed();
        }
    }

    /// Run the player until the future is dropped (the Display Module stops). Call `stopped`
    /// after that.
    pub async fn run(self: Arc<Self>) {
        let mut inbox = self.inbox.lock().await;
        while inbox.try_recv().is_ok() {} // requests from before a restart
        self.running.store(true, Ordering::Relaxed);
        let (tv, tv_wanted) = watch::channel(false);
        let _tv_task = AbortOnDrop(tokio::spawn(follow_tv(self.host.clone(), tv_wanted)));
        let mut failures = 0usize;
        let mut again: Option<Media> = None;
        loop {
            let Some(output) = self.host.output() else {
                self.update(|v| {
                    *v = ScreenView {
                        decoders: std::mem::take(&mut v.decoders),
                        hardware_decoders: std::mem::take(&mut v.hardware_decoders),
                        decoder: v.decoder.take(),
                        ..Default::default()
                    }
                });
                tv.send_replace(false);
                // Wait for an output; requests meanwhile are refused by `ready`.
                tokio::time::sleep(Duration::from_secs(2)).await;
                while inbox.try_recv().is_ok() {}
                continue;
            };
            let name = output.name.clone();
            self.update(|v| v.output = Some(name));
            let link = match self.process.spawn(&output) {
                Ok(link) => link,
                Err(e) => {
                    log::warn!("cannot start the video player: {e}");
                    self.update(|v| v.error = Some(format!("cannot start the video player: {e}")));
                    failures += 1;
                    tokio::time::sleep(backoff(failures)).await;
                    continue;
                }
            };
            let started = Instant::now();
            let mut run = Run::new(&self, output, link, &tv, again.take());
            let end = run.drive(&mut inbox).await;
            again = run.photo_to_show_again();
            drop(run);
            if started.elapsed() >= STEADY {
                failures = 0;
            }
            match end {
                End::OutputChanged => {
                    failures = 0;
                    // The new screen starts black; only a photo is shown again on it.
                    if again.is_none() {
                        self.update(|v| {
                            *v = ScreenView {
                                state: State::Black,
                                decoders: std::mem::take(&mut v.decoders),
                                hardware_decoders: std::mem::take(&mut v.hardware_decoders),
                                decoder: v.decoder.take(),
                                ..Default::default()
                            }
                        });
                    }
                }
                End::Died(why) => {
                    log::warn!("the video player {why}; starting it again");
                    failures += 1;
                    self.update(|v| {
                        if v.state == State::Playing || v.state == State::Paused || v.state == State::Starting {
                            v.error = Some(format!("the video player {why}"));
                        }
                        v.state = State::Black;
                        v.kind = None;
                    });
                    tokio::time::sleep(backoff(failures)).await;
                }
            }
        }
    }

    /// The Display Module stopped: nothing shows, and the TV goes back as it was.
    pub fn stopped(&self) -> Option<Task> {
        self.running.store(false, Ordering::Relaxed);
        let was = self.view().state;
        self.update(|v| {
            *v = ScreenView {
                decoders: std::mem::take(&mut v.decoders),
                hardware_decoders: std::mem::take(&mut v.hardware_decoders),
                decoder: v.decoder.take(),
                ..Default::default()
            }
        });
        matches!(was, State::Photo | State::Playing | State::Paused | State::Starting).then(|| self.host.tv(false))
    }
}

/// A player that ran this long counts as working again: its next crash waits the least.
const STEADY: Duration = Duration::from_secs(60);

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn backoff(failures: usize) -> Duration {
    Duration::from_secs(BACKOFF[failures.saturating_sub(1).min(BACKOFF.len() - 1)])
}

/// Applies the latest TV wish, one at a time and in order.
async fn follow_tv(host: Arc<dyn ScreenHost>, mut wanted: watch::Receiver<bool>) {
    let mut applied = false;
    while wanted.changed().await.is_ok() {
        let want = *wanted.borrow_and_update();
        if want != applied {
            host.tv(want).await;
            applied = want;
        }
    }
}

enum End {
    Died(&'static str),
    OutputChanged,
}

/// One life of the player process.
struct Run<'a> {
    screen: &'a Screen,
    output: VideoOutput,
    link: PlayerLink,
    tv: &'a watch::Sender<bool>,
    /// What shows, or is about to.
    current: Option<Media>,
    /// A video waiting for its probe.
    probing: Option<Media>,
    has_audio: bool,
    hold: Option<Box<dyn SoundHold>>,
    /// The video stopped to give its sound away; it starts again at `position_ms`.
    suspended: bool,
    position_ms: u64,
    last_heard: Instant,
    last_ping: Instant,
    /// A photo shown before a restart, shown again once the player is ready.
    show_again: Option<Media>,
}

impl<'a> Run<'a> {
    fn new(
        screen: &'a Screen,
        output: VideoOutput,
        link: PlayerLink,
        tv: &'a watch::Sender<bool>,
        show_again: Option<Media>,
    ) -> Run<'a> {
        Run {
            screen,
            output,
            link,
            tv,
            current: None,
            probing: None,
            has_audio: false,
            hold: None,
            suspended: false,
            position_ms: 0,
            last_heard: Instant::now(),
            last_ping: Instant::now(),
            show_again,
        }
    }

    fn photo_to_show_again(&self) -> Option<Media> {
        self.current.clone().filter(|m| m.kind == Kind::Photo).or_else(|| self.show_again.clone())
    }

    fn send(&self, cmd: PlayerCommand) {
        let _ = self.link.commands.send(cmd);
    }

    async fn drive(&mut self, inbox: &mut mpsc::UnboundedReceiver<Request>) -> End {
        let mut tick = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                request = inbox.recv() => match request {
                    Some(r) => self.request(r).await,
                    None => return End::Died("lost its requests"),
                },
                event = self.link.events.recv() => match event {
                    Some(e) => {
                        self.last_heard = Instant::now();
                        self.event(e).await;
                    }
                    None => return End::Died("stopped"),
                },
                _ = tick.tick() => {
                    if self.hold.as_ref().is_some_and(|h| h.lost()) {
                        // A phone started playing: it has the sound now, the video pauses.
                        self.hold = None;
                        self.suspended = true;
                        self.send(PlayerCommand::Suspend);
                        self.screen.update(|v| v.state = State::Paused);
                    }
                    if self.last_heard.elapsed() >= HANG {
                        return End::Died("does not answer");
                    }
                    if self.last_ping.elapsed() >= PING_EVERY {
                        self.last_ping = Instant::now();
                        self.send(PlayerCommand::Ping);
                    }
                    if self.screen.host.output().as_ref() != Some(&self.output) {
                        return End::OutputChanged;
                    }
                }
            }
        }
    }

    fn uri_shown(media: &Media) -> String {
        screen::shown_uri(&media.uri)
    }

    async fn request(&mut self, request: Request) {
        match request {
            Request::Show(media) => {
                // A video after a video keeps the sound until the probe says whether it has
                // any, so the phone doesn't start again in between.
                if media.kind == Kind::Photo {
                    self.hold = None;
                }
                self.suspended = false;
                self.position_ms = 0;
                self.screen.update(|v| {
                    v.state = State::Starting;
                    v.kind = Some(media.kind);
                    v.title = media.title.clone();
                    v.uri = Self::uri_shown(&media);
                    v.position_ms = 0;
                    v.duration_ms = 0;
                    v.error = None;
                });
                self.tv.send_replace(true);
                match media.kind {
                    Kind::Photo => {
                        self.probing = None;
                        self.send(PlayerCommand::Photo { uri: media.uri.clone() });
                        self.current = Some(media);
                    }
                    _ => {
                        self.send(PlayerCommand::Probe { uri: media.uri.clone() });
                        self.current = None;
                        self.probing = Some(media);
                    }
                }
            }
            Request::Pause => {
                if self.screen.view().state == State::Playing {
                    self.send(PlayerCommand::Pause);
                }
            }
            Request::Resume => {
                if self.suspended {
                    self.play(self.position_ms).await;
                } else if self.screen.view().state == State::Paused {
                    self.send(PlayerCommand::Resume);
                }
            }
            Request::Stop => self.black(None),
            Request::Volume => {
                if self.current.as_ref().is_some_and(|m| m.kind == Kind::Video) {
                    self.send(PlayerCommand::Volume { volume: self.screen.host.volume() });
                }
            }
        }
    }

    /// Play the current video from `position_ms`, taking the sound first if it has any.
    async fn play(&mut self, position_ms: u64) {
        let Some(media) = self.current.clone() else { return };
        if !screen::takes_sound(media.kind, self.has_audio) {
            self.hold = None;
        } else if self.hold.is_none() {
            let host = self.screen.host.clone();
            self.hold = tokio::task::spawn_blocking(move || host.take_sound()).await.ok();
        }
        self.suspended = false;
        let audio = self.has_audio.then(|| self.output.device.clone());
        let (volume, lip_sync_ms) = (self.screen.host.volume(), self.screen.host.lip_sync_ms());
        self.send(PlayerCommand::Video { uri: media.uri, audio, volume, position_ms, lip_sync_ms });
    }

    /// Nothing shows: black, the sound goes back, and so does the TV.
    fn black(&mut self, error: Option<String>) {
        self.hold = None;
        self.suspended = false;
        self.probing = None;
        self.current = None;
        self.show_again = None;
        self.send(PlayerCommand::Black);
        self.tv.send_replace(false);
        self.screen.update(|v| {
            v.state = State::Black;
            v.kind = None;
            v.title.clear();
            v.uri.clear();
            v.position_ms = 0;
            v.duration_ms = 0;
            v.error = error;
        });
    }

    async fn event(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::Ready { decoders } => {
                self.screen.update(|v| {
                    v.hardware_decoders =
                        decoders.iter().filter(|d| crate::domain::screen::hardware_decoder(d)).cloned().collect();
                    v.decoders = decoders;
                    if v.state == State::Off {
                        v.state = State::Black;
                    }
                });
                if let Some(photo) = self.show_again.take() {
                    self.tv.send_replace(true);
                    self.send(PlayerCommand::Photo { uri: photo.uri.clone() });
                    self.current = Some(photo);
                }
            }
            PlayerEvent::Probed { uri, has_audio, has_video: _, duration_ms } => {
                // The answer about an earlier video, after another was asked for.
                if self.probing.as_ref().is_none_or(|m| m.uri != uri) {
                    return;
                }
                let Some(media) = self.probing.take() else { return };
                self.has_audio = has_audio;
                self.current = Some(media);
                self.screen.update(|v| v.duration_ms = duration_ms);
                self.play(0).await;
            }
            PlayerEvent::Decoder { name } => self.screen.update(|v| v.decoder = Some(name)),
            PlayerEvent::Showing => self.screen.update(|v| v.state = State::Photo),
            PlayerEvent::Playing { position_ms, duration_ms } => {
                if self.suspended || self.current.is_none() {
                    return;
                }
                self.position_ms = position_ms;
                self.screen.update(|v| {
                    v.state = State::Playing;
                    v.position_ms = position_ms;
                    v.duration_ms = duration_ms.max(v.duration_ms);
                });
            }
            PlayerEvent::Paused { position_ms } => {
                self.position_ms = position_ms;
                self.screen.update(|v| {
                    v.state = State::Paused;
                    v.position_ms = position_ms;
                });
            }
            // A video that ended while the next one is probed: the next one goes on.
            PlayerEvent::Ended if self.current.is_none() && self.probing.is_some() => {}
            PlayerEvent::Ended => self.black(None),
            PlayerEvent::Error { message, uri } => {
                let about = |m: &Option<Media>| m.as_ref().is_some_and(|m| m.uri == uri);
                if !uri.is_empty() && !about(&self.probing) && !about(&self.current) {
                    return log::info!("video player: {message} (about an earlier photo or video)");
                }
                log::warn!("video player: {message}");
                self.black(Some(message));
            }
            PlayerEvent::Pong => {}
        }
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        // The sound goes back at once; the TV only when nothing will show again.
        self.hold = None;
        if self.photo_to_show_again().is_none() {
            self.tv.send_replace(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Host {
        output: Mutex<Option<VideoOutput>>,
        sound_taken: AtomicUsize,
        sound_held: Arc<AtomicBool>,
        sound_lost: Arc<AtomicBool>,
        tv: Mutex<Vec<bool>>,
    }

    struct Hold {
        held: Arc<AtomicBool>,
        lost: Arc<AtomicBool>,
    }

    impl SoundHold for Hold {
        fn lost(&self) -> bool {
            self.lost.load(Ordering::Relaxed)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            self.held.store(false, Ordering::Relaxed);
        }
    }

    impl ScreenHost for Host {
        fn output(&self) -> Option<VideoOutput> {
            self.output.lock().unwrap().clone()
        }
        fn take_sound(&self) -> Box<dyn SoundHold> {
            self.sound_taken.fetch_add(1, Ordering::Relaxed);
            self.sound_held.store(true, Ordering::Relaxed);
            self.sound_lost.store(false, Ordering::Relaxed);
            Box::new(Hold { held: self.sound_held.clone(), lost: self.sound_lost.clone() })
        }
        fn volume(&self) -> u8 {
            30
        }
        fn tv(&self, on: bool) -> Task {
            self.tv.lock().unwrap().push(on);
            Box::pin(async {})
        }
        fn changed(&self) {}
    }

    /// A player that answers like the real one, and records what it was told.
    #[derive(Default)]
    struct Fake {
        told: Arc<Mutex<Vec<PlayerCommand>>>,
        has_audio: bool,
        spawned: AtomicUsize,
        /// Events to send as if the player sent them.
        inject: Mutex<Option<mpsc::UnboundedSender<PlayerEvent>>>,
        /// Ends the process, as a crash does.
        crash: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    impl Fake {
        fn says(&self, event: PlayerEvent) {
            self.inject.lock().unwrap().as_ref().unwrap().send(event).unwrap();
        }
    }

    impl PlayerProcess for Fake {
        fn missing(&self) -> Option<String> {
            None
        }
        fn spawn(&self, _output: &VideoOutput) -> std::io::Result<PlayerLink> {
            self.spawned.fetch_add(1, Ordering::Relaxed);
            let (commands, mut rx) = mpsc::unbounded_channel::<PlayerCommand>();
            let (tx, events) = mpsc::unbounded_channel();
            let (inject, mut injected) = mpsc::unbounded_channel();
            let (crash, mut crashed) = tokio::sync::oneshot::channel();
            *self.inject.lock().unwrap() = Some(inject);
            *self.crash.lock().unwrap() = Some(crash);
            let _ = tx.send(PlayerEvent::Ready { decoders: vec!["v4l2slh264dec".into()] });
            let (told, has_audio) = (self.told.clone(), self.has_audio);
            tokio::spawn(async move {
                loop {
                    let cmd = tokio::select! {
                        cmd = rx.recv() => match cmd { Some(c) => c, None => break },
                        Some(ev) = injected.recv() => {
                            let _ = tx.send(ev);
                            continue;
                        }
                        _ = &mut crashed => break,
                    };
                    told.lock().unwrap().push(cmd.clone());
                    let reply = match cmd {
                        PlayerCommand::Probe { uri } => {
                            Some(PlayerEvent::Probed { uri, has_audio, has_video: true, duration_ms: 60_000 })
                        }
                        PlayerCommand::Photo { .. } => Some(PlayerEvent::Showing),
                        PlayerCommand::Video { position_ms, .. } => {
                            Some(PlayerEvent::Playing { position_ms, duration_ms: 60_000 })
                        }
                        PlayerCommand::Pause => Some(PlayerEvent::Paused { position_ms: 1000 }),
                        PlayerCommand::Resume => Some(PlayerEvent::Playing { position_ms: 1000, duration_ms: 60_000 }),
                        PlayerCommand::Ping => Some(PlayerEvent::Pong),
                        _ => None,
                    };
                    if let Some(r) = reply {
                        let _ = tx.send(r);
                    }
                }
            });
            Ok(PlayerLink { commands, events })
        }
    }

    fn output() -> VideoOutput {
        VideoOutput { device: "hdmi0".into(), name: "TV".into(), connector: None }
    }

    fn media(kind: Kind) -> Media {
        Media { kind, uri: format!("http://ha/{kind:?}?token=x"), title: "Holiday".into() }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn start(has_audio: bool) -> (Arc<Screen>, Arc<Host>, Arc<Fake>) {
        let host = Arc::new(Host::default());
        *host.output.lock().unwrap() = Some(output());
        let fake = Arc::new(Fake { has_audio, ..Default::default() });
        let screen = Screen::new(host.clone(), fake.clone());
        tokio::spawn(screen.clone().run());
        (screen, host, fake)
    }

    #[tokio::test(start_paused = true)]
    async fn a_photo_leaves_the_sound_alone_and_turns_the_tv_on() {
        let (screen, host, _) = start(true);
        settle().await;
        screen.show(media(Kind::Photo)).unwrap();
        settle().await;
        let view = screen.view();
        assert_eq!((view.state, view.title.as_str()), (State::Photo, "Holiday"));
        assert_eq!(view.uri, "http://ha/Photo", "the token is not shown");
        assert_eq!(host.sound_taken.load(Ordering::Relaxed), 0);
        assert_eq!(*host.tv.lock().unwrap(), [true]);
        screen.stop().unwrap();
        settle().await;
        assert_eq!(screen.view().state, State::Black);
        assert_eq!(*host.tv.lock().unwrap(), [true, false]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_video_with_sound_takes_it_and_gives_it_back_at_the_end() {
        let (screen, host, fake) = start(true);
        settle().await;
        screen.show(media(Kind::Video)).unwrap();
        settle().await;
        assert_eq!(screen.view().state, State::Playing);
        assert!(host.sound_held.load(Ordering::Relaxed));
        let video = fake.told.lock().unwrap().iter().find(|c| matches!(c, PlayerCommand::Video { .. })).cloned();
        assert_eq!(
            video,
            Some(PlayerCommand::Video {
                uri: "http://ha/Video?token=x".into(),
                audio: Some("hdmi0".into()),
                volume: 30,
                position_ms: 0,
                lip_sync_ms: 0
            })
        );
        fake.says(PlayerEvent::Ended);
        settle().await;
        assert_eq!(screen.view().state, State::Black);
        assert!(!host.sound_held.load(Ordering::Relaxed), "the music comes back");
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_video_keeps_the_sound_and_old_answers_change_nothing() {
        let (screen, host, fake) = start(true);
        settle().await;
        screen.show(media(Kind::Video)).unwrap();
        settle().await;
        let second = Media { uri: "http://ha/second.mp4".into(), ..media(Kind::Video) };
        screen.show(second).unwrap();
        settle().await;
        assert_eq!(host.sound_taken.load(Ordering::Relaxed), 1, "the phone doesn't start in between");
        assert!(host.sound_held.load(Ordering::Relaxed));
        fake.says(PlayerEvent::Probed {
            uri: "http://ha/old.mp4".into(),
            has_audio: false,
            has_video: true,
            duration_ms: 1,
        });
        fake.says(PlayerEvent::Error { message: "gone".into(), uri: "http://ha/old.mp4".into() });
        settle().await;
        assert_eq!(screen.view().state, State::Playing, "answers about another video are ignored");
        assert!(host.sound_held.load(Ordering::Relaxed));
        fake.says(PlayerEvent::Error { message: "broken".into(), uri: "http://ha/second.mp4".into() });
        settle().await;
        assert_eq!(screen.view().state, State::Black);
        assert!(!host.sound_held.load(Ordering::Relaxed));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_video_plays_next_to_the_music() {
        let (screen, host, fake) = start(false);
        settle().await;
        screen.show(media(Kind::Video)).unwrap();
        settle().await;
        assert_eq!(screen.view().state, State::Playing);
        assert_eq!(host.sound_taken.load(Ordering::Relaxed), 0);
        assert!(fake.told.lock().unwrap().iter().any(|c| matches!(c, PlayerCommand::Video { audio: None, .. })));
        fake.says(PlayerEvent::Decoder { name: "v4l2slh264dec".into() });
        settle().await;
        assert_eq!(screen.view().decoder.as_deref(), Some("v4l2slh264dec"), "the System page shows the decoder");
        assert_eq!(screen.view().hardware_decoders, ["v4l2slh264dec"], "and the hardware ones the kernel offers");
        screen.stop().unwrap();
        settle().await;
        assert_eq!(screen.view().decoder.as_deref(), Some("v4l2slh264dec"), "and keeps it after the video");
    }

    #[tokio::test(start_paused = true)]
    async fn a_phone_that_plays_pauses_the_video_and_play_goes_on_where_it_stopped() {
        let (screen, host, fake) = start(true);
        settle().await;
        screen.show(media(Kind::Video)).unwrap();
        settle().await;
        fake.says(PlayerEvent::Playing { position_ms: 7000, duration_ms: 60_000 });
        settle().await;
        host.sound_lost.store(true, Ordering::Relaxed);
        tokio::time::sleep(TICK * 2).await;
        settle().await;
        assert_eq!(screen.view().state, State::Paused);
        assert!(fake.told.lock().unwrap().contains(&PlayerCommand::Suspend));
        screen.resume().unwrap();
        settle().await;
        assert_eq!(host.sound_taken.load(Ordering::Relaxed), 2, "resuming takes the sound again");
        let last_video =
            fake.told.lock().unwrap().iter().rev().find(|c| matches!(c, PlayerCommand::Video { .. })).cloned();
        assert!(matches!(last_video, Some(PlayerCommand::Video { position_ms: 7000, .. })));
        assert_eq!(screen.view().state, State::Playing);
    }

    #[tokio::test(start_paused = true)]
    async fn a_crashed_player_starts_again_and_shows_the_photo_again() {
        let (screen, _, fake) = start(true);
        settle().await;
        screen.show(media(Kind::Photo)).unwrap();
        settle().await;
        fake.told.lock().unwrap().clear();
        let _ = fake.crash.lock().unwrap().take().unwrap().send(());
        settle().await;
        assert_eq!(screen.view().state, State::Black);
        tokio::time::sleep(backoff(1) + TICK).await;
        settle().await;
        assert!(fake.spawned.load(Ordering::Relaxed) >= 2, "started again");
        assert!(fake.told.lock().unwrap().iter().any(|c| matches!(c, PlayerCommand::Photo { .. })));
        assert_eq!(screen.view().state, State::Photo);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_shows_without_a_video_output() {
        let (screen, host, _) = start(true);
        settle().await;
        *host.output.lock().unwrap() = None;
        assert_eq!(screen.show(media(Kind::Photo)), Err(ScreenError::NoOutput));
        assert_eq!(screen.show(media(Kind::Audio)), Err(ScreenError::NotPicture));
    }
}
