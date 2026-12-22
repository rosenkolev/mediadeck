//! Shared state of the gateway.

use crate::application::settings::SettingsService;
use crate::cec::catalog::Model;
use crate::domain::settings::{Settings, TvPort};
use crate::mqtt::peerlink::Event;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, watch, Notify};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warning,
    Info,
}

/// A setup problem: the cause and the fix, shown in the web UI, the log and Home Assistant.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Problem {
    pub id: String,
    pub level: Level,
    pub title: String,
    pub detail: String,
    pub fix: Vec<String>,
}

impl Problem {
    pub fn new(id: &str, level: Level, title: impl Into<String>, detail: impl Into<String>) -> Problem {
        Problem { id: id.into(), level, title: title.into(), detail: detail.into(), fix: Vec::new() }
    }

    pub fn fix(mut self, lines: &[&str]) -> Problem {
        self.fix = lines.iter().map(|s| s.to_string()).collect();
        self
    }
}

/// Another service on the peer channel.
#[derive(Clone, Debug, Serialize)]
pub struct Peer {
    pub info: crate::mqtt::peerlink::Info,
    pub online: bool,
    /// bluetooth-to-speaker's pairing window is open (from its state).
    pub pairing: bool,
}

/// One gateway per HDMI port: its own CEC adapter, catalog, sessions, MQTT entities and data folder.
pub struct App {
    /// The port: `/dev/cec{hdmi}` is HDMI `hdmi + 1`.
    pub hdmi: u32,
    /// The CEC adapter, e.g. /dev/cec0.
    pub device: String,
    pub data_dir: PathBuf,
    pub node: String,
    pub base: String,
    settings: Arc<SettingsService>,
    /// This port in the settings.
    pub key: String,
    pub model: Mutex<Model>,
    pub bus: crate::cec::bus::Bus,
    pub sessions: Mutex<crate::cec::session::Sessions>,
    pub peers: Mutex<BTreeMap<String, Peer>>,
    pub problems: Mutex<Vec<Problem>>,
    /// Bus events, to MQTT, sessions, the web UI and consumers inside the gateway.
    pub events: broadcast::Sender<Event>,
    /// State changed: MQTT and the web UI publish again.
    pub changed: watch::Sender<u64>,
    /// Commands for one device run one at a time.
    device_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub pairing_until: AtomicU64,
    pub pair_request: Notify,
    /// When pairing was asked for (unix seconds): a request that waited while BlueZ was
    /// away is dropped instead of opening the window much later.
    pub pair_asked_at: AtomicU64,
    /// Machine id of the host, from D-Bus: tells which peers run on this host.
    pub host_id: Mutex<String>,
    save_requested: Notify,
    /// One writer of the data files at a time (the saver task and the stop).
    flushing: Mutex<()>,
    /// Publishes to MQTT from outside the MQTT task (pairing through the speaker).
    pub mqtt: Mutex<Option<rumqttc::AsyncClient>>,
    /// The broker ("host:port") while connected.
    pub mqtt_broker: Mutex<Option<String>>,
    /// The port's tasks (CEC, sessions, MQTT and theirs): stopped when it is disabled.
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    /// Set by start(), cleared by stop().
    started: std::sync::atomic::AtomicBool,
    /// Each pairing window gets a number; a newer window or a stop ends the older one.
    pub pair_gen: AtomicU64,
    /// Every port's gateway, set once the web server starts.
    pub board: std::sync::OnceLock<Vec<Arc<App>>>,
    pub published: Mutex<crate::mqtt::cec::Published>,
}

impl App {
    pub fn new(hdmi: u32, device: String, key: String, data_dir: PathBuf, settings: Arc<SettingsService>) -> Arc<App> {
        let fixed_id = std::env::var("GATEWAY_ID").ok().filter(|s| s.chars().count() >= 8 && hdmi == 0);
        let uid = fixed_id.unwrap_or_else(|| load_uid(&data_dir));
        let short: String = uid.chars().take(8).collect();
        let node: String = format!("bt2cec_{short}")
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let mut model = Model::load(&data_dir.join("devices.json"));
        if settings.get().tv_port(&key).audio_system {
            model.devices.insert(crate::cec::catalog::BOARD_AUDIO.into(), crate::cec::catalog::board_audio());
        }
        let sessions = crate::cec::session::Sessions::load(&data_dir.join("sessions.json"));
        Arc::new(App {
            base: format!("bluetooth-to-hdmi-cec/{node}"),
            node,
            settings,
            key,
            model: Mutex::new(model),
            bus: crate::cec::bus::Bus::default(),
            sessions: Mutex::new(sessions),
            peers: Mutex::new(BTreeMap::new()),
            problems: Mutex::new(Vec::new()),
            events: broadcast::channel(256).0,
            changed: watch::channel(0).0,
            device_locks: Mutex::new(HashMap::new()),
            pairing_until: AtomicU64::new(0),
            pair_request: Notify::new(),
            pair_asked_at: AtomicU64::new(0),
            host_id: Mutex::new(String::new()),
            save_requested: Notify::new(),
            flushing: Mutex::new(()),
            mqtt: Mutex::new(None),
            mqtt_broker: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
            started: std::sync::atomic::AtomicBool::new(false),
            pair_gen: AtomicU64::new(0),
            board: std::sync::OnceLock::new(),
            published: Mutex::default(),
            hdmi,
            device,
            data_dir,
        })
    }

    /// Run a task of this port: it stops with the port.
    pub fn spawn<F>(&self, task: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(task).abort_handle();
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|t| !t.is_finished());
        tasks.push(handle);
    }

    /// The port's tasks run.
    pub fn running(&self) -> bool {
        self.started.load(Ordering::Relaxed)
    }

    /// Open the adapter and start the port: CEC, sessions and MQTT.
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::Relaxed) {
            return;
        }
        {
            let mut model = self.model.lock().unwrap();
            if self.port().audio_system {
                model
                    .devices
                    .entry(crate::cec::catalog::BOARD_AUDIO.into())
                    .or_insert_with(crate::cec::catalog::board_audio);
            } else {
                model.devices.remove(crate::cec::catalog::BOARD_AUDIO);
            }
            model.catalog_dirty = true;
        }
        log::info!("HDMI {}: started", self.hdmi + 1);
        self.spawn(crate::cec::bus::run(self.clone()));
        self.spawn(crate::cec::session::run(self.clone()));
        self.spawn(crate::mqtt::cec::run(self.clone()));
    }

    /// Stop the port and close its adapter. `retire`: also remove its Home Assistant entities
    /// and announcement from the broker (the port is disabled).
    pub fn stop(self: &Arc<Self>, retire: bool) {
        self.started.store(false, Ordering::Relaxed);
        for task in self.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
        // Aborted tasks leave no marks: peers are seen again over MQTT, and delayed restores
        // are scheduled again from sessions.json when the port starts.
        self.peers.lock().unwrap().clear();
        self.sessions.lock().unwrap().clear_restoring();
        crate::cec::bus::close(self);
        *self.mqtt.lock().unwrap() = None;
        *self.mqtt_broker.lock().unwrap() = None;
        self.problems.lock().unwrap().retain(|p| p.id == "root" || p.id == "bluetooth" || p.id == "hid");
        log::info!("HDMI {}: stopped", self.hdmi + 1);
        if retire {
            tokio::spawn(crate::mqtt::cec::retire(self.clone()));
        }
        self.notify();
    }

    /// Apply settings that are read when the adapter opens (name on the TV, device type).
    pub fn reopen(self: &Arc<Self>) {
        if self.running() {
            self.stop(false);
            self.start();
        }
    }

    /// Every port's gateway.
    pub fn ports(self: &Arc<Self>) -> Vec<Arc<App>> {
        self.board.get().cloned().unwrap_or_else(|| vec![self.clone()])
    }

    /// The port that gets phone keys: the first one running.
    pub fn keys_port(self: &Arc<Self>) -> Arc<App> {
        let ports = self.ports();
        ports.iter().find(|a| a.running()).unwrap_or(&ports[0]).clone()
    }

    /// A problem of the board (Bluetooth, phone keys): shown on every port.
    pub fn set_board_problem(self: &Arc<Self>, p: Problem) {
        self.ports().iter().for_each(|a| a.set_problem(p.clone()));
    }

    pub fn clear_board_problem(self: &Arc<Self>, id: &str) {
        self.ports().iter().for_each(|a| a.clear_problem(id));
    }

    /// This port's name: the gateway name, plus " HDMI N" when the board has more than one port.
    pub fn name(&self) -> String {
        let name = self.cfg().name.clone();
        if self.hdmi == 0 && self.board.get().is_none_or(|b| b.len() < 2) {
            name
        } else {
            format!("{name} HDMI {}", self.hdmi + 1)
        }
    }

    pub fn cfg(&self) -> Arc<Settings> {
        self.settings.get()
    }

    /// This port's settings.
    pub fn port(&self) -> TvPort {
        self.settings.get().tv_port(&self.key)
    }

    pub fn settings(&self) -> &Arc<SettingsService> {
        &self.settings
    }

    /// Change this port's settings; saved a moment later.
    pub fn update_port(&self, change: impl FnOnce(&mut TvPort)) {
        let key = self.key.clone();
        self.settings.update(|s| change(s.tv.entry(key).or_default()));
    }

    /// Ask the board's pairing task to open the window.
    pub fn ask_pairing(&self) {
        self.pair_asked_at.store(now(), Ordering::Relaxed);
        self.pair_request.notify_one();
    }

    pub fn notify(&self) {
        self.changed.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Send events to everyone listening and save the catalog if it changed.
    pub fn emit(&self, events: Vec<Event>) {
        let dirty = self.model.lock().unwrap().catalog_dirty;
        if events.is_empty() && !dirty {
            return;
        }
        for e in events {
            log::debug!("event {}", serde_json::to_string(&e).unwrap_or_default());
            let _ = self.events.send(e);
        }
        if dirty {
            self.request_save();
        }
        self.notify();
    }

    pub fn device_lock(&self, device: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.device_locks.lock().unwrap().entry(device.to_string()).or_default().clone()
    }

    /// Add or update a setup problem. Logged once, when it appears or changes.
    pub fn set_problem(&self, p: Problem) {
        {
            let mut list = self.problems.lock().unwrap();
            if list.contains(&p) {
                return;
            }
            list.retain(|o| o.id != p.id);
            list.push(p.clone());
            list.sort_by_key(|p| p.level);
        }
        let fix = if p.fix.is_empty() { String::new() } else { format!(" Fix: {}", p.fix.join(" ; ")) };
        match p.level {
            Level::Info => log::info!("{}: {}{fix}", p.title, p.detail),
            _ => log::warn!("{}: {}{fix}", p.title, p.detail),
        }
        self.notify();
    }

    pub fn clear_problem(&self, id: &str) {
        let removed = {
            let mut list = self.problems.lock().unwrap();
            let before = list.len();
            list.retain(|p| p.id != id);
            before != list.len()
        };
        if removed {
            log::info!("solved: {id}");
            self.notify();
        }
    }

    pub fn problems(&self) -> Vec<Problem> {
        self.problems.lock().unwrap().clone()
    }

    pub fn pairing_open(&self) -> bool {
        self.pairing_until.load(Ordering::Relaxed) > now()
    }

    pub fn info(&self) -> crate::mqtt::peerlink::Info {
        let cfg = self.cfg();
        let url = crate::net::local_ip()
            .map(|ip| format!("http://{}/#cec{}", std::net::SocketAddr::new(ip, cfg.web.tv_port), self.hdmi))
            .unwrap_or_default();
        crate::mqtt::peerlink::Info {
            app: "bluetooth-to-hdmi-cec".into(),
            role: crate::mqtt::peerlink::Role::Gateway,
            node: self.node.clone(),
            base: self.base.clone(),
            name: self.name(),
            version: crate::VERSION.into(),
            peer_api: crate::mqtt::peerlink::PEER_API,
            url,
            host: self.host_id.lock().unwrap().clone(),
        }
    }

    /// Writes the catalog and the settings at most every 2 seconds (SD cards wear out).
    pub async fn run_saver(self: Arc<Self>) {
        loop {
            self.save_requested.notified().await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let app = self.clone();
            let _ = tokio::task::spawn_blocking(move || app.flush()).await;
        }
    }

    /// Ask the saver task to write the catalog and the sessions soon.
    pub fn request_save(&self) {
        self.save_requested.notify_one();
    }

    /// Write the catalog and changed sessions. Blocking: run it with `spawn_blocking`.
    /// The locks are held only to copy the data, never while the disk works.
    pub fn flush(&self) {
        let _writer = self.flushing.lock().unwrap();
        let devices = {
            let mut model = self.model.lock().unwrap();
            model.catalog_dirty = false;
            model.to_json()
        };
        crate::infrastructure::files::write_text(&self.data_dir.join("devices.json"), &devices);
        if let Some(sessions) = self.sessions.lock().unwrap().take_json() {
            crate::infrastructure::files::write_text(&self.data_dir.join("sessions.json"), &sessions);
        }
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let model = self.model.lock().unwrap();
        serde_json::json!({
            "info": self.info(),
            "devices": model.catalog().devices,
            "state": model.state(self.bus.is_up()),
            "sessions": self.sessions.lock().unwrap().list(),
            "peers": self.peers.lock().unwrap().values().cloned().collect::<Vec<_>>(),
            "problems": self.problems(),
            "pairing_secs_left": self.pairing_until.load(Ordering::Relaxed).saturating_sub(now()),
        })
    }
}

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
    if let Err(e) = std::fs::write(&path, &uid) {
        log::warn!("cannot save {}: {e}; ids change on every start (set GATEWAY_ID)", path.display());
    }
    uid
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn now_millis() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}
