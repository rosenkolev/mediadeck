//! Input devices, behind one seam: evdev (`/dev/input`) on the board, `FakeKeyboards` in the
//! whole-program tests. Phone keys (`keys.rs`) find and read devices only through
//! `InputDevices`.

use crate::application::discovery::Discovery;
use crate::domain::discovery::{Change, DeviceEvent};
use evdev::{AttributeSetRef, BusType, EventSummary, KeyCode};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// Key presses of an open device; ends when the device goes away.
pub type Presses = UnboundedReceiver<KeyCode>;

/// An input device with remote keys, before it is opened.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub path: PathBuf,
    pub name: String,
    /// The Bluetooth address for a Bluetooth device (lower case), else what evdev reports.
    pub unique: String,
    pub bluetooth: bool,
}

pub trait InputDevices: Send + Sync {
    /// The board has input devices to read at all.
    fn present(&self) -> bool;
    /// Devices with remote keys.
    fn scan(&self) -> Vec<Candidate>;
    /// Take the device's keys for this app only. Dropping the presses lets it go.
    fn open(&self, path: &Path) -> io::Result<Presses>;
}

/// The board's input devices.
pub struct Evdev;

impl InputDevices for Evdev {
    fn present(&self) -> bool {
        std::fs::read_dir("/dev/input").is_ok()
    }

    fn scan(&self) -> Vec<Candidate> {
        let candidate = |(path, d): (PathBuf, evdev::Device)| Candidate {
            name: d.name().unwrap_or("input device").to_string(),
            unique: d.unique_name().unwrap_or_default().to_lowercase(),
            bluetooth: d.input_id().bus_type() == BusType::BUS_BLUETOOTH,
            path,
        };
        evdev::enumerate().filter(|(_, d)| has_remote_keys(d)).map(candidate).collect()
    }

    fn open(&self, path: &Path) -> io::Result<Presses> {
        let mut device = evdev::Device::open(path)?;
        if let Err(e) = device.grab() {
            log::warn!("{}: cannot take the keys for this app only: {e}", path.display());
        }
        let mut stream = device.into_event_stream()?;
        let (tx, rx) = unbounded_channel();
        tokio::spawn(async move {
            while let Ok(ev) = stream.next_event().await {
                // Presses only: the TV repeats a held key itself.
                if let EventSummary::Key(_, code, 1) = ev.destructure() {
                    if tx.send(code).is_err() {
                        return; // the keys were let go
                    }
                }
            }
        });
        Ok(rx)
    }
}

fn has_remote_keys(device: &evdev::Device) -> bool {
    device.supported_keys().is_some_and(takes_keys)
}

/// Also nodes with only power keys: Linux splits a phone's keyboard into several input devices,
/// and the host shuts down or sleeps on a power key from a "System Control" one left to it.
fn takes_keys(keys: &AttributeSetRef<KeyCode>) -> bool {
    [KeyCode::KEY_UP, KeyCode::KEY_VOLUMEUP, KeyCode::KEY_POWER, KeyCode::KEY_SLEEP, KeyCode::KEY_SUSPEND]
        .iter()
        .any(|k| keys.contains(*k))
}

/// Phone keyboards for the whole-program tests: a phone connects its keyboard and presses keys.
#[derive(Clone, Default)]
pub struct FakeKeyboards {
    devices: Arc<Mutex<HashMap<PathBuf, FakeKeyboard>>>,
    /// Told when a keyboard comes or goes, as the kernel tells the board.
    discovery: Arc<std::sync::OnceLock<Arc<Discovery>>>,
}

struct FakeKeyboard {
    candidate: Candidate,
    /// The board's side while it reads the keyboard.
    reader: Option<UnboundedSender<KeyCode>>,
}

impl FakeKeyboards {
    pub fn new() -> FakeKeyboards {
        FakeKeyboards::default()
    }

    /// Report keyboards that come and go to `discovery`, as the kernel does on the board.
    pub fn announce_to(&self, discovery: Arc<Discovery>) {
        discovery.set_watching();
        let _ = self.discovery.set(discovery);
    }

    fn announce(&self, change: Change, path: &Path) {
        if let Some(discovery) = self.discovery.get() {
            let node = path.strip_prefix("/dev").unwrap_or(path).to_string_lossy().trim_start_matches('/').to_string();
            discovery.publish(DeviceEvent { change, subsystem: "input".into(), node });
        }
    }

    /// The phone with this Bluetooth address connects its keyboard.
    pub fn connect(&self, address: &str, name: &str) {
        let path = keyboard_path(address);
        let candidate =
            Candidate { path: path.clone(), name: name.into(), unique: address.to_lowercase(), bluetooth: true };
        self.devices.lock().unwrap().insert(path.clone(), FakeKeyboard { candidate, reader: None });
        self.announce(Change::Found, &path);
    }

    pub fn disconnect(&self, address: &str) {
        let path = keyboard_path(address);
        self.devices.lock().unwrap().remove(&path);
        self.announce(Change::Lost, &path);
    }

    /// The board reads this phone's keyboard now.
    pub fn is_read(&self, address: &str) -> bool {
        let devices = self.devices.lock().unwrap();
        devices.get(&keyboard_path(address)).and_then(|k| k.reader.as_ref()).is_some_and(|r| !r.is_closed())
    }

    /// A key press on the phone; lost when the board does not read the keyboard.
    pub fn press(&self, address: &str, key: KeyCode) {
        let devices = self.devices.lock().unwrap();
        if let Some(reader) = devices.get(&keyboard_path(address)).and_then(|k| k.reader.as_ref()) {
            let _ = reader.send(key);
        }
    }
}

fn keyboard_path(address: &str) -> PathBuf {
    PathBuf::from(format!("/dev/input/phone-{}", address.to_lowercase()))
}

impl InputDevices for FakeKeyboards {
    fn present(&self) -> bool {
        true
    }

    fn scan(&self) -> Vec<Candidate> {
        self.devices.lock().unwrap().values().map(|k| k.candidate.clone()).collect()
    }

    fn open(&self, path: &Path) -> io::Result<Presses> {
        let mut devices = self.devices.lock().unwrap();
        let keyboard = devices.get_mut(path).ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))?;
        let (tx, rx) = unbounded_channel();
        keyboard.reader = Some(tx);
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_only_devices_are_taken_from_the_host() {
        let set = |keys: &[KeyCode]| keys.iter().copied().collect::<evdev::AttributeSet<KeyCode>>();
        assert!(takes_keys(&set(&[KeyCode::KEY_POWER, KeyCode::KEY_SLEEP, KeyCode::KEY_WAKEUP])));
        assert!(takes_keys(&set(&[KeyCode::KEY_VOLUMEUP])));
        assert!(!takes_keys(&set(&[KeyCode::BTN_LEFT])));
    }

    #[test]
    fn a_fake_keyboard_sends_presses_while_it_is_read() {
        let keyboards = FakeKeyboards::new();
        keyboards.connect("AA:BB:CC:DD:EE:FF", "Pixel 9");
        let found = keyboards.scan();
        assert_eq!((found[0].unique.as_str(), found[0].bluetooth), ("aa:bb:cc:dd:ee:ff", true));
        let mut presses = keyboards.open(&found[0].path).unwrap();
        keyboards.press("AA:BB:CC:DD:EE:FF", KeyCode::KEY_UP);
        assert_eq!(presses.try_recv(), Ok(KeyCode::KEY_UP));
        keyboards.disconnect("AA:BB:CC:DD:EE:FF");
        assert!(presses.try_recv().is_err(), "a disconnected keyboard ends its presses");
    }
}
