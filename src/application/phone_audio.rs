//! What the BlueZ session needs from the sound: play a phone's stream, read and set the
//! volume and the track, and report setup problems.

use crate::domain::playback::{Owner, Source, Track};
use crate::domain::problems::Problem;
use std::os::fd::OwnedFd;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Set to stop a stream.
pub type Stop = Arc<AtomicBool>;

pub trait PhoneAudio: Send + Sync {
    /// A phone streams: it gets the sound, and its audio plays from `fd` (SBC packets of at
    /// most `mtu` bytes). Returns the stream's stop flag and who had the sound before.
    fn play(&self, phone: &str, fd: OwnedFd, mtu: usize) -> (Stop, Option<Owner>);
    /// Stop any phone's stream.
    fn stop_phones(&self);
    fn playing(&self) -> Source;
    fn volume(&self) -> u8;
    /// The phone changed its volume: not sent back to it.
    fn set_volume_from_phone(&self, volume: u8);
    fn track(&self) -> Track;
    fn set_track(&self, track: Track);
    fn report(&self, problem: Problem);
    fn solve(&self, id: &str);
    /// Run the setup checks now, to explain a problem.
    fn check_setup(&self);
    /// How long a phone's sound takes to reach the speakers, told to phones that ask (A2DP
    /// delay reporting), so their video matches.
    fn delay_ms(&self) -> u32;
}
