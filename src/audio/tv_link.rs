//! The link between the sound and the TV: the sound owns its rules ("when playback starts,
//! turn the receiver on"); each HDMI port says what its devices can do and runs commands.
//! TV remote keys and TV volume keys from a port control playback and the volume. Each port
//! belongs to a player (`players::port_player`): its rules follow that player's playback, and
//! its keys and volume act on that player. All in this program: the ports are reached through
//! `TvPorts`.

use crate::application::bluetooth::Command as PhoneCommand;
use crate::audio::app::{App, Source};
use crate::audio::players::Player;
use crate::domain::players;
use crate::domain::rules::{Event as RuleEvent, Trigger};
use crate::mqtt::peerlink::{Action, Command, Devices, Event, Info, Reply, State, Target};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the TV link keeps: the HDMI ports, their links and rules, and what it remembers
/// between events.
pub struct TvLink {
    /// The HDMI ports with TV control, once they are found.
    tv: std::sync::OnceLock<Arc<dyn TvPorts>>,
    links: Mutex<Vec<Link>>,
    /// Playback changes by player: a delayed command fires only if its player's playback did
    /// not change meanwhile.
    playback_changes: Mutex<BTreeMap<String, u64>>,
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

fn playback_changes(app: &App, player: &str) -> u64 {
    app.link.playback_changes.lock().unwrap().get(player).copied().unwrap_or_default()
}

/// A running port now, and the player it belongs to: the one with an output on that HDMI
/// port, else the one phones play on.
struct PortNow {
    gateway: Gateway,
    player: Option<String>,
}

/// The running ports by node, each worked out once.
fn ports_now(app: &App) -> BTreeMap<String, PortNow> {
    let cfg = app.cfg();
    let addresses = crate::audio::hdmi::learned_addresses(app);
    let ports = gateways(app).into_iter().map(|gateway| {
        let address = gateway.state.as_ref().and_then(|s| s.bus.physical_address.as_deref());
        let player = players::port_player(&cfg.audio, &addresses, address).map(|p| p.id);
        (gateway.info.node.clone(), PortNow { gateway, player })
    });
    ports.collect()
}

fn port_player(app: &App, node: &str) -> Option<String> {
    ports_now(app).remove(node)?.player
}

/// One linked gateway and what the speaker does with it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Link {
    /// Gateway node, e.g. `mediadeck_tv_ab12cd34`.
    pub gateway: String,
    #[serde(deserialize_with = "lenient")]
    pub rules: Vec<Rule>,
    /// TV remote keys that control playback.
    pub remote_keys: Option<RemoteKeys>,
    /// Device whose volume keys change the speaker volume (the gateway's virtual audio system).
    pub volume_keys: Option<String>,
    /// Turn on and switch to this board when a phone connects or plays; put everything back
    /// when it disconnects (or after 30 minutes of silence). The rules come from what the
    /// gateway's port has (`auto_rules`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// Receiver input (1-8) the speaker's analog or optical cable is on; HDMI-CEC cannot
    /// find it. Only when no output plays on the gateway's HDMI port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_input: Option<u8>,
}

const LINKS_FILE: &str = "links.json";

impl TvLink {
    /// With the links saved in the data folder.
    pub fn load(data_dir: &std::path::Path) -> TvLink {
        TvLink {
            tv: std::sync::OnceLock::new(),
            links: Mutex::new(load_links(data_dir)),
            playback_changes: Mutex::default(),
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

/// The session the automatic rules open and close.
const AUTO_SESSION: &str = "speaker-main";
/// Silence that ends the automatic session while a phone stays connected.
const AUTO_IDLE_SECS: u64 = 30 * 60;

/// An enabled output of this speaker plays on the gateway's HDMI port (same HDMI address).
pub fn plays_on(app: &App, g: &Gateway) -> bool {
    let Some(address) = g.state.as_ref().and_then(|s| s.bus.physical_address.clone()) else { return false };
    crate::audio::hdmi::output_addresses(app).contains(&address)
}

/// Rules of a link with `auto`: open the session on connect and play, close it on
/// disconnect and after long silence. On the board's own HDMI port the receiver selects the
/// board (System Audio with its address), or the TV does when there is no receiver. On
/// another port only the receiver turns on, to the input set by hand.
fn auto_rules(app: &App, link: &Link) -> Vec<Rule> {
    let Some(g) = gateway(app, &link.gateway) else { return Vec::new() };
    let has = |id: &str| g.devices.as_ref().is_some_and(|d| d.devices.iter().any(|x| x.id == id));
    let on = |device: &str| Target { device: device.into(), power: Some("on".into()), ..Default::default() };
    let targets = match (plays_on(app, &g), has("audio")) {
        (true, true) => vec![Target { system_audio: Some("on".into()), ..on("audio") }],
        (true, false) if has("tv") => {
            vec![on("tv"), Target { device: "bus".into(), source: Some("board".into()), ..Default::default() }]
        }
        (false, true) => vec![Target { audio_input: link.audio_input.map(|n| format!("input:{n}")), ..on("audio") }],
        _ => return Vec::new(),
    };
    let rule = |when: &str, action: Action, delay_secs: u64| Rule {
        when: when.into(),
        source: any(),
        delay_secs,
        action,
        session: Some(AUTO_SESSION.into()),
        restore: (action == Action::SessionEnd).then_some(true),
        targets: if action == Action::SessionStart { targets.clone() } else { Vec::new() },
    };
    vec![
        rule("phone_connected", Action::SessionStart, 0),
        rule("playing", Action::SessionStart, 0),
        rule("phone_disconnected", Action::SessionEnd, 0),
        rule("idle", Action::SessionEnd, AUTO_IDLE_SECS),
    ]
}

impl Link {
    /// TV remote keys: set by hand, or the TV's with `auto`.
    fn remote_device(&self) -> Option<&str> {
        self.remote_keys.as_ref().map(|r| r.device.as_str()).or(self.auto.then_some("tv"))
    }

    /// Volume keys: set by hand, or the gateway's virtual audio system with `auto`.
    fn volume_device(&self) -> Option<&str> {
        self.volume_keys.as_deref().or(self.auto.then_some("board_audio"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// playing, idle, phone_connected or phone_disconnected.
    pub when: String,
    /// `playing` only: bluetooth, network or any.
    #[serde(default = "any")]
    pub source: String,
    /// `idle`: seconds of silence first. For `session.end` the gateway waits, so playing
    /// again in the meantime cancels the restore.
    #[serde(default)]
    pub delay_secs: u64,
    pub action: Action,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<Target>,
}

fn any() -> String {
    "any".into()
}

/// A list where entries that do not parse (a typo, a newer version) are dropped with a
/// warning, so one bad rule never makes the whole config.json unreadable.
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
pub struct Gateway {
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
    fn ports(&self) -> Vec<Gateway>;
    /// Run a command on the port with this node.
    fn run(&self, node: &str, cmd: Command) -> Pin<Box<dyn Future<Output = Option<Reply>> + Send>>;
    /// Events of every port, with the port's node.
    fn events(&self) -> tokio::sync::mpsc::UnboundedReceiver<(String, Event)>;
}

/// The ports, with the last error of each.
pub fn gateways(app: &App) -> Vec<Gateway> {
    let Some(tv) = app.link.tv.get() else { return Vec::new() };
    let errors = app.link.last_errors.lock().unwrap();
    tv.ports().into_iter().map(|g| Gateway { last_error: errors.get(&g.info.node).cloned(), ..g }).collect()
}

fn gateway(app: &App, node: &str) -> Option<Gateway> {
    gateways(app).into_iter().find(|g| g.info.node == node)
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
fn on_event(app: &App, gateway: &str, e: &Event) {
    let (Some(device), Some(key)) = (&e.device, &e.key) else { return };
    if e.kind != "key" || e.origin.as_deref() == Some(&node(app)) {
        return;
    }
    let on_player = port_player(app, gateway).unwrap_or_default();
    trigger(app, RuleEvent::RemoteKey, &on_player, None, key, &format!("cec:{gateway}"));
    let Some(link) = links(app).into_iter().find(|l| l.gateway == gateway) else { return };
    let Some(player) = port_player(app, gateway) else { return };
    if link.volume_device() == Some(device.as_str()) {
        return volume_key(app, &player, key);
    }
    let keys =
        link.remote_keys.as_ref().map(|r| r.keys.clone()).unwrap_or_else(|| AUTO_KEYS.map(String::from).to_vec());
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

/// Watches each player's playback and the phones; runs the rules of the ports of a player
/// when its playback changes, and of the phones' player when a phone comes or goes.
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
                *app.link.playback_changes.lock().unwrap().entry(id.clone()).or_default() += 1;
                if now == "playing" {
                    fire(&app, &ports, &id, "playing", Some(source));
                    trigger(&app, RuleEvent::Playing, &id, Some(source), "", origin_of(source));
                } else if before == "playing" {
                    fire(&app, &ports, &id, "idle", Some(last_source));
                    trigger(&app, RuleEvent::Stopped, &id, Some(last_source), "", origin_of(last_source));
                }
            }
            last.insert(id, (now, last_source));
        }
        let phone = phone_connected(&app);
        if phone != last_phone {
            let event = if phone { RuleEvent::PhoneConnected } else { RuleEvent::PhoneDisconnected };
            trigger(&app, event, &app.phones_player().id, Some(Source::Bluetooth), "", "bluetooth");
            fire(
                &app,
                &ports,
                &app.phones_player().id,
                if phone { "phone_connected" } else { "phone_disconnected" },
                None,
            );
            last_phone = phone;
        }
        report_volumes(&app, &ports, &mut shown);
    }
}

/// Remote keys that control playback.
const AUTO_KEYS: [&str; 5] = ["play", "pause", "stop", "next", "previous"];

/// Show every port's volume on its TV now, e.g. when TV volume keys were just turned on.
pub fn show_volumes(app: &Arc<App>) {
    report_volumes(app, &ports_now(app), &mut BTreeMap::new());
}

/// The gateway's virtual audio system shows the volume of the port's player on the TV. Only
/// volumes that differ from `shown` (by port) are sent.
fn report_volumes(app: &Arc<App>, ports: &BTreeMap<String, PortNow>, shown: &mut BTreeMap<String, u8>) {
    let cfg = app.cfg();
    for link in links(app) {
        let Some(device) = link.volume_device().map(String::from) else { continue };
        let Some(port) = ports.get(&link.gateway) else { continue };
        // Only to a device the gateway has (a port without the virtual audio system has none).
        if !port.gateway.devices.as_ref().is_some_and(|d| d.devices.iter().any(|x| x.id == device)) {
            continue;
        }
        let Some(volume) = port.player.as_deref().and_then(|p| players::volume(&cfg.audio, p)) else {
            continue;
        };
        if shown.insert(link.gateway.clone(), volume) == Some(volume) {
            continue;
        }
        let target =
            Target { device, volume: Some(crate::mqtt::peerlink::Volume::Level(volume)), ..Default::default() };
        let mut cmd = Command::new(id(), node(app), Action::Apply);
        cmd.reply = false;
        cmd.targets.push(target);
        send(app, &link.gateway, cmd, None);
    }
}

/// Run the rules for `when` on the ports of `player`.
fn fire(app: &Arc<App>, ports: &BTreeMap<String, PortNow>, player: &str, when: &str, source: Option<Source>) {
    let of_player = |l: &Link| ports.get(&l.gateway).and_then(|p| p.player.as_deref()) == Some(player);
    for link in links(app).into_iter().filter(of_player) {
        let auto = if link.auto { auto_rules(app, &link) } else { Vec::new() };
        for rule in link.rules.iter().chain(&auto).filter(|r| r.when == when) {
            let source_ok = match (rule.source.as_str(), source) {
                ("bluetooth", Some(s)) => s == Source::Bluetooth,
                ("network", Some(s)) => s == Source::Network,
                _ => true,
            };
            if !source_ok {
                continue;
            }
            let mut cmd = Command::new(id(), node(app), rule.action);
            cmd.session = rule.session.clone();
            cmd.restore = rule.restore;
            cmd.targets = rule.targets.clone();
            // The gateway delays a restore itself (and cancels it when playback starts again).
            let local_delay = if rule.action == Action::SessionEnd {
                cmd.delay_secs = Some(rule.delay_secs);
                0
            } else {
                rule.delay_secs
            };
            log::info!("link {}: {when} -> {:?}", link.gateway, rule.action);
            send(app, &link.gateway, cmd, (local_delay > 0).then_some((local_delay, player)));
        }
    }
}

fn id() -> String {
    format!(
        "{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros()).unwrap_or(0)
    )
}

/// Run a command on a port; with `delay` (seconds, player) only if that player's playback did
/// not change meanwhile (pause, play, pause again restarts the wait).
fn send(app: &Arc<App>, gateway: &str, cmd: Command, delay: Option<(u64, &str)>) {
    let Some(tv) = app.link.tv.get().cloned() else { return };
    let delay = delay.map(|(secs, player)| (secs, player.to_string(), playback_changes(app, player)));
    let (gateway, app) = (gateway.to_string(), app.clone());
    tokio::spawn(async move {
        if let Some((secs, player, changes)) = delay {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            if playback_changes(&app, &player) != changes {
                return;
            }
        }
        let wants_reply = cmd.reply;
        let Some(reply) = tv.run(&gateway, cmd).await else {
            return log::debug!("link {gateway}: port not found");
        };
        if wants_reply {
            record(&app, &gateway, &reply);
            app.notify();
        }
    });
}

/// Keep the failures of a reply for the web page.
fn record(app: &App, gateway: &str, reply: &Reply) {
    let failed: Vec<String> = reply
        .results
        .iter()
        .filter(|f| !f.ok)
        .map(|f| format!("{} {}: {}", f.device, f.field, f.message.clone().unwrap_or_default()))
        .collect();
    let mut errors = app.link.last_errors.lock().unwrap();
    if failed.is_empty() {
        errors.remove(gateway);
    } else {
        errors.insert(gateway.to_string(), failed.join("; "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mqtt::peerlink::{Device, Role};
    use std::sync::Mutex;

    /// TV ports that keep the commands they get.
    struct FakePorts {
        devices: Vec<&'static str>,
        commands: Mutex<Vec<(String, Command)>>,
    }

    impl TvPorts for FakePorts {
        fn ports(&self) -> Vec<Gateway> {
            let info = Info {
                app: "mediadeck-tv".into(),
                role: Role::Gateway,
                node: "tv1".into(),
                base: "mediadeck/tv1".into(),
                name: "Living room".into(),
                version: String::new(),
                peer_api: crate::mqtt::peerlink::PEER_API,
                url: String::new(),
                host: String::new(),
            };
            let devices = self.devices.iter().map(|id| Device { id: id.to_string(), ..Default::default() }).collect();
            vec![Gateway { info, online: true, devices: Some(Devices { devices }), state: None, last_error: None }]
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
        let link = Link { gateway: "tv1".into(), auto: true, ..Default::default() };
        let (app, ports) = app_with(link, vec!["board_audio"]);
        app.set_volume(40, true);
        show_volumes(&app);
        let commands = sent(&ports).await;
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].1.targets[0].volume, Some(crate::mqtt::peerlink::Volume::Level(40)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn no_volume_for_a_port_without_the_device() {
        let link = Link { gateway: "tv1".into(), auto: true, ..Default::default() };
        let (app, ports) = app_with(link, vec!["tv"]);
        show_volumes(&app);
        assert!(sent(&ports).await.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tv_volume_keys_change_the_volume() {
        let link = Link { gateway: "tv1".into(), volume_keys: Some("board_audio".into()), ..Default::default() };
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

    #[tokio::test(flavor = "current_thread")]
    async fn rules_run_on_the_port_when_playback_starts() {
        let rule = Rule {
            when: "playing".into(),
            source: any(),
            delay_secs: 0,
            action: Action::SessionStart,
            session: Some("music".into()),
            restore: None,
            targets: vec![Target { device: "audio".into(), power: Some("on".into()), ..Default::default() }],
        };
        let link = Link { gateway: "tv1".into(), rules: vec![rule], ..Default::default() };
        let (app, ports) = app_with(link, vec!["audio"]);
        let phones = app.phones_player().id.clone();
        let now = ports_now(&app);
        fire(&app, &now, &phones, "playing", Some(Source::Bluetooth));
        fire(&app, &now, &phones, "idle", Some(Source::Bluetooth));
        fire(&app, &now, "another_player", "playing", Some(Source::Network));
        let commands = sent(&ports).await;
        assert_eq!(commands.len(), 1, "only the rules of the port's own player");
        assert_eq!((commands[0].0.as_str(), commands[0].1.action), ("tv1", Action::SessionStart));
    }

    #[test]
    fn rule_config_round_trip() {
        let text = r#"{"gateway":"mediadeck_tv_ab12cd34","rules":[
            {"when":"playing","action":"session.start","session":"speaker-main","targets":[{"device":"audio","power":"on"}]},
            {"when":"idle","delay_secs":30,"action":"session.end","session":"speaker-main","restore":true}],
            "remote_keys":{"device":"tv","keys":["play","pause"]}}"#;
        let link: Link = serde_json::from_str(text).unwrap();
        assert_eq!(link.rules[0].source, "any");
        assert_eq!(link.rules[1].action, Action::SessionEnd);
        assert_eq!(serde_json::from_str::<Link>(&serde_json::to_string(&link).unwrap()).unwrap(), link);
    }

    #[test]
    fn a_bad_rule_is_dropped_not_the_config() {
        let text =
            r#"{"gateway":"g","rules":[{"when":"playing","action":"teleport"},{"when":"idle","action":"apply"}]}"#;
        let link: Link = serde_json::from_str(text).unwrap();
        assert_eq!(link.rules.len(), 1);
    }
}
