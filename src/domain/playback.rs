//! Who has the sound: the latest source to start plays, and the one it replaced may come back.

use serde::Serialize;

/// Silence after which playback starts at the default output volumes again.
pub const LONG_SILENCE_SECS: u64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Idle,
    Bluetooth,
    Network,
}

/// What the phone plays, from AVRCP.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub status: String,
}

/// The source playing now. `device`: the phone, for Bluetooth.
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub id: u64,
    pub source: Source,
    pub device: Option<String>,
}

/// The sound: one owner at a time. A new claim replaces the owner, who has to stop.
#[derive(Default)]
pub struct Sound {
    owner: Option<Owner>,
    last_id: u64,
}

impl Sound {
    /// Take the sound. Returns the new owner's id and the owner it replaced.
    pub fn claim(&mut self, source: Source, device: Option<String>) -> (u64, Option<Owner>) {
        self.last_id += 1;
        let previous = self.owner.replace(Owner { id: self.last_id, source, device });
        (self.last_id, previous)
    }

    /// The owner with this id is done. A replaced owner changes nothing.
    pub fn release(&mut self, id: u64) {
        if self.owner.as_ref().is_some_and(|o| o.id == id) {
            self.owner = None;
        }
    }

    pub fn current(&self) -> Source {
        self.owner.as_ref().map_or(Source::Idle, |o| o.source)
    }

    pub fn owner(&self) -> Option<&Owner> {
        self.owner.as_ref()
    }
}

/// What to do with the phone that network playback replaced.
#[derive(Debug, PartialEq)]
pub enum Takeover {
    /// Nothing was playing from a phone.
    Nothing,
    /// Pause this phone and keep it connected; `resume`: play it again afterwards.
    PausePhone { phone: String, resume: bool },
}

/// Network playback took the sound from `previous`.
pub fn network_takes_over(previous: Option<&Owner>, resume_bluetooth: bool) -> Takeover {
    match previous {
        Some(Owner { source: Source::Bluetooth, device: Some(phone), .. }) => {
            Takeover::PausePhone { phone: phone.clone(), resume: resume_bluetooth }
        }
        _ => Takeover::Nothing,
    }
}

/// Network playback ended. Returns the phone to play again: only when nothing else took
/// the sound meanwhile.
pub fn phone_to_resume(now_playing: Source, waiting: Option<String>) -> Option<String> {
    waiting.filter(|_| now_playing == Source::Idle)
}

/// Playback starts after `idle_since` (Unix seconds, 0 = was playing): whether the output
/// volumes go back to their defaults.
pub fn restores_default_volumes(idle_since: u64, now: u64, enabled: bool) -> bool {
    enabled && idle_since != 0 && now.saturating_sub(idle_since) >= LONG_SILENCE_SECS
}

/// A volume asked for, within the highest volume allowed.
pub fn allowed_volume(asked: u8, max: u8) -> u8 {
    asked.min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_claim_gets_the_sound() {
        let mut s = Sound::default();
        let (phone, _) = s.claim(Source::Bluetooth, Some("A".into()));
        let (_, previous) = s.claim(Source::Network, None);
        assert_eq!(previous.map(|o| (o.id, o.source)), Some((phone, Source::Bluetooth)));
        assert_eq!(s.current(), Source::Network);
    }

    #[test]
    fn a_replaced_owner_cannot_release_the_new_one() {
        let mut s = Sound::default();
        let (old, _) = s.claim(Source::Bluetooth, None);
        let (new, _) = s.claim(Source::Network, None);
        s.release(old);
        assert_eq!(s.current(), Source::Network);
        s.release(new);
        assert_eq!(s.current(), Source::Idle);
    }

    #[test]
    fn network_pauses_the_phone_it_replaced() {
        let phone = Owner { id: 1, source: Source::Bluetooth, device: Some("A".into()) };
        assert_eq!(network_takes_over(Some(&phone), true), Takeover::PausePhone { phone: "A".into(), resume: true });
        let network = Owner { id: 2, source: Source::Network, device: None };
        assert_eq!(network_takes_over(Some(&network), true), Takeover::Nothing);
        assert_eq!(network_takes_over(None, true), Takeover::Nothing);
    }

    #[test]
    fn the_phone_resumes_only_into_silence() {
        assert_eq!(phone_to_resume(Source::Idle, Some("A".into())).as_deref(), Some("A"));
        assert_eq!(phone_to_resume(Source::Bluetooth, Some("A".into())), None);
        assert_eq!(phone_to_resume(Source::Idle, None), None);
    }

    #[test]
    fn default_volumes_return_after_a_long_silence() {
        assert!(restores_default_volumes(100, 100 + LONG_SILENCE_SECS, true));
        assert!(!restores_default_volumes(100, 100 + LONG_SILENCE_SECS - 1, true));
        assert!(!restores_default_volumes(0, 1000, true));
        assert!(!restores_default_volumes(100, 1000, false));
    }

    #[test]
    fn volume_stays_under_the_maximum() {
        assert_eq!(allowed_volume(90, 70), 70);
        assert_eq!(allowed_volume(40, 70), 40);
    }
}
