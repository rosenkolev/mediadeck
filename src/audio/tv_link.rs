//! The link between the sound and the TV: the sound owns its rules ("when playback starts,
//! turn the receiver on"); each HDMI port says what its devices can do and runs commands.
//! TV remote keys and TV volume keys from a port control playback and the volume. All in
//! this program: the ports are reached through `TvPorts`.

use crate::application::bluetooth::Command as PhoneCommand;
use crate::audio::app::{App, Source};
use crate::mqtt::peerlink::{Action, Command, Devices, Event, Info, Reply, State, Target};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Increases on every playback change: a delayed command fires only if nothing changed.
static PLAYBACK_CHANGES: AtomicU64 = AtomicU64::new(0);
/// Volume before the TV mute key, restored by the next press (0: not muted).
static VOLUME_BEFORE_MUTE: AtomicU8 = AtomicU8::new(0);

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

/// The links saved in the data folder; entries that do not parse are dropped.
pub fn load_links(data_dir: &std::path::Path) -> Vec<Link> {
    #[derive(Default, Deserialize)]
    struct File(#[serde(deserialize_with = "lenient")] Vec<Link>);
    crate::infrastructure::files::load::<File>(&data_dir.join(LINKS_FILE)).ok().flatten().unwrap_or_default().0
}

/// Replace the links and save them. Blocking file I/O.
pub fn save_links(app: &App, links: Vec<Link>) -> bool {
    *app.links.lock().unwrap() = links.clone();
    crate::infrastructure::files::save(&app.data_dir.join(LINKS_FILE), &links)
}

fn links(app: &App) -> Vec<Link> {
    app.links.lock().unwrap().clone()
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

/// Last failed command by port, for the web page.
static LAST_ERRORS: std::sync::Mutex<BTreeMap<String, String>> = std::sync::Mutex::new(BTreeMap::new());

/// The ports, with the last error of each.
pub fn gateways(app: &App) -> Vec<Gateway> {
    let Some(tv) = app.tv.get() else { return Vec::new() };
    let errors = LAST_ERRORS.lock().unwrap();
    tv.ports().into_iter().map(|g| Gateway { last_error: errors.get(&g.info.node).cloned(), ..g }).collect()
}

fn gateway(app: &App, node: &str) -> Option<Gateway> {
    gateways(app).into_iter().find(|g| g.info.node == node)
}

pub fn node(app: &App) -> String {
    format!("mediadeck_{}", &app.uid[..8])
}

/// idle, playing or paused. A paused DLNA stream keeps the output but counts as paused.
pub fn playback(app: &App) -> &'static str {
    let player = app.phones_player();
    let source = player.output.current();
    let st = player.status.lock().unwrap();
    if source == Source::Network {
        let paused = st.network.as_ref().is_some_and(|n| n.state == "PAUSED_PLAYBACK");
        return if paused { "paused" } else { "playing" };
    }
    if source != Source::Idle {
        return "playing";
    }
    if app.track.lock().unwrap().status == "paused" && phone_connected(app) {
        "paused"
    } else {
        "idle"
    }
}

fn phone_connected(app: &App) -> bool {
    app.bluetooth.phones().iter().any(|p| p.connected)
}

/// Remote keys control playback; volume keys change the volume. Only while something plays
/// or is paused: otherwise the TV keeps its keys for itself.
fn on_event(app: &App, gateway: &str, e: &Event) {
    let (Some(device), Some(key)) = (&e.device, &e.key) else { return };
    if e.kind != "key" || e.origin.as_deref() == Some(&node(app)) {
        return;
    }
    let Some(link) = links(app).into_iter().find(|l| l.gateway == gateway) else { return };
    if link.volume_device() == Some(device.as_str()) {
        let v = app.volume();
        match key.as_str() {
            "volume_up" => app.set_volume(v.saturating_add(5).min(100), false),
            "volume_down" => app.set_volume(v.saturating_sub(5), false),
            // Mute toggles: the next press brings the old level back.
            "mute" => match VOLUME_BEFORE_MUTE.swap(0, Ordering::Relaxed) {
                0 if v > 0 => {
                    VOLUME_BEFORE_MUTE.store(v, Ordering::Relaxed);
                    app.set_volume(0, false);
                }
                0 => {}
                before => app.set_volume(before, false),
            },
            _ => {}
        }
        return;
    }
    let keys =
        link.remote_keys.as_ref().map(|r| r.keys.clone()).unwrap_or_else(|| AUTO_KEYS.map(String::from).to_vec());
    let wanted = link.remote_device() == Some(device.as_str()) && keys.contains(key);
    // Media keys reach the phone; DLNA playback has its own controller.
    if !wanted || playback(app) == "idle" || app.phones_player().output.current() == Source::Network {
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

/// TV keys from the ports.
pub async fn listen(app: Arc<App>) {
    let Some(tv) = app.tv.get().cloned() else { return };
    let mut events = tv.events();
    report_volume(&app, app.volume()); // the ports' virtual audio systems start at a default
    while let Some((node, event)) = events.recv().await {
        on_event(&app, &node, &event);
    }
}

/// Watches playback and phones; runs the rules of every link on each change.
pub async fn run(app: Arc<App>) {
    let mut rx = app.changed.subscribe();
    let (mut last_playback, mut last_phone, mut last_volume) = ("idle", phone_connected(&app), None::<u8>);
    let mut last_source = Source::Idle;
    loop {
        if rx.changed().await.is_err() {
            return;
        }
        let (playback, phone, source) = (playback(&app), phone_connected(&app), app.phones_player().output.current());
        if source != Source::Idle {
            last_source = source;
        }
        if playback != last_playback {
            PLAYBACK_CHANGES.fetch_add(1, Ordering::Relaxed);
            if playback == "playing" {
                fire(&app, "playing", Some(source));
            } else if last_playback == "playing" {
                fire(&app, "idle", Some(last_source));
            }
            last_playback = playback;
        }
        if phone != last_phone {
            fire(&app, if phone { "phone_connected" } else { "phone_disconnected" }, None);
            last_phone = phone;
        }
        let volume = app.volume();
        if last_volume != Some(volume) {
            last_volume = Some(volume);
            report_volume(&app, volume);
        }
    }
}

/// Remote keys that control playback.
const AUTO_KEYS: [&str; 5] = ["play", "pause", "stop", "next", "previous"];

/// The gateway's virtual audio system shows the speaker's volume on the TV.
pub fn report_volume(app: &Arc<App>, volume: u8) {
    for link in links(app) {
        if let Some(device) = link.volume_device().map(String::from) {
            // Only to a device the gateway has (a port without the virtual audio system has none).
            let known = gateway(app, &link.gateway).and_then(|g| g.devices);
            if !known.is_some_and(|d| d.devices.iter().any(|x| x.id == device)) {
                continue;
            }
            let target =
                Target { device, volume: Some(crate::mqtt::peerlink::Volume::Level(volume)), ..Default::default() };
            let mut cmd = Command::new(id(), node(app), Action::Apply);
            cmd.reply = false;
            cmd.targets.push(target);
            send(app, &link.gateway, cmd, 0);
        }
    }
}

fn fire(app: &Arc<App>, when: &str, source: Option<Source>) {
    for link in links(app) {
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
            send(app, &link.gateway, cmd, local_delay);
        }
    }
}

fn id() -> String {
    format!(
        "{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros()).unwrap_or(0)
    )
}

/// Run a command on a port, after `delay_secs` if playback did not change meanwhile (pause,
/// play, pause again restarts the wait).
fn send(app: &Arc<App>, gateway: &str, cmd: Command, delay_secs: u64) {
    let Some(tv) = app.tv.get().cloned() else { return };
    let (gateway, changes, app) = (gateway.to_string(), PLAYBACK_CHANGES.load(Ordering::Relaxed), app.clone());
    tokio::spawn(async move {
        if delay_secs > 0 {
            tokio::time::sleep(Duration::from_secs(delay_secs)).await;
            if PLAYBACK_CHANGES.load(Ordering::Relaxed) != changes {
                return;
            }
        }
        let wants_reply = cmd.reply;
        let Some(reply) = tv.run(&gateway, cmd).await else {
            return log::debug!("link {gateway}: port not found");
        };
        if wants_reply {
            record(&gateway, &reply);
            app.notify();
        }
    });
}

/// Keep the failures of a reply for the web page.
fn record(gateway: &str, reply: &Reply) {
    let failed: Vec<String> = reply
        .results
        .iter()
        .filter(|f| !f.ok)
        .map(|f| format!("{} {}: {}", f.device, f.field, f.message.clone().unwrap_or_default()))
        .collect();
    let mut errors = LAST_ERRORS.lock().unwrap();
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
        let bluetooth = Arc::new(crate::application::bluetooth::Bluetooth::new().0);
        let privilege = crate::privilege::Privilege::Started { uid: 1000 };
        let app = App::new(dir, settings, bluetooth, privilege);
        *app.links.lock().unwrap() = vec![link];
        let ports = Arc::new(FakePorts { devices, commands: Mutex::default() });
        let _ = app.tv.set(ports.clone());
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
        report_volume(&app, 40);
        let commands = sent(&ports).await;
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].1.targets[0].volume, Some(crate::mqtt::peerlink::Volume::Level(40)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn no_volume_for_a_port_without_the_device() {
        let link = Link { gateway: "tv1".into(), auto: true, ..Default::default() };
        let (app, ports) = app_with(link, vec!["tv"]);
        report_volume(&app, 40);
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
        fire(&app, "playing", Some(Source::Bluetooth));
        fire(&app, "idle", Some(Source::Bluetooth));
        let commands = sent(&ports).await;
        assert_eq!(commands.len(), 1);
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
