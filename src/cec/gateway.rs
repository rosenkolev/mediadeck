//! Shared state of the gateway.

use crate::application::problems::Problems;
use crate::application::settings::SettingsService;
use crate::cec::catalog::Model;
use crate::domain::bluetooth::PhoneEvent;
use crate::domain::settings::{Settings, TvPort};
use crate::mqtt::peerlink::Event;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch, Notify};

pub use crate::domain::problems::{Level, Problem};

/// Longest name a user gives a device.
const DEVICE_NAME_CHARS: usize = 40;
/// Problems of the whole board: they stay when a port stops.
const BOARD_PROBLEMS: [&str; 3] = ["root", "bluetooth", "hid"];

/// Another service on the peer channel.
#[derive(Clone, Debug, Serialize)]
pub struct Peer {
    pub info: crate::mqtt::peerlink::Info,
    pub online: bool,
}

/// One gateway per HDMI port: its own CEC adapter, catalog, sessions, MQTT entities and data folder.
pub struct App {
    /// The port: `/dev/cec{hdmi}` is HDMI `hdmi + 1`.
    pub(in crate::cec) hdmi: u32,
    /// The CEC adapter, e.g. /dev/cec0.
    pub(in crate::cec) device: String,
    /// Opens the adapter: the kernel's, or a fake in tests.
    pub(in crate::cec) devices: Arc<dyn crate::cec::device::CecDevices>,
    pub(in crate::cec) data_dir: PathBuf,
    pub(in crate::cec) node: String,
    pub(in crate::cec) base: String,
    settings: Arc<SettingsService>,
    /// This port in the settings.
    pub(in crate::cec) key: String,
    pub(in crate::cec) model: Mutex<Model>,
    pub(in crate::cec) bus: crate::cec::bus::Bus,
    pub(in crate::cec) sessions: Mutex<crate::cec::session::Sessions>,
    pub(in crate::cec) peers: Mutex<BTreeMap<String, Peer>>,
    problems: Problems,
    /// Bus events, to MQTT, sessions, the web UI and consumers inside the gateway.
    pub(in crate::cec) events: broadcast::Sender<Event>,
    /// State changed: MQTT and the web UI publish again.
    pub(in crate::cec) changed: watch::Sender<u64>,
    /// Commands for one device run one at a time.
    device_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    save_requested: Notify,
    /// One writer of the data files at a time (the saver task and the stop).
    flushing: Mutex<()>,
    /// What the MQTT side keeps for this port.
    mqtt: crate::mqtt::cec::PortMqtt,
    /// The port's tasks (CEC, sessions, MQTT and theirs): stopped when it is disabled.
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    /// Set by start(), cleared by stop().
    started: std::sync::atomic::AtomicBool,
    /// Every port's gateway, set once the web server starts.
    pub(in crate::cec) board: std::sync::OnceLock<Vec<Arc<App>>>,
    /// Device events: the port opens its adapter again as soon as it comes back.
    pub(in crate::cec) discovery: std::sync::OnceLock<Arc<crate::application::discovery::Discovery>>,
}

impl App {
    pub fn new(
        hdmi: u32,
        device: String,
        key: String,
        data_dir: PathBuf,
        settings: Arc<SettingsService>,
        devices: Arc<dyn crate::cec::device::CecDevices>,
    ) -> Arc<App> {
        let fixed_id = std::env::var("GATEWAY_ID").ok().filter(|s| s.chars().count() >= 8 && hdmi == 0);
        let uid = fixed_id.unwrap_or_else(|| load_uid(&data_dir));
        let short: String = uid.chars().take(8).collect();
        let node: String = format!("mediadeck_tv_{short}")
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
            base: format!("mediadeck/{node}"),
            node,
            settings,
            key,
            model: Mutex::new(model),
            bus: crate::cec::bus::Bus::default(),
            sessions: Mutex::new(sessions),
            peers: Mutex::new(BTreeMap::new()),
            problems: Problems::default(),
            events: broadcast::channel(256).0,
            changed: watch::channel(0).0,
            device_locks: Mutex::new(HashMap::new()),
            save_requested: Notify::new(),
            flushing: Mutex::new(()),
            mqtt: Default::default(),
            tasks: Mutex::new(Vec::new()),
            started: std::sync::atomic::AtomicBool::new(false),
            board: std::sync::OnceLock::new(),
            discovery: std::sync::OnceLock::new(),
            hdmi,
            device,
            devices,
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

    /// Hear when adapters come and go.
    pub fn watch_devices(&self, discovery: Arc<crate::application::discovery::Discovery>) {
        let _ = self.discovery.set(discovery);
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
        crate::mqtt::cec::leave(self);
        self.problems.retain(|p| BOARD_PROBLEMS.contains(&p.id.as_str()));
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

    // ---------------------------------------------------------------- the handle
    // What the other modules (web, MQTT, phone keys, start-up) use; the fields stay inside cec.

    /// The board's MQTT connection and every port's gateway, once at start.
    pub fn connect(&self, hub: crate::mqtt::hub::Hub, board: Vec<Arc<App>>) {
        self.mqtt.connect(hub);
        let _ = self.board.set(board);
    }

    /// The port: `/dev/cec{hdmi}` is HDMI `hdmi + 1`.
    pub fn hdmi(&self) -> u32 {
        self.hdmi
    }

    /// The adapter, such as /dev/cec0.
    pub fn device(&self) -> &str {
        &self.device
    }

    /// This port in the settings.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The port's id on the peer channel and in Home Assistant.
    pub fn node(&self) -> &str {
        &self.node
    }

    /// The root of the port's MQTT topics.
    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn mqtt(&self) -> &crate::mqtt::cec::PortMqtt {
        &self.mqtt
    }

    /// Ticks on every change of what the port shows.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// The adapter is open and the TV connected.
    pub fn bus_up(&self) -> bool {
        self.bus.is_up()
    }

    /// The devices and their state, as the peer channel and the web page show them.
    pub fn state(&self) -> crate::mqtt::peerlink::State {
        self.model.lock().unwrap().state(self.bus.is_up())
    }

    /// The devices the user did not turn off.
    pub fn catalog(&self) -> crate::mqtt::peerlink::Devices {
        let catalog = self.model.lock().unwrap().catalog();
        self.shown(catalog).0
    }

    /// The catalog split in the devices shown and those the user turned off.
    pub fn shown(
        &self,
        mut catalog: crate::mqtt::peerlink::Devices,
    ) -> (crate::mqtt::peerlink::Devices, Vec<crate::mqtt::peerlink::Device>) {
        let port = self.port();
        let (off, on) = catalog.devices.into_iter().partition(|d| port.disabled(&d.id));
        catalog.devices = on;
        (catalog, off)
    }

    /// The name of the port's TV, else of another device on it.
    pub fn tv_name(&self) -> Option<String> {
        let model = self.model.lock().unwrap();
        let other = model.devices.values().find(|d| d.id != crate::cec::catalog::BOARD_AUDIO);
        model.devices.get("tv").or(other).map(|d| d.name().to_string())
    }

    /// Names, key buttons or settings changed: publish the catalog and save it.
    pub fn catalog_changed(&self) {
        self.model.lock().unwrap().catalog_dirty = true;
        self.emit(Vec::new());
    }

    pub fn has_device(&self, id: &str) -> bool {
        self.model.lock().unwrap().devices.contains_key(id)
    }

    /// Give a device a name of the user's; false when there is no such device.
    pub fn rename_device(&self, id: &str, name: &str) -> bool {
        {
            let mut model = self.model.lock().unwrap();
            let Some(dev) = model.devices.get_mut(id) else { return false };
            dev.user_name = name.trim().chars().take(DEVICE_NAME_CHARS).collect();
            model.catalog_dirty = true;
        }
        self.emit(Vec::new());
        true
    }

    /// Forget a device until it is seen again; what it was, if there was one.
    pub fn forget_device(&self, id: &str) -> Option<crate::mqtt::peerlink::Device> {
        let mut model = self.model.lock().unwrap();
        let catalog = model.catalog();
        model.devices.remove(id).and_then(|_| catalog.devices.into_iter().find(|d| d.id == id))
    }

    /// Where phone keys go: volume keys to the receiver (or the TV), the others to `target`
    /// ("source": the device that is the active source, else the TV).
    pub fn key_targets(&self, target: &str) -> (&'static str, String) {
        let model = self.model.lock().unwrap();
        let volume = if model.devices.contains_key("audio") { "audio" } else { "tv" };
        let other = match target {
            "source" => model
                .source
                .and_then(|p| model.devices.values().find(|d| d.phys == Some(p) && d.live.la.is_some()))
                .map(|d| d.id.clone())
                .unwrap_or_else(|| "tv".into()),
            other => other.to_string(),
        };
        (volume, other)
    }

    /// Other services on the peer channel.
    pub fn peers(&self) -> Vec<Peer> {
        self.peers.lock().unwrap().values().cloned().collect()
    }

    pub fn peer(&self, node: &str) -> Option<Peer> {
        self.peers.lock().unwrap().get(node).cloned()
    }

    /// A peer announced itself (again).
    pub fn set_peer(&self, peer: Peer) {
        self.peers.lock().unwrap().insert(peer.info.node.clone(), peer);
        self.notify();
    }

    pub fn forget_peer(&self, node: &str) {
        self.peers.lock().unwrap().remove(node);
        self.notify();
    }

    /// The peer whose topics are under `base`.
    pub fn peer_at(&self, base: &str) -> Option<String> {
        self.peers.lock().unwrap().values().find(|p| p.info.base == base).map(|p| p.info.node.clone())
    }

    pub fn set_peer_online(&self, node: &str, online: bool) {
        if let Some(p) = self.peers.lock().unwrap().get_mut(node) {
            p.online = online;
        }
        self.notify();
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

    pub fn info(&self) -> crate::mqtt::peerlink::Info {
        let cfg = self.cfg();
        let url = crate::net::local_ip()
            .map(|ip| format!("http://{}/tv/#cec{}", std::net::SocketAddr::new(ip, cfg.web.port), self.hdmi))
            .unwrap_or_default();
        crate::mqtt::peerlink::Info {
            app: "mediadeck-tv".into(),
            role: crate::mqtt::peerlink::Role::Gateway,
            node: self.node.clone(),
            base: self.base.clone(),
            name: self.name(),
            version: crate::VERSION.into(),
            peer_api: crate::mqtt::peerlink::PEER_API,
            url,
            host: String::new(),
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
        let (shown, disabled) = self.shown(model.catalog());
        serde_json::json!({
            "info": self.info(),
            "devices": shown.devices,
            "disabled": disabled,
            "state": model.state(self.bus.is_up()),
            "sessions": self.sessions.lock().unwrap().list(),
            "peers": self.peers.lock().unwrap().values().cloned().collect::<Vec<_>>(),
            "problems": self.problems(),
        })
    }
}

/// Phones connecting and disconnecting, as `phone` events of the port that gets the keys.
pub async fn report_phones(main: Arc<App>, mut events: tokio::sync::broadcast::Receiver<PhoneEvent>) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        let (phone, connected) = match events.recv().await {
            Ok(PhoneEvent::Connected(p)) => (p, true),
            Ok(PhoneEvent::Disconnected(p)) => (p, false),
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        if !phone.is_phone {
            continue;
        }
        log::info!("phone \"{}\" {}", phone.name, if connected { "connected" } else { "disconnected" });
        let value = serde_json::json!({ "phone": phone.name, "connected": connected });
        let event = crate::mqtt::peerlink::Event { kind: "phone".into(), value: Some(value), ..Default::default() };
        main.keys_port().emit(vec![event]);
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

pub use crate::infrastructure::clock::{now, now_millis};
