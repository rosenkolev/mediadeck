//! The Bluetooth handle: paired phones, the pairing window and commands for the BlueZ session.
//!
//! Callers ask (`pair`, `connect`, `rename`, ...) and read (`phones`, `pairing_secs_left`).
//! The BlueZ session takes the commands and reports what BlueZ says.

use crate::domain::bluetooth::{connection_changes, PairingWindow, Phone, PhoneEvent};
use std::sync::Mutex;
use tokio::sync::{broadcast, mpsc, watch};

const EVENT_BUFFER: usize = 32;

/// What the BlueZ session is asked to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    OpenPairing,
    ClosePairing,
    Connect(String),
    Disconnect(String),
    Remove(String),
    Rename(String),
    /// play, pause, next or previous on the phone that plays.
    Media(String),
    /// The main volume changed (0..100) elsewhere; tell the phones.
    VolumeChanged(u8),
    /// Network playback took the sound from this phone: pause it, keep it connected.
    Preempted(String),
    /// Network playback ended: this phone plays again.
    Resume(String),
}

/// How BlueZ is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Adapter {
    /// BlueZ answers.
    pub bluez: bool,
    /// The adapter exists and is on.
    pub ready: bool,
    pub address: String,
}

#[derive(Default)]
struct State {
    phones: Vec<Phone>,
    pairing: PairingWindow,
    adapter: Adapter,
    /// The phone whose sound plays or played last.
    active: Option<String>,
}

pub struct Bluetooth {
    state: Mutex<State>,
    commands: mpsc::UnboundedSender<Command>,
    events: broadcast::Sender<PhoneEvent>,
    changed: watch::Sender<u64>,
}

impl Bluetooth {
    /// The handle, and the receiver of its commands for the BlueZ session.
    pub fn new() -> (Bluetooth, mpsc::UnboundedReceiver<Command>) {
        let (commands, rx) = mpsc::unbounded_channel();
        let bluetooth = Bluetooth {
            state: Mutex::default(),
            commands,
            events: broadcast::channel(EVENT_BUFFER).0,
            changed: watch::channel(0).0,
        };
        (bluetooth, rx)
    }

    pub fn send(&self, command: Command) {
        // No receiver: the session is gone, and the command means nothing without it.
        let _ = self.commands.send(command);
    }

    /// Paired devices: connected ones first, then by name.
    pub fn phones(&self) -> Vec<Phone> {
        self.state.lock().unwrap().phones.clone()
    }

    pub fn phone(&self, address: &str) -> Option<Phone> {
        self.phones().into_iter().find(|p| p.address.eq_ignore_ascii_case(address))
    }

    pub fn adapter(&self) -> Adapter {
        self.state.lock().unwrap().adapter.clone()
    }

    pub fn active(&self) -> Option<String> {
        self.state.lock().unwrap().active.clone()
    }

    pub fn pairing_secs_left(&self, now: u64) -> u64 {
        self.state.lock().unwrap().pairing.secs_left(now)
    }

    pub fn pairing_open(&self, now: u64) -> bool {
        self.state.lock().unwrap().pairing.is_open(now)
    }

    /// Phones connecting and disconnecting.
    pub fn subscribe(&self) -> broadcast::Receiver<PhoneEvent> {
        self.events.subscribe()
    }

    /// Ticks on every change.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// From the BlueZ session: the paired devices now.
    pub fn set_phones(&self, mut phones: Vec<Phone>) {
        phones.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.cmp(&b.name)));
        let changes = {
            let mut state = self.state.lock().unwrap();
            let changes = connection_changes(&state.phones, &phones);
            state.phones = phones;
            changes
        };
        for event in changes {
            // No subscriber is fine: nobody needs the event then.
            let _ = self.events.send(event);
        }
        self.notify();
    }

    pub fn set_adapter(&self, adapter: Adapter) {
        self.state.lock().unwrap().adapter = adapter;
        self.notify();
    }

    pub fn set_active(&self, address: Option<String>) {
        self.state.lock().unwrap().active = address;
        self.notify();
    }

    pub fn set_pairing(&self, window: PairingWindow) {
        self.state.lock().unwrap().pairing = window;
        self.notify();
    }

    pub fn notify(&self) {
        self.changed.send_modify(|v| *v = v.wrapping_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone(address: &str, name: &str, connected: bool) -> Phone {
        Phone { address: address.into(), name: name.into(), connected, ..Default::default() }
    }

    #[test]
    fn commands_reach_the_session() {
        let (bt, mut rx) = Bluetooth::new();
        bt.send(Command::OpenPairing);
        assert_eq!(rx.try_recv(), Ok(Command::OpenPairing));
    }

    #[test]
    fn phones_are_listed_connected_first() {
        let (bt, _rx) = Bluetooth::new();
        bt.set_phones(vec![phone("A", "Anna", false), phone("B", "Ben", true)]);
        let names: Vec<_> = bt.phones().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Ben", "Anna"]);
        assert_eq!(bt.phone("b").map(|p| p.name).as_deref(), Some("Ben"));
    }

    #[test]
    fn subscribers_hear_connections() {
        let (bt, _rx) = Bluetooth::new();
        let mut events = bt.subscribe();
        bt.set_phones(vec![phone("A", "Anna", true)]);
        bt.set_phones(vec![phone("A", "Anna", false)]);
        assert!(matches!(events.try_recv(), Ok(PhoneEvent::Connected(p)) if p.name == "Anna"));
        assert!(matches!(events.try_recv(), Ok(PhoneEvent::Disconnected(p)) if p.name == "Anna"));
    }

    #[test]
    fn the_pairing_window_counts_down() {
        let (bt, _rx) = Bluetooth::new();
        bt.set_pairing(PairingWindow::open(100, 60));
        assert_eq!(bt.pairing_secs_left(130), 30);
        assert!(!bt.pairing_open(160));
    }
}
