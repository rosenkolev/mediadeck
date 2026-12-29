//! The sound cards, behind one seam: ALSA on the board (`Alsa`), `FakeCards` in the
//! whole-program tests. The sound code opens, plays, sets hardware volume and reads the HDMI
//! link only through `SoundCards`.

use crate::audio::output::{HdmiLink, HwVolume, Output, OutputDevice};
use std::path::Path;

/// A card's sound device, open for interleaved 32-bit samples. Opened and used on the output's
/// own thread, as are the hardware volume and the HDMI link.
pub trait Pcm {
    /// Blocking write; true on underrun.
    fn write(&self, samples: &[i32]) -> Result<bool, String>;
    /// Frames queued and not played yet.
    fn delay(&self) -> i64;
    /// Play what is queued, then close.
    fn drain(&self);
    /// Close at once.
    fn drop_now(&self);
}

/// A card's hardware volume control.
pub trait HardwareVolume {
    fn control(&self) -> &str;
    /// Set the control to `db` (0 dB is the control's maximum), or mute. Returns the part the
    /// hardware could not reach, to apply in software.
    fn set(&self, db: Option<f32>) -> f32;
}

/// The HDMI link of an output: what the TV or receiver reports (ELD).
pub trait Link {
    /// Empty when nothing on the port takes audio; None when it could not be read.
    fn eld(&self) -> Option<Vec<u8>>;
}

pub trait SoundCards: Send + Sync {
    /// The playback devices to choose from.
    fn list(&self) -> Vec<OutputDevice>;
    /// The board has a playback device at all.
    fn has_playback(&self) -> bool;
    fn open(&self, device: &str, rate: u32, channels: u32, latency_ms: u32) -> Result<Box<dyn Pcm>, String>;
    /// `want`: "auto" or a control name.
    fn hardware_volume(&self, device: &str, want: &str) -> Result<Box<dyn HardwareVolume>, String>;
    /// None when the output is not HDMI.
    fn hdmi_link(&self, device: &str) -> Option<Box<dyn Link>>;
    /// Open the device for a moment, as a check; the error number when it cannot be opened.
    fn probe(&self, device: &str) -> Result<(), i32>;
}

/// ALSA: the board's real sound cards.
pub struct Alsa;

impl SoundCards for Alsa {
    fn list(&self) -> Vec<OutputDevice> {
        crate::audio::output::list_devices()
    }

    fn has_playback(&self) -> bool {
        std::fs::read_dir(Path::new("/dev/snd"))
            .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().ends_with('p')))
            .unwrap_or(false)
    }

    fn open(&self, device: &str, rate: u32, channels: u32, latency_ms: u32) -> Result<Box<dyn Pcm>, String> {
        Output::open(device, rate, channels, latency_ms).map(|o| Box::new(o) as Box<dyn Pcm>).map_err(|e| e.to_string())
    }

    fn hardware_volume(&self, device: &str, want: &str) -> Result<Box<dyn HardwareVolume>, String> {
        HwVolume::open(device, want).map(|h| Box::new(h) as Box<dyn HardwareVolume>)
    }

    fn hdmi_link(&self, device: &str) -> Option<Box<dyn Link>> {
        HdmiLink::open(device).map(|l| Box::new(l) as Box<dyn Link>)
    }

    fn probe(&self, device: &str) -> Result<(), i32> {
        alsa::pcm::PCM::new(device, alsa::Direction::Playback, true).map(|_| ()).map_err(|e| e.errno())
    }
}

impl Pcm for Output {
    fn write(&self, samples: &[i32]) -> Result<bool, String> {
        Output::write(self, samples).map_err(|e| e.to_string())
    }

    fn delay(&self) -> i64 {
        Output::delay(self)
    }

    fn drain(&self) {
        Output::drain(self)
    }

    fn drop_now(&self) {
        Output::drop_now(self)
    }
}

impl HardwareVolume for HwVolume {
    fn control(&self) -> &str {
        HwVolume::control(self)
    }

    fn set(&self, db: Option<f32>) -> f32 {
        HwVolume::set(self, db)
    }
}

impl Link for HdmiLink {
    fn eld(&self) -> Option<Vec<u8>> {
        HdmiLink::eld(self)
    }
}
