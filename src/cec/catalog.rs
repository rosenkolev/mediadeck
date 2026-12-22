//! What the gateway knows about the bus: devices with stable ids, their capabilities and
//! live state. Turns received CEC messages into events. Pure: no I/O.

use crate::cec::sys::Msg;
use crate::domain::cec::msg::*;
use crate::mqtt::peerlink::{Cap, Capabilities, Choice, Confidence, Event, KeysCap, Options, VolumeCap};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const BUS: &str = "bus";
pub const BOARD_AUDIO: &str = "board_audio";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Dev {
    pub id: String,
    pub kind: String,
    pub osd_name: String,
    /// The user's name for the device; wins over the OSD name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_name: String,
    pub vendor: Option<u32>,
    pub fingerprint: String,
    pub phys: Option<u16>,
    pub caps: Capabilities,
    #[serde(skip)]
    pub live: Live,
}

#[derive(Clone, Debug, Default)]
pub struct Live {
    pub la: Option<u8>,
    pub online: bool,
    pub misses: u8,
    pub power: Option<String>,
    pub volume: Option<u8>,
    pub muted: Option<bool>,
    pub system_audio: Option<bool>,
    pub audio_input: Option<String>,
    /// Power report waiting for more matching reports (quirk `power_debounce`), and when the
    /// first of them came.
    pub power_votes: Option<(String, u8, Instant)>,
    /// Key held down and when it was last seen: repeats of it are not new presses.
    pub held_key: Option<(u8, Instant)>,
    /// Increases with every volume level command: older step loops stop.
    pub volume_generation: u64,
}

impl Dev {
    pub fn name(&self) -> &str {
        if self.user_name.is_empty() {
            &self.osd_name
        } else {
            &self.user_name
        }
    }
}

/// Values a command just set: a matching change from the bus is caused by that command.
pub(crate) struct Expect {
    device: String,
    field: &'static str,
    value: Value,
    origin: String,
    until: Instant,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Learned {
    pub sources: Vec<Choice>,
    pub audio_inputs: Vec<Choice>,
    /// Last valid physical address, used while the TV is off (design section 6).
    #[serde(default)]
    pub last_phys: Option<u16>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    devices: Vec<Dev>,
    learned: Learned,
}

#[derive(Default)]
pub struct Model {
    pub devices: BTreeMap<String, Dev>,
    pub learned: Learned,
    pub own_phys: u16,
    pub own_las: Vec<u8>,
    /// The board's main address (its playback, recorder or tuner type), when claimed.
    pub own_la: Option<u8>,
    /// Physical address of the active source, when known.
    pub source: Option<u16>,
    pub board_active: bool,
    /// The physical address was set by the gateway (TV off), not read from EDID.
    pub phys_substituted: bool,
    pub(crate) expects: Vec<Expect>,
    /// Structural change since the last catalog publish.
    pub catalog_dirty: bool,
    /// Logical addresses whose device changed: the bus probes them again.
    pub reprobe: Vec<u8>,
}

/// Identity found by probing a logical address. `osd_name` is `None` when the device did
/// not answer (often in standby).
pub struct Found {
    pub la: u8,
    pub phys: Option<u16>,
    pub osd_name: Option<String>,
    pub vendor: Option<u32>,
}

/// Fingerprints of devices that did not tell their name start with this.
const UNNAMED: &str = "?";
/// Vendor part of a fingerprint when the device did not answer Give Device Vendor ID.
const NO_VENDOR: &str = "FFFFFF";
/// A press repeats every 200-500 ms while held; without a repeat or a release for this
/// long, the key is up (CEC spec: 550 ms).
const KEY_HOLD: Duration = Duration::from_millis(550);
/// Matching power reports count only within this time (quirk `power_debounce`).
const VOTE_WINDOW: Duration = Duration::from_secs(10);

impl Model {
    pub fn load(path: &std::path::Path) -> Model {
        let saved: Saved = crate::infrastructure::files::load(path).ok().flatten().unwrap_or_default();
        Model {
            devices: saved
                .devices
                .into_iter()
                .map(|mut d| {
                    // Before 0.4.3 a device without a name was called after its kind ("audio system").
                    if d.osd_name == d.kind.replace('_', " ") {
                        d.osd_name = kind_label(&d.kind).into();
                    }
                    (d.id.clone(), d)
                })
                .collect(),
            learned: saved.learned,
            phys_substituted: false,
            own_phys: PHYS_INVALID,
            ..Default::default()
        }
    }

    /// Content of devices.json.
    pub fn to_json(&self) -> String {
        let devices = self.devices.values().filter(|d| d.id != BOARD_AUDIO).cloned().collect();
        serde_json::to_string_pretty(&Saved { devices, learned: self.learned.clone() }).unwrap_or_default()
    }

    pub fn id_of(&self, la: u8) -> Option<String> {
        self.devices.values().find(|d| d.live.la == Some(la)).map(|d| d.id.clone())
    }

    pub fn la_of(&self, id: &str) -> Option<u8> {
        self.devices.get(id).and_then(|d| d.live.la)
    }

    /// Bind a probed logical address to a stable device id (design section 4).
    pub fn bind(&mut self, f: Found) -> String {
        let kind = kind_of(f.la).to_string();
        let fingerprint = match &f.osd_name {
            Some(name) => match f.vendor {
                Some(v) => format!("{v:06X}|{name}|{kind}"),
                None => format!("{NO_VENDOR}|{name}|{kind}"),
            },
            None => format!("{UNNAMED}|{kind}|{:04x}", f.phys.unwrap_or(PHYS_INVALID)),
        };
        let id = match f.la {
            LA_TV => "tv".to_string(),
            LA_AUDIO_SYSTEM => "audio".to_string(),
            _ => self
                .find_by_fingerprint(&fingerprint, &kind, f.la, f.phys)
                .unwrap_or_else(|| self.new_id(&kind, &fingerprint)),
        };
        for d in self.devices.values_mut().filter(|d| d.live.la == Some(f.la) && d.id != id) {
            d.live.la = None;
            d.live.online = false;
        }
        let dev = self.devices.entry(id.clone()).or_insert_with(|| {
            self.catalog_dirty = true;
            Dev { id: id.clone(), kind: kind.clone(), caps: baseline(&kind), ..Default::default() }
        });
        // A device that did not tell its name keeps the name and fingerprint it had; one that
        // did not tell its vendor (slow after a power cut) keeps the vendor it had.
        if let Some(name) = f.osd_name {
            let keep_vendor = f.vendor.is_none() && dev.vendor.is_some();
            let fingerprint = if keep_vendor { dev.fingerprint.clone() } else { fingerprint };
            let vendor = f.vendor.or(dev.vendor);
            if dev.osd_name != name || dev.vendor != vendor || dev.fingerprint != fingerprint {
                self.catalog_dirty = true;
            }
            dev.osd_name = name;
            dev.vendor = vendor;
            dev.fingerprint = fingerprint;
        } else if dev.fingerprint.is_empty() {
            dev.osd_name = kind_label(&kind).into();
            dev.fingerprint = fingerprint;
        }
        dev.phys = f.phys.or(dev.phys);
        dev.live.la = Some(f.la);
        dev.live.online = true;
        dev.live.misses = 0;
        id
    }

    /// A device with this fingerprint that is not answering at another address. When either
    /// side has no vendor, name and kind are enough. A device that once did not tell its name
    /// matches by kind and physical address (an unknown address matches any).
    fn find_by_fingerprint(&self, fp: &str, kind: &str, la: u8, phys: Option<u16>) -> Option<String> {
        let free = |d: &&Dev| d.live.la.is_none() || d.live.la == Some(la) || !d.live.online;
        let same_name = |a: &str, b: &str| match (a.split_once('|'), b.split_once('|')) {
            (Some((va, ra)), Some((vb, rb))) => ra == rb && (va == vb || va == NO_VENDOR || vb == NO_VENDOR),
            _ => false,
        };
        let named = !fp.starts_with(UNNAMED);
        let exact: Vec<&Dev> = self
            .devices
            .values()
            .filter(|d| d.fingerprint == fp || (named && same_name(&d.fingerprint, fp)))
            .filter(free)
            .collect();
        let place = |d: &Dev| d.phys == phys || d.phys.is_none() || phys.is_none();
        let by_place = || {
            self.devices
                .values()
                .filter(free)
                .find(|d| d.kind == kind && place(d) && (fp.starts_with(UNNAMED) || d.fingerprint.starts_with(UNNAMED)))
        };
        let best =
            exact.iter().find(|d| d.fingerprint == fp && d.phys == phys).or(exact.iter().find(|d| d.phys == phys));
        best.or(exact.first()).copied().or_else(by_place).map(|d| d.id.clone())
    }

    fn new_id(&self, kind: &str, fp: &str) -> String {
        let hash = fp.bytes().fold(0x811c9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x01000193));
        let base = format!("{kind}_{:04x}", (hash ^ (hash >> 16)) & 0xffff);
        (1..)
            .map(|n| if n == 1 { base.clone() } else { format!("{base}_{n}") })
            .find(|id| !self.devices.contains_key(id))
            .unwrap()
    }

    /// A poll to this address was acknowledged. `None`: probe it, because no device is bound
    /// to it, or its device was offline (after a power-up another device may hold the address).
    pub fn seen(&mut self, la: u8) -> Option<Option<Event>> {
        let dev = self.devices.values_mut().find(|d| d.live.la == Some(la))?;
        dev.live.misses = 0;
        if dev.live.online {
            return Some(None);
        }
        dev.live.la = None;
        None
    }

    /// A poll to this address was not acknowledged.
    pub fn missed(&mut self, la: u8) -> Option<Event> {
        let dev = self.devices.values_mut().find(|d| d.live.la == Some(la))?;
        dev.live.misses = dev.live.misses.saturating_add(1);
        if dev.live.misses < 2 || !dev.live.online {
            return None;
        }
        dev.live.online = false;
        Some(event(&dev.id, "online", json!(false), "cec"))
    }

    /// Address of a receiver to ask for volume and mute: not while it is off or silent.
    pub fn audio_to_poll(&self) -> Option<u8> {
        let dev = self.devices.get("audio")?;
        let awake = dev.live.online && dev.live.power.as_deref() != Some("standby");
        dev.live.la.filter(|_| awake && dev.caps.volume.is_some())
    }

    pub fn confirm_cap(&mut self, id: &str, cap: &str) {
        let Some(dev) = self.devices.get_mut(id) else { return };
        let before = dev.caps.clone();
        let c = &mut dev.caps;
        let confirmed = Cap { confidence: Confidence::Confirmed };
        match cap {
            "power" => c.power = Some(confirmed),
            "system_audio" => c.system_audio = Some(confirmed),
            "remote" => c.remote = Some(confirmed),
            "volume" => c.volume.get_or_insert_with(VolumeCap::default).confidence = Confidence::Confirmed,
            "volume_absolute" => {
                *c.volume.get_or_insert_with(VolumeCap::default) =
                    VolumeCap { absolute: true, confidence: Confidence::Confirmed }
            }
            _ => {}
        }
        self.catalog_dirty |= dev.caps != before;
    }

    /// Feature Abort "unrecognized opcode": the device does not have the capability.
    pub fn remove_cap(&mut self, id: &str, cap: &str) {
        let Some(dev) = self.devices.get_mut(id) else { return };
        let c = &mut dev.caps;
        let had = match cap {
            "power" => c.power.take().is_some(),
            "system_audio" => c.system_audio.take().is_some(),
            "volume" => c.volume.take().is_some(),
            _ => false,
        };
        self.catalog_dirty |= had;
    }

    pub fn expect(&mut self, device: &str, field: &'static str, value: Value, origin: &str, for_secs: u64) {
        self.expects.retain(|e| !(e.device == device && e.field == field));
        self.expects.push(Expect {
            device: device.into(),
            field,
            value,
            origin: origin.into(),
            until: Instant::now() + Duration::from_secs(for_secs),
        });
    }

    fn origin_of(&mut self, device: &str, field: &str, value: &Value) -> String {
        let now = Instant::now();
        self.expects.retain(|e| e.until > now);
        match self.expects.iter().position(|e| e.device == device && e.field == field && &e.value == value) {
            Some(i) => self.expects.remove(i).origin,
            None => "cec".into(),
        }
    }

    /// Apply a received message. Returns the events it causes.
    pub fn on_message(&mut self, m: &Msg, debounce: impl Fn(Option<u32>) -> u8) -> Vec<Event> {
        let Some(op) = m.opcode() else { return Vec::new() };
        let from = m.initiator();
        let p = m.params();
        let from_id = self.id_of(from);
        if let Some(d) = from_id.as_ref().and_then(|id| self.devices.get_mut(id)) {
            d.live.online = true;
            d.live.misses = 0;
        }
        match op {
            REPORT_POWER_STATUS if !p.is_empty() => {
                let Some(id) = from_id else { return Vec::new() };
                let n = debounce(self.devices.get(&id).and_then(|d| d.vendor));
                self.set_power(&id, power_name(p[0]), n)
            }
            STANDBY if m.destination() == LA_BROADCAST => {
                let ids: Vec<String> =
                    self.devices.values().filter(|d| d.live.la.is_some()).map(|d| d.id.clone()).collect();
                self.board_active = false;
                ids.iter().flat_map(|id| self.set_power(id, "standby", 1)).collect()
            }
            STANDBY if self.own_las.contains(&m.destination()) => {
                self.board_active = false;
                Vec::new()
            }
            STANDBY => match self.id_of(m.destination()) {
                Some(id) => self.set_power(&id, "standby", 1), // seen in monitor mode
                None => Vec::new(),
            },
            // Turning on, until a power report confirms it (design 7.4).
            IMAGE_VIEW_ON | TEXT_VIEW_ON => self.set_power("tv", "transition", 1),
            ACTIVE_SOURCE | SET_STREAM_PATH | ROUTING_INFORMATION => self.set_source(phys_param(p)),
            ROUTING_CHANGE if p.len() >= 4 => self.set_source(phys_param(&p[2..])),
            SYSTEM_AUDIO_MODE_REQUEST if m.destination() == LA_AUDIO_SYSTEM && self.has_board_audio() => {
                self.set_field(BOARD_AUDIO, "system_audio", json!(if p.is_empty() { "off" } else { "on" }))
            }
            SET_SYSTEM_AUDIO_MODE | SYSTEM_AUDIO_MODE_STATUS if !p.is_empty() => {
                self.set_field("audio", "system_audio", json!(if p[0] == 1 { "on" } else { "off" }))
            }
            REPORT_AUDIO_STATUS if !p.is_empty() => {
                let Some(id) = from_id else { return Vec::new() };
                self.set_volume(&id, p[0])
            }
            USER_CONTROL_PRESSED if !p.is_empty() => {
                let dev = self.key_device(m, from_id);
                self.key_pressed(&dev, from, p[0])
            }
            USER_CONTROL_RELEASED => {
                let dev = self.key_device(m, from_id);
                if let Some(d) = self.devices.get_mut(&dev) {
                    d.live.held_key = None;
                }
                Vec::new()
            }
            DECK_CONTROL | PLAY if !p.is_empty() => match (deck_key(op, p[0]), from_id) {
                (Some(key), Some(id)) => vec![key_event(&id, key)],
                _ => Vec::new(),
            },
            REPORT_PHYSICAL_ADDR => {
                let Some(phys) = phys_param(p) else { return Vec::new() };
                let Some(dev) = from_id.and_then(|id| self.devices.get_mut(&id)) else { return Vec::new() };
                match dev.phys {
                    None => {
                        dev.phys = Some(phys);
                        self.catalog_dirty = true;
                    }
                    // Another device took this logical address: find out who it is.
                    Some(old) if old != phys => {
                        dev.live.la = None;
                        dev.live.online = false;
                        self.reprobe.push(from);
                    }
                    Some(_) => {}
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Keys sent to the virtual audio system belong to it; others to the sender.
    fn key_device(&self, m: &Msg, from_id: Option<String>) -> String {
        if m.destination() == LA_AUDIO_SYSTEM && self.has_board_audio() {
            BOARD_AUDIO.to_string()
        } else {
            from_id.unwrap_or_else(|| kind_of(m.initiator()).to_string())
        }
    }

    /// The virtual audio system answers only while the board holds logical address 5. It
    /// stays in the catalog either way (offline meanwhile), so Home Assistant keeps it.
    pub fn has_board_audio(&self) -> bool {
        self.devices.contains_key(BOARD_AUDIO) && self.own_las.contains(&LA_AUDIO_SYSTEM)
    }

    /// The board's physical address: the current one, else the last known (TV off).
    fn board_phys(&self) -> Option<u16> {
        Some(self.own_phys).filter(|&p| p != PHYS_INVALID).or(self.learned.last_phys)
    }

    fn set_power(&mut self, id: &str, value: &str, needed: u8) -> Vec<Event> {
        let Some(dev) = self.devices.get_mut(id) else { return Vec::new() };
        if dev.live.power.as_deref() == Some(value) {
            dev.live.power_votes = None;
            return Vec::new();
        }
        let (votes, since) = match &dev.live.power_votes {
            Some((v, n, at)) if v == value && at.elapsed() < VOTE_WINDOW => (n + 1, *at),
            _ => (1, Instant::now()),
        };
        if votes < needed {
            dev.live.power_votes = Some((value.into(), votes, since));
            return Vec::new();
        }
        dev.live.power_votes = None;
        dev.live.power = Some(value.into());
        let origin = self.origin_of(id, "power", &json!(value));
        vec![event(id, "power", json!(value), &origin)]
    }

    fn set_source(&mut self, phys: Option<u16>) -> Vec<Event> {
        let Some(phys) = phys else { return Vec::new() };
        self.board_active = phys == self.own_phys;
        if self.source == Some(phys) {
            return Vec::new();
        }
        self.source = Some(phys);
        self.remember_source(phys);
        let value = json!(self.source_id(phys));
        let origin = self.origin_of(BUS, "source", &value);
        vec![event(BUS, "source", value, &origin)]
    }

    /// A source without HDMI-CEC: the TV announced it (Routing Change) but no device answers
    /// there. Kept as a source option, named after its input: "HDMI 3" or "HDMI 1.2.0.0".
    fn remember_source(&mut self, phys: u16) {
        let id = format!("hdmi:{}", phys_to_string(phys));
        let known = phys == 0
            || phys == PHYS_INVALID
            || Some(phys) == self.board_phys()
            || self.devices.values().any(|d| d.phys == Some(phys))
            || self.learned.sources.iter().any(|c| c.id == id);
        if known {
            return;
        }
        let name =
            if phys & 0x0fff == 0 { format!("HDMI {}", phys >> 12) } else { format!("HDMI {}", phys_to_string(phys)) };
        self.learned.sources.push(Choice { id, name });
        self.catalog_dirty = true;
    }

    /// Option id for a physical address: `tv`, `board` or `hdmi:x.x.x.x`.
    pub fn source_id(&self, phys: u16) -> String {
        match phys {
            0 => "tv".into(),
            p if Some(p) == self.board_phys() => "board".into(),
            p => format!("hdmi:{}", phys_to_string(p)),
        }
    }

    pub fn source_phys(&self, id: &str) -> Option<u16> {
        match id {
            "tv" => Some(0),
            "board" => self.board_phys(),
            other => other.strip_prefix("hdmi:").and_then(parse_phys),
        }
    }

    fn set_field(&mut self, id: &str, field: &'static str, value: Value) -> Vec<Event> {
        let Some(dev) = self.devices.get_mut(id) else { return Vec::new() };
        let on = value == json!("on");
        let changed = match field {
            "system_audio" => dev.live.system_audio.replace(on) != Some(on),
            "audio_input" => {
                let v = value.as_str().map(String::from);
                std::mem::replace(&mut dev.live.audio_input, v.clone()) != v
            }
            _ => false,
        };
        if !changed {
            return Vec::new();
        }
        let origin = self.origin_of(id, field, &value);
        vec![event(id, field, value, &origin)]
    }

    pub fn set_audio_input(&mut self, id: &str, input: &str) -> Vec<Event> {
        self.set_field(id, "audio_input", json!(input))
    }

    /// The board made itself the active source (its own broadcast is not received back).
    pub fn set_own_source(&mut self) -> Vec<Event> {
        self.set_source(Some(self.own_phys))
    }

    pub fn next_volume_generation(&mut self, id: &str) -> u64 {
        self.devices
            .get_mut(id)
            .map(|d| {
                d.live.volume_generation += 1;
                d.live.volume_generation
            })
            .unwrap_or(0)
    }

    pub fn volume_generation(&self, id: &str) -> u64 {
        self.devices.get(id).map(|d| d.live.volume_generation).unwrap_or(0)
    }

    /// Volume byte from Report Audio Status: bit 7 mute, 0x7f unknown.
    pub fn set_volume(&mut self, id: &str, status: u8) -> Vec<Event> {
        let Some(dev) = self.devices.get_mut(id) else { return Vec::new() };
        let level = Some(status & 0x7f).filter(|&v| v <= 100);
        let muted = status & 0x80 != 0;
        if dev.live.volume == level && dev.live.muted == Some(muted) {
            return Vec::new();
        }
        dev.live.volume = level;
        dev.live.muted = Some(muted);
        let value = json!({ "level": level, "muted": muted });
        let origin = self.origin_of(id, "volume", &json!(level));
        vec![event(id, "volume", value, &origin)]
    }

    /// Only presses, not the repeats while a key is held.
    fn key_pressed(&mut self, dev_id: &str, from: u8, code: u8) -> Vec<Event> {
        let Some(name) = key_name(code) else { return Vec::new() };
        if let Some(d) = self.devices.get_mut(dev_id) {
            let repeat = d.live.held_key.is_some_and(|(k, at)| k == code && at.elapsed() < KEY_HOLD);
            d.live.held_key = Some((code, Instant::now()));
            if repeat {
                return Vec::new();
            }
            if d.caps.remote.as_ref().is_none_or(|c| c.confidence != Confidence::Confirmed) && from == LA_TV {
                d.caps.remote = Some(Cap { confidence: Confidence::Confirmed });
                self.catalog_dirty = true;
            }
        }
        vec![key_event(dev_id, name)]
    }

    pub fn set_learned(&mut self, audio_input: bool, choice: Choice) {
        let list = if audio_input { &mut self.learned.audio_inputs } else { &mut self.learned.sources };
        list.retain(|c| c.id != choice.id);
        list.push(choice);
        self.catalog_dirty = true;
    }

    /// The `devices` topic.
    pub fn catalog(&self) -> crate::mqtt::peerlink::Devices {
        let mut options = vec![Choice { id: "tv".into(), name: "TV".into() }];
        let board = self.board_phys();
        if board.is_some() {
            options.push(Choice { id: "board".into(), name: "This board".into() });
        }
        for d in self.devices.values() {
            if let Some(p) = d.phys.filter(|&p| p != 0 && Some(p) != board && d.kind != "audio_system") {
                options.push(Choice { id: format!("hdmi:{}", phys_to_string(p)), name: d.name().to_string() });
            }
        }
        for c in &self.learned.sources {
            if !options.iter().any(|o| o.id == c.id) {
                options.push(c.clone());
            }
        }
        let bus = crate::mqtt::peerlink::Device {
            id: BUS.into(),
            name: "HDMI bus".into(),
            kind: BUS.into(),
            vendor: None,
            capabilities: Capabilities { source: Some(Options { options }), ..Default::default() },
        };
        let devices = self.devices.values().map(|d| {
            let mut caps = d.caps.clone();
            if d.id == "audio" && !self.learned.audio_inputs.is_empty() {
                caps.audio_input = Some(Options { options: self.learned.audio_inputs.clone() });
            }
            crate::mqtt::peerlink::Device {
                id: d.id.clone(),
                name: d.name().to_string(),
                kind: d.kind.clone(),
                vendor: d.vendor.map(|v| {
                    crate::domain::cec::quirks::vendor_name(v).map(String::from).unwrap_or(format!("{v:06X}"))
                }),
                capabilities: caps,
            }
        });
        crate::mqtt::peerlink::Devices { devices: std::iter::once(bus).chain(devices).collect() }
    }

    /// The `state` topic.
    pub fn state(&self, online: bool) -> crate::mqtt::peerlink::State {
        let devices = self
            .devices
            .values()
            .map(|d| {
                let l = &d.live;
                let state = crate::mqtt::peerlink::DeviceState {
                    online: if d.id == BOARD_AUDIO { self.has_board_audio() } else { l.online },
                    power: l.power.clone(),
                    volume: l.volume,
                    muted: l.muted,
                    system_audio: l.system_audio.map(|on| if on { "on" } else { "off" }.to_string()),
                    audio_input: l.audio_input.clone(),
                };
                (d.id.clone(), state)
            })
            .collect();
        crate::mqtt::peerlink::State {
            online,
            bus: crate::mqtt::peerlink::BusState {
                physical_address: Some(self.own_phys).filter(|&p| p != PHYS_INVALID).map(phys_to_string),
                source: self.source.map(|p| self.source_id(p)),
            },
            devices,
        }
    }

    /// Current value of a field, as commands write it.
    pub fn value(&self, device: &str, field: &str) -> Option<Value> {
        if device == BUS {
            return (field == "source").then(|| self.source.map(|p| json!(self.source_id(p)))).flatten();
        }
        let l = &self.devices.get(device)?.live;
        match field {
            "power" => l.power.clone().map(Value::from),
            "system_audio" => l.system_audio.map(|on| json!(if on { "on" } else { "off" })),
            "volume" => l.volume.map(Value::from),
            "audio_input" => l.audio_input.clone().map(Value::from),
            _ => None,
        }
    }
}

pub const PHYS_INVALID: u16 = crate::cec::sys::PHYS_ADDR_INVALID;

/// Capabilities guessed from the device kind.
fn baseline(kind: &str) -> Capabilities {
    let assumed = || Some(Cap { confidence: Confidence::Assumed });
    let keys = |k: &str| Some(KeysCap { keys: keys_for(k) }).filter(|k| !k.keys.is_empty());
    match kind {
        "tv" => Capabilities { power: assumed(), key: keys(kind), remote: assumed(), ..Default::default() },
        "audio_system" => Capabilities {
            power: assumed(),
            volume: Some(VolumeCap { absolute: false, confidence: Confidence::Assumed }),
            system_audio: assumed(),
            ..Default::default()
        },
        _ => Capabilities { power: assumed(), key: keys(kind), ..Default::default() },
    }
}

/// The virtual audio system (design 8.6).
pub fn board_audio() -> Dev {
    Dev {
        id: BOARD_AUDIO.into(),
        kind: "audio_system".into(),
        osd_name: "Board audio".into(),
        caps: Capabilities {
            volume: Some(VolumeCap { absolute: true, confidence: Confidence::Confirmed }),
            remote: Some(Cap { confidence: Confidence::Confirmed }),
            ..Default::default()
        },
        live: Live {
            online: true,
            power: Some("on".into()),
            volume: Some(50),
            muted: Some(false),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn event(device: &str, kind: &str, value: Value, origin: &str) -> Event {
    Event {
        device: Some(device.into()),
        kind: kind.into(),
        value: Some(value),
        origin: Some(origin.into()),
        ..Default::default()
    }
}

fn key_event(device: &str, key: &str) -> Event {
    Event {
        device: Some(device.into()),
        kind: "key".into(),
        key: Some(key.into()),
        origin: Some("cec".into()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(from: u8, to: u8, data: &[u8]) -> Msg {
        let mut m = Msg::default();
        m.msg[0] = (from << 4) | to;
        m.msg[1..=data.len()].copy_from_slice(data);
        m.len = data.len() as u32 + 1;
        m
    }

    fn model() -> Model {
        let mut m = Model { own_phys: 0x2000, own_las: vec![4], ..Default::default() };
        m.bind(Found {
            la: 0,
            phys: Some(0),
            osd_name: Some("TV".into()),
            vendor: Some(crate::domain::cec::quirks::LG),
        });
        m.bind(Found { la: 5, phys: Some(0x1000), osd_name: Some("AVR".into()), vendor: None });
        m
    }

    fn found(la: u8, phys: u16, name: Option<&str>) -> Found {
        Found { la, phys: Some(phys), osd_name: name.map(String::from), vendor: name.map(|_| 0x10fa) }
    }

    #[test]
    fn stable_ids_survive_a_new_logical_address() {
        let mut m = model();
        let a = m.bind(found(8, 0x3000, Some("Apple TV")));
        // Still bound to 8 but gone quiet, then answers at 11 on another port.
        m.devices.get_mut(&a).unwrap().live.online = false;
        let b = m.bind(found(11, 0x4000, Some("Apple TV")));
        assert_eq!(a, b);
        assert!(a.starts_with("playback_"));
        assert_eq!(m.la_of(&a), Some(11));
        assert_eq!(m.bind(Found { la: 0, phys: Some(0), osd_name: Some("Other".into()), vendor: None }), "tv");
    }

    #[test]
    fn a_device_that_did_not_tell_its_name_keeps_one_id() {
        let mut m = model();
        let unnamed = m.bind(found(8, 0x3000, None));
        m.devices.get_mut(&unnamed).unwrap().live.online = false;
        let named = m.bind(found(8, 0x3000, Some("Apple TV")));
        assert_eq!(unnamed, named);
        assert_eq!(m.devices[&named].osd_name, "Apple TV");
        m.devices.get_mut(&named).unwrap().live.online = false;
        assert_eq!(m.bind(found(8, 0x3000, None)), named); // asleep again: same id, name kept
        assert_eq!(m.devices[&named].osd_name, "Apple TV");
    }

    #[test]
    fn virtual_audio_keys_release_on_the_same_device() {
        let mut m = model();
        m.own_las = vec![4, 5];
        m.devices.insert(BOARD_AUDIO.into(), board_audio());
        assert_eq!(m.on_message(&msg(0, 5, &[USER_CONTROL_PRESSED, 0x41]), |_| 1).len(), 1);
        m.on_message(&msg(0, 5, &[USER_CONTROL_RELEASED]), |_| 1);
        let ev = m.on_message(&msg(0, 5, &[USER_CONTROL_PRESSED, 0x41]), |_| 1);
        assert_eq!(ev[0].device.as_deref(), Some(BOARD_AUDIO));
        // Losing address 5 (TV off) keeps the entities: offline, not removed.
        m.own_las = vec![4];
        assert!(m.catalog().devices.iter().any(|d| d.id == BOARD_AUDIO));
        assert!(!m.state(true).devices[BOARD_AUDIO].online);
    }

    #[test]
    fn new_owner_of_an_address_is_probed_and_slow_vendor_keeps_the_id() {
        let mut m = model();
        let apple =
            m.bind(Found { la: 4, phys: Some(0x1000), osd_name: Some("Apple TV".into()), vendor: Some(0x10fa) });
        // Another device now answers at 4 with another physical address.
        m.on_message(&msg(4, 15, &[REPORT_PHYSICAL_ADDR, 0x20, 0x00, 4]), |_| 1);
        assert_eq!(m.reprobe, vec![4]);
        assert_eq!(m.devices[&apple].phys, Some(0x1000));
        assert_eq!(m.devices[&apple].live.la, None);
        // After a power cut the vendor answer is late: same id, vendor kept.
        let again = m.bind(Found { la: 8, phys: Some(0x1000), osd_name: Some("Apple TV".into()), vendor: None });
        assert_eq!(again, apple);
        assert_eq!(m.devices[&apple].vendor, Some(0x10fa));
    }

    #[test]
    fn power_only_from_power_messages_with_debounce() {
        let mut m = model();
        assert!(m.on_message(&msg(0, 15, &[REPORT_PHYSICAL_ADDR, 0, 0, 0]), |_| 1).is_empty());
        assert_eq!(m.devices["tv"].live.power, None);
        assert!(m.on_message(&msg(0, 4, &[REPORT_POWER_STATUS, 0]), |_| 2).is_empty());
        let ev = m.on_message(&msg(0, 4, &[REPORT_POWER_STATUS, 0]), |_| 2);
        assert_eq!(ev[0].value, Some(json!("on")));
    }

    #[test]
    fn polled_mute_is_an_event() {
        let mut m = model();
        m.devices.get_mut("audio").unwrap().live.online = true;
        assert_eq!(m.audio_to_poll(), Some(5));
        m.on_message(&msg(5, 4, &[REPORT_AUDIO_STATUS, 30]), |_| 1);
        assert!(m.on_message(&msg(5, 4, &[REPORT_AUDIO_STATUS, 30]), |_| 1).is_empty());
        let ev = m.on_message(&msg(5, 4, &[REPORT_AUDIO_STATUS, 0x80 | 30]), |_| 1);
        assert_eq!(ev[0].value, Some(json!({ "level": 30, "muted": true })));
        m.on_message(&msg(5, 4, &[REPORT_POWER_STATUS, 1]), |_| 1);
        assert_eq!(m.audio_to_poll(), None);
    }

    #[test]
    fn origin_follows_expected_values() {
        let mut m = model();
        m.expect(BUS, "source", json!("board"), "bt2speaker_1", 10);
        let ev = m.on_message(&msg(4, 15, &[ACTIVE_SOURCE, 0x20, 0x00]), |_| 1);
        assert_eq!(ev[0].origin.as_deref(), Some("bt2speaker_1"));
        let ev = m.on_message(&msg(0, 15, &[ACTIVE_SOURCE, 0x00, 0x00]), |_| 1);
        assert_eq!((ev[0].value.clone(), ev[0].origin.as_deref()), (Some(json!("tv")), Some("cec")));
    }

    #[test]
    fn held_keys_are_one_press() {
        let mut m = model();
        assert_eq!(m.on_message(&msg(0, 4, &[USER_CONTROL_PRESSED, 0x46]), |_| 1).len(), 1);
        assert!(m.on_message(&msg(0, 4, &[USER_CONTROL_PRESSED, 0x46]), |_| 1).is_empty());
        m.on_message(&msg(0, 4, &[USER_CONTROL_RELEASED]), |_| 1);
        let ev = m.on_message(&msg(0, 4, &[USER_CONTROL_PRESSED, 0x46]), |_| 1);
        assert_eq!(ev[0].key.as_deref(), Some("pause"));
    }

    #[test]
    fn catalog_has_bus_sources() {
        let m = model();
        let c = m.catalog();
        let ids: Vec<&str> = c.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["bus", "audio", "tv"]);
        let opts = &c.devices[0].capabilities.source.as_ref().unwrap().options;
        assert!(opts.iter().any(|o| o.id == "board"));
    }
}
