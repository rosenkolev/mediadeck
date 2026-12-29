//! The BlueZ session: A2DP sink endpoint, pairing agent, pairing window, AVRCP, and the list
//! of paired phones. The only client of BlueZ; others use the `Bluetooth` handle.
//!
//! Uses only a unique bus name (no well-known name), so no host D-Bus policy file is needed.

use crate::application::bluetooth::{Adapter, Bluetooth, Command};
use crate::application::phone_audio::PhoneAudio;
use crate::application::settings::SettingsService;
use crate::domain::bluetooth::{from_avrcp, is_phone, to_avrcp, Connections, PairingWindow, Phone, QuickDrops};
use crate::domain::playback::{Source, Track};
use crate::domain::problems::{other_sink, Level, Problem};
use crate::infrastructure::clock::now;
use futures_util::StreamExt;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use zbus::message::Type as MsgType;
use zbus::{Connection, MatchRule, Message, MessageStream};
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

const BLUEZ: &str = "org.bluez";
const A2DP_SINK_UUID: &str = "0000110b-0000-1000-8000-00805f9b34fb";
const ENDPOINT_PATH: &str = "/io/mediadeck/sbc_sink";
const AGENT_PATH: &str = "/io/mediadeck/agent";
/// UUID prefix of the HID profile: the phone pairs as a keyboard.
const HID_UUID_PREFIX: &str = "00001124-";
const IF_ADAPTER: &str = "org.bluez.Adapter1";
const IF_DEVICE: &str = "org.bluez.Device1";
const IF_TRANSPORT: &str = "org.bluez.MediaTransport1";
const IF_PLAYER: &str = "org.bluez.MediaPlayer1";

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;

// ---------------------------------------------------------------- endpoint

enum EpEvent {
    SetConfiguration { transport: String, device: String },
    ClearConfiguration { transport: String },
    Release,
}

struct Endpoint {
    tx: mpsc::UnboundedSender<EpEvent>,
    max_bitpool: u8,
}

#[zbus::interface(name = "org.bluez.MediaEndpoint1")]
impl Endpoint {
    async fn set_configuration(&self, transport: OwnedObjectPath, properties: HashMap<String, OwnedVariant>) {
        let device = properties.get("Device").and_then(v_str).unwrap_or_default();
        let _ = self.tx.send(EpEvent::SetConfiguration { transport: transport.to_string(), device });
    }

    async fn select_configuration(&self, capabilities: Vec<u8>) -> zbus::fdo::Result<Vec<u8>> {
        select_sbc(&capabilities, self.max_bitpool)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("unsupported SBC capabilities".into()))
    }

    async fn clear_configuration(&self, transport: OwnedObjectPath) {
        let _ = self.tx.send(EpEvent::ClearConfiguration { transport: transport.to_string() });
    }

    async fn release(&self) {
        let _ = self.tx.send(EpEvent::Release);
    }
}

/// SBC capabilities we accept as a sink. The bitpool cap limits radio airtime.
fn sbc_capabilities(max_bitpool: u8) -> Vec<u8> {
    // byte0: 16/32/44.1/48 kHz | mono/dual/stereo/joint
    // byte1: blocks 4/8/12/16 | subbands 4/8 | SNR/loudness
    vec![0xff, 0xff, 2, max_bitpool]
}

fn select_sbc(caps: &[u8], max_bitpool: u8) -> Option<Vec<u8>> {
    if caps.len() < 4 {
        return None;
    }
    let pick = |bits: u8, prefs: &[u8]| prefs.iter().copied().find(|p| bits & p != 0);
    let freq = pick(caps[0] & 0xf0, &[0x20, 0x10, 0x40, 0x80])?; // 44.1k, 48k, 32k, 16k
    let mode = pick(caps[0] & 0x0f, &[0x01, 0x02, 0x04, 0x08])?; // joint, stereo, dual, mono
    let blocks = pick(caps[1] & 0xf0, &[0x10, 0x20, 0x40, 0x80])?; // 16, 12, 8, 4
    let subbands = pick(caps[1] & 0x0c, &[0x04, 0x08])?; // 8, 4
    let alloc = pick(caps[1] & 0x03, &[0x01, 0x02])?; // loudness, SNR
    let min_bp = caps[2].max(2);
    let max_bp = caps[3].min(max_bitpool).max(min_bp);
    Some(vec![freq | mode, blocks | subbands | alloc, min_bp, max_bp])
}

// ---------------------------------------------------------------- agent

/// Become the default pairing agent. BlueZ keeps the agent that had the role right behind us.
async fn request_default_agent(conn: &Connection) -> bool {
    let Ok(path) = ObjectPath::try_from(AGENT_PATH) else { return false };
    match call(conn, "/org/bluez", "org.bluez.AgentManager1", "RequestDefaultAgent", &(path,)).await {
        Ok(_) => true,
        Err(e) => {
            log::warn!("could not become default agent: {e}");
            false
        }
    }
}

/// Stop being the default pairing agent: BlueZ gives the role back to the agent that had it
/// before, or to us again when there is none. Our agent stays registered for our own phones.
async fn give_back_default_agent(conn: &Connection) {
    let Ok(path) = ObjectPath::try_from(AGENT_PATH) else { return };
    let manager = "org.bluez.AgentManager1";
    if let Err(e) = call(conn, "/org/bluez", manager, "UnregisterAgent", &(path.clone(),)).await {
        log::warn!("pairing agent: {e}");
        return;
    }
    if let Err(e) = call(conn, "/org/bluez", manager, "RegisterAgent", &(path, "NoInputNoOutput")).await {
        log::warn!("pairing agent: {e}");
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

struct Agent {
    bluetooth: Arc<Bluetooth>,
}

impl Agent {
    fn allow_pairing(&self, device: &ObjectPath<'_>) -> Result<(), AgentError> {
        if self.bluetooth.pairing_open(now()) {
            log::info!("pairing accepted: {}", addr_of(device.as_str()));
            Ok(())
        } else {
            log::info!("pairing rejected (window closed): {}", addr_of(device.as_str()));
            Err(AgentError::Rejected("pairing window closed".into()))
        }
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn release(&self) {}

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentError> {
        self.allow_pairing(&device)?;
        Ok("0000".into())
    }

    async fn display_pin_code(&self, device: ObjectPath<'_>, _pincode: String) -> Result<(), AgentError> {
        self.allow_pairing(&device)
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentError> {
        self.allow_pairing(&device)?;
        Ok(0)
    }

    async fn display_passkey(&self, _device: ObjectPath<'_>, _passkey: u32, _entered: u16) {}

    async fn request_confirmation(&self, device: ObjectPath<'_>, _passkey: u32) -> Result<(), AgentError> {
        self.allow_pairing(&device)
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentError> {
        self.allow_pairing(&device)
    }

    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        _uuid: String,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(), AgentError> {
        let paired =
            get_prop(conn, device.as_str(), IF_DEVICE, "Paired").await.ok().and_then(|v| v_bool(&v)).unwrap_or(false);
        if paired || self.bluetooth.pairing_open(now()) {
            Ok(())
        } else {
            Err(AgentError::Rejected("unknown device".into()))
        }
    }

    async fn cancel(&self) {}
}

// ---------------------------------------------------------------- task

/// What the session works with.
#[derive(Clone)]
pub struct Parts {
    pub audio: Arc<dyn PhoneAudio>,
    pub settings: Arc<SettingsService>,
    pub bluetooth: Arc<Bluetooth>,
    /// Remembers the last phone that played, to connect it again at start.
    pub last_phone_file: PathBuf,
}

pub async fn run(parts: Parts, mut rx: mpsc::UnboundedReceiver<Command>) {
    let mut first = true;
    let mut last_error = String::new();
    let audio = &parts.audio;
    loop {
        match session(&parts, &mut rx, first).await {
            Ok(()) => {
                log::warn!("bluez went away, reconnecting");
                last_error.clear();
                audio.check_setup(); // explain what is wrong right away
            }
            Err(e) => {
                if is_access_denied(&e) {
                    audio.report(
                        Problem::new(
                            "bluez_denied",
                            Level::Error,
                            "BlueZ refuses this app",
                            format!(
                                "The host's D-Bus policy does not let user {} use Bluetooth.",
                                unsafe { libc::geteuid() }
                            ),
                        )
                        .fix(&[
                            "echo '<busconfig><policy user=\"1000\"><allow send_destination=\"org.bluez\"/></policy></busconfig>' | sudo tee /etc/dbus-1/system.d/mediadeck.conf",
                            "sudo systemctl reload dbus",
                        ])
                        .help("runs-as-root"),
                    );
                }
                // The checks explain a missing BlueZ; repeat the same error only in the debug log.
                let text = e.to_string();
                if text != last_error {
                    log::warn!("bluez session error: {text}");
                    last_error = text;
                    audio.check_setup();
                } else {
                    log::debug!("bluez session error: {text}");
                }
            }
        }
        first = false;
        parts.bluetooth.set_adapter(Adapter::default());
        audio.stop_phones();
        // Drain commands that make no sense without BlueZ.
        while rx.try_recv().is_ok() {}
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

struct Transport {
    device: String,
    stop: Option<Arc<AtomicBool>>,
}

struct Session<'a> {
    audio: &'a Arc<dyn PhoneAudio>,
    settings: &'a Arc<SettingsService>,
    bluetooth: &'a Arc<Bluetooth>,
    last_phone_file: &'a Path,
    conn: Connection,
    adapter: String,
    transports: HashMap<String, Transport>,
    pairing_was_open: bool,
    quick_drops: QuickDrops,
    connections: Connections,
    /// Addresses of paired devices.
    known: std::collections::HashSet<String>,
    /// A2DP sink transports that just appeared, to tell ours from another program's.
    new_transports: Vec<(String, std::time::Instant)>,
    /// Set when BlueZ dropped our registrations: the adapter was removed and added again
    /// (a controller reset, or Home Assistant recovering its Bluetooth adapter) or BlueZ
    /// released the endpoint. The session then starts over and registers again.
    restart: Option<&'static str>,
    /// "auto": we asked to be the default pairing agent for the open pairing window.
    default_agent_borrowed: bool,
}

async fn session(parts: &Parts, rx: &mut mpsc::UnboundedReceiver<Command>, first: bool) -> zbus::Result<()> {
    let Parts { audio, settings, bluetooth, last_phone_file } = parts;
    let cfg = settings.get();
    let conn = Connection::system().await?;
    let adapter = format!("/org/bluez/{}", cfg.bluetooth.adapter);

    let rule = MatchRule::builder().msg_type(MsgType::Signal).sender(BLUEZ).build()?;
    let mut bluez_signals = MessageStream::for_match_rule(rule, &conn, NonZeroUsize::new(256)).await?;
    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .add_arg(BLUEZ)
        .build()?;
    let mut owner_signals = MessageStream::for_match_rule(rule, &conn, NonZeroUsize::new(16)).await?;

    let objects = managed_objects(&conn).await?;
    audio.solve("bluez_denied");
    audio.solve("bluez");
    if !objects.iter().any(|(p, i)| p.as_str() == adapter && i.contains_key(IF_ADAPTER)) {
        let others: Vec<String> = objects
            .iter()
            .filter(|(_, i)| i.contains_key(IF_ADAPTER))
            .filter_map(|(p, _)| p.as_str().rsplit('/').next().map(str::to_string))
            .collect();
        let p = if others.is_empty() {
            Problem::new(
                "adapter",
                Level::Error,
                "No Bluetooth adapter",
                "BlueZ runs, but the host has no Bluetooth adapter, or it is switched off by rfkill.",
            )
            .fix(&[
                "rfkill list bluetooth   # \"Soft blocked: yes\"?",
                "sudo rfkill unblock bluetooth",
                "# no adapter at all: plug in a USB Bluetooth adapter",
            ])
        } else {
            Problem::new(
                "adapter",
                Level::Error,
                format!("Bluetooth adapter {} not found", cfg.bluetooth.adapter),
                format!("The host has {}.", others.join(", ")),
            )
            .fix_owned(vec![format!("# set BT_ADAPTER={} (or bluetooth.adapter in settings.json)", others[0])])
        };
        audio.report(p.help("bluez-not-reachable-or-no-adapter"));
        bluetooth.set_adapter(Adapter { bluez: true, ..Default::default() });
        return Err(zbus::Error::Failure(format!("adapter {adapter} not found")));
    }

    // The adapter's power is the host's (ADR 0005): an adapter that is off is reported, and
    // phones connect once something on the host switches it on.
    let powered = get_prop(&conn, &adapter, IF_ADAPTER, "Powered").await.ok().and_then(|v| v_bool(&v));
    if powered == Some(false) {
        audio.report(switched_off());
    } else {
        audio.solve("adapter");
    }
    let discovering = get_prop(&conn, &adapter, IF_ADAPTER, "Discovering").await.ok().and_then(|v| v_bool(&v));
    scanning(audio.as_ref(), discovering == Some(true));
    // The Bluetooth name belongs to the adapter (BlueZ keeps it); the app only shows it and
    // changes it when asked.
    if let Some(alias) = get_prop(&conn, &adapter, IF_ADAPTER, "Alias").await.ok().and_then(|v| v_str(&v)) {
        set_name(settings, bluetooth, alias);
    }
    let address =
        get_prop(&conn, &adapter, IF_ADAPTER, "Address").await.ok().and_then(|v| v_str(&v)).unwrap_or_default();

    // A2DP sink endpoint.
    let (ep_tx, mut ep_rx) = mpsc::unbounded_channel();
    conn.object_server().at(ENDPOINT_PATH, Endpoint { tx: ep_tx, max_bitpool: cfg.bluetooth.max_bitpool }).await?;
    let mut props: HashMap<&str, Variant> = HashMap::new();
    props.insert("UUID", Variant::from(A2DP_SINK_UUID));
    props.insert("Codec", Variant::U8(0)); // SBC
    props.insert("Capabilities", Variant::from(sbc_capabilities(cfg.bluetooth.max_bitpool)));
    // Phones may ask how late the sound plays, and hold their video back to match.
    props.insert("DelayReporting", Variant::Bool(true));
    call(&conn, &adapter, "org.bluez.Media1", "RegisterEndpoint", &(ObjectPath::try_from(ENDPOINT_PATH)?, props))
        .await?;

    // Pairing agent.
    conn.object_server().at(AGENT_PATH, Agent { bluetooth: bluetooth.clone() }).await?;
    let agent_path = ObjectPath::try_from(AGENT_PATH)?;
    call(&conn, "/org/bluez", "org.bluez.AgentManager1", "RegisterAgent", &(agent_path.clone(), "NoInputNoOutput"))
        .await?;
    // BlueZ makes the first agent registered the default one. "default" takes the role from any
    // other program; "auto" takes it only while the pairing window is open (ADR 0005), and
    // "passive" never does.
    if cfg.bluetooth.agent == "default" {
        request_default_agent(&conn).await;
    }

    log::info!("bluez ready: adapter {adapter} ({address}), name \"{}\"", settings.get().name);
    bluetooth.set_adapter(Adapter { bluez: true, ready: true, address });

    let mut sess = Session {
        audio,
        settings,
        bluetooth,
        last_phone_file,
        conn: conn.clone(),
        adapter,
        transports: HashMap::new(),
        pairing_was_open: false,
        quick_drops: QuickDrops::default(),
        connections: Connections::default(),
        known: Default::default(),
        new_transports: Vec::new(),
        restart: None,
        default_agent_borrowed: false,
    };
    sess.refresh_devices().await;
    sess.connections.set(bluetooth.phones().into_iter().filter(|p| p.connected).map(|p| p.address).collect());

    if first && cfg.bluetooth.reconnect_on_start {
        if let Ok(addr) = std::fs::read_to_string(last_phone_file) {
            let path = sess.device_path(addr.trim());
            let conn = conn.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Err(e) = call(&conn, &path, IF_DEVICE, "Connect", &()).await {
                    log::info!("reconnect to last phone failed: {e}");
                }
            });
        }
    }

    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            msg = bluez_signals.next() => match msg {
                Some(Ok(msg)) => sess.on_signal(&msg).await,
                Some(Err(_)) => {}
                // The D-Bus connection is gone: start a new session.
                None => return Err(zbus::Error::Failure("D-Bus connection closed".into())),
            },
            msg = owner_signals.next() => match msg {
                Some(Ok(msg)) => {
                    if let Ok((_, _, new)) = msg.body().deserialize::<(String, String, String)>() {
                        if new.is_empty() { return Ok(()); }
                    }
                }
                Some(Err(_)) => {}
                None => return Err(zbus::Error::Failure("D-Bus connection closed".into())),
            },
            Some(ev) = ep_rx.recv() => sess.on_endpoint(ev).await,
            Some(cmd) = rx.recv() => sess.on_cmd(cmd).await,
            _ = tick.tick() => sess.on_tick().await,
        }
        if let Some(why) = sess.restart.take() {
            log::warn!("bluez: {why}; registering again");
            return Ok(());
        }
    }
}

/// The adapter's name, as the speaker's name (Home Assistant, DLNA, the web UI).
pub(crate) fn set_name(settings: &SettingsService, bluetooth: &Bluetooth, alias: String) {
    if alias.is_empty() || settings.get().name == alias {
        return;
    }
    settings.update(|s| s.name = alias);
    bluetooth.notify();
}

impl Session<'_> {
    fn device_path(&self, addr: &str) -> String {
        format!("{}/dev_{}", self.adapter, addr.replace(':', "_"))
    }

    async fn refresh_devices(&mut self) {
        let Ok(objects) = managed_objects(&self.conn).await else { return };
        let prefix = format!("{}/", self.adapter);
        let phones: Vec<Phone> = objects
            .iter()
            .filter(|(p, _)| p.as_str().starts_with(&prefix))
            .filter_map(|(_, ifs)| ifs.get(IF_DEVICE))
            .filter(|d| d.get("Paired").and_then(v_bool).unwrap_or(false))
            .map(phone_of)
            .collect();
        self.known = phones.iter().map(|p| p.address.clone()).collect();
        self.bluetooth.set_phones(phones);
    }

    /// Signals about a device that is not ours (BLE sensors seen by Home Assistant's scanner
    /// change RSSI many times a second) are skipped before their body is decoded.
    fn is_ours(&self, path: &str) -> bool {
        if !path.contains("/dev_") {
            return true; // adapter, BlueZ root
        }
        let addr = addr_of(path);
        self.bluetooth.pairing_open(now())
            || self.known.contains(&addr)
            || self.transports.values().any(|t| t.device == path)
    }

    async fn on_signal(&mut self, msg: &Message) {
        let hdr = msg.header();
        let (Some(member), Some(path)) = (hdr.member(), hdr.path()) else { return };
        let path = path.as_str().to_string();
        match member.as_str() {
            "PropertiesChanged" if !self.is_ours(&path) => {}
            "PropertiesChanged" => {
                let Ok((iface, changed, _)) =
                    msg.body().deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
                else {
                    return;
                };
                match iface.as_str() {
                    IF_TRANSPORT => {
                        if let Some(state) = changed.get("State").and_then(v_str) {
                            self.on_transport_state(&path, &state).await;
                        }
                        if let Some(v) = changed.get("Volume").and_then(v_u16) {
                            self.audio.set_volume_from_phone(from_avrcp(v));
                        }
                    }
                    IF_DEVICE => {
                        if changed.get("Paired").and_then(v_bool) == Some(true) {
                            log::info!("paired: {}", addr_of(&path));
                            let _ = set_prop(&self.conn, &path, IF_DEVICE, "Trusted", Variant::Bool(true)).await;
                            self.close_pairing().await; // one new phone per window
                        }
                        match changed.get("Connected").and_then(v_bool) {
                            Some(true) => {
                                self.quick_drops.connected(&addr_of(&path), std::time::Instant::now());
                                self.on_device_connected(addr_of(&path)).await
                            }
                            Some(false) => {
                                let addr = addr_of(&path);
                                self.on_quick_drop(&addr).await;
                                self.connections.on_disconnected(&addr);
                                let was_active = self.bluetooth.active().as_deref() == Some(addr.as_str());
                                if was_active && self.audio.playing() != Source::Bluetooth {
                                    self.bluetooth.set_active(None);
                                    self.audio.set_track(Track::default());
                                }
                            }
                            None => {}
                        }
                        if DEVICE_LIST_KEYS.iter().any(|k| changed.contains_key(*k)) {
                            self.refresh_devices().await;
                        }
                    }
                    IF_PLAYER => {
                        let mut track = self.audio.track();
                        if let Some(st) = changed.get("Status").and_then(v_str) {
                            track.status = st;
                        }
                        if let Some(t) = changed.get("Track") {
                            let t = v_dict(t);
                            track.title = t.get("Title").cloned().unwrap_or_default();
                            track.artist = t.get("Artist").cloned().unwrap_or_default();
                            track.album = t.get("Album").cloned().unwrap_or_default();
                        }
                        self.audio.set_track(track);
                    }
                    IF_ADAPTER => {
                        // Renamed here or on the host.
                        if let Some(alias) = changed.get("Alias").and_then(v_str) {
                            set_name(self.settings, self.bluetooth, alias);
                        }
                        // Off while the pairing window opens: our own restart of the adapter.
                        let pairing = self.bluetooth.pairing_open(now());
                        if changed.get("Powered").and_then(v_bool) == Some(false) && !pairing {
                            self.audio.report(switched_off());
                        } else if changed.get("Powered").and_then(v_bool) == Some(true) {
                            self.audio.solve("adapter");
                        }
                        if let Some(on) = changed.get("Discovering").and_then(v_bool) {
                            scanning(self.audio.as_ref(), on);
                        }
                    }
                    _ => {}
                }
            }
            // Only paired devices matter; BLE devices come and go all the time.
            "InterfacesAdded" => {
                type Added = (OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>);
                let Ok((obj, ifaces)) = msg.body().deserialize::<Added>() else { return };
                if obj.as_str() == self.adapter && ifaces.contains_key(IF_ADAPTER) {
                    self.restart = Some("the Bluetooth adapter was added again");
                    return;
                }
                // An A2DP sink stream. Ours gets SetConfiguration right after; if not, another
                // program on the host took it (checked in on_tick).
                if ifaces.get(IF_TRANSPORT).and_then(|t| t.get("UUID")).and_then(v_str).as_deref()
                    == Some(A2DP_SINK_UUID)
                {
                    self.new_transports.push((obj.to_string(), std::time::Instant::now()));
                }
                let paired = ifaces.get(IF_DEVICE).and_then(|d| d.get("Paired")).and_then(v_bool).unwrap_or(false);
                if paired || self.known.contains(&addr_of(obj.as_str())) {
                    self.refresh_devices().await;
                }
            }
            "InterfacesRemoved" => {
                let Ok((obj, ifaces)) = msg.body().deserialize::<(OwnedObjectPath, Vec<String>)>() else { return };
                if obj.as_str() == self.adapter && ifaces.iter().any(|i| i == IF_ADAPTER) {
                    self.restart = Some("the Bluetooth adapter was removed");
                    return;
                }
                if self.known.contains(&addr_of(obj.as_str())) {
                    self.refresh_devices().await;
                }
            }
            _ => {}
        }
    }

    async fn on_endpoint(&mut self, ev: EpEvent) {
        match ev {
            EpEvent::SetConfiguration { transport, device } => {
                log::info!("transport configured: {transport}");
                self.audio.solve("other_sink_stream");
                self.transports.insert(transport.clone(), Transport { device, stop: None });
                // The state may already be pending.
                if let Ok(v) = get_prop(&self.conn, &transport, IF_TRANSPORT, "State").await {
                    if let Some(state) = v_str(&v) {
                        self.on_transport_state(&transport, &state).await;
                    }
                }
                // Tell the phone our volume.
                let vol = to_avrcp(self.audio.volume());
                let _ = set_prop(&self.conn, &transport, IF_TRANSPORT, "Volume", Variant::U16(vol)).await;
            }
            EpEvent::ClearConfiguration { transport } => {
                if let Some(t) = self.transports.remove(&transport) {
                    if let Some(stop) = t.stop {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
            }
            EpEvent::Release => {
                for t in self.transports.values() {
                    if let Some(stop) = &t.stop {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                self.transports.clear();
                self.restart = Some("BlueZ released the audio endpoint");
            }
        }
    }

    async fn on_transport_state(&mut self, path: &str, state: &str) {
        let Some(t) = self.transports.get(path) else { return };
        let running = t.stop.as_ref().map(|s| !s.load(Ordering::Relaxed)).unwrap_or(false);
        let addr = addr_of(&t.device);
        match state {
            "pending" | "active" if !running => {
                // A device we just switched away from may not take the speaker straight back
                // (phones that ignore AVRCP pause would otherwise ping-pong).
                if !self.connections.may_take_over(&addr, std::time::Instant::now()) {
                    log::info!("{addr} wants to stream again right after a switch; ignored");
                    return;
                }
                let method = if state == "pending" { "TryAcquire" } else { "Acquire" };
                let reply = call(&self.conn, path, IF_TRANSPORT, method, &()).await;
                let reply = match reply {
                    Ok(r) => r,
                    Err(e) => {
                        log::warn!("{method} failed on {path}: {e}");
                        return;
                    }
                };
                let Ok((fd, read_mtu, _write_mtu)) = reply.body().deserialize::<(zbus::OwnedFd, u16, u16)>() else {
                    log::warn!("bad Acquire reply");
                    return;
                };
                let (stop, prev) = self.audio.play(&addr, fd.into(), read_mtu as usize);
                // In tenths of a millisecond. Phones that don't ask, and older BlueZ, refuse it.
                let delay = (self.audio.delay_ms() * 10).min(u32::from(u16::MAX)) as u16;
                if let Err(e) = set_prop(&self.conn, path, IF_TRANSPORT, "Delay", Variant::U16(delay)).await {
                    log::debug!("{addr} takes no delay report: {e}");
                }
                if let Some(t) = self.transports.get_mut(path) {
                    t.stop = Some(stop);
                }
                if let Some(p) = prev {
                    match (p.source, p.device) {
                        (Source::Bluetooth, Some(old)) if old != addr => {
                            log::info!("switching from {old} to {addr}");
                            self.connections.switched(&old, &addr, std::time::Instant::now());
                            self.preempt(&old).await;
                        }
                        (src, _) => log::info!("{addr} takes output from {src:?}"),
                    }
                }
                let _ = std::fs::write(self.last_phone_file, &addr);
                self.bluetooth.set_active(Some(addr));
            }
            "idle" => {
                let stop = self.transports.get_mut(path).and_then(|t| t.stop.take());
                if let Some(stop) = stop {
                    stop.store(true, Ordering::Relaxed);
                    let _ = call(&self.conn, path, IF_TRANSPORT, "Release", &()).await;
                }
            }
            _ => {}
        }
    }

    /// Another source took the speaker from this phone: pause it and free its stream.
    async fn preempt(&mut self, addr: &str) {
        self.avrcp(addr, "pause").await;
        let paths: Vec<String> =
            self.transports.iter().filter(|(_, t)| addr_of(&t.device) == addr).map(|(p, _)| p.clone()).collect();
        for p in paths {
            if let Some(t) = self.transports.get_mut(&p) {
                if let Some(stop) = t.stop.take() {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            let _ = call(&self.conn, &p, IF_TRANSPORT, "Release", &()).await;
        }
        if !self.settings.get().bluetooth.multipoint {
            self.device_call(addr, IF_DEVICE, "Disconnect");
        }
    }

    /// A paired device connected (for example, picked in a tablet's Bluetooth menu).
    async fn on_device_connected(&mut self, addr: String) {
        let active = self.bluetooth.active();
        let multipoint = self.settings.get().bluetooth.multipoint;
        for old in self.connections.on_connected(&addr, active.as_deref(), multipoint) {
            log::info!("{addr} connected; disconnecting {old}");
            if Some(&old) == active.as_ref() {
                self.preempt(&old).await;
            }
            self.device_call(&old, IF_DEVICE, "Disconnect");
        }
    }

    async fn on_cmd(&mut self, cmd: Command) {
        match cmd {
            Command::OpenPairing => self.open_pairing().await,
            Command::ClosePairing => self.close_pairing().await,
            Command::VolumeChanged(v) => {
                let vol = to_avrcp(v);
                for path in self.transports.keys() {
                    let _ = set_prop(&self.conn, path, IF_TRANSPORT, "Volume", Variant::U16(vol)).await;
                }
            }
            Command::Connect(addr) => self.device_call(&addr, IF_DEVICE, "Connect"),
            Command::Disconnect(addr) => self.device_call(&addr, IF_DEVICE, "Disconnect"),
            Command::Remove(addr) => {
                let dev = ObjectPath::try_from(self.device_path(&addr)).map(|p| p.into_owned());
                if let Ok(dev) = dev {
                    if let Err(e) = call(&self.conn, &self.adapter, IF_ADAPTER, "RemoveDevice", &(dev,)).await {
                        log::warn!("remove {addr}: {e}");
                    }
                }
                self.refresh_devices().await;
            }
            Command::Media(action) => {
                if let Some(addr) = self.bluetooth.active() {
                    self.avrcp(&addr, &action).await;
                }
            }
            Command::Rename(name) => {
                let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "Alias", Variant::from(name.as_str())).await;
            }
            Command::Preempted(addr) => {
                // Home Assistant took the speaker. Pause the phone but keep it connected,
                // so it can resume when Home Assistant is done.
                self.avrcp(&addr, "pause").await;
                let paths: Vec<String> = self
                    .transports
                    .iter()
                    .filter(|(_, t)| addr_of(&t.device) == addr)
                    .map(|(p, _)| p.clone())
                    .collect();
                for p in paths {
                    if let Some(t) = self.transports.get_mut(&p) {
                        t.stop = None;
                    }
                    let _ = call(&self.conn, &p, IF_TRANSPORT, "Release", &()).await;
                }
            }
            Command::Resume(addr) => self.avrcp(&addr, "play").await,
        }
    }

    fn device_call(&self, addr: &str, iface: &'static str, method: &'static str) {
        let conn = self.conn.clone();
        let path = self.device_path(addr);
        let addr = addr.to_string();
        // Connect / Disconnect can take seconds; do not block the loop.
        tokio::spawn(async move {
            if let Err(e) = call(&conn, &path, iface, method, &()).await {
                log::warn!("{method} {addr}: {e}");
            }
        });
    }

    async fn avrcp(&self, addr: &str, action: &str) {
        let method = match action {
            "play" => "Play",
            "pause" => "Pause",
            "next" => "Next",
            "previous" => "Previous",
            "stop" => "Stop",
            _ => return,
        };
        let dev = self.device_path(addr);
        let player = match get_prop(&self.conn, &dev, "org.bluez.MediaControl1", "Player").await {
            Ok(v) => v_str(&v),
            Err(_) => None,
        };
        let player = match player {
            Some(p) => p,
            None => match managed_objects(&self.conn).await {
                Ok(objs) => {
                    match objs.keys().find(|p| p.as_str().starts_with(&dev) && objs[*p].contains_key(IF_PLAYER)) {
                        Some(p) => p.to_string(),
                        None => return,
                    }
                }
                Err(_) => return,
            },
        };
        if let Err(e) = call(&self.conn, &player, IF_PLAYER, method, &()).await {
            log::warn!("AVRCP {method} on {addr}: {e}");
        }
    }

    /// A paired phone that forgot us connects and drops at once, again and again: its new
    /// pairing never starts while we keep the old one. Twice in a pairing window: remove ours.
    async fn on_quick_drop(&mut self, addr: &str) {
        let pairing = self.bluetooth.pairing_open(now());
        if !self.quick_drops.disconnected(addr, std::time::Instant::now(), pairing) || !self.known.contains(addr) {
            return;
        }
        log::info!("{addr} drops at once: it forgot this speaker; removing the old pairing so it can pair again");
        if let Ok(dev) = ObjectPath::try_from(self.device_path(addr)) {
            if let Err(e) = call(&self.conn, &self.adapter, IF_ADAPTER, "RemoveDevice", &(dev,)).await {
                log::warn!("remove {addr}: {e}");
            }
        }
        self.refresh_devices().await;
    }

    async fn open_pairing(&mut self) {
        let secs = self.settings.get().bluetooth.pairing_window_secs;
        self.quick_drops.reset();
        let cfg = self.settings.get();
        // Only for this window: closing it gives the role back to the program that had it.
        if cfg.bluetooth.agent == "auto" && !self.default_agent_borrowed {
            self.default_agent_borrowed = request_default_agent(&self.conn).await;
        }
        // Some controllers (Realtek) stop taking new connections after a while, while they
        // still look fine. Switching the adapter off and on brings them back. It cuts
        // Bluetooth for every program on the host, so only when the user turned it on, and
        // only when no phone is connected, so nothing playing is cut.
        if cfg.bluetooth.restart_adapter && self.connections.is_empty() {
            log::info!("pairing: restarting the Bluetooth adapter first");
            self.bluetooth.set_pairing(PairingWindow::open(now(), secs));
            let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "Powered", Variant::Bool(false)).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Err(e) = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "Powered", Variant::Bool(true)).await {
                log::warn!("pairing: switching the adapter on: {e}");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        // Both end on their own, so a crash doesn't leave the adapter open to pairing.
        let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "PairableTimeout", Variant::U32(secs as u32)).await;
        let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "DiscoverableTimeout", Variant::U32(secs as u32)).await;
        let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "Pairable", Variant::Bool(true)).await;
        let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "Discoverable", Variant::Bool(true)).await;
        self.bluetooth.set_pairing(PairingWindow::open(now(), secs));
        self.pairing_was_open = true;
        log::info!("pairing window open for {secs}s");
    }

    async fn close_pairing(&mut self) {
        self.bluetooth.set_pairing(PairingWindow::closed());
        if self.pairing_was_open {
            let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "Discoverable", Variant::Bool(false)).await;
            let _ = set_prop(&self.conn, &self.adapter, IF_ADAPTER, "Pairable", Variant::Bool(false)).await;
            self.pairing_was_open = false;
            log::info!("pairing window closed");
        }
        if std::mem::take(&mut self.default_agent_borrowed) {
            give_back_default_agent(&self.conn).await;
        }
    }

    async fn on_tick(&mut self) {
        let instant = std::time::Instant::now();
        let (due, waiting): (Vec<_>, Vec<_>) =
            self.new_transports.drain(..).partition(|(_, t)| instant.duration_since(*t) >= Duration::from_secs(3));
        self.new_transports = waiting;
        for (path, _) in due {
            if self.transports.contains_key(&path) {
                continue;
            }
            let addr = addr_of(&path);
            let name = self.bluetooth.phone(&addr).map(|p| p.name).unwrap_or(addr);
            self.audio.report(other_sink(
                "other_sink_stream",
                &name,
                "another program (PipeWire, PulseAudio or bluez-alsa)",
            ));
        }
        if self.pairing_was_open {
            if self.bluetooth.pairing_open(now()) {
                self.bluetooth.notify(); // countdown in the UI
            } else {
                self.close_pairing().await;
            }
        }
    }
}

/// Device properties that change the list of paired phones.
const DEVICE_LIST_KEYS: [&str; 5] = ["Connected", "Paired", "Trusted", "Alias", "UUIDs"];

/// A paired device from its BlueZ properties.
fn phone_of(d: &HashMap<String, OwnedVariant>) -> Phone {
    let uuids = d.get("UUIDs").and_then(|v| <Vec<String>>::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
    let class = d.get("Class").and_then(|v| u32::try_from(v.try_clone().ok()?).ok()).unwrap_or(0);
    Phone {
        address: d.get("Address").and_then(v_str).unwrap_or_default(),
        name: d.get("Alias").and_then(v_str).unwrap_or_default(),
        connected: d.get("Connected").and_then(v_bool).unwrap_or(false),
        trusted: d.get("Trusted").and_then(v_bool).unwrap_or(false),
        keyboard: uuids.iter().any(|u| u.starts_with(HID_UUID_PREFIX)),
        is_phone: is_phone(&d.get("Icon").and_then(v_str).unwrap_or_default(), class),
    }
}

// ---------------------------------------------------------------- D-Bus helpers

/// BlueZ can stall (adapter reset, heavy scanning). No call may block the session for long.
const DBUS_TIMEOUT: Duration = Duration::from_secs(10);

async fn with_timeout<T>(f: impl std::future::Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    tokio::time::timeout(DBUS_TIMEOUT, f)
        .await
        .unwrap_or_else(|_| Err(zbus::Error::Failure("BlueZ did not answer in time".into())))
}

async fn call<B>(conn: &Connection, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<Message>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    with_timeout(conn.call_method(Some(BLUEZ), path, Some(iface), method, body)).await
}

async fn get_prop(conn: &Connection, path: &str, iface: &str, name: &str) -> zbus::Result<OwnedVariant> {
    let reply = call(conn, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name)).await?;
    reply.body().deserialize::<OwnedVariant>()
}

async fn set_prop(conn: &Connection, path: &str, iface: &str, name: &str, value: Variant<'_>) -> zbus::Result<()> {
    call(conn, path, "org.freedesktop.DBus.Properties", "Set", &(iface, name, value)).await?;
    Ok(())
}

async fn managed_objects(conn: &Connection) -> zbus::Result<ManagedObjects> {
    let reply = call(conn, "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects", &()).await?;
    reply.body().deserialize::<ManagedObjects>()
}

fn is_access_denied(e: &zbus::Error) -> bool {
    matches!(e, zbus::Error::MethodError(name, _, _) if name.as_str() == "org.freedesktop.DBus.Error.AccessDenied")
}

fn v_bool(v: &OwnedVariant) -> Option<bool> {
    match &**v {
        Variant::Bool(b) => Some(*b),
        _ => None,
    }
}

fn v_u16(v: &OwnedVariant) -> Option<u16> {
    match &**v {
        Variant::U16(x) => Some(*x),
        _ => None,
    }
}

fn v_str(v: &OwnedVariant) -> Option<String> {
    match &**v {
        Variant::Str(s) => Some(s.to_string()),
        Variant::ObjectPath(p) => Some(p.to_string()),
        _ => None,
    }
}

fn v_dict(v: &OwnedVariant) -> HashMap<String, String> {
    let Ok(owned) = v.try_clone() else { return HashMap::new() };
    let Ok(map) = HashMap::<String, OwnedVariant>::try_from(owned) else { return HashMap::new() };
    map.into_iter().filter_map(|(k, v)| v_str(&v).map(|s| (k, s))).collect()
}

/// "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF" → "AA:BB:CC:DD:EE:FF"
pub fn addr_of(path: &str) -> String {
    path.rsplit('/').find(|s| s.starts_with("dev_")).map(|s| s[4..].replace('_', ":")).unwrap_or_default()
}

/// The adapter scans for devices. MediaDeck never scans (ADR 0005), so another program does:
/// often Home Assistant's Bluetooth integration. Scanning takes radio time from the phone's
/// sound.
fn scanning(audio: &dyn PhoneAudio, on: bool) {
    if !on {
        return audio.solve("scanning");
    }
    audio.report(
        Problem::new(
            "scanning",
            Level::Info,
            "Another program scans for Bluetooth devices",
            "A program on the host searches for Bluetooth devices with the adapter MediaDeck uses, \
             often Home Assistant's Bluetooth integration. Phone sound can stutter while it scans.",
        )
        .fix(&[
            "# give one of them its own adapter (a USB dongle), then set BT_ADAPTER=hci1",
            "# or in Home Assistant: Bluetooth integration > Configure > passive scanning",
        ])
        .help("another-program-scans-for-bluetooth-devices"),
    );
}

/// The adapter is off. MediaDeck doesn't switch it on: that is the host's choice (ADR 0005).
fn switched_off() -> Problem {
    Problem::new(
        "adapter",
        Level::Error,
        "Bluetooth is switched off",
        "The Bluetooth adapter is off, so phones cannot connect. MediaDeck leaves it as the host set it.",
    )
    .fix(&["bluetoothctl power on", "sudo rfkill unblock bluetooth   # if it is blocked"])
    .help("bluez-not-reachable-or-no-adapter")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_bitpool_and_prefers_quality() {
        let cfg = select_sbc(&[0xff, 0xff, 2, 53], 35).unwrap();
        assert_eq!(cfg, vec![0x20 | 0x01, 0x10 | 0x04 | 0x01, 2, 35]);
        assert!(select_sbc(&[0x00, 0xff, 2, 53], 35).is_none());
    }

    #[test]
    fn address_from_path() {
        assert_eq!(addr_of("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/fd0"), "AA:BB:CC:DD:EE:FF");
    }
}
