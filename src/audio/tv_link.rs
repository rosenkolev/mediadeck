//! The link between the sound and the TV: TV remote keys and TV volume keys from an HDMI port
//! control playback and the volume, and playback, phones and keys become Triggers for the
//! Rules, which start and end Activities (ADR 0004). Each port belongs to a player
//! (`players::port_player`): its keys and volume act on that player. All in this program: the
//! ports are reached through `TvPorts`.

use crate::application::bluetooth::Command as PhoneCommand;
use crate::audio::app::{App, Source};
use crate::audio::players::Player;
use crate::cec::messages::{Action, Command, Devices, Event, Info, Reply, State, Target};
use crate::domain::players;
use crate::domain::rules::{Event as RuleEvent, Trigger};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// What the TV link keeps: the HDMI ports, their links, and what it remembers between events.
pub struct TvLink {
    /// The HDMI ports with TV control, once they are found.
    tv: std::sync::OnceLock<Arc<dyn TvPorts>>,
    links: Mutex<Vec<Link>>,
    /// Volume by player before the TV mute key, restored by the next press.
    volume_before_mute: Mutex<BTreeMap<String, u8>>,
    /// Last failed command by port, for the web page.
    last_errors: Mutex<BTreeMap<String, String>>,
    /// Where playback, phones and TV remote keys go as Triggers for the Rules.
    triggers: std::sync::OnceLock<Arc<crate::application::triggers::Triggers>>,
}
/// TV volume keys change the volume by this much.
const VOLUME_STEP: u8 = 5;
const MAX_VOLUME: u8 = 100;

/// A running port now, and the player it belongs to: the one with an output on that HDMI
/// port, else the one phones play on.
struct PortNow {
    port: Port,
    player: Option<String>,
}

/// The running ports by node, each worked out once.
fn ports_now(app: &App) -> BTreeMap<String, PortNow> {
    let cfg = app.cfg();
    let addresses = crate::audio::hdmi::learned_addresses(app);
    let ports = ports(app).into_iter().map(|port| {
        let address = port.state.as_ref().and_then(|s| s.bus.physical_address.as_deref());
        let player = players::port_player(&cfg.audio, &addresses, address).map(|p| p.id);
        (port.info.node.clone(), PortNow { port, player })
    });
    ports.collect()
}

fn port_player(app: &App, node: &str) -> Option<String> {
    ports_now(app).remove(node)?.player
}

/// What an HDMI port's TV keys do with the sound.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Link {
    /// The port's node, e.g. `mediadeck_tv_ab12cd34`.
    pub port: String,
    /// TV remote keys that control playback.
    pub remote_keys: Option<RemoteKeys>,
    /// Device whose volume keys change the speaker volume (the port's virtual audio system).
    pub volume_keys: Option<String>,
    /// The TV's remote keys control playback and its volume keys the volume.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tv_keys: bool,
}

const LINKS_FILE: &str = "links.json";

impl TvLink {
    /// With the links saved in the data folder.
    pub fn load(data_dir: &std::path::Path) -> TvLink {
        TvLink {
            tv: std::sync::OnceLock::new(),
            links: Mutex::new(load_links(data_dir)),
            volume_before_mute: Mutex::default(),
            last_errors: Mutex::default(),
            triggers: std::sync::OnceLock::new(),
        }
    }

    /// Publish playback, phones and TV remote keys as Triggers from now on.
    pub fn publish_triggers_to(&self, triggers: Arc<crate::application::triggers::Triggers>) {
        let _ = self.triggers.set(triggers);
    }

    /// The HDMI ports with TV control, once they are found at start.
    pub fn connect(&self, ports: Arc<dyn TvPorts>) {
        let _ = self.tv.set(ports);
    }
}

/// The links saved in the data folder; entries that do not parse are dropped.
fn load_links(data_dir: &std::path::Path) -> Vec<Link> {
    #[derive(Default, Deserialize)]
    struct File(#[serde(deserialize_with = "lenient")] Vec<Link>);
    crate::infrastructure::files::load::<File>(&data_dir.join(LINKS_FILE)).ok().flatten().unwrap_or_default().0
}

/// Replace the links and save them. Blocking file I/O.
pub fn save_links(app: &App, links: Vec<Link>) -> bool {
    *app.link.links.lock().unwrap() = links.clone();
    crate::infrastructure::files::save(&app.data_dir.join(LINKS_FILE), &links)
}

/// The links and their rules now.
pub fn links(app: &App) -> Vec<Link> {
    app.link.links.lock().unwrap().clone()
}

impl Link {
    /// TV remote keys: set by hand, or the TV's with `tv_keys`.
    fn remote_device(&self) -> Option<&str> {
        self.remote_keys.as_ref().map(|r| r.device.as_str()).or(self.tv_keys.then_some("tv"))
    }

    /// Volume keys: set by hand, or the port's virtual audio system with `tv_keys`.
    fn volume_device(&self) -> Option<&str> {
        self.volume_keys.as_deref().or(self.tv_keys.then_some("board_audio"))
    }
}

/// A list where entries that do not parse (a typo, a newer version) are dropped with a
/// warning, so one bad link never makes the whole file unreadable.
pub fn lenient<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let raw = Vec::<serde_json::Value>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .filter_map(|v| match serde_json::from_value(v.clone()) {
            Ok(t) => Some(t),
            Err(e) => {
                log::warn!("links: ignored {v} ({e})");
                None
            }
        })
        .collect())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteKeys {
    pub device: String,
    pub keys: Vec<String>,
}

/// One HDMI port with TV control.
#[derive(Clone, Debug, Serialize)]
pub struct Port {
    pub info: Info,
    pub online: bool,
    pub devices: Option<Devices>,
    pub state: Option<State>,
    /// Last command that failed, for the web page.
    pub last_error: Option<String>,
}

/// The HDMI ports with TV control.
pub trait TvPorts: Send + Sync {
    /// The running ports, by node.
    fn ports(&self) -> Vec<Port>;
    /// Run a command on the port with this node.
    fn run(&self, node: &str, cmd: Command) -> Pin<Box<dyn Future<Output = Option<Reply>> + Send>>;
    /// Events of every port, with the port's node.
    fn events(&self) -> tokio::sync::mpsc::UnboundedReceiver<(String, Event)>;
}

/// The ports, with the last error of each.
pub fn ports(app: &App) -> Vec<Port> {
    let Some(tv) = app.link.tv.get() else { return Vec::new() };
    let errors = app.link.last_errors.lock().unwrap();
    tv.ports().into_iter().map(|p| Port { last_error: errors.get(&p.info.node).cloned(), ..p }).collect()
}

pub fn node(app: &App) -> String {
    format!("mediadeck_{}", &app.uid[..8])
}

/// The playback of the player phones play on: idle, playing or paused.
pub fn playback(app: &App) -> &'static str {
    player_playback(app, &app.phones_player())
}

/// idle, playing or paused. A paused DLNA stream keeps the output but counts as paused; so does
/// a paused phone on the player phones play on.
fn player_playback(app: &App, player: &Player) -> &'static str {
    let source = player.output.current();
    let st = player.status.lock().unwrap();
    if source == Source::Network {
        let paused = st.network.as_ref().is_some_and(|n| n.state == "PAUSED_PLAYBACK");
        return if paused { "paused" } else { "playing" };
    }
    if source != Source::Idle {
        return "playing";
    }
    let phones = player.id == app.phones_player().id;
    if phones && app.track.lock().unwrap().status == "paused" && phone_connected(app) {
        "paused"
    } else {
        "idle"
    }
}

fn phone_connected(app: &App) -> bool {
    app.bluetooth.phones().iter().any(|p| p.connected)
}

/// Something happened: a Trigger for the Rules.
fn trigger(app: &App, event: RuleEvent, player: &str, source: Option<Source>, key: &str, origin: &str) {
    let Some(triggers) = app.link.triggers.get() else { return };
    let source = match source {
        Some(Source::Bluetooth) => "bluetooth",
        Some(Source::Network) => "network",
        Some(Source::Video) => "video",
        Some(Source::Idle) | None => "",
    };
    triggers.publish(Trigger {
        event,
        player: player.into(),
        source: source.into(),
        key: key.into(),
        origin: origin.into(),
    });
}

fn origin_of(source: Source) -> &'static str {
    match source {
        Source::Idle | Source::Bluetooth => "bluetooth",
        Source::Network => "dlna",
        Source::Video => "video",
    }
}

/// Remote keys control playback; volume keys change the volume of the port's player. Remote
/// keys only while a phone plays or is paused there: otherwise the TV keeps them for itself.
fn on_event(app: &App, port: &str, e: &Event) {
    let (Some(device), Some(key)) = (&e.device, &e.key) else { return };
    if e.kind != "key" || e.origin.as_deref() == Some(&node(app)) {
        return;
    }
    let on_player = port_player(app, port).unwrap_or_default();
    trigger(app, RuleEvent::RemoteKey, &on_player, None, key, &format!("cec:{port}"));
    let Some(link) = links(app).into_iter().find(|l| l.port == port) else { return };
    let Some(player) = port_player(app, port) else { return };
    if link.volume_device() == Some(device.as_str()) {
        return volume_key(app, &player, key);
    }
    let keys =
        link.remote_keys.as_ref().map(|r| r.keys.clone()).unwrap_or_else(|| MEDIA_KEYS.map(String::from).to_vec());
    let wanted = link.remote_device() == Some(device.as_str()) && keys.contains(key);
    // Media keys reach the phone; DLNA playback has its own controller.
    let phones = app.phones_player();
    if !wanted
        || player != phones.id
        || player_playback(app, &phones) == "idle"
        || phones.output.current() == Source::Network
    {
        return;
    }
    let action = match key.as_str() {
        "play" | "pause" | "next" | "previous" => key.as_str(),
        "stop" => "pause",
        _ => return,
    };
    log::info!("TV remote {key}: {action}");
    app.bluetooth.send(PhoneCommand::Media(action.into()));
}

fn volume_key(app: &App, player: &str, key: &str) {
    let Some(v) = players::volume(&app.cfg().audio, player) else { return };
    let set = |volume: u8| {
        app.set_player_volume(player, volume, false);
    };
    match key {
        "volume_up" => set(v.saturating_add(VOLUME_STEP).min(MAX_VOLUME)),
        "volume_down" => set(v.saturating_sub(VOLUME_STEP)),
        // Mute toggles: the next press brings the old level back.
        "mute" => {
            let before = app.link.volume_before_mute.lock().unwrap().remove(player);
            match before {
                Some(before) => set(before),
                None if v > 0 => {
                    app.link.volume_before_mute.lock().unwrap().insert(player.to_string(), v);
                    set(0);
                }
                None => {}
            }
        }
        _ => {}
    }
}

/// TV keys from the ports.
pub async fn listen(app: Arc<App>) {
    let Some(tv) = app.link.tv.get().cloned() else { return };
    let mut events = tv.events();
    show_volumes(&app); // the ports' virtual audio systems start at a default
    while let Some((node, event)) = events.recv().await {
        on_event(&app, &node, &event);
    }
}

/// Watches each player's playback and the phones, and publishes their changes as Triggers.
pub async fn run(app: Arc<App>) {
    let mut rx = app.changed.subscribe();
    // By player: its playback, and the source that played last.
    let mut last: BTreeMap<String, (&'static str, Source)> = BTreeMap::new();
    let mut last_phone = phone_connected(&app);
    let mut shown = BTreeMap::new();
    loop {
        if rx.changed().await.is_err() {
            return;
        }
        let ports = ports_now(&app);
        let ids: Vec<String> = players::players(&app.cfg().audio).into_iter().map(|p| p.id).collect();
        last.retain(|id, _| ids.contains(id)); // removed players
        for id in ids {
            let player = app.players.get(&id);
            let (now, source) = (player_playback(&app, &player), player.output.current());
            let (before, mut last_source) = last.get(&id).copied().unwrap_or(("idle", Source::Idle));
            if source != Source::Idle {
                last_source = source;
            }
            if now != before {
                if now == "playing" {
                    trigger(&app, RuleEvent::Playing, &id, Some(source), "", origin_of(source));
                } else if before == "playing" {
                    trigger(&app, RuleEvent::Stopped, &id, Some(last_source), "", origin_of(last_source));
                }
            }
            last.insert(id, (now, last_source));
        }
        let phone = phone_connected(&app);
        if phone != last_phone {
            let event = if phone { RuleEvent::PhoneConnected } else { RuleEvent::PhoneDisconnected };
            trigger(&app, event, &app.phones_player().id, Some(Source::Bluetooth), "", "bluetooth");
            last_phone = phone;
        }
        report_volumes(&app, &ports, &mut shown);
    }
}

/// Remote keys that control playback.
const MEDIA_KEYS: [&str; 5] = ["play", "pause", "stop", "next", "previous"];

/// Show every port's volume on its TV now, e.g. when TV volume keys were just turned on.
pub fn show_volumes(app: &Arc<App>) {
    report_volumes(app, &ports_now(app), &mut BTreeMap::new());
}

/// The port's virtual audio system shows the volume of the port's player on the TV. Only
/// volumes that differ from `shown` (by port) are sent.
fn report_volumes(app: &Arc<App>, ports: &BTreeMap<String, PortNow>, shown: &mut BTreeMap<String, u8>) {
    let cfg = app.cfg();
    for link in links(app) {
        let Some(device) = link.volume_device().map(String::from) else { continue };
        let Some(port) = ports.get(&link.port) else { continue };
        // Only to a device the port has (a port without the virtual audio system has none).
        if !port.port.devices.as_ref().is_some_and(|d| d.devices.iter().any(|x| x.id == device)) {
            continue;
        }
        let Some(volume) = port.player.as_deref().and_then(|p| players::volume(&cfg.audio, p)) else {
            continue;
        };
        if shown.insert(link.port.clone(), volume) == Some(volume) {
            continue;
        }
        let target = Target { device, volume: Some(crate::cec::messages::Volume::Level(volume)), ..Default::default() };
        let mut cmd = Command::new(id(), node(app), Action::Apply);
        cmd.reply = false;
        cmd.targets.push(target);
        send(app, &link.port, cmd);
    }
}

fn id() -> String {
    format!(
        "{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros()).unwrap_or(0)
    )
}

/// Run a command on a port.
fn send(app: &Arc<App>, port: &str, cmd: Command) {
    let Some(tv) = app.link.tv.get().cloned() else { return };
    let (port, app) = (port.to_string(), app.clone());
    tokio::spawn(async move {
        let wants_reply = cmd.reply;
        let Some(reply) = tv.run(&port, cmd).await else {
            return log::debug!("TV link {port}: port not found");
        };
        if wants_reply {
            record(&app, &port, &reply);
            app.notify();
        }
    });
}

/// Keep the failures of a reply for the web page.
fn record(app: &App, port: &str, reply: &Reply) {
    let failed: Vec<String> = reply
        .results
        .iter()
        .filter(|f| !f.ok)
        .map(|f| format!("{} {}: {}", f.device, f.field, f.message.clone().unwrap_or_default()))
        .collect();
    let mut errors = app.link.last_errors.lock().unwrap();
    if failed.is_empty() {
        errors.remove(port);
    } else {
        errors.insert(port.to_string(), failed.join("; "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cec::messages::Device;
    use std::sync::Mutex;

    /// TV ports that keep the commands they get.
    struct FakePorts {
        devices: Vec<&'static str>,
        commands: Mutex<Vec<(String, Command)>>,
    }

    impl TvPorts for FakePorts {
        fn ports(&self) -> Vec<Port> {
            let info = Info {
                app: "mediadeck-tv".into(),
                node: "tv1".into(),
                base: "mediadeck/tv1".into(),
                name: "Living room".into(),
                version: String::new(),
                url: String::new(),
            };
            let devices = self.devices.iter().map(|id| Device { id: id.to_string(), ..Default::default() }).collect();
            vec![Port { info, online: true, devices: Some(Devices { devices }), state: None, last_error: None }]
        }

        fn run(&self, node: &str, cmd: Command) -> Pin<Box<dyn Future<Output = Option<Reply>> + Send>> {
            let reply = Reply::new(&cmd.id, None, Vec::new());
            self.commands.lock().unwrap().push((node.to_string(), cmd));
            Box::pin(async move { Some(reply) })
        }

        fn events(&self) -> tokio::sync::mpsc::UnboundedReceiver<(String, Event)> {
            tokio::sync::mpsc::unbounded_channel().1
        }
    }

    fn app_with(link: Link, devices: Vec<&'static str>) -> (Arc<App>, Arc<FakePorts>) {
        let dir = std::env::temp_dir().join(format!("mediadeck-link-{}-{}", std::process::id(), id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::application::settings::in_memory(Default::default());
        let bluetooth = Arc::new(crate::application::bluetooth::Bluetooth::new());
        let privilege = crate::privilege::Privilege::Started { uid: 1000 };
        let cards = Arc::new(crate::audio::fake_cards::FakeCards::new(&[]));
        let app = App::new(dir, settings, bluetooth, privilege, cards);
        *app.link.links.lock().unwrap() = vec![link];
        let ports = Arc::new(FakePorts { devices, commands: Mutex::default() });
        let _ = app.link.tv.set(ports.clone());
        (app, ports)
    }

    async fn sent(ports: &FakePorts) -> Vec<(String, Command)> {
        tokio::task::yield_now().await;
        std::mem::take(&mut *ports.commands.lock().unwrap())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_tv_shows_the_volume() {
        let link = Link { port: "tv1".into(), tv_keys: true, ..Default::default() };
        let (app, ports) = app_with(link, vec!["board_audio"]);
        app.set_volume(40, true);
        show_volumes(&app);
        let commands = sent(&ports).await;
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].1.targets[0].volume, Some(crate::cec::messages::Volume::Level(40)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn no_volume_for_a_port_without_the_device() {
        let link = Link { port: "tv1".into(), tv_keys: true, ..Default::default() };
        let (app, ports) = app_with(link, vec!["tv"]);
        show_volumes(&app);
        assert!(sent(&ports).await.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tv_volume_keys_change_the_volume() {
        let link = Link { port: "tv1".into(), volume_keys: Some("board_audio".into()), ..Default::default() };
        let (app, _ports) = app_with(link, vec!["board_audio"]);
        app.set_volume(50, true);
        let key = |k: &str| Event {
            kind: "key".into(),
            device: Some("board_audio".into()),
            key: Some(k.into()),
            ..Default::default()
        };
        on_event(&app, "tv1", &key("volume_up"));
        assert_eq!(app.volume(), 55);
        on_event(&app, "tv1", &key("mute"));
        assert_eq!(app.volume(), 0);
        on_event(&app, "tv1", &key("mute"));
        assert_eq!(app.volume(), 55);
    }

    #[test]
    fn a_link_round_trips() {
        let text = r#"{"port":"mediadeck_tv_ab12cd34","tv_keys":true,"remote_keys":{"device":"tv","keys":["play"]}}"#;
        let link: Link = serde_json::from_str(text).unwrap();
        assert_eq!((link.port.as_str(), link.tv_keys), ("mediadeck_tv_ab12cd34", true));
        assert_eq!(serde_json::from_str::<Link>(&serde_json::to_string(&link).unwrap()).unwrap(), link);
    }
}
