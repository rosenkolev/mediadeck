use crate::application::bluetooth::{Bluetooth, Command};
use crate::application::problems::Problems;
use crate::application::settings::SettingsService;
use crate::audio::players::{Player, Players};
use crate::domain::playback::restores_default_volumes;
use crate::domain::players::{self, Group, GroupError};
use crate::domain::problems::Problem;
use crate::domain::settings::{Output, Settings};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stream {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bitpool: u8,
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

pub use crate::audio::players::PlayerStatus;
pub use crate::domain::playback::{Source, Track};

pub struct App {
    pub(in crate::audio) data_dir: PathBuf,
    /// Stable id of this installation (MQTT node id, DLNA UDN).
    pub(in crate::audio) uid: String,
    pub(in crate::audio) settings: Arc<SettingsService>,
    /// What the phone plays, from AVRCP.
    pub(in crate::audio) track: Mutex<Track>,
    pub(in crate::audio) bluetooth: Arc<Bluetooth>,
    pub(in crate::audio) changed: watch::Sender<u64>,
    /// Each group, and each output in no group, plays on its own.
    pub(in crate::audio) players: Players,
    /// User the app runs as (see `privilege`).
    pub(in crate::audio) privilege: crate::privilege::Privilege,
    /// Setup problems, most severe first (see `checks`).
    problems: Problems,
    /// Run the setup checks now.
    pub(in crate::audio) check_now: tokio::sync::Notify,
    /// The HDMI ports with TV control and their links (see `tv_link`).
    pub(in crate::audio) link: crate::audio::tv_link::TvLink,
    /// The HDMI ports and EDIDs the outputs learned (`hdmi.json`), once read.
    pub(in crate::audio) hdmi_learned: Mutex<Option<std::collections::HashMap<String, crate::audio::hdmi::Learned>>>,
    /// The broker ("host:port") while connected.
    pub(in crate::audio) mqtt_broker: Mutex<Option<String>>,
    /// The sound cards: ALSA, or fakes in tests.
    pub(in crate::audio) cards: Arc<dyn crate::audio::cards::SoundCards>,
    /// Photos and video on the output set to "Video & Audio", once the Display part exists.
    screen: std::sync::OnceLock<Arc<crate::application::screen::Screen>>,
}

impl App {
    pub fn new(
        data_dir: PathBuf,
        settings: Arc<SettingsService>,
        bluetooth: Arc<Bluetooth>,
        privilege: crate::privilege::Privilege,
        cards: Arc<dyn crate::audio::cards::SoundCards>,
    ) -> Arc<App> {
        let (changed, _) = watch::channel(0);
        let uid = load_uid(&data_dir);
        let link = crate::audio::tv_link::TvLink::load(&data_dir);
        Arc::new(App {
            data_dir,
            cards,
            uid,
            settings,
            track: Mutex::new(Track::default()),
            bluetooth,
            changed,
            players: Players::new(now()),
            privilege,
            problems: Problems::default(),
            check_now: tokio::sync::Notify::new(),
            link,
            hdmi_learned: Mutex::new(None),
            mqtt_broker: Mutex::new(None),
            screen: std::sync::OnceLock::new(),
        })
    }

    pub fn set_screen(&self, screen: Arc<crate::application::screen::Screen>) {
        let _ = self.screen.set(screen);
    }

    /// Photos and video, for DLNA, MQTT and the page.
    pub fn screen(&self) -> Option<Arc<crate::application::screen::Screen>> {
        self.screen.get().cloned()
    }

    /// The player phones play on. Never fails: with no output on, an empty one.
    pub fn phones_player(&self) -> Arc<Player> {
        let id = players::phones_player(&self.cfg().audio).map(|p| p.id).unwrap_or_default();
        self.players.get(&id)
    }

    /// The enabled outputs a player plays on now; none if the player is gone.
    pub fn player_outputs(&self, id: &str) -> Vec<Output> {
        let cfg = self.cfg();
        let devices = players::players(&cfg.audio).into_iter().find(|p| p.id == id).map(|p| p.outputs);
        devices.unwrap_or_default().iter().filter_map(|d| cfg.audio.output(d).cloned()).collect()
    }

    /// Add or update a setup problem. Logged once, when it appears or changes.
    pub fn set_problem(&self, p: Problem) {
        if self.problems.set(p) {
            self.notify();
        }
    }

    /// The problem is gone.
    pub fn clear_problem(&self, id: &str) {
        self.retain_problems(|p| p.id != id);
    }

    pub fn retain_problems(&self, keep: impl Fn(&Problem) -> bool) {
        if self.problems.retain(keep) {
            self.notify();
        }
    }

    pub fn problems(&self) -> Vec<Problem> {
        self.problems.all()
    }

    // ---------------------------------------------------------------- the handle
    // What the other modules (web, MQTT, DLNA, checks, start-up) use; the fields stay inside
    // the sound module.

    /// Ticks on every change of what the sound shows.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Ask the setup checks to run now.
    pub fn request_checks(&self) {
        self.check_now.notify_one();
    }

    /// Returns when the setup checks were asked to run.
    pub async fn checks_requested(&self) {
        self.check_now.notified().await;
    }

    pub fn privilege(&self) -> &crate::privilege::Privilege {
        &self.privilege
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// Stable id of this installation.
    pub fn uid(&self) -> &str {
        &self.uid
    }

    pub fn cards(&self) -> &dyn crate::audio::cards::SoundCards {
        self.cards.as_ref()
    }

    /// Why the settings file could not be read at start, if it could not.
    pub fn settings_unreadable(&self) -> Option<String> {
        self.settings.unreadable().map(String::from)
    }

    pub fn update_settings(&self, change: impl FnOnce(&mut Settings)) {
        self.settings.update(change);
    }

    /// Something plays, or an output is kept open between songs.
    pub fn outputs_in_use(&self) -> bool {
        self.players.busy() || self.players.any_parked()
    }

    /// A player's running state; made when first asked for.
    pub fn player(&self, id: &str) -> Arc<Player> {
        self.players.get(id)
    }

    /// Stop every phone and network stream (MediaDeck stops).
    pub fn stop_all(&self) {
        self.players.stop_source(Source::Bluetooth);
        self.players.stop_source(Source::Network);
    }

    /// Stop every network (DLNA) stream.
    pub fn stop_network(&self) {
        self.players.stop_source(Source::Network);
    }

    /// Network playback took the sound from this phone: it pauses and stays connected.
    pub fn preempt_phone(&self, phone: &str) {
        self.bluetooth.send(Command::Preempted(phone.to_string()));
    }

    /// The broker ("host:port") while connected, for the web page.
    pub fn set_mqtt_broker(&self, broker: Option<String>) {
        *self.mqtt_broker.lock().unwrap() = broker;
    }

    /// Changes when the outputs or groups change.
    pub fn outputs_generation(&self) -> u64 {
        self.players.generation()
    }

    /// What the phone plays.
    pub fn track(&self) -> Track {
        self.track.lock().unwrap().clone()
    }

    /// The HDMI ports with TV control and their rules.
    pub fn links(&self) -> Vec<crate::audio::tv_link::Link> {
        crate::audio::tv_link::links(self)
    }

    /// The HDMI ports with TV control, once they are found at start.
    /// Publish playback, phones and TV remote keys as Triggers for the Rules.
    pub fn publish_triggers_to(&self, triggers: Arc<crate::application::triggers::Triggers>) {
        self.link.publish_triggers_to(triggers);
    }

    pub fn connect_tv(&self, ports: Arc<dyn crate::audio::tv_link::TvPorts>) {
        self.link.connect(ports);
    }

    pub fn cfg(&self) -> Arc<Settings> {
        self.settings.get()
    }

    pub fn notify(&self) {
        self.changed.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn update_status(&self, player: &Player, f: impl FnOnce(&mut PlayerStatus)) {
        f(&mut player.status.lock().unwrap());
        self.notify();
    }

    pub fn set_track(&self, track: Track) {
        *self.track.lock().unwrap() = track;
        self.notify();
    }

    /// The volume of the player phones play on.
    pub fn volume(&self) -> u8 {
        let cfg = self.cfg();
        players::volume(&cfg.audio, &cfg.audio.phones_play_on).unwrap_or_default()
    }

    /// Set the volume of the player phones play on. `from_bt` avoids echoing a phone change
    /// back to the phone.
    pub fn set_volume(&self, v: u8, from_bt: bool) {
        let id = self.cfg().audio.phones_play_on.clone();
        self.set_player_volume(&id, v, from_bt);
    }

    /// Set one player's volume. False: no such player.
    pub fn set_player_volume(&self, player: &str, v: u8, from_bt: bool) -> bool {
        let before = players::volume(&self.cfg().audio, player);
        let Some(before) = before else { return false };
        self.settings.update(|s| {
            players::set_volume(&mut s.audio, player, v);
        });
        let cfg = self.cfg();
        let now = players::volume(&cfg.audio, player).unwrap_or(before);
        if now != before {
            if !from_bt && player == cfg.audio.phones_play_on {
                self.bluetooth.send(Command::VolumeChanged(now));
            }
            if let Some(screen) = self.screen.get() {
                screen.volume_changed();
            }
            self.notify();
        }
        true
    }

    /// Set one output's own volume: its level in a group, or its volume alone. Takes effect
    /// within ~50 ms; no reopen needed.
    pub fn set_output_volume(&self, device: &str, volume: u8) -> bool {
        let found = self.cfg().audio.output(device).is_some();
        if found {
            self.settings.update(|s| s.audio.output_mut(device).into_iter().for_each(|o| o.volume = volume.min(100)));
            self.notify();
        }
        found
    }

    /// Put every output and group back to its default volume.
    pub fn restore_default_volumes(&self) {
        self.settings.update(|s| players::restore_default_volumes(&mut s.audio));
        self.notify();
    }

    /// Call when a source starts playing. After a long silence, volumes go back to their
    /// defaults (if enabled), so a loud evening does not carry over.
    pub fn playback_starting(&self) {
        let idle_since = self.players.playback_starting();
        if restores_default_volumes(idle_since, now(), self.cfg().audio.restore_default_volumes) {
            log::info!("playback after a long pause: restoring default volumes");
            self.restore_default_volumes();
        }
    }

    /// Call when a player becomes idle.
    pub fn playback_stopped(&self) {
        self.players.playback_stopped(now());
    }

    /// Replace the output list; playing streams switch within a moment.
    pub fn set_outputs(&self, outputs: Vec<Output>) {
        let old = self.cfg().audio.outputs.clone();
        if old == outputs {
            return;
        }
        self.settings.update(|s| {
            let before = players::players(&s.audio);
            s.audio.outputs = outputs;
            players::sanitize_groups(&mut s.audio);
            players::follow_phones(&mut s.audio, &before);
        });
        let new = &self.cfg().audio.outputs;
        let reopen = old.len() != new.len() || old.iter().zip(new).any(|(a, b)| !a.same_device_setup(b));
        if !reopen {
            self.notify();
            return;
        }
        // An output turned on or off: its HDMI port follows "Keep HDMI on".
        crate::audio::hdmi::sync(self);
        self.players_changed();
    }

    /// Turn one output on or off.
    pub fn enable_output(&self, device: &str, on: bool) {
        let mut outputs = self.cfg().audio.outputs.clone();
        if let Some(o) = outputs.iter_mut().find(|o| o.device == device) {
            o.enabled = on;
            self.set_outputs(outputs);
        }
    }

    /// Create or change a group. Returns its id and the groups removed for lack of outputs.
    pub fn save_group(&self, group: Group) -> Result<(String, Vec<String>), GroupError> {
        let mut result = Err(GroupError::NoName);
        self.settings.update(|s| result = players::save_group(&mut s.audio, group));
        if result.is_ok() {
            self.players_changed();
        }
        result
    }

    pub fn remove_group(&self, id: &str) -> Result<(), GroupError> {
        let mut result = Ok(());
        self.settings.update(|s| result = players::remove_group(&mut s.audio, id));
        if result.is_ok() {
            self.players_changed();
        }
        result
    }

    /// Phones play on this player from now on. False: no such player.
    pub fn set_phones_player(&self, id: &str) -> bool {
        if !players::players(&self.cfg().audio).iter().any(|p| p.id == id) {
            return false;
        }
        self.settings.update(|s| s.audio.phones_play_on = id.into());
        self.players_changed();
        true
    }

    /// The Sound cards Module was turned on or off: every player opens its outputs again, or
    /// none at all.
    pub fn sound_cards_switched(&self) {
        self.players_changed();
    }

    /// Outputs moved between players: streams reopen on their player's outputs, and cards
    /// kept open by another player are freed.
    fn players_changed(&self) {
        self.players.outputs_moved();
        self.notify();
    }

    /// Full state for the web UI and MQTT.
    pub fn snapshot(&self) -> serde_json::Value {
        let cfg = self.cfg();
        let phones = self.phones_player();
        let addresses = crate::audio::hdmi::learned_addresses(self);
        serde_json::json!({
            "name": cfg.name,
            "version": crate::VERSION,
            "playback": crate::audio::tv_link::playback(self),
            "volume": self.volume(),
            "source": phones.output.current(),
            "pairing_secs_left": self.bluetooth.pairing_secs_left(now()),
            "outputs": cfg.audio.outputs.iter().map(|o| serde_json::json!({
                "device": o.device, "name": o.name, "enabled": o.enabled, "volume": o.volume,
                "default_volume": o.default_volume, "hdmi_address": addresses.get(&o.device),
            })).collect::<Vec<_>>(),
            "groups": cfg.audio.groups,
            "players": self.players_json(),
            "phones_play_on": phones.id,
            "status": status_json(self, &phones),
            "problems": self.problems(),
            "mqtt": { "enabled": cfg.mqtt.enabled, "broker": self.mqtt_broker.lock().unwrap().clone() },
            "password": !cfg.web.password.is_empty(),
            "stats": {
                "packets": self.players.stats().packets.load(Ordering::Relaxed),
                "decode_errors": self.players.stats().decode_errors.load(Ordering::Relaxed),
                "underruns": self.players.stats().underruns.load(Ordering::Relaxed),
            },
        })
    }

    /// Each player: what it is, its volume and what plays on it.
    fn players_json(&self) -> serde_json::Value {
        let cfg = self.cfg();
        let all = players::players(&cfg.audio).into_iter().map(|p| {
            let live = self.players.get(&p.id);
            let status = live.status.lock().unwrap().clone();
            serde_json::json!({
                "id": p.id, "name": p.name, "group": p.group, "outputs": p.outputs,
                "volume": players::volume(&cfg.audio, &p.id),
                "source": live.output.current(),
                "stream": status.stream, "network": status.network, "output_states": status.outputs,
            })
        });
        all.collect::<Vec<_>>().into()
    }
}

/// The status as the audio page reads it: the phones' player and the phones.
fn status_json(app: &App, phones: &Player) -> serde_json::Value {
    let adapter = app.bluetooth.adapter();
    let devices: Vec<_> = app
        .bluetooth
        .phones()
        .into_iter()
        .map(|p| serde_json::json!({ "address": p.address, "name": p.name, "connected": p.connected, "trusted": p.trusted }))
        .collect();
    let mut json = serde_json::to_value(phones.status.lock().unwrap().clone()).unwrap_or_default();
    json["track"] = serde_json::to_value(app.track.lock().unwrap().clone()).unwrap_or_default();
    json["bluez_ok"] = adapter.bluez.into();
    json["adapter_ok"] = adapter.ready.into();
    json["adapter_address"] = adapter.address.into();
    json["devices"] = devices.into();
    json["active_device"] = app.bluetooth.active().into();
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

pub use crate::infrastructure::clock::now;
