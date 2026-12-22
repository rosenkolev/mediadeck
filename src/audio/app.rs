use crate::application::bluetooth::{Bluetooth, Command};
use crate::application::settings::SettingsService;
use crate::checks::{Level, Problem};
use crate::domain::settings::{Output, Settings};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub status: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stream {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bitpool: u8,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub track: Track,
    pub stream: Option<Stream>,
    /// DLNA / Home Assistant playback.
    pub network: Option<NetworkPlayback>,
    /// Live state of each output while a stream plays.
    pub outputs: Vec<OutputStatus>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct OutputStatus {
    pub device: String,
    /// playing | idle | unavailable: … | error: …
    pub state: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NetworkPlayback {
    pub uri: String,
    pub title: String,
    pub state: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Idle,
    Bluetooth,
    Network,
}

#[derive(Default, Serialize)]
pub struct Stats {
    pub packets: AtomicU64,
    pub decode_errors: AtomicU64,
    pub underruns: AtomicU64,
}

pub struct App {
    pub data_dir: PathBuf,
    /// Stable id of this installation (MQTT node id, DLNA UDN).
    pub uid: String,
    pub settings: Arc<SettingsService>,
    pub status: Mutex<Status>,
    pub volume: AtomicU8,
    pub stats: Stats,
    pub bluetooth: Arc<Bluetooth>,
    pub changed: watch::Sender<u64>,
    pub output: crate::audio::player::OutputArbiter,
    /// Bumped when the output list changes; running streams reopen their outputs.
    pub outputs_gen: AtomicU64,
    /// Unix seconds since the output went idle (0 = playing).
    pub idle_since: AtomicU64,
    /// User the app runs as (see `privilege`).
    pub privilege: crate::privilege::Privilege,
    /// Setup problems, most severe first (see `checks`).
    problems: Mutex<Vec<Problem>>,
    /// Run the setup checks now.
    pub check_now: tokio::sync::Notify,
    /// Outputs kept open (playing silence) between streams, with their parking number.
    parked: Mutex<Option<(u64, crate::audio::group::OutputGroup)>>,
    park_seq: AtomicU64,
    /// Gateways found on the peer channel (see `link`).
    pub gateways: Mutex<crate::mqtt::link::Gateways>,
    /// Linked gateways and their rules (see `link`).
    pub links: Mutex<Vec<crate::mqtt::link::Link>>,
    /// MQTT client and base topic, once connected.
    pub mqtt: Mutex<Option<(rumqttc::AsyncClient, String)>>,
    /// The broker ("host:port") while connected.
    pub mqtt_broker: Mutex<Option<String>>,
}

impl App {
    pub fn new(
        data_dir: PathBuf,
        settings: Arc<SettingsService>,
        bluetooth: Arc<Bluetooth>,
        privilege: crate::privilege::Privilege,
    ) -> Arc<App> {
        let (changed, _) = watch::channel(0);
        let uid = load_uid(&data_dir);
        let links = Mutex::new(crate::mqtt::link::load_links(&data_dir));
        Arc::new(App {
            data_dir,
            uid,
            volume: AtomicU8::new(settings.get().audio.volume),
            settings,
            status: Mutex::new(Status::default()),
            stats: Stats::default(),
            bluetooth,
            changed,
            output: crate::audio::player::OutputArbiter::default(),
            outputs_gen: AtomicU64::new(0),
            idle_since: AtomicU64::new(now()),
            privilege,
            problems: Mutex::new(Vec::new()),
            check_now: tokio::sync::Notify::new(),
            parked: Mutex::new(None),
            park_seq: AtomicU64::new(0),
            gateways: Mutex::new(Default::default()),
            links,
            mqtt: Mutex::new(None),
            mqtt_broker: Mutex::new(None),
        })
    }

    /// A stream ended: keep its outputs open, playing silence, so the next stream (the
    /// next song, the phone resuming) starts without the click of a card powering up.
    /// They close after `LINGER` if nothing takes them over.
    pub fn park_outputs(self: &Arc<Self>, group: crate::audio::group::OutputGroup) {
        if group.is_empty() || !group.park() {
            group.close(false);
            return;
        }
        let id = self.park_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let old = self.parked.lock().unwrap().replace((id, group));
        if let Some((_, old)) = old {
            old.close(false);
        }
        let app = self.clone();
        let _ = std::thread::Builder::new().name("park".into()).spawn(move || {
            std::thread::sleep(crate::audio::group::LINGER);
            let expired = {
                let mut p = app.parked.lock().unwrap();
                if p.as_ref().map(|(i, _)| *i) == Some(id) {
                    p.take()
                } else {
                    None
                }
            };
            if let Some((_, g)) = expired {
                g.close(false);
            }
        });
    }

    /// The parked outputs, if they suit a stream of this format.
    pub fn take_parked(
        &self,
        rate: u32,
        channels: u32,
        gen: u64,
        latency_ms: u32,
    ) -> Option<crate::audio::group::OutputGroup> {
        let mut p = self.parked.lock().unwrap();
        if p.as_ref().is_some_and(|(_, g)| g.compatible(rate, channels, gen, latency_ms) && g.alive()) {
            p.take().map(|(_, g)| g)
        } else {
            None
        }
    }

    /// Close the parked outputs (in the background), so another stream can open the cards.
    pub fn evict_parked(&self) {
        if let Some((_, g)) = self.parked.lock().unwrap().take() {
            let _ = std::thread::Builder::new().name("unpark".into()).spawn(move || g.close(false));
        }
    }

    pub fn outputs_parked(&self) -> bool {
        self.parked.lock().unwrap().is_some()
    }

    /// Add or update a setup problem. Logged once, when it appears or changes.
    pub fn set_problem(&self, p: Problem) {
        {
            let mut list = self.problems.lock().unwrap();
            if let Some(old) = list.iter_mut().find(|o| o.id == p.id) {
                if *old == p {
                    return;
                }
                *old = p.clone();
            } else {
                list.push(p.clone());
            }
            list.sort_by_key(|p| p.level);
        }
        let fix = if p.fix.is_empty() { String::new() } else { format!(" Fix: {}", p.fix.join(" ; ")) };
        match p.level {
            Level::Info => log::info!("{}: {}{fix}", p.title, p.detail),
            _ => log::warn!("{}: {}{fix}", p.title, p.detail),
        }
        self.notify();
    }

    /// The problem is gone.
    pub fn clear_problem(&self, id: &str) {
        self.retain_problems(|p| p.id != id);
    }

    pub fn retain_problems(&self, keep: impl Fn(&Problem) -> bool) {
        let removed: Vec<Problem> = {
            let mut list = self.problems.lock().unwrap();
            let (kept, removed): (Vec<Problem>, Vec<Problem>) = list.drain(..).partition(|p| keep(p));
            *list = kept;
            removed
        };
        for p in &removed {
            log::info!("solved: {}", p.title);
        }
        if !removed.is_empty() {
            self.notify();
        }
    }

    pub fn problems(&self) -> Vec<Problem> {
        self.problems.lock().unwrap().clone()
    }

    pub fn cfg(&self) -> Arc<Settings> {
        self.settings.get()
    }

    pub fn notify(&self) {
        self.changed.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn update_status(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
        self.notify();
    }

    pub fn volume(&self) -> u8 {
        self.volume.load(Ordering::Relaxed)
    }

    /// Set master volume. `from_bt` avoids echoing a phone change back to the phone.
    pub fn set_volume(&self, v: u8, from_bt: bool) {
        let max = self.cfg().audio.max_volume;
        let v = v.min(max);
        if self.volume.swap(v, Ordering::Relaxed) == v {
            return;
        }
        if !from_bt {
            self.bluetooth.send(Command::VolumeChanged(v));
        }
        self.settings.update(|s| s.audio.volume = v);
        self.notify();
    }

    /// Current volume of one output (0..100); 100 if unknown.
    pub fn output_volume(&self, device: &str) -> u8 {
        self.cfg().audio.output(device).map(|o| o.volume).unwrap_or(100)
    }

    /// Set one output's volume. Takes effect within ~50 ms; no reopen needed.
    pub fn set_output_volume(&self, device: &str, volume: u8) -> bool {
        let found = self.cfg().audio.output(device).is_some();
        if found {
            self.settings.update(|s| s.audio.output_mut(device).into_iter().for_each(|o| o.volume = volume));
            self.notify();
        }
        found
    }

    /// Put every output back to its default volume.
    pub fn restore_default_volumes(&self) {
        self.settings.update(|s| s.audio.outputs.iter_mut().for_each(|o| o.volume = o.default_volume));
        self.notify();
    }

    /// Call when a source starts playing. After a long silence, output volumes
    /// go back to their defaults (if enabled), so a loud evening does not carry over.
    pub fn playback_starting(&self) {
        let idle_since = self.idle_since.swap(0, Ordering::Relaxed);
        if idle_since != 0 && now().saturating_sub(idle_since) >= 300 && self.cfg().audio.restore_default_volumes {
            log::info!("playback after a long pause: restoring default output volumes");
            self.restore_default_volumes();
        }
    }

    /// Call when the output becomes idle.
    pub fn playback_stopped(&self) {
        if self.output.current() == Source::Idle {
            self.idle_since.store(now(), Ordering::Relaxed);
        }
    }

    /// Replace the output list; playing streams switch within a moment.
    pub fn set_outputs(&self, outputs: Vec<Output>) {
        let old = self.cfg().audio.outputs.clone();
        if old == outputs {
            return;
        }
        self.settings.update(|s| s.audio.outputs = outputs);
        let new = &self.cfg().audio.outputs;
        let reopen = old.len() != new.len() || old.iter().zip(new).any(|(a, b)| !a.same_device_setup(b));
        if !reopen {
            self.notify();
            return;
        }
        // An output turned on or off: its HDMI port follows "Keep HDMI on".
        crate::audio::hdmi::sync(self);
        self.outputs_gen.fetch_add(1, Ordering::Relaxed);
        self.evict_parked(); // kept open with the old settings
        self.update_status(|s| s.outputs.clear());
    }

    /// Turn one output on or off.
    pub fn enable_output(&self, device: &str, on: bool) {
        let mut outputs = self.cfg().audio.outputs.clone();
        if let Some(o) = outputs.iter_mut().find(|o| o.device == device) {
            o.enabled = on;
            self.set_outputs(outputs);
        }
    }

    /// Full state for the web UI and MQTT.
    pub fn snapshot(&self) -> serde_json::Value {
        let status = self.status.lock().unwrap().clone();
        let cfg = self.cfg();
        serde_json::json!({
            "name": cfg.name,
            "playback": crate::mqtt::link::playback(self),
            "volume": self.volume(),
            "source": self.output.current(),
            "pairing_secs_left": self.bluetooth.pairing_secs_left(now()),
            "outputs": cfg.audio.outputs.iter().map(|o| serde_json::json!({
                "device": o.device, "name": o.name, "enabled": o.enabled, "volume": o.volume,
            })).collect::<Vec<_>>(),
            "status": status_json(&status, &self.bluetooth),
            "problems": self.problems(),
            "mqtt": { "enabled": cfg.mqtt.enabled, "broker": self.mqtt_broker.lock().unwrap().clone() },
            "password": !cfg.web.password.is_empty(),
            "stats": {
                "packets": self.stats.packets.load(Ordering::Relaxed),
                "decode_errors": self.stats.decode_errors.load(Ordering::Relaxed),
                "underruns": self.stats.underruns.load(Ordering::Relaxed),
            },
        })
    }
}

/// The status as the audio page reads it: the sound and the phones.
fn status_json(status: &Status, bluetooth: &Bluetooth) -> serde_json::Value {
    let adapter = bluetooth.adapter();
    let devices: Vec<_> = bluetooth
        .phones()
        .into_iter()
        .map(|p| serde_json::json!({ "address": p.address, "name": p.name, "connected": p.connected, "trusted": p.trusted }))
        .collect();
    let mut json = serde_json::to_value(status).unwrap_or_default();
    json["bluez_ok"] = adapter.bluez.into();
    json["adapter_ok"] = adapter.ready.into();
    json["adapter_address"] = adapter.address.into();
    json["devices"] = devices.into();
    json["active_device"] = bluetooth.active().into();
    json
}

/// The uid file exists but could not be read: the id changes on every start.
pub static TEMPORARY_UID: AtomicBool = AtomicBool::new(false);

/// Read or create a random UUID in the data directory.
fn load_uid(data_dir: &std::path::Path) -> String {
    let path = data_dir.join("uid");
    if let Ok(s) = std::fs::read_to_string(&path) {
        let s = s.trim().to_string();
        if s.len() == 36 {
            return s;
        }
    }
    let uid = std::fs::read_to_string("/proc/sys/kernel/random/uuid")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| format!("00000000-0000-4000-8000-{:012x}", now()));
    if path.exists() {
        // There, but unreadable: keep it for the next start with the right owner.
        log::warn!("cannot read {}; using a temporary device id", path.display());
        TEMPORARY_UID.store(true, Ordering::Relaxed);
        return uid;
    }
    if let Err(e) = std::fs::write(&path, &uid) {
        log::warn!("cannot save {}: {e}; the device id changes on every start", path.display());
    }
    uid
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
