//! The screen: what the HDMI output set to "Video & Audio" shows, and the words MediaDeck and
//! its player process speak.
//!
//! Rules (plan, "Rules"): a photo never asks for the sound, so music goes on. A video with sound
//! takes the sound of the screen's player; the music it replaced comes back after the video.
//! A phone that starts playing takes the sound back, and the video pauses.

use crate::domain::activities::{Device, DeviceKind, Field, Setting};
use serde::{Deserialize, Serialize};

/// What a URL holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Audio,
    Photo,
    Video,
}

/// A photo or a video to show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Media {
    pub kind: Kind,
    pub uri: String,
    #[serde(default)]
    pub title: String,
}

pub const MAX_URI: usize = 8192;

/// A URL the player may open: http or https, of a sane length.
pub fn valid_uri(uri: &str) -> bool {
    (uri.starts_with("http://") || uri.starts_with("https://"))
        && uri.len() <= MAX_URI
        && !uri.chars().any(char::is_control)
}

/// What a URL holds, from its MIME type, its DLNA class (`object.item.imageItem.photo`) or, when
/// both say nothing, its file extension.
pub fn kind_of(mime: &str, upnp_class: &str, uri: &str) -> Kind {
    let mime = mime.trim().to_ascii_lowercase();
    let class = upnp_class.trim().to_ascii_lowercase();
    if mime.starts_with("image/") || class.starts_with("object.item.imageitem") {
        return Kind::Photo;
    }
    if mime.starts_with("video/") || class.starts_with("object.item.videoitem") {
        return Kind::Video;
    }
    if mime.starts_with("audio/") || class.starts_with("object.item.audioitem") {
        return Kind::Audio;
    }
    let path = uri.split(['?', '#']).next().unwrap_or_default();
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" => Kind::Photo,
        "mp4" | "m4v" | "mkv" | "webm" | "mov" | "avi" | "ts" | "m2ts" | "mpg" | "mpeg" => Kind::Video,
        _ => Kind::Audio,
    }
}

/// The MIME types DLNA controllers may send to the screen's renderer, besides sound.
pub const PICTURE_PROTOCOLS: &str = "http-get:*:image/jpeg:*,http-get:*:image/png:*,http-get:*:image/gif:*,\
http-get:*:image/webp:*,http-get:*:video/mp4:*,http-get:*:video/x-matroska:*,http-get:*:video/webm:*,\
http-get:*:video/quicktime:*,http-get:*:video/mp2t:*,http-get:*:video/mpeg:*";

/// The player writes a video's sound to this file descriptor, which MediaDeck opens as a pipe
/// when it starts the player: raw PCM, signed 16-bit little-endian, interleaved, as it plays.
/// MediaDeck plays it on every output of the player the video output is in.
pub const SOUND_FD: i32 = 3;
pub const SOUND_RATE: u32 = 48_000;
pub const SOUND_CHANNELS: u32 = 2;

/// A command to the player process, one JSON object per line on its stdin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum PlayerCommand {
    /// Find out whether a video has sound, before it takes any.
    Probe {
        uri: String,
    },
    /// Show a photo until the next command.
    Photo {
        uri: String,
    },
    /// Play a video. `sound`: its sound goes to [`SOUND_FD`]; else it plays without sound.
    Video {
        uri: String,
        sound: bool,
        position_ms: u64,
        /// The sound plays this much later than the picture (negative: earlier).
        #[serde(default)]
        lip_sync_ms: i32,
    },
    /// Pause, keeping the picture.
    Pause,
    Resume,
    /// Stop and remember the position; the screen goes black.
    Suspend,
    /// A black picture: nothing to show.
    Black,
    /// Answered with `Pong`: the player is alive.
    Ping,
}

/// What the player process reports, one JSON object per line on its stdout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PlayerEvent {
    /// Started; `decoders`: the video decoders GStreamer offers on this board.
    Ready {
        #[serde(default)]
        decoders: Vec<String>,
    },
    /// What `Probe` found about `uri`.
    Probed {
        uri: String,
        has_audio: bool,
        has_video: bool,
        duration_ms: u64,
    },
    /// The video decoder GStreamer picked for the video that starts.
    Decoder {
        name: String,
    },
    /// The photo is on the screen.
    Showing,
    Playing {
        position_ms: u64,
        duration_ms: u64,
    },
    Paused {
        position_ms: u64,
    },
    /// The video played to its end.
    Ended,
    /// `uri`: the photo or video it is about; empty when the player can't tell.
    Error {
        message: String,
        #[serde(default)]
        uri: String,
    },
    Pong,
}

/// What the screen does now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// No player: the Display Module is off, or no output is set to "Video & Audio".
    #[default]
    Off,
    /// Nothing to show: a black picture.
    Black,
    /// Opening a photo or a video.
    Starting,
    Photo,
    Playing,
    Paused,
}

/// The screen for the page and Home Assistant.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ScreenView {
    pub state: State,
    pub kind: Option<Kind>,
    pub title: String,
    /// The URL without its query string, which may hold an access token.
    pub uri: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// The output that shows video.
    pub output: Option<String>,
    pub error: Option<String>,
    /// The video decoders GStreamer offers.
    pub decoders: Vec<String>,
    /// Those of `decoders` that use the board's hardware.
    pub hardware_decoders: Vec<String>,
    /// The decoder of the last video.
    pub decoder: Option<String>,
}

/// The URL as the page shows it: no query string, which may hold an access token.
pub fn shown_uri(uri: &str) -> String {
    uri.split('?').next().unwrap_or_default().to_string()
}

/// Whether showing this takes the sound of the screen's player.
pub fn takes_sound(kind: Kind, has_audio: bool) -> bool {
    kind == Kind::Video && has_audio
}

/// Whether a GStreamer video decoder uses the board's hardware: the kernel's V4L2 decoders,
/// VA-API, NVIDIA, OpenMAX, Intel Media SDK and Rockchip MPP. The others decode in software.
pub fn hardware_decoder(name: &str) -> bool {
    ["v4l2", "va", "nv", "omx", "msdk", "qsv", "mpp"].iter().any(|p| name.starts_with(p))
}

/// Ways an output may be used.
pub const USE_FOR: [&str; 3] = ["audio", "video", "control"];

/// "1.3.0.0" as 0x1300.
pub fn parse_address(text: &str) -> Option<u16> {
    let parts: Vec<u16> =
        text.split('.').map(|p| u16::from_str_radix(p, 16).ok().filter(|n| *n < 16)).collect::<Option<_>>()?;
    (parts.len() == 4).then(|| parts.iter().fold(0, |a, n| a << 4 | n))
}

/// What the TV does while something shows: on the HDMI port the video output plays on (the
/// board has the output's HDMI `address` there), or the only port, the TV turns on and shows the
/// board. Nothing when the port or its TV is not known.
pub fn tv_settings(devices: &[Device], address: Option<u16>) -> Vec<Setting> {
    let boards: Vec<&Device> = devices.iter().filter(|d| d.kind == DeviceKind::Board).collect();
    let port = match address.and_then(|a| boards.iter().find(|b| b.address == Some(a))) {
        Some(b) => b.port.clone(),
        None if boards.len() == 1 => boards[0].port.clone(),
        None => return Vec::new(),
    };
    let Some(tv) = devices.iter().find(|d| d.port == port && d.kind == DeviceKind::Tv) else { return Vec::new() };
    let setting = |device: &str, field, value: &str| Setting {
        port: port.clone(),
        device: device.into(),
        field,
        value: value.into(),
    };
    vec![setting(&tv.id, Field::Power, "on"), setting("bus", Field::Source, "board")]
}

/// The screen's Session on the Device controls, and its owner.
pub const TV_OWNER: &str = "display";
pub const TV_SESSION: &str = "screen";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_decoders_are_told_from_software_ones() {
        for name in ["v4l2slh264dec", "v4l2h265dec", "vah264dec", "vaapih265dec", "nvh264dec", "mpph264dec"] {
            assert!(hardware_decoder(name), "{name}");
        }
        for name in ["avdec_h264", "vp8dec", "dav1ddec", "jpegdec", "theoradec"] {
            assert!(!hardware_decoder(name), "{name}");
        }
    }

    #[test]
    fn the_kind_comes_from_the_mime_type_then_the_class_then_the_extension() {
        assert_eq!(kind_of("image/jpeg", "", "http://a/x"), Kind::Photo);
        assert_eq!(kind_of("", "object.item.videoItem.movie", "http://a/x"), Kind::Video);
        assert_eq!(kind_of("", "object.item.audioItem.musicTrack", "http://a/x.jpg"), Kind::Audio);
        assert_eq!(kind_of("", "", "http://a/b/IMG_1.JPG?token=1"), Kind::Photo);
        assert_eq!(kind_of("", "", "http://a/film.mkv"), Kind::Video);
        assert_eq!(kind_of("", "", "http://a/song.mp3"), Kind::Audio);
        assert_eq!(kind_of("", "", "http://a/stream"), Kind::Audio);
    }

    #[test]
    fn only_a_video_with_sound_takes_the_sound() {
        assert!(takes_sound(Kind::Video, true));
        assert!(!takes_sound(Kind::Video, false));
        assert!(!takes_sound(Kind::Photo, true));
    }

    #[test]
    fn only_web_urls_are_opened() {
        assert!(valid_uri("http://192.168.1.2:8123/media/a.jpg?authSig=x"));
        assert!(!valid_uri("file:///etc/passwd"));
        assert!(!valid_uri("http://a/b\nc"));
        assert!(!valid_uri(&format!("http://a/{}", "x".repeat(MAX_URI))));
    }

    fn device(port: &str, id: &str, kind: DeviceKind, address: Option<u16>) -> Device {
        Device {
            port: port.into(),
            id: id.into(),
            name: id.into(),
            kind,
            power: None,
            state: crate::domain::activities::StateSource::Reported,
            address,
        }
    }

    #[test]
    fn the_tv_of_the_video_outputs_port_turns_on_and_shows_the_board() {
        let devices = [
            device("p0", "board", DeviceKind::Board, Some(0x1000)),
            device("p0", "tv", DeviceKind::Tv, Some(0)),
            device("p1", "board", DeviceKind::Board, Some(0x2000)),
            device("p1", "tv", DeviceKind::Tv, Some(0)),
        ];
        let on = tv_settings(&devices, parse_address("2.0.0.0"));
        assert_eq!(
            on.iter().map(|s| (s.port.as_str(), s.device.as_str(), s.field)).collect::<Vec<_>>(),
            [("p1", "tv", Field::Power), ("p1", "bus", Field::Source)]
        );
        assert_eq!(on[1].value, "board");
        assert!(tv_settings(&devices, None).is_empty(), "two ports and no address: unknown");
        assert_eq!(tv_settings(&devices[..2], None).len(), 2, "one port: that one");
        assert!(tv_settings(&devices[..1], None).is_empty(), "no TV");
    }

    #[test]
    fn addresses_read_like_hdmi_writes_them() {
        assert_eq!(parse_address("1.3.0.0"), Some(0x1300));
        assert_eq!(parse_address("f.f.f.f"), Some(0xffff));
        assert_eq!(parse_address("1.3.0"), None);
        assert_eq!(parse_address("1.30.0.0"), None);
    }

    #[test]
    fn the_shown_url_has_no_token() {
        assert_eq!(shown_uri("http://ha/media/a.jpg?authSig=secret"), "http://ha/media/a.jpg");
    }

    #[test]
    fn commands_and_events_are_one_json_object_each() {
        let cmd = PlayerCommand::Video { uri: "http://a/b.mp4".into(), sound: false, position_ms: 0, lip_sync_ms: 0 };
        let line = serde_json::to_string(&cmd).unwrap();
        assert!(line.starts_with(r#"{"cmd":"video""#));
        assert_eq!(serde_json::from_str::<PlayerCommand>(&line).unwrap(), cmd);
        let ev: PlayerEvent =
            serde_json::from_str(r#"{"event":"probed","uri":"u","has_audio":true,"has_video":true,"duration_ms":5}"#)
                .unwrap();
        assert_eq!(ev, PlayerEvent::Probed { uri: "u".into(), has_audio: true, has_video: true, duration_ms: 5 });
        let ready: PlayerEvent = serde_json::from_str(r#"{"event":"ready"}"#).unwrap();
        assert_eq!(ready, PlayerEvent::Ready { decoders: vec![] });
    }
}
