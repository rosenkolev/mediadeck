//! mediadeck-player: shows photos and plays video on one HDMI output, for MediaDeck.
//!
//! MediaDeck starts it as a child process and speaks JSON lines with it: commands on stdin,
//! events on stdout (`mediadeck::player_protocol`). It holds the display all the time: with
//! nothing to show, the picture is black. Its log goes to stderr.
//!
//! `--connector card0-HDMI-A-1`: the DRM connector to show on; without it, kmssink picks one.
//! `MEDIADECK_VIDEO_SINK` replaces kmssink (tests use fakesink). A video's sound goes to
//! MediaDeck as raw PCM on file descriptor 3 (`player_protocol::SOUND_FD`), and MediaDeck plays
//! it on its sound cards.

use gstreamer as gst;
use gstreamer::prelude::*;
use mediadeck::player_protocol::{PlayerCommand, PlayerEvent, SOUND_CHANNELS, SOUND_FD, SOUND_RATE};
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a URL may take to answer what it holds.
const PROBE_TIMEOUT: u64 = 10;
/// How long a pipeline may take to start.
const START_TIMEOUT: u64 = 15;
const REPORT_EVERY: Duration = Duration::from_secs(1);

fn say(event: &PlayerEvent) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(event).unwrap_or_default());
    let _ = out.flush();
}

fn ms(t: Option<gst::ClockTime>) -> u64 {
    t.map(|t| t.mseconds()).unwrap_or(0)
}

/// What shows now.
#[derive(PartialEq)]
enum Now {
    Black,
    Photo,
    Video,
}

struct Player {
    connector_id: Option<i32>,
    /// The DRM card, given to kmssink as `fd`; see `open_card`.
    card: Option<std::fs::File>,
    video_sink: String,
    pipeline: Option<gst::Element>,
    now: Now,
    /// The photo or video that shows, for its errors.
    uri: String,
    last_report: Instant,
}

impl Player {
    fn video_sink(&self) -> Result<gst::Element, String> {
        let sink =
            gst::ElementFactory::make(&self.video_sink).build().map_err(|e| format!("{}: {e}", self.video_sink))?;
        if self.video_sink == "kmssink" {
            if let Some(id) = self.connector_id {
                sink.set_property("connector-id", id);
            }
            if let Some(card) = &self.card {
                use std::os::fd::AsRawFd;
                sink.set_property("fd", card.as_raw_fd());
            }
        }
        if sink.has_property("sync") {
            // A test's fakesink plays in real time, like a screen.
            sink.set_property("sync", true);
        }
        Ok(sink)
    }

    /// The video's sound as raw PCM on `SOUND_FD`, in real time; without sound, nowhere.
    fn audio_sink(sound: bool) -> Result<gst::Element, String> {
        if !sound {
            return gst::ElementFactory::make("fakesink").property("sync", true).build().map_err(|e| e.to_string());
        }
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("layout", "interleaved")
            .field("rate", SOUND_RATE as i32)
            .field("channels", SOUND_CHANNELS as i32)
            .build();
        let filter =
            gst::ElementFactory::make("capsfilter").property("caps", caps).build().map_err(|e| e.to_string())?;
        let sink = gst::ElementFactory::make("fdsink")
            .property("fd", SOUND_FD)
            .property("sync", true)
            .build()
            .map_err(|e| format!("fdsink: {e}"))?;
        let (convert, resample) = (make("audioconvert")?, make("audioresample")?);
        let bin = gst::Bin::new();
        bin.add_many([&convert, &resample, &filter, &sink]).map_err(|e| e.to_string())?;
        gst::Element::link_many([&convert, &resample, &filter, &sink]).map_err(|e| e.to_string())?;
        let pad = convert.static_pad("sink").ok_or("no sink pad")?;
        bin.add_pad(&gst::GhostPad::with_target(&pad).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        Ok(bin.upcast())
    }

    fn stop(&mut self) {
        if let Some(p) = self.pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
    }

    /// Start `pipeline` and wait until it runs.
    fn start(&mut self, pipeline: gst::Element, now: Now) -> Result<(), String> {
        self.stop();
        pipeline.set_state(gst::State::Playing).map_err(|e| format!("cannot start: {e}"))?;
        let (done, _, _) = pipeline.state(gst::ClockTime::from_seconds(START_TIMEOUT));
        if let Err(e) = done {
            let why = first_error(&pipeline).unwrap_or_else(|| e.to_string());
            let _ = pipeline.set_state(gst::State::Null);
            return Err(why);
        }
        self.pipeline = Some(pipeline);
        self.now = now;
        Ok(())
    }

    /// A black picture: the display stays held, so HDMI sound keeps its signal.
    fn black(&mut self) -> Result<(), String> {
        self.uri.clear();
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("videotestsrc")
            .property_from_str("pattern", "black")
            .property("num-buffers", 1)
            .build()
            .map_err(|e| e.to_string())?;
        let freeze = make("imagefreeze")?;
        let convert = make("videoconvert")?;
        let sink = self.video_sink()?;
        pipeline.add_many([&src, &freeze, &convert, &sink]).map_err(|e| e.to_string())?;
        gst::Element::link_many([&src, &freeze, &convert, &sink]).map_err(|e| e.to_string())?;
        self.start(pipeline.upcast(), Now::Black)
    }

    /// A photo, turned the way the camera held it, until the next command.
    fn photo(&mut self, uri: &str) -> Result<(), String> {
        let pipeline = gst::Pipeline::new();
        let source =
            gst::ElementFactory::make("uridecodebin3").property("uri", uri).build().map_err(|e| e.to_string())?;
        let flip = gst::ElementFactory::make("videoflip")
            .property_from_str("video-direction", "auto")
            .build()
            .map_err(|e| e.to_string())?;
        let freeze = make("imagefreeze")?;
        let convert = make("videoconvert")?;
        let scale = make("videoscale")?;
        let sink = self.video_sink()?;
        pipeline.add_many([&source, &flip, &freeze, &convert, &scale, &sink]).map_err(|e| e.to_string())?;
        gst::Element::link_many([&flip, &freeze, &convert, &scale, &sink]).map_err(|e| e.to_string())?;
        let target = flip.static_pad("sink").ok_or("no sink pad")?;
        source.connect_pad_added(move |_, pad| {
            let video = pad.current_caps().or_else(|| Some(pad.query_caps(None))).is_some_and(|caps| {
                caps.structure(0).is_some_and(|s| s.name().starts_with("video/") || s.name().starts_with("image/"))
            });
            if video && !target.is_linked() {
                let _ = pad.link(&target);
            }
        });
        self.start(pipeline.upcast(), Now::Photo)
    }

    fn video(&mut self, uri: &str, sound: bool, position_ms: u64, lip_sync_ms: i32) -> Result<(), String> {
        let playbin = gst::ElementFactory::make("playbin3").property("uri", uri).build().map_err(|e| e.to_string())?;
        if let Some(bin) = playbin.downcast_ref::<gst::Bin>() {
            // Say which video decoder GStreamer picked: hardware or software.
            bin.connect_deep_element_added(|_, _, element| {
                let Some(factory) = element.factory() else { return };
                let class = factory.metadata("klass").unwrap_or_default();
                if class.contains("Decoder") && class.contains("Video") {
                    say(&PlayerEvent::Decoder { name: factory.name().to_string() });
                }
            });
        }
        playbin.set_property("video-sink", self.video_sink()?);
        playbin.set_property("audio-sink", Self::audio_sink(sound)?);
        // playsink delays the picture for a positive av-offset and the sound for a negative one.
        playbin.set_property("av-offset", -i64::from(lip_sync_ms) * 1_000_000);
        self.stop();
        if position_ms > 0 {
            // Start where it stopped: open paused, seek, then play.
            playbin.set_state(gst::State::Paused).map_err(|e| format!("cannot start: {e}"))?;
            let (done, _, _) = playbin.state(gst::ClockTime::from_seconds(START_TIMEOUT));
            if let Err(e) = done {
                let why = first_error(&playbin).unwrap_or_else(|| e.to_string());
                let _ = playbin.set_state(gst::State::Null);
                return Err(why);
            }
            let at = gst::ClockTime::from_mseconds(position_ms);
            if let Err(e) = playbin.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, at) {
                eprintln!("cannot go back to {position_ms} ms: {e}");
            }
        }
        self.start(playbin, Now::Video)?;
        self.report();
        Ok(())
    }

    fn position(&self) -> (u64, u64) {
        let Some(p) = &self.pipeline else { return (0, 0) };
        (ms(p.query_position::<gst::ClockTime>()), ms(p.query_duration::<gst::ClockTime>()))
    }

    fn report(&mut self) {
        self.last_report = Instant::now();
        let (position_ms, duration_ms) = self.position();
        say(&PlayerEvent::Playing { position_ms, duration_ms });
    }

    /// End of the video, errors and the regular position report.
    fn watch(&mut self) {
        let Some(pipeline) = self.pipeline.clone() else { return };
        let Some(bus) = pipeline.bus() else { return };
        while let Some(msg) = bus.pop_filtered(&[gst::MessageType::Eos, gst::MessageType::Error]) {
            match msg.view() {
                gst::MessageView::Eos(_) if self.now == Now::Video => {
                    self.stop();
                    say(&PlayerEvent::Ended);
                    let _ = self.black();
                    return;
                }
                gst::MessageView::Error(e) => {
                    let message = format!("{} ({})", e.error(), e.debug().unwrap_or_default());
                    eprintln!("error: {message}");
                    self.stop();
                    say(&PlayerEvent::Error { message: e.error().to_string(), uri: std::mem::take(&mut self.uri) });
                    let _ = self.black();
                    return;
                }
                _ => {}
            }
        }
        let playing = pipeline.current_state() == gst::State::Playing;
        if self.now == Now::Video && playing && self.last_report.elapsed() >= REPORT_EVERY {
            self.report();
        }
    }

    fn handle(&mut self, command: PlayerCommand) {
        let failed = |message: String, uri: String| say(&PlayerEvent::Error { message, uri });
        match command {
            PlayerCommand::Ping => say(&PlayerEvent::Pong),
            PlayerCommand::Probe { uri } => match probe(&uri) {
                Ok(event) => say(&event),
                Err(e) => failed(e, uri),
            },
            PlayerCommand::Photo { uri } => match self.photo(&uri) {
                Ok(()) => {
                    self.uri = uri;
                    say(&PlayerEvent::Showing);
                }
                Err(e) => {
                    failed(e, uri);
                    let _ = self.black();
                }
            },
            PlayerCommand::Video { uri, sound, position_ms, lip_sync_ms } => {
                match self.video(&uri, sound, position_ms, lip_sync_ms) {
                    Ok(()) => self.uri = uri,
                    Err(e) => {
                        failed(e, uri);
                        let _ = self.black();
                    }
                }
            }
            PlayerCommand::Pause => {
                if let (Some(p), Now::Video) = (&self.pipeline, &self.now) {
                    let _ = p.set_state(gst::State::Paused);
                    say(&PlayerEvent::Paused { position_ms: self.position().0 });
                }
            }
            PlayerCommand::Resume => {
                if let (Some(p), Now::Video) = (&self.pipeline, &self.now) {
                    let _ = p.set_state(gst::State::Playing);
                    self.report();
                }
            }
            PlayerCommand::Suspend => {
                let position_ms = self.position().0;
                self.stop();
                if let Err(e) = self.black() {
                    eprintln!("black: {e}");
                }
                say(&PlayerEvent::Paused { position_ms });
            }
            PlayerCommand::Black => {
                if let Err(e) = self.black() {
                    failed(e, String::new());
                }
            }
        }
    }
}

fn make(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name).build().map_err(|e| format!("{name}: {e}"))
}

/// The first error on the pipeline's bus, if it has one.
fn first_error(pipeline: &gst::Element) -> Option<String> {
    let msg = pipeline.bus()?.pop_filtered(&[gst::MessageType::Error])?;
    match msg.view() {
        gst::MessageView::Error(e) => Some(e.error().to_string()),
        _ => None,
    }
}

fn probe(uri: &str) -> Result<PlayerEvent, String> {
    let discoverer =
        gstreamer_pbutils::Discoverer::new(gst::ClockTime::from_seconds(PROBE_TIMEOUT)).map_err(|e| e.to_string())?;
    let info = discoverer.discover_uri(uri).map_err(|e| format!("cannot open the video: {e}"))?;
    Ok(PlayerEvent::Probed {
        uri: uri.to_string(),
        has_audio: !info.audio_streams().is_empty(),
        has_video: !info.video_streams().is_empty(),
        duration_ms: ms(info.duration()),
    })
}

/// The video decoders this board's GStreamer offers, best first.
fn decoders() -> Vec<String> {
    let kind = gst::ElementFactoryType::DECODER | gst::ElementFactoryType::MEDIA_VIDEO;
    let mut list: Vec<(gst::Rank, String)> = gst::ElementFactory::factories_with_type(kind, gst::Rank::MARGINAL)
        .iter()
        .map(|f| (f.rank(), f.name().to_string()))
        .collect();
    list.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    list.into_iter().map(|(_, name)| name).collect()
}

/// The DRM card of "card0-HDMI-A-1". kmssink only takes a card it finds under /dev/dri, so a
/// container needs `/dev/dri` passed in; /host/dev/dri is the last resort.
fn open_card(connector: &str) -> Option<std::fs::File> {
    let card = connector.split('-').next()?;
    ["/dev/dri", "/host/dev/dri"]
        .iter()
        .find_map(|dir| std::fs::OpenOptions::new().read(true).write(true).open(Path::new(dir).join(card)).ok())
}

/// The DRM connector id of "card0-HDMI-A-1": from sysfs (Linux 6.2 and later), else asked of
/// the card. Without it kmssink takes the first connected screen, which may be the other one.
fn connector_id(name: &str, card: Option<&std::fs::File>) -> Option<i32> {
    let path = format!("/sys/class/drm/{name}/connector_id");
    if let Some(id) = std::fs::read_to_string(path).ok().and_then(|s| s.trim().parse().ok()) {
        return Some(id);
    }
    use std::os::fd::AsRawFd;
    let (kind, index) = connector_kind(name)?;
    drm::connectors(card?.as_raw_fd()).into_iter().find(|c| c.1 == kind && c.2 == index).map(|c| c.0 as i32)
}

/// The DRM connector type and its index in "card0-HDMI-A-1": (11, 1).
fn connector_kind(name: &str) -> Option<(u32, u32)> {
    let (_card, rest) = name.split_once('-')?;
    let (kind, index) = rest.rsplit_once('-')?;
    let kind = match kind {
        "VGA" => 1,
        "DVI-I" => 2,
        "DVI-D" => 3,
        "DVI-A" => 4,
        "DP" => 10,
        "HDMI-A" => 11,
        "HDMI-B" => 12,
        "eDP" => 14,
        "DSI" => 16,
        "DPI" => 17,
        _ => return None,
    };
    Some((kind, index.parse().ok()?))
}

/// The two DRM ioctls the player needs (linux/drm_mode.h).
mod drm {
    #[repr(C)]
    #[derive(Default)]
    struct CardRes {
        fb_id_ptr: u64,
        crtc_id_ptr: u64,
        connector_id_ptr: u64,
        encoder_id_ptr: u64,
        count_fbs: u32,
        count_crtcs: u32,
        count_connectors: u32,
        count_encoders: u32,
        min_width: u32,
        max_width: u32,
        min_height: u32,
        max_height: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct GetConnector {
        encoders_ptr: u64,
        modes_ptr: u64,
        props_ptr: u64,
        prop_values_ptr: u64,
        count_modes: u32,
        count_props: u32,
        count_encoders: u32,
        encoder_id: u32,
        connector_id: u32,
        connector_type: u32,
        connector_type_id: u32,
        connection: u32,
        mm_width: u32,
        mm_height: u32,
        subpixel: u32,
        pad: u32,
    }

    const fn iowr(nr: u64, size: usize) -> u64 {
        (3 << 30) | ((size as u64) << 16) | ((b'd' as u64) << 8) | nr
    }
    const GET_RESOURCES: u64 = iowr(0xA0, std::mem::size_of::<CardRes>());
    const GET_CONNECTOR: u64 = iowr(0xA7, std::mem::size_of::<GetConnector>());

    fn ioctl<T>(fd: i32, request: u64, arg: &mut T) -> bool {
        // SAFETY: `arg` is the struct the kernel expects for `request`, and lives for the call.
        unsafe { libc::ioctl(fd, request as _, arg as *mut T) == 0 }
    }

    /// Every connector of the card: (id, type, index of that type).
    pub fn connectors(fd: i32) -> Vec<(u32, u32, u32)> {
        let mut res = CardRes::default();
        if !ioctl(fd, GET_RESOURCES, &mut res) || res.count_connectors == 0 {
            return Vec::new();
        }
        let mut ids = vec![0u32; res.count_connectors as usize];
        res = CardRes {
            connector_id_ptr: ids.as_mut_ptr() as u64,
            count_connectors: ids.len() as u32,
            ..Default::default()
        };
        if !ioctl(fd, GET_RESOURCES, &mut res) {
            return Vec::new();
        }
        ids.truncate(res.count_connectors as usize);
        ids.into_iter()
            .filter_map(|id| {
                let mut c = GetConnector { connector_id: id, ..Default::default() };
                ioctl(fd, GET_CONNECTOR, &mut c).then_some((id, c.connector_type, c.connector_type_id))
            })
            .collect()
    }

    #[cfg(test)]
    #[test]
    fn the_requests_match_the_kernel_headers() {
        assert_eq!(GET_RESOURCES, 0xC040_64A0);
        assert_eq!(GET_CONNECTOR, 0xC050_64A7);
    }
}

#[cfg(test)]
#[test]
fn a_connector_name_gives_its_type_and_index() {
    assert_eq!(connector_kind("card0-HDMI-A-1"), Some((11, 1)));
    assert_eq!(connector_kind("card1-DP-2"), Some((10, 2)));
    assert_eq!(connector_kind("card0-Writeback-1"), None);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let connector = args.iter().position(|a| a == "--connector").and_then(|i| args.get(i + 1));
    if let Err(e) = gst::init() {
        eprintln!("cannot start GStreamer: {e}");
        std::process::exit(1);
    }
    let card = connector.and_then(|c| open_card(c));
    let mut player = Player {
        connector_id: connector.and_then(|c| connector_id(c, card.as_ref())),
        card,
        video_sink: std::env::var("MEDIADECK_VIDEO_SINK").unwrap_or_else(|_| "kmssink".into()),
        pipeline: None,
        now: Now::Black,
        uri: String::new(),
        last_report: Instant::now(),
    };
    if let Some(c) = connector {
        eprintln!("showing on {c} (connector {:?})", player.connector_id);
    }
    if let Err(e) = player.black() {
        eprintln!("cannot show a black picture: {e}");
    }
    say(&PlayerEvent::Ready { decoders: decoders() });

    let (tx, commands) = mpsc::channel::<PlayerCommand>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str(&line) {
                Ok(command) => {
                    if tx.send(command).is_err() {
                        break;
                    }
                }
                Err(e) => eprintln!("not a command: {e}"),
            }
        }
    });
    loop {
        match commands.recv_timeout(Duration::from_millis(200)) {
            Ok(command) => player.handle(command),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // MediaDeck is gone: so is the player.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        player.watch();
    }
    player.stop();
}
