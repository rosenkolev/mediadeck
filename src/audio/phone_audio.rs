//! The sound as the BlueZ session sees it.

use crate::application::phone_audio::{PhoneAudio, Stop};
use crate::audio::app::{App, Source, Track};
use crate::domain::playback::Owner;
use crate::domain::problems::Problem;
use std::os::fd::OwnedFd;
use std::sync::Arc;

pub struct SoundForPhones(pub Arc<App>);

impl PhoneAudio for SoundForPhones {
    fn play(&self, phone: &str, fd: OwnedFd, mtu: usize) -> (Stop, Option<Owner>) {
        let player = self.0.phones_player();
        let (lease, previous) = player.output.claim(Source::Bluetooth, Some(phone.to_string()));
        let stop = lease.stop.clone();
        let app = self.0.clone();
        let phone = phone.to_string();
        let started = std::thread::Builder::new().name("bt-audio".into()).spawn(move || {
            crate::infrastructure::realtime::raise_priority();
            crate::audio::player::run_bt_stream(app, player, phone, fd, mtu, lease)
        });
        if let Err(e) = started {
            log::error!("cannot start audio thread: {e}");
        }
        (stop, previous)
    }

    fn stop_phones(&self) {
        self.0.players.stop_source(Source::Bluetooth);
    }

    fn playing(&self) -> Source {
        self.0.phones_player().output.current()
    }

    fn volume(&self) -> u8 {
        self.0.volume()
    }

    fn set_volume_from_phone(&self, volume: u8) {
        self.0.set_volume(volume, true);
    }

    fn track(&self) -> Track {
        self.0.track.lock().unwrap().clone()
    }

    fn set_track(&self, track: Track) {
        self.0.set_track(track);
    }

    fn report(&self, problem: Problem) {
        self.0.set_problem(problem);
    }

    fn solve(&self, id: &str) {
        self.0.clear_problem(id);
    }

    fn check_setup(&self) {
        self.0.check_now.notify_one();
    }

    fn delay_ms(&self) -> u32 {
        crate::domain::players::phone_delay_ms(&self.0.cfg().audio)
    }
}
