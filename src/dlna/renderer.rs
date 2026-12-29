//! Minimal UPnP/DLNA MediaRenderer so Home Assistant (dlna_dmr) and Music Assistant
//! can play here: one renderer per player. Events are not supported: SUBSCRIBE is rejected and
//! controllers fall back to polling.

use crate::audio::app::{App, NetworkPlayback, Source};
use crate::audio::player::run_network;
use crate::audio::players::Player;
use crate::domain::playback::{network_takes_over, Takeover};
use crate::domain::players;
use crate::domain::screen::{self as screen_rules, Kind, State as ScreenState};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::Router;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const AVT: &str = "urn:schemas-upnp-org:service:AVTransport:1";
const RC: &str = "urn:schemas-upnp-org:service:RenderingControl:1";
const CM: &str = "urn:schemas-upnp-org:service:ConnectionManager:1";
const SINK_PROTOCOLS: &str = "http-get:*:audio/mpeg:*,http-get:*:audio/mp3:*,http-get:*:audio/flac:*,\
http-get:*:audio/x-flac:*,http-get:*:audio/aac:*,http-get:*:audio/mp4:*,http-get:*:audio/x-m4a:*,\
http-get:*:audio/ogg:*,http-get:*:audio/wav:*,http-get:*:audio/x-wav:*,http-get:*:audio/L16:*";

pub struct Dlna {
    app: Arc<App>,
    player: Arc<Player>,
    media: Mutex<Media>,
}

/// The renderers of the players there are now.
pub struct Renderers {
    app: Arc<App>,
    all: Mutex<HashMap<String, Arc<Dlna>>>,
}

impl Renderers {
    fn get(&self, player: &str) -> Option<Arc<Dlna>> {
        if !players::players(&self.app.cfg().audio).iter().any(|p| p.id == player) {
            return None;
        }
        let mut all = self.all.lock().unwrap();
        let make = || {
            let player = self.app.player(player);
            Arc::new(Dlna { app: self.app.clone(), player, media: Mutex::new(Media::default()) })
        };
        Some(all.entry(player.to_string()).or_insert_with(make).clone())
    }
}

/// The renderer's UPnP id. The main group, or the first output before there were groups,
/// keeps the installation's id, so Home Assistant keeps its media player.
pub fn udn(app: &App, player: &str) -> String {
    let audio = &app.cfg().audio;
    let main = audio.groups.iter().any(|g| g.id == players::MAIN_GROUP);
    let first = audio.outputs.first().map(|o| players::output_id(&o.device));
    let keeps_id = player == players::MAIN_GROUP || (!main && first.as_deref() == Some(player));
    if keeps_id {
        return format!("uuid:{}", app.uid());
    }
    derived_udn(app.uid(), player)
}

/// FNV-1a, 64 bits: a small stable hash.
const FNV_OFFSET: u64 = 14_695_981_039_346_656_037;
const FNV_PRIME: u64 = 1_099_511_628_211;
/// The last part of a UUID: 12 hex digits, after 24 characters.
const UUID_NODE_BITS: u32 = 48;
const UUID_NODE_START: usize = 24;

/// A stable id of the same form as the installation's, made from it and the player id.
fn derived_udn(uid: &str, player: &str) -> String {
    let hash = format!("{uid}/{player}").bytes().fold(FNV_OFFSET, |h, b| (h ^ u64::from(b)).wrapping_mul(FNV_PRIME));
    let prefix = uid.get(..UUID_NODE_START).unwrap_or("00000000-0000-4000-8000-");
    format!("uuid:{prefix}{:012x}", hash & ((1 << UUID_NODE_BITS) - 1))
}

/// The name controllers show: the board's name while there is one player.
fn friendly_name(app: &App, player: &str) -> String {
    let cfg = app.cfg();
    let all = players::players(&cfg.audio);
    match all.iter().find(|p| p.id == player) {
        Some(p) if all.len() > 1 => p.name.clone(),
        _ => cfg.name.clone(),
    }
}

#[derive(Default, Clone)]
struct Media {
    uri: String,
    meta: String,
    title: String,
    muted_volume: Option<u8>,
    /// A photo or a video: it goes to the screen, not to the sound cards.
    picture: Option<Kind>,
}

pub fn router(app: Arc<App>) -> Router {
    let renderers = Arc::new(Renderers { app, all: Mutex::new(HashMap::new()) });
    Router::new()
        .route("/dlna/{player}/description.xml", get(description))
        .route("/dlna/{player}/{scpd}", get(scpd))
        .route("/dlna/{player}/control/{svc}", post(control))
        .route("/dlna/{player}/event/{svc}", any(|| async { StatusCode::NOT_IMPLEMENTED }))
        .layer(axum::middleware::from_fn_with_state(renderers.app.clone(), only_while_on))
        .with_state(renderers)
}

/// With the DLNA Module off, there are no renderers.
async fn only_while_on(
    State(app): State<Arc<App>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if !app.cfg().dlna.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    next.run(req).await
}

async fn description(State(r): State<Arc<Renderers>>, Path(player): Path<String>) -> Response {
    let Some(d) = r.get(&player) else { return StatusCode::NOT_FOUND.into_response() };
    let name = xml_escape(&friendly_name(&d.app, &player));
    let udn = udn(&d.app, &player);
    let svc = |ty: &str, id: &str| {
        format!(
            "<service><serviceType>{ty}</serviceType><serviceId>urn:upnp-org:serviceId:{id}</serviceId>\
<SCPDURL>/dlna/{player}/{id}.xml</SCPDURL><controlURL>/dlna/{player}/control/{id}</controlURL>\
<eventSubURL>/dlna/{player}/event/{id}</eventSubURL></service>"
        )
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<root xmlns=\"urn:schemas-upnp-org:device-1-0\" xmlns:dlna=\"urn:schemas-dlna-org:device-1-0\">\
<specVersion><major>1</major><minor>0</minor></specVersion><device>\
<deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>\
<friendlyName>{name}</friendlyName><manufacturer>MediaDeck</manufacturer>\
<modelName>MediaDeck</modelName><modelNumber>{ver}</modelNumber>\
<dlna:X_DLNADOC>DMR-1.50</dlna:X_DLNADOC><UDN>{udn}</UDN><serviceList>{a}{r}{c}</serviceList>\
</device></root>",
        ver = crate::VERSION,
        a = svc(AVT, "AVTransport"),
        r = svc(RC, "RenderingControl"),
        c = svc(CM, "ConnectionManager"),
    );
    xml(body)
}

async fn scpd(Path((_, file)): Path<(String, String)>) -> Response {
    match file.as_str() {
        "AVTransport.xml" => xml(scpd_avtransport()),
        "RenderingControl.xml" => xml(scpd_rendering()),
        "ConnectionManager.xml" => xml(scpd_connection()),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn control(
    State(r): State<Arc<Renderers>>,
    Path((player, svc)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(d) = r.get(&player) else { return StatusCode::NOT_FOUND.into_response() };
    let body = String::from_utf8_lossy(&body);
    let action = headers
        .get("soapaction")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim_matches('"').rsplit('#').next())
        .unwrap_or("")
        .to_string();
    let (ns, result) = match svc.as_str() {
        "AVTransport" => (AVT, d.avtransport(&action, &body)),
        "RenderingControl" => (RC, d.rendering(&action, &body)),
        "ConnectionManager" => (CM, d.connection(&action)),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    match result {
        Ok(args) => {
            let args: String = args.iter().map(|(k, v)| format!("<{k}>{}</{k}>", xml_escape(v))).collect();
            xml(format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
<s:Body><u:{action}Response xmlns:u=\"{ns}\">{args}</u:{action}Response></s:Body></s:Envelope>"
            ))
        }
        Err((code, desc)) => {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
<s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail>\
<UPnPError xmlns=\"urn:schemas-upnp-org:control-1-0\"><errorCode>{code}</errorCode>\
<errorDescription>{desc}</errorDescription></UPnPError></detail></s:Fault></s:Body></s:Envelope>"
            );
            (StatusCode::INTERNAL_SERVER_ERROR, [(header::CONTENT_TYPE, "text/xml; charset=\"utf-8\"")], body)
                .into_response()
        }
    }
}

type ActionResult = Result<Vec<(&'static str, String)>, (u32, &'static str)>;

impl Dlna {
    /// This renderer's player has the output set to "Video & Audio" and the Display Module is
    /// on: it takes photos and video.
    fn shows_pictures(&self) -> bool {
        let cfg = self.app.cfg();
        let Some(video) = cfg.audio.video_output().filter(|_| cfg.display.enabled) else { return false };
        self.app.screen().is_some()
            && crate::audio::video_sound::player_of(&self.app, &video.device).as_deref() == Some(&self.player.id)
    }

    fn picture(&self) -> Option<Kind> {
        self.media.lock().unwrap().picture
    }

    fn screen_view(&self) -> screen_rules::ScreenView {
        self.app.screen().map(|s| s.view()).unwrap_or_default()
    }

    /// Show the current photo or video on the screen.
    fn show(&self, kind: Kind) -> ActionResult {
        let Some(screen) = self.app.screen() else { return Err((701, "Transition not available")) };
        let m = self.media.lock().unwrap().clone();
        // Music that this renderer played makes way, as a new song would.
        self.player.output.stop_source(Source::Network);
        let media = screen_rules::Media { kind, uri: m.uri, title: m.title };
        screen.show(media).map_err(|_| (701, "Transition not available"))?;
        Ok(vec![])
    }

    fn transport_state(&self) -> &'static str {
        if self.picture().is_some() {
            return match self.screen_view().state {
                ScreenState::Starting | ScreenState::Photo | ScreenState::Playing => "PLAYING",
                ScreenState::Paused => "PAUSED_PLAYBACK",
                ScreenState::Black | ScreenState::Off => "STOPPED",
            };
        }
        let playing = self.player.net.playing.load(Ordering::Relaxed);
        if playing && self.player.net.paused.load(Ordering::Relaxed) {
            "PAUSED_PLAYBACK"
        } else if playing {
            "PLAYING"
        } else if self.media.lock().unwrap().uri.is_empty() {
            "NO_MEDIA_PRESENT"
        } else {
            "STOPPED"
        }
    }

    fn avtransport(self: &Arc<Self>, action: &str, body: &str) -> ActionResult {
        match action {
            "SetAVTransportURI" => {
                let uri = arg(body, "CurrentURI").unwrap_or_default();
                if !(uri.starts_with("http://") || uri.starts_with("https://")) || uri.len() > 8192 {
                    return Err((714, "Illegal MIME-type"));
                }
                let meta = arg(body, "CurrentURIMetaData").unwrap_or_default();
                let title = didl_title(&meta).unwrap_or_default();
                let kind = screen_rules::kind_of(&didl_mime(&meta), &didl_class(&meta), &uri);
                let picture = (kind != Kind::Audio).then_some(kind);
                if picture.is_some() && !self.shows_pictures() {
                    return Err((714, "Illegal MIME-type"));
                }
                let was_showing = self.picture().is_some() && self.transport_state() != "STOPPED";
                let was_playing = self.player.net.playing.load(Ordering::Relaxed);
                {
                    let mut m = self.media.lock().unwrap();
                    m.uri = uri.clone();
                    m.meta = meta;
                    m.title = title.clone();
                    m.picture = picture;
                }
                if let Some(kind) = picture {
                    // A video in place of the music: the controller moved on, so the music
                    // doesn't come back after it.
                    if kind == Kind::Video && was_playing {
                        self.player.output.stop_source(Source::Network);
                    }
                    // A slideshow sends the next photo while one shows: it shows at once.
                    if was_showing || was_playing {
                        self.show(kind)?;
                    }
                    return Ok(vec![]);
                }
                if was_showing {
                    // Music after a photo or a video: the screen goes black and the TV back.
                    if let Some(screen) = self.app.screen() {
                        let _ = screen.stop();
                    }
                }
                // Shown in the web UI without the query string, which may hold an access token.
                let shown = uri.split('?').next().unwrap_or_default().to_string();
                self.app.update_status(&self.player, |s| {
                    s.network = Some(NetworkPlayback { uri: shown, title, state: "STOPPED".into() })
                });
                // Controllers expect a playing renderer to switch to the new URI at once.
                if was_playing {
                    self.start();
                }
                Ok(vec![])
            }
            "Play" => {
                if let Some(kind) = self.picture() {
                    let paused = self.screen_view().state == ScreenState::Paused;
                    return match self.app.screen() {
                        Some(screen) if paused => {
                            screen.resume().map(|_| vec![]).map_err(|_| (701, "Transition not available"))
                        }
                        _ => self.show(kind),
                    };
                }
                if self.player.net.playing.load(Ordering::Relaxed) {
                    self.player.net.paused.store(false, Ordering::Relaxed);
                    self.set_state("PLAYING");
                } else if self.media.lock().unwrap().uri.is_empty() {
                    return Err((701, "Transition not available"));
                } else {
                    self.start();
                }
                Ok(vec![])
            }
            "Pause" => {
                if self.picture().is_some() {
                    if let Some(screen) = self.app.screen() {
                        let _ = screen.pause();
                    }
                    return Ok(vec![]);
                }
                self.player.net.paused.store(true, Ordering::Relaxed);
                self.set_state("PAUSED_PLAYBACK");
                Ok(vec![])
            }
            "Stop" => {
                if self.picture().is_some() {
                    if let Some(screen) = self.app.screen() {
                        let _ = screen.stop();
                    }
                    return Ok(vec![]);
                }
                self.player.output.stop_source(Source::Network);
                self.set_state("STOPPED");
                Ok(vec![])
            }
            "GetTransportInfo" => Ok(vec![
                ("CurrentTransportState", self.transport_state().into()),
                ("CurrentTransportStatus", "OK".into()),
                ("CurrentSpeed", "1".into()),
            ]),
            "GetPositionInfo" => {
                let m = self.media.lock().unwrap().clone();
                let (dur, pos) = if m.picture.is_some() {
                    let v = self.screen_view();
                    (hms(v.duration_ms), hms(v.position_ms))
                } else {
                    let net = &self.player.net;
                    (hms(net.duration_ms.load(Ordering::Relaxed)), hms(net.position_ms.load(Ordering::Relaxed)))
                };
                Ok(vec![
                    ("Track", if m.uri.is_empty() { "0" } else { "1" }.into()),
                    ("TrackDuration", dur),
                    ("TrackMetaData", m.meta),
                    ("TrackURI", m.uri),
                    ("RelTime", pos.clone()),
                    ("AbsTime", pos),
                    ("RelCount", "2147483647".into()),
                    ("AbsCount", "2147483647".into()),
                ])
            }
            "GetMediaInfo" => {
                let m = self.media.lock().unwrap().clone();
                Ok(vec![
                    ("NrTracks", if m.uri.is_empty() { "0" } else { "1" }.into()),
                    ("MediaDuration", hms(self.player.net.duration_ms.load(Ordering::Relaxed))),
                    ("CurrentURI", m.uri),
                    ("CurrentURIMetaData", m.meta),
                    ("NextURI", String::new()),
                    ("NextURIMetaData", String::new()),
                    ("PlayMedium", "NETWORK".into()),
                    ("RecordMedium", "NOT_IMPLEMENTED".into()),
                    ("WriteStatus", "NOT_IMPLEMENTED".into()),
                ])
            }
            "GetTransportSettings" => {
                Ok(vec![("PlayMode", "NORMAL".into()), ("RecQualityMode", "NOT_IMPLEMENTED".into())])
            }
            "GetDeviceCapabilities" => Ok(vec![
                ("PlayMedia", "NETWORK".into()),
                ("RecMedia", "NOT_IMPLEMENTED".into()),
                ("RecQualityModes", "NOT_IMPLEMENTED".into()),
            ]),
            "GetCurrentTransportActions" => {
                let actions = match self.transport_state() {
                    "PLAYING" => "Pause,Stop",
                    "PAUSED_PLAYBACK" => "Play,Stop",
                    "STOPPED" => "Play",
                    _ => "",
                };
                Ok(vec![("Actions", actions.into())])
            }
            _ => Err((401, "Invalid Action")),
        }
    }

    fn rendering(&self, action: &str, body: &str) -> ActionResult {
        match action {
            "GetVolume" => Ok(vec![("CurrentVolume", self.volume().to_string())]),
            "SetVolume" => {
                let v: u8 = arg(body, "DesiredVolume").and_then(|v| v.parse().ok()).ok_or((402, "Invalid Args"))?;
                self.media.lock().unwrap().muted_volume = None;
                self.set_volume(v.min(100));
                Ok(vec![])
            }
            "GetMute" => {
                let muted = self.media.lock().unwrap().muted_volume.is_some();
                Ok(vec![("CurrentMute", if muted { "1" } else { "0" }.into())])
            }
            "SetMute" => {
                let want = matches!(arg(body, "DesiredMute").as_deref(), Some("1") | Some("true") | Some("True"));
                let mut m = self.media.lock().unwrap();
                if want && m.muted_volume.is_none() {
                    m.muted_volume = Some(self.volume());
                    self.set_volume(0);
                } else if !want {
                    if let Some(v) = m.muted_volume.take() {
                        self.set_volume(v);
                    }
                }
                Ok(vec![])
            }
            "ListPresets" => Ok(vec![("CurrentPresetNameList", "FactoryDefaults".into())]),
            "SelectPreset" => Ok(vec![]),
            _ => Err((401, "Invalid Action")),
        }
    }

    fn connection(&self, action: &str) -> ActionResult {
        match action {
            "GetProtocolInfo" => {
                let sink = if self.shows_pictures() {
                    format!("{SINK_PROTOCOLS},{}", screen_rules::PICTURE_PROTOCOLS)
                } else {
                    SINK_PROTOCOLS.into()
                };
                Ok(vec![("Source", String::new()), ("Sink", sink)])
            }
            "GetCurrentConnectionIDs" => Ok(vec![("ConnectionIDs", "0".into())]),
            "GetCurrentConnectionInfo" => Ok(vec![
                ("RcsID", "0".into()),
                ("AVTransportID", "0".into()),
                ("ProtocolInfo", String::new()),
                ("PeerConnectionManager", String::new()),
                ("PeerConnectionID", "-1".into()),
                ("Direction", "Input".into()),
                ("Status", "OK".into()),
            ]),
            _ => Err((401, "Invalid Action")),
        }
    }

    fn volume(&self) -> u8 {
        players::volume(&self.app.cfg().audio, &self.player.id).unwrap_or_default()
    }

    fn set_volume(&self, v: u8) {
        self.app.set_player_volume(&self.player.id, v, false);
    }

    fn set_state(&self, state: &str) {
        self.app.update_status(&self.player, |s| {
            if let Some(n) = s.network.as_mut() {
                n.state = state.into();
            }
        });
    }

    /// Start playing the current URI, taking the output from Bluetooth if needed.
    fn start(self: &Arc<Self>) {
        let uri = self.media.lock().unwrap().uri.clone();
        let (lease, prev) = self.player.output.claim(Source::Network, None);
        let resume_bluetooth = self.app.cfg().audio.resume_bluetooth;
        if let Takeover::PausePhone { phone, resume } = network_takes_over(prev.as_ref(), resume_bluetooth) {
            self.app.preempt_phone(&phone);
            if resume {
                *self.player.net.resume.lock().unwrap() = Some(phone);
            }
        }
        self.player.net.paused.store(false, Ordering::Relaxed);
        // Mark playing now so polling controllers see PLAYING right away.
        self.player.net.playing.store(true, Ordering::Relaxed);
        self.set_state("PLAYING");
        let (app, player) = (self.app.clone(), self.player.clone());
        // Only the host: media URLs of Home Assistant carry signed access tokens.
        log::info!("dlna play from {}", uri.split('/').nth(2).unwrap_or("?"));
        // Normal priority: HTTP and decoding may burst; only the output writers are real-time.
        let res =
            std::thread::Builder::new().name("net-audio".into()).spawn(move || run_network(app, player, uri, lease, 0));
        if let Err(e) = res {
            log::error!("cannot start network audio thread: {e}");
        }
    }
}

// ---------------------------------------------------------------- SCPD

struct Var(&'static str, &'static str, &'static [&'static str]);

type Action<'a> = (&'a str, &'a [(&'a str, bool, &'a str)]);

fn scpd_doc(actions: &[Action<'_>], vars: &[Var], extra_vars: &str) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><scpd xmlns=\"urn:schemas-upnp-org:service-1-0\">\
<specVersion><major>1</major><minor>0</minor></specVersion><actionList>",
    );
    for (name, args) in actions {
        s.push_str(&format!("<action><name>{name}</name><argumentList>"));
        for (arg, out, var) in args.iter() {
            let dir = if *out { "out" } else { "in" };
            s.push_str(&format!(
                "<argument><name>{arg}</name><direction>{dir}</direction><relatedStateVariable>{var}</relatedStateVariable></argument>"
            ));
        }
        s.push_str("</argumentList></action>");
    }
    s.push_str("</actionList><serviceStateTable>");
    for Var(name, ty, allowed) in vars {
        let events = if *name == "LastChange" { "yes" } else { "no" };
        s.push_str(&format!("<stateVariable sendEvents=\"{events}\"><name>{name}</name><dataType>{ty}</dataType>"));
        if !allowed.is_empty() {
            s.push_str("<allowedValueList>");
            for v in allowed.iter() {
                s.push_str(&format!("<allowedValue>{v}</allowedValue>"));
            }
            s.push_str("</allowedValueList>");
        }
        s.push_str("</stateVariable>");
    }
    s.push_str(extra_vars);
    s.push_str("</serviceStateTable></scpd>");
    s
}

const I: bool = false;
const O: bool = true;

fn scpd_avtransport() -> String {
    let id = ("InstanceID", I, "A_ARG_TYPE_InstanceID");
    scpd_doc(
        &[
            (
                "SetAVTransportURI",
                &[id, ("CurrentURI", I, "AVTransportURI"), ("CurrentURIMetaData", I, "AVTransportURIMetaData")],
            ),
            ("Play", &[id, ("Speed", I, "TransportPlaySpeed")]),
            ("Pause", &[id]),
            ("Stop", &[id]),
            (
                "GetTransportInfo",
                &[
                    id,
                    ("CurrentTransportState", O, "TransportState"),
                    ("CurrentTransportStatus", O, "TransportStatus"),
                    ("CurrentSpeed", O, "TransportPlaySpeed"),
                ],
            ),
            (
                "GetPositionInfo",
                &[
                    id,
                    ("Track", O, "CurrentTrack"),
                    ("TrackDuration", O, "CurrentTrackDuration"),
                    ("TrackMetaData", O, "CurrentTrackMetaData"),
                    ("TrackURI", O, "CurrentTrackURI"),
                    ("RelTime", O, "RelativeTimePosition"),
                    ("AbsTime", O, "AbsoluteTimePosition"),
                    ("RelCount", O, "RelativeCounterPosition"),
                    ("AbsCount", O, "AbsoluteCounterPosition"),
                ],
            ),
            (
                "GetMediaInfo",
                &[
                    id,
                    ("NrTracks", O, "NumberOfTracks"),
                    ("MediaDuration", O, "CurrentMediaDuration"),
                    ("CurrentURI", O, "AVTransportURI"),
                    ("CurrentURIMetaData", O, "AVTransportURIMetaData"),
                    ("NextURI", O, "NextAVTransportURI"),
                    ("NextURIMetaData", O, "NextAVTransportURIMetaData"),
                    ("PlayMedium", O, "PlaybackStorageMedium"),
                    ("RecordMedium", O, "RecordStorageMedium"),
                    ("WriteStatus", O, "RecordMediumWriteStatus"),
                ],
            ),
            (
                "GetTransportSettings",
                &[id, ("PlayMode", O, "CurrentPlayMode"), ("RecQualityMode", O, "CurrentRecordQualityMode")],
            ),
            (
                "GetDeviceCapabilities",
                &[
                    id,
                    ("PlayMedia", O, "PossiblePlaybackStorageMedia"),
                    ("RecMedia", O, "PossibleRecordStorageMedia"),
                    ("RecQualityModes", O, "PossibleRecordQualityModes"),
                ],
            ),
            ("GetCurrentTransportActions", &[id, ("Actions", O, "CurrentTransportActions")]),
        ],
        &[
            Var(
                "TransportState",
                "string",
                &["STOPPED", "PLAYING", "PAUSED_PLAYBACK", "TRANSITIONING", "NO_MEDIA_PRESENT"],
            ),
            Var("TransportStatus", "string", &["OK", "ERROR_OCCURRED"]),
            Var("TransportPlaySpeed", "string", &["1"]),
            Var("CurrentMediaDuration", "string", &[]),
            Var("AVTransportURI", "string", &[]),
            Var("AVTransportURIMetaData", "string", &[]),
            Var("NextAVTransportURI", "string", &[]),
            Var("NextAVTransportURIMetaData", "string", &[]),
            Var("CurrentTrackDuration", "string", &[]),
            Var("CurrentTrackMetaData", "string", &[]),
            Var("CurrentTrackURI", "string", &[]),
            Var("RelativeTimePosition", "string", &[]),
            Var("AbsoluteTimePosition", "string", &[]),
            Var("RelativeCounterPosition", "i4", &[]),
            Var("AbsoluteCounterPosition", "i4", &[]),
            Var("PlaybackStorageMedium", "string", &["NETWORK", "NONE"]),
            Var("RecordStorageMedium", "string", &["NOT_IMPLEMENTED"]),
            Var("PossiblePlaybackStorageMedia", "string", &[]),
            Var("PossibleRecordStorageMedia", "string", &[]),
            Var("PossibleRecordQualityModes", "string", &[]),
            Var("RecordMediumWriteStatus", "string", &["NOT_IMPLEMENTED"]),
            Var("CurrentPlayMode", "string", &["NORMAL"]),
            Var("CurrentRecordQualityMode", "string", &["NOT_IMPLEMENTED"]),
            Var("CurrentTransportActions", "string", &[]),
            Var("LastChange", "string", &[]),
            Var("A_ARG_TYPE_InstanceID", "ui4", &[]),
        ],
        "<stateVariable sendEvents=\"no\"><name>NumberOfTracks</name><dataType>ui4</dataType>\
<allowedValueRange><minimum>0</minimum><maximum>1</maximum></allowedValueRange></stateVariable>\
<stateVariable sendEvents=\"no\"><name>CurrentTrack</name><dataType>ui4</dataType>\
<allowedValueRange><minimum>0</minimum><maximum>1</maximum><step>1</step></allowedValueRange></stateVariable>",
    )
}

fn scpd_rendering() -> String {
    let id = ("InstanceID", I, "A_ARG_TYPE_InstanceID");
    let ch = ("Channel", I, "A_ARG_TYPE_Channel");
    scpd_doc(
        &[
            ("ListPresets", &[id, ("CurrentPresetNameList", O, "PresetNameList")]),
            ("SelectPreset", &[id, ("PresetName", I, "A_ARG_TYPE_PresetName")]),
            ("GetMute", &[id, ch, ("CurrentMute", O, "Mute")]),
            ("SetMute", &[id, ch, ("DesiredMute", I, "Mute")]),
            ("GetVolume", &[id, ch, ("CurrentVolume", O, "Volume")]),
            ("SetVolume", &[id, ch, ("DesiredVolume", I, "Volume")]),
        ],
        &[
            Var("PresetNameList", "string", &[]),
            Var("LastChange", "string", &[]),
            Var("Mute", "boolean", &[]),
            Var("A_ARG_TYPE_Channel", "string", &["Master"]),
            Var("A_ARG_TYPE_InstanceID", "ui4", &[]),
            Var("A_ARG_TYPE_PresetName", "string", &["FactoryDefaults"]),
        ],
        "<stateVariable sendEvents=\"no\"><name>Volume</name><dataType>ui2</dataType>\
<allowedValueRange><minimum>0</minimum><maximum>100</maximum><step>1</step></allowedValueRange></stateVariable>",
    )
}

fn scpd_connection() -> String {
    scpd_doc(
        &[
            ("GetProtocolInfo", &[("Source", O, "SourceProtocolInfo"), ("Sink", O, "SinkProtocolInfo")]),
            ("GetCurrentConnectionIDs", &[("ConnectionIDs", O, "CurrentConnectionIDs")]),
            (
                "GetCurrentConnectionInfo",
                &[
                    ("ConnectionID", I, "A_ARG_TYPE_ConnectionID"),
                    ("RcsID", O, "A_ARG_TYPE_RcsID"),
                    ("AVTransportID", O, "A_ARG_TYPE_AVTransportID"),
                    ("ProtocolInfo", O, "A_ARG_TYPE_ProtocolInfo"),
                    ("PeerConnectionManager", O, "A_ARG_TYPE_ConnectionManager"),
                    ("PeerConnectionID", O, "A_ARG_TYPE_ConnectionID"),
                    ("Direction", O, "A_ARG_TYPE_Direction"),
                    ("Status", O, "A_ARG_TYPE_ConnectionStatus"),
                ],
            ),
        ],
        &[
            Var("SourceProtocolInfo", "string", &[]),
            Var("SinkProtocolInfo", "string", &[]),
            Var("CurrentConnectionIDs", "string", &[]),
            Var(
                "A_ARG_TYPE_ConnectionStatus",
                "string",
                &["OK", "ContentFormatMismatch", "InsufficientBandwidth", "UnreliableChannel", "Unknown"],
            ),
            Var("A_ARG_TYPE_ConnectionManager", "string", &[]),
            Var("A_ARG_TYPE_Direction", "string", &["Input", "Output"]),
            Var("A_ARG_TYPE_ProtocolInfo", "string", &[]),
            Var("A_ARG_TYPE_ConnectionID", "i4", &[]),
            Var("A_ARG_TYPE_AVTransportID", "i4", &[]),
            Var("A_ARG_TYPE_RcsID", "i4", &[]),
        ],
        "",
    )
}

// ---------------------------------------------------------------- helpers

fn xml(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/xml; charset=\"utf-8\"")], body).into_response()
}

pub fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            _ => o.push(c),
        }
    }
    o
}

fn xml_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Value of a SOAP argument element (namespace prefixes tolerated).
fn arg(body: &str, name: &str) -> Option<String> {
    let mut search = 0;
    while let Some(pos) = body[search..].find(name) {
        let start = search + pos;
        search = start + name.len();
        // Must be an opening tag: "<name" or "<prefix:name", followed by '>', ' ' or '/'.
        let before = &body[..start];
        let lt = before.rfind('<')?;
        let tag_prefix = &before[lt + 1..];
        if tag_prefix.starts_with('/') || tag_prefix.contains(|c: char| c.is_whitespace() || c == '>') {
            continue;
        }
        let after = &body[search..];
        // The whole name: "<CurrentURIMetaData/>" is not "<CurrentURI>".
        if !(after.starts_with('>') || after.starts_with(' ') || after.starts_with('/')) {
            continue;
        }
        let gt = after.find('>')?;
        if after[..gt].ends_with('/') {
            return Some(String::new());
        }
        let content = &after[gt + 1..];
        let close = format!("</{tag_prefix}{name}>");
        let end = content.find(&close)?;
        return Some(xml_unescape(&content[..end]));
    }
    None
}

fn didl_title(meta: &str) -> Option<String> {
    let start = meta.find("<dc:title>")? + "<dc:title>".len();
    let end = meta[start..].find("</dc:title>")?;
    Some(xml_unescape(&meta[start..start + end]))
}

/// The MIME type of the first resource: `protocolInfo="http-get:*:image/jpeg:*"`.
fn didl_mime(meta: &str) -> String {
    let Some(start) = meta.find("protocolInfo=\"").map(|i| i + "protocolInfo=\"".len()) else { return String::new() };
    let info = &meta[start..meta[start..].find('"').map_or(meta.len(), |e| start + e)];
    info.split(':').nth(2).unwrap_or_default().to_string()
}

/// The item's class, such as `object.item.imageItem.photo`.
fn didl_class(meta: &str) -> String {
    let Some(start) = meta.find("<upnp:class>").map(|i| i + "<upnp:class>".len()) else { return String::new() };
    meta[start..].split('<').next().unwrap_or_default().trim().to_string()
}

fn hms(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longer_empty_tag_is_another_arg() {
        let body = "<u:X><CurrentURIMetaData/><CurrentURI>http://a/b.mp3</CurrentURI></u:X>";
        assert_eq!(arg(body, "CurrentURI").as_deref(), Some("http://a/b.mp3"));
        assert_eq!(arg(body, "CurrentURIMetaData").as_deref(), Some(""));
    }

    #[test]
    fn parses_soap_args() {
        let body = r#"<s:Envelope><s:Body><u:SetAVTransportURI xmlns:u="urn:x"><InstanceID>0</InstanceID>
<CurrentURI>http://ha:8123/api/tts?a=1&amp;b=2</CurrentURI>
<CurrentURIMetaData>&lt;DIDL-Lite&gt;&lt;item&gt;&lt;dc:title&gt;Rock &amp;amp; Roll&lt;/dc:title&gt;&lt;/item&gt;&lt;/DIDL-Lite&gt;</CurrentURIMetaData>
</u:SetAVTransportURI></s:Body></s:Envelope>"#;
        assert_eq!(arg(body, "InstanceID").as_deref(), Some("0"));
        assert_eq!(arg(body, "CurrentURI").as_deref(), Some("http://ha:8123/api/tts?a=1&b=2"));
        let meta = arg(body, "CurrentURIMetaData").unwrap();
        assert_eq!(didl_title(&meta).as_deref(), Some("Rock & Roll"));
        assert_eq!(arg("<a><DesiredMute/></a>", "DesiredMute").as_deref(), Some(""));
    }

    #[test]
    fn a_derived_id_is_stable_and_differs_per_player() {
        let uid = "12345678-9abc-4def-8123-456789abcdef";
        let a = derived_udn(uid, "g1");
        assert_eq!(a, derived_udn(uid, "g1"));
        assert_ne!(a, derived_udn(uid, "g2"));
        assert_eq!(a.len(), "uuid:".len() + uid.len());
        assert!(a.starts_with("uuid:12345678-9abc-4def-8123-"));
    }

    #[test]
    fn reads_the_kind_of_an_item() {
        let meta = r#"<DIDL-Lite><item><dc:title>Beach</dc:title><upnp:class>object.item.imageItem.photo</upnp:class>
<res protocolInfo="http-get:*:image/jpeg:DLNA.ORG_PN=JPEG_LRG">http://ha/a</res></item></DIDL-Lite>"#;
        assert_eq!(didl_mime(meta), "image/jpeg");
        assert_eq!(didl_class(meta), "object.item.imageItem.photo");
        assert_eq!(didl_mime("<DIDL-Lite/>"), "");
    }

    #[test]
    fn formats_time() {
        assert_eq!(hms(3_725_000), "1:02:05");
    }
}
