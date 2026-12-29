//! Fake sound cards for the whole-program tests. A card plays in real time: its buffer drains
//! at the sample rate, so writes block as on ALSA and outputs of a group keep their pace. Each
//! card keeps how much it played and how loud the last moment was.

use crate::audio::cards::{HardwareVolume, Link, Pcm, SoundCards};
use crate::audio::output::OutputDevice;
use crate::domain::settings::unshared_pcm;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The level is measured over this part of a second (100 ms).
const LEVEL_WINDOW_DIVISOR: usize = 10;
/// How long a blocked write waits before it looks at the buffer again.
const WRITE_WAIT: Duration = Duration::from_millis(2);
const MS_PER_SECOND: u64 = 1000;

/// The test's side: the cards, and what they played.
#[derive(Clone)]
pub struct FakeCards {
    inner: Arc<Inner>,
}

struct Inner {
    /// (device, name)
    cards: Vec<(String, String)>,
    played: Mutex<HashMap<String, Played>>,
    /// Cards another program holds.
    held: Mutex<HashSet<String>>,
}

#[derive(Default)]
struct Played {
    frames: u64,
    open: bool,
    /// The last samples, for the level.
    recent: VecDeque<i32>,
    window: usize,
}

impl FakeCards {
    /// Cards as (ALSA device, name), such as ("plughw:CARD=Jack,DEV=0", "Jack").
    pub fn new(cards: &[(&str, &str)]) -> FakeCards {
        let cards = cards.iter().map(|(d, n)| (d.to_string(), n.to_string())).collect();
        FakeCards { inner: Arc::new(Inner { cards, played: Mutex::default(), held: Mutex::default() }) }
    }

    /// Frames a card played so far.
    pub fn frames(&self, device: &str) -> u64 {
        self.inner.played.lock().unwrap().get(device).map_or(0, |p| p.frames)
    }

    /// How loud the last 100 ms on a card were: the RMS level, from 0.0 (silence) to 1.0.
    pub fn level(&self, device: &str) -> f64 {
        let played = self.inner.played.lock().unwrap();
        let Some(p) = played.get(device).filter(|p| !p.recent.is_empty()) else { return 0.0 };
        let full = f64::from(i32::MAX);
        let sum: f64 = p.recent.iter().map(|&s| (f64::from(s) / full).powi(2)).sum();
        (sum / p.recent.len() as f64).sqrt()
    }

    /// The card is open now.
    pub fn is_open(&self, device: &str) -> bool {
        self.inner.played.lock().unwrap().get(device).is_some_and(|p| p.open)
    }

    /// Another program holds the card (or lets it go): opening it fails as busy, unless it is
    /// opened shared (dmix).
    pub fn hold(&self, device: &str, held: bool) {
        let mut set = self.inner.held.lock().unwrap();
        if held {
            set.insert(device.to_string());
        } else {
            set.remove(device);
        }
    }

    fn known(&self, device: &str) -> bool {
        self.inner.cards.iter().any(|(d, _)| d == device)
    }

    fn held(&self, device: &str) -> bool {
        self.inner.held.lock().unwrap().contains(device)
    }
}

impl SoundCards for FakeCards {
    fn list(&self) -> Vec<OutputDevice> {
        let card = |(id, name): &(String, String)| OutputDevice {
            id: id.clone(),
            name: name.clone(),
            mixers: Vec::new(),
            hdmi: false,
        };
        self.inner.cards.iter().map(card).collect()
    }

    fn has_playback(&self) -> bool {
        !self.inner.cards.is_empty()
    }

    fn open(&self, device: &str, rate: u32, channels: u32, latency_ms: u32) -> Result<Box<dyn Pcm>, String> {
        self.probe(device).map_err(|errno| std::io::Error::from_raw_os_error(errno).to_string())?;
        // Shared: it plays on the card itself.
        let card = unshared_pcm(device);
        let device = card.as_deref().unwrap_or(device);
        let window = rate as usize * channels as usize / LEVEL_WINDOW_DIVISOR;
        let mut played = self.inner.played.lock().unwrap();
        let p = played.entry(device.to_string()).or_default();
        p.open = true;
        p.window = window;
        let buffer = u64::from(rate) * u64::from(latency_ms) / MS_PER_SECOND;
        let clock = Clock { written: 0, played: 0.0, last: Instant::now() };
        Ok(Box::new(FakePcm {
            device: device.to_string(),
            cards: self.inner.clone(),
            rate,
            channels: channels as usize,
            buffer,
            clock: Mutex::new(clock),
        }))
    }

    fn hardware_volume(&self, device: &str, _want: &str) -> Result<Box<dyn HardwareVolume>, String> {
        Err(format!("{device}: fake cards have no hardware volume"))
    }

    fn hdmi_link(&self, _device: &str) -> Option<Box<dyn Link>> {
        None
    }

    fn probe(&self, device: &str) -> Result<(), i32> {
        if let Some(card) = unshared_pcm(device) {
            return if self.known(&card) { Ok(()) } else { Err(libc::ENOENT) };
        }
        if !self.known(device) {
            Err(libc::ENOENT)
        } else if self.held(device) {
            Err(libc::EBUSY)
        } else {
            Ok(())
        }
    }
}

/// Frames written, and frames played at the sample rate since then.
struct Clock {
    written: u64,
    played: f64,
    last: Instant,
}

impl Clock {
    /// Let time pass: the card plays what is queued, never more.
    fn advance(&mut self, rate: u32) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.played = (self.played + elapsed * f64::from(rate)).min(self.written as f64);
        self.last = now;
    }

    fn queued(&self) -> u64 {
        self.written.saturating_sub(self.played as u64)
    }
}

struct FakePcm {
    device: String,
    cards: Arc<Inner>,
    rate: u32,
    channels: usize,
    /// Frames the buffer holds.
    buffer: u64,
    clock: Mutex<Clock>,
}

impl Pcm for FakePcm {
    fn write(&self, samples: &[i32]) -> Result<bool, String> {
        let frames = (samples.len() / self.channels) as u64;
        let underrun = loop {
            let mut clock = self.clock.lock().unwrap();
            clock.advance(self.rate);
            if clock.queued() + frames <= self.buffer.max(frames) {
                let underrun = clock.written > 0 && clock.queued() == 0;
                clock.written += frames;
                break underrun;
            }
            drop(clock);
            std::thread::sleep(WRITE_WAIT);
        };
        let mut played = self.cards.played.lock().unwrap();
        let p = played.entry(self.device.clone()).or_default();
        p.frames += frames;
        p.recent.extend(samples);
        let excess = p.recent.len().saturating_sub(p.window);
        p.recent.drain(..excess);
        Ok(underrun)
    }

    fn delay(&self) -> i64 {
        let mut clock = self.clock.lock().unwrap();
        clock.advance(self.rate);
        clock.queued() as i64
    }

    fn drain(&self) {
        let queued = self.delay() as f64;
        std::thread::sleep(Duration::from_secs_f64(queued / f64::from(self.rate)));
    }

    fn drop_now(&self) {}
}

impl Drop for FakePcm {
    fn drop(&mut self) {
        if let Some(p) = self.cards.played.lock().unwrap().get_mut(&self.device) {
            p.open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48000;

    #[test]
    fn a_card_plays_in_real_time() {
        let cards = FakeCards::new(&[("hw:0", "Jack")]);
        let pcm = cards.open("hw:0", RATE, 2, 20).unwrap();
        let tenth = vec![i32::MAX / 2; RATE as usize / 10 * 2];
        let started = Instant::now();
        pcm.write(&tenth).unwrap();
        pcm.write(&tenth).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(80), "the second write waits for room");
        assert_eq!(cards.frames("hw:0"), u64::from(RATE) / 5);
        assert!((cards.level("hw:0") - 0.5).abs() < 0.01);
        assert!(cards.is_open("hw:0"));
        drop(pcm);
        assert!(!cards.is_open("hw:0"));
    }

    #[test]
    fn a_held_or_missing_card_does_not_open() {
        let cards = FakeCards::new(&[("hw:0", "Jack")]);
        cards.hold("hw:0", true);
        assert_eq!(cards.probe("hw:0"), Err(libc::EBUSY));
        assert!(cards.open("hw:0", RATE, 2, 20).is_err());
        assert_eq!(cards.probe("hw:9"), Err(libc::ENOENT));
    }
}
