//! The real `mediadeck-player`, with GStreamer's fakesinks in place of the screen and the sound
//! card: what it answers to each command. Only with `--features video`.
#![cfg(feature = "video")]

use gstreamer as gst;
use gstreamer::prelude::*;
use mediadeck::player_protocol::{PlayerCommand, PlayerEvent};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// A photo and a two-second video with sound, made once.
fn media() -> (String, String) {
    let dir = std::env::temp_dir().join(format!("mediadeck-player-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let photo = dir.join("photo.jpg");
    let video = dir.join("clip.webm");
    gst::init().unwrap();
    make(&format!(
        "videotestsrc num-buffers=1 ! video/x-raw,width=320,height=240 ! jpegenc ! filesink location={}",
        photo.display()
    ));
    make(&format!(
        "webmmux name=m ! filesink location={} \
         videotestsrc num-buffers=60 ! video/x-raw,width=320,height=240,framerate=30/1 ! vp8enc keyframe-max-dist=10 ! m. \
         audiotestsrc num-buffers=90 ! vorbisenc ! m.",
        video.display()
    ));
    (uri(&photo), uri(&video))
}

fn make(description: &str) {
    let pipeline = gst::parse::launch(description).unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    let bus = pipeline.bus().unwrap();
    let msg =
        bus.timed_pop_filtered(gst::ClockTime::from_seconds(20), &[gst::MessageType::Eos, gst::MessageType::Error]);
    assert!(matches!(msg.as_ref().map(|m| m.view()), Some(gst::MessageView::Eos(_))), "{description}");
    pipeline.set_state(gst::State::Null).unwrap();
}

fn uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

struct Player {
    child: Child,
    stdin: Option<ChildStdin>,
    events: mpsc::Receiver<PlayerEvent>,
}

impl Player {
    fn start() -> Player {
        let mut child = Command::new(PathBuf::from(env!("CARGO_BIN_EXE_mediadeck-player")))
            .env("MEDIADECK_VIDEO_SINK", "fakesink")
            .env("MEDIADECK_AUDIO_SINK", "fakesink")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut player = Player { child, stdin: Some(stdin), events };
        assert!(matches!(player.next(), PlayerEvent::Ready { .. }));
        player
    }

    fn tell(&mut self, command: PlayerCommand) {
        writeln!(self.stdin.as_mut().unwrap(), "{}", serde_json::to_string(&command).unwrap()).unwrap();
    }

    fn next(&mut self) -> PlayerEvent {
        self.events.recv_timeout(Duration::from_secs(20)).expect("the player answers")
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_player_shows_photos_plays_videos_and_says_what_happens() {
    let (photo, video) = media();
    let mut player = Player::start();

    player.tell(PlayerCommand::Ping);
    assert_eq!(player.next(), PlayerEvent::Pong);

    player.tell(PlayerCommand::Photo { uri: photo });
    assert_eq!(player.next(), PlayerEvent::Showing);

    player.tell(PlayerCommand::Probe { uri: video.clone() });
    let PlayerEvent::Probed { has_audio, has_video, duration_ms, .. } = player.next() else { panic!("no probe") };
    assert!(has_audio && has_video);
    assert!((1900..=2200).contains(&duration_ms), "{duration_ms}");

    // From the middle, as after a phone took the sound.
    player.tell(PlayerCommand::Video {
        uri: video.clone(),
        audio: Some("default".into()),
        volume: 40,
        position_ms: 1000,
        lip_sync_ms: 100,
    });
    let mut decoder = None;
    let position_ms = loop {
        match player.next() {
            PlayerEvent::Decoder { name } => decoder = Some(name),
            PlayerEvent::Playing { position_ms, .. } => break position_ms,
            other => panic!("not playing: {other:?}"),
        }
    };
    assert_eq!(decoder.as_deref(), Some("vp8dec"), "it says which decoder plays the video");
    assert!(position_ms >= 900, "starts where it stopped: {position_ms}");
    player.tell(PlayerCommand::Pause);
    assert!(matches!(player.next(), PlayerEvent::Paused { .. }));
    player.tell(PlayerCommand::Resume);
    assert!(matches!(player.next(), PlayerEvent::Playing { .. }));
    let end = loop {
        match player.next() {
            PlayerEvent::Playing { .. } => continue,
            other => break other,
        }
    };
    assert_eq!(end, PlayerEvent::Ended);

    player.tell(PlayerCommand::Video {
        uri: "file:///no/such/film.webm".into(),
        audio: None,
        volume: 40,
        position_ms: 0,
        lip_sync_ms: 0,
    });
    assert!(matches!(player.next(), PlayerEvent::Error { .. }), "a broken URL is an error, not a hang");
    player.tell(PlayerCommand::Ping);
    assert_eq!(player.next(), PlayerEvent::Pong, "and the player goes on");
}

#[test]
fn the_player_ends_with_mediadeck() {
    let mut player = Player::start();
    drop(player.stdin.take());
    for _ in 0..50 {
        if player.child.try_wait().unwrap().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("the player kept running after its stdin closed");
}
