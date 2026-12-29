//! Phones and pairing: who may pair, who stays connected, and what changed.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Max phones connected at once in multipoint mode.
const MAX_CONNECTED: usize = 2;
/// After a switch, the old phone may not take the sound back for this long (phones that
/// ignore AVRCP pause would otherwise ping-pong).
pub const SWITCH_GUARD: Duration = Duration::from_secs(5);
/// A connection shorter than this is a quick drop.
const QUICK_DROP: Duration = Duration::from_secs(5);
/// Quick drops in one pairing window that show the phone forgot its pairing.
const QUICK_DROPS_TO_FORGET: u32 = 2;
/// Bluetooth major device class "phone".
const MAJOR_CLASS_PHONE: u32 = 2;
const AVRCP_MAX: u32 = 127;
const VOLUME_MAX: u32 = 100;

/// A paired device.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Phone {
    /// Bluetooth address, as BlueZ writes it: "AA:BB:CC:DD:EE:FF".
    pub address: String,
    pub name: String,
    pub connected: bool,
    pub trusted: bool,
    /// It paired with its keyboard profile (HID): its keys reach the TV.
    pub keyboard: bool,
    /// A phone, not headphones or a keyboard.
    pub is_phone: bool,
}

/// Whether a device is a phone, from its BlueZ icon or its class of device.
pub fn is_phone(icon: &str, class: u32) -> bool {
    icon.starts_with("phone") || (class >> 8) & 0x1f == MAJOR_CLASS_PHONE
}

#[derive(Clone, Debug, PartialEq)]
pub enum PhoneEvent {
    Connected(Phone),
    Disconnected(Phone),
}

/// What changed between two lists of paired devices.
pub fn connection_changes(old: &[Phone], new: &[Phone]) -> Vec<PhoneEvent> {
    let was_connected = |p: &Phone| old.iter().any(|o| o.address == p.address && o.connected);
    let now_connected = |p: &Phone| new.iter().any(|n| n.address == p.address && n.connected);
    let connected = new.iter().filter(|p| p.connected && !was_connected(p)).cloned().map(PhoneEvent::Connected);
    let gone = old.iter().filter(|p| p.connected && !now_connected(p));
    let disconnected = gone.map(|p| {
        let latest = new.iter().find(|n| n.address == p.address).unwrap_or(p);
        PhoneEvent::Disconnected(Phone { connected: false, ..latest.clone() })
    });
    connected.chain(disconnected).collect()
}

/// The time while new phones may pair, in Unix seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PairingWindow {
    until: u64,
}

impl PairingWindow {
    pub fn open(now: u64, secs: u64) -> PairingWindow {
        PairingWindow { until: now + secs }
    }

    pub fn closed() -> PairingWindow {
        PairingWindow::default()
    }

    pub fn secs_left(&self, now: u64) -> u64 {
        self.until.saturating_sub(now)
    }

    pub fn is_open(&self, now: u64) -> bool {
        self.secs_left(now) > 0
    }
}

/// A paired phone that forgot this board connects and drops at once, again and again: its
/// new pairing never starts while the old one is kept. Spots that, so the old one is removed.
#[derive(Default)]
pub struct QuickDrops {
    connected_at: HashMap<String, Instant>,
    drops: HashMap<String, u32>,
}

impl QuickDrops {
    pub fn connected(&mut self, address: &str, now: Instant) {
        self.connected_at.insert(address.to_string(), now);
    }

    /// True: remove this phone's pairing.
    pub fn disconnected(&mut self, address: &str, now: Instant, pairing_open: bool) -> bool {
        let quick = self.connected_at.remove(address).is_some_and(|t| now.duration_since(t) < QUICK_DROP);
        if !quick || !pairing_open {
            return false;
        }
        let drops = self.drops.entry(address.to_string()).or_default();
        *drops += 1;
        if *drops < QUICK_DROPS_TO_FORGET {
            return false;
        }
        self.drops.remove(address);
        true
    }

    /// A new pairing window counts from zero.
    pub fn reset(&mut self) {
        self.drops.clear();
    }
}

/// Connected phones, oldest first, and which to drop when one more connects.
#[derive(Default)]
pub struct Connections {
    connected: Vec<String>,
    switched_away: HashMap<String, Instant>,
}

impl Connections {
    pub fn set(&mut self, connected: Vec<String>) {
        self.connected = connected;
    }

    /// A phone connected. Returns the phones to disconnect: in single mode every other one;
    /// in multipoint mode the oldest beyond two, never the one playing.
    pub fn on_connected(&mut self, address: &str, playing: Option<&str>, multipoint: bool) -> Vec<String> {
        self.connected.retain(|a| a != address);
        self.connected.push(address.to_string());
        let keep = if multipoint { MAX_CONNECTED } else { 1 };
        let mut dropped = Vec::new();
        while self.connected.len() > keep {
            let droppable = |a: &String| a != address && (!multipoint || Some(a.as_str()) != playing);
            let Some(pos) = self.connected.iter().position(droppable) else { break };
            dropped.push(self.connected.remove(pos));
        }
        dropped
    }

    pub fn on_disconnected(&mut self, address: &str) {
        self.connected.retain(|a| a != address);
    }

    pub fn is_empty(&self) -> bool {
        self.connected.is_empty()
    }

    /// The sound moved from `from` to `to`.
    pub fn switched(&mut self, from: &str, to: &str, now: Instant) {
        self.switched_away.insert(from.to_string(), now);
        self.switched_away.remove(to);
    }

    /// A phone the sound just moved away from may not take it straight back.
    pub fn may_take_over(&self, address: &str, now: Instant) -> bool {
        self.switched_away.get(address).is_none_or(|t| now.duration_since(*t) >= SWITCH_GUARD)
    }
}

/// Main volume 0..100 to the AVRCP absolute volume 0..127. Rounded so that a round trip
/// returns the same value (no flapping between the phone and MediaDeck).
pub fn to_avrcp(volume: u8) -> u16 {
    ((volume.min(100) as u32 * AVRCP_MAX + VOLUME_MAX / 2) / VOLUME_MAX) as u16
}

pub fn from_avrcp(volume: u16) -> u8 {
    ((volume.min(127) as u32 * VOLUME_MAX + AVRCP_MAX / 2) / AVRCP_MAX) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone(address: &str, connected: bool) -> Phone {
        Phone { address: address.into(), name: address.into(), connected, ..Default::default() }
    }

    #[test]
    fn avrcp_volume_round_trip() {
        for v in 0..=100u8 {
            assert_eq!(from_avrcp(to_avrcp(v)), v, "volume {v}");
        }
        assert_eq!((to_avrcp(100), from_avrcp(127)), (127, 100));
    }

    #[test]
    fn phones_by_icon_or_class() {
        assert!(is_phone("phone", 0));
        assert!(is_phone("", 0x5a020c));
        assert!(!is_phone("audio-headphones", 0x240404));
    }

    #[test]
    fn connection_changes_name_each_phone_once() {
        let old = [phone("A", true), phone("B", false)];
        let new = [phone("A", false), phone("B", true)];
        assert_eq!(
            connection_changes(&old, &new),
            [PhoneEvent::Connected(phone("B", true)), PhoneEvent::Disconnected(phone("A", false))]
        );
        assert!(connection_changes(&new, &new).is_empty());
    }

    #[test]
    fn a_removed_phone_counts_as_disconnected() {
        assert_eq!(connection_changes(&[phone("A", true)], &[]), [PhoneEvent::Disconnected(phone("A", false))]);
    }

    #[test]
    fn pairing_window_counts_down() {
        let w = PairingWindow::open(100, 120);
        assert_eq!((w.secs_left(150), w.is_open(220)), (70, false));
        assert!(!PairingWindow::closed().is_open(0));
    }

    #[test]
    fn two_quick_drops_in_the_window_forget_the_phone() {
        let (mut q, t) = (QuickDrops::default(), Instant::now());
        q.connected("A", t);
        assert!(!q.disconnected("A", t + Duration::from_secs(1), true));
        q.connected("A", t);
        assert!(q.disconnected("A", t + Duration::from_secs(1), true));
    }

    #[test]
    fn slow_drops_or_a_closed_window_keep_the_phone() {
        let (mut q, t) = (QuickDrops::default(), Instant::now());
        for _ in 0..3 {
            q.connected("A", t);
            assert!(!q.disconnected("A", t + Duration::from_secs(10), true));
            q.connected("A", t);
            assert!(!q.disconnected("A", t, false));
        }
    }

    #[test]
    fn single_mode_keeps_only_the_new_phone() {
        let mut c = Connections::default();
        c.set(vec!["A".into(), "B".into()]);
        assert_eq!(c.on_connected("C", Some("A"), false), ["A", "B"]);
    }

    #[test]
    fn multipoint_drops_the_oldest_idle_phone() {
        let mut c = Connections::default();
        c.set(vec!["A".into(), "B".into()]);
        assert_eq!(c.on_connected("C", Some("A"), true), ["B"]);
    }

    #[test]
    fn the_phone_switched_away_from_waits() {
        let (mut c, t) = (Connections::default(), Instant::now());
        c.switched("A", "B", t);
        assert!(!c.may_take_over("A", t + Duration::from_secs(1)));
        assert!(c.may_take_over("A", t + SWITCH_GUARD));
        assert!(c.may_take_over("B", t));
    }
}
