//! The settings of one MediaDeck: what the user chose, and the rules that keep it valid.

use crate::domain::cec::quirks::QuirkOverride;
use crate::domain::players::{self, Group};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_NAME: &str = "MediaDeck";
const MAX_NAME_CHARS: usize = 60;
const MAX_OUTPUTS: usize = 8;
const MAX_OUTPUT_DELAY_MS: u32 = 2000;
/// Lip sync moves a video's sound by at most this much, either way.
const MAX_LIP_SYNC_MS: i32 = 1000;
const MAX_ALSA_DEVICE_LEN: usize = 100;
const MAX_ALSA_MIXER_LEN: usize = 64;
const TV_NAME_CHARS: usize = 14;
const DEVICE_TYPES: [&str; 3] = ["playback", "recorder", "tuner"];
const AGENTS: [&str; 3] = ["auto", "default", "passive"];

/// ALSA PCM plugins that may be named. ALSA also accepts inline configuration in a device
/// name, including the `file` plugin with `|command`, which runs a program.
const ALSA_PLUGINS: &[&str] =
    &["default", "sysdefault", "hw", "plughw", "plug", "dmix", "front", "iec958", "hdmi", "null", "pulse", "pipewire"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Name on phones, in Home Assistant and (first 14 characters) in the TV's input list.
    pub name: String,
    pub web: Web,
    pub mqtt: Mqtt,
    pub bluetooth: Bluetooth,
    pub keys: Keys,
    pub audio: Audio,
    pub dlna: Dlna,
    /// HDMI-CEC for every HDMI port.
    pub cec: Cec,
    /// Photos and video on the output set to "Video & Audio".
    pub display: Display,
    /// HDMI-CEC settings by HDMI port key.
    pub tv: BTreeMap<String, TvPort>,
    /// The user's own Activities, the Rules that start them, and the cables they drew.
    pub activities: Activities,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Activities {
    pub own: Vec<crate::domain::activities::Activity>,
    pub rules: Vec<crate::domain::rules::Rule>,
    pub connections: Vec<crate::domain::activities::Connection>,
}

impl Activities {
    fn sanitize(&mut self) {
        crate::domain::activities::sanitize_own(&mut self.own);
        let own: Vec<String> = self.own.iter().map(|a| a.id.clone()).collect();
        let known = |id: &str| {
            [crate::domain::activities::MUSIC, crate::domain::activities::ALL_OFF].contains(&id)
                || own.iter().any(|o| o == id)
        };
        crate::domain::rules::sanitize(&mut self.rules, known);
        crate::domain::activities::sanitize_drawn(&mut self.connections);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Web {
    pub port: u16,
    /// Host names the web page may be opened with, besides IP addresses, localhost and *.local.
    pub allowed_hosts: Vec<String>,
    /// Never saved: it comes from the environment. Empty: no login.
    #[serde(skip)]
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mqtt {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub discovery_prefix: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bluetooth {
    /// The Bluetooth Module is on: phones play here and pair.
    pub enabled: bool,
    /// hci0, hci1, ...
    pub adapter: String,
    /// The pairing agent. "auto": the default agent only while the pairing window is open, or
    /// when no other program has one. "default": always. "passive": never; another service on
    /// this host pairs phones.
    pub agent: String,
    /// Switch the adapter off and on before pairing. It helps some Realtek adapters that stop
    /// taking new connections, but cuts Bluetooth for every program on the host for 2 s.
    pub restart_adapter: bool,
    /// Seconds MediaDeck stays visible and pairable after "Pair".
    pub pairing_window_secs: u64,
    /// SBC max bitpool offered to phones. 35 = Wi-Fi friendly, 53 = best quality.
    pub max_bitpool: u8,
    /// Keep two phones connected; the one that starts playing last wins.
    pub multipoint: bool,
    pub reconnect_on_start: bool,
}

/// Phone keys: Bluetooth keyboards and remotes that control the TV.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    pub enabled: bool,
    /// Device that receives the keys: a device id, or "source" for the current source.
    pub target: String,
    /// Extra input devices by Bluetooth address, besides Bluetooth keyboards.
    pub devices: Vec<String>,
    /// evdev key name (KEY_HOMEPAGE) to CEC key name (home).
    pub keymap: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    /// The Sound cards Module is on: outputs play.
    pub enabled: bool,
    pub outputs: Vec<Output>,
    /// Outputs that play the same sound, in sync (see `players`).
    pub groups: Vec<Group>,
    /// The player phones play on.
    pub phones_play_on: String,
    /// Output buffer (jitter buffer) in milliseconds.
    pub latency_ms: u32,
    /// Highest volume a source may set.
    pub max_volume: u8,
    /// Resume the phone after Home Assistant or DLNA playback ends.
    pub resume_bluetooth: bool,
    /// Reset output volumes to their defaults when playback starts after a long silence.
    pub restore_default_volumes: bool,
    /// Keep enabled HDMI outputs on with the receiver's learned EDID.
    pub keep_hdmi_on: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    /// ALSA device, e.g. "plughw:CARD=rockchipes8316,DEV=0".
    pub device: String,
    pub name: String,
    pub enabled: bool,
    /// Extra delay to line up with slower outputs (TVs add 50-150 ms).
    pub delay_ms: u32,
    /// 0..100: the output's volume when it plays alone, its level when it is in a group.
    pub volume: u8,
    pub default_volume: u8,
    /// "" = software volume, "auto" = the card's mixer if found, else an ALSA mixer control.
    pub mixer: String,
    /// "audio": sound only. "video": sound, photos and video (one output at most).
    /// "control": neither; only HDMI-CEC uses its port.
    pub use_for: String,
    /// Videos on this output: their sound plays this much later (negative: earlier), to match
    /// a TV that shows the picture late.
    pub lip_sync_ms: i32,
    /// Share the card with other programs through ALSA's dmix, instead of holding it alone.
    pub share: bool,
}

/// The Display Module: photos and video on one HDMI output, through the player process.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Display {
    pub enabled: bool,
}

impl Default for Display {
    fn default() -> Self {
        Display { enabled: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dlna {
    pub enabled: bool,
}

/// The HDMI-CEC Module: TV and receiver control on every HDMI port.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cec {
    pub enabled: bool,
}

/// HDMI-CEC on one HDMI port.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TvPort {
    /// A turned off port is still found and shown, but not opened.
    pub enabled: bool,
    /// How the board shows up on the bus: playback, recorder or tuner.
    pub device_type: String,
    /// Used when the adapter has none (TV off), e.g. "2.0.0.0". Empty: from EDID.
    pub physical_address: String,
    /// Act as the audio system so TV volume keys reach MediaDeck. The TV mutes its speakers.
    pub audio_system: bool,
    /// Publish keys, power and source changes over MQTT. Off: only the state.
    pub report_events: bool,
    /// Offer device controls to Home Assistant. Off: read-only entities.
    pub mqtt_controls: bool,
    /// Also see messages between other devices (needs CAP_NET_ADMIN and driver support).
    pub monitor_all: bool,
    /// Allow raw CEC frames over HTTP, for debugging.
    pub allow_raw: bool,
    pub power_poll_secs: u64,
    /// Devices whose power is polled.
    pub power_poll: Vec<String>,
    /// After a session's command, changes on that device are side effects for this long.
    pub settle_secs: u64,
    /// Remote keys offered as Home Assistant buttons.
    pub key_buttons: Vec<String>,
    /// Quirk overrides by vendor id, e.g. `"0000F0": {"min_gap_ms": 400}`.
    pub quirks: BTreeMap<String, QuirkOverride>,
    /// Devices turned off by the user: not on Home, in Activities or in Home Assistant.
    pub disabled: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            name: DEFAULT_NAME.into(),
            web: Web::default(),
            mqtt: Mqtt::default(),
            bluetooth: Bluetooth::default(),
            keys: Keys::default(),
            audio: Audio::default(),
            dlna: Dlna { enabled: true },
            cec: Cec::default(),
            display: Display::default(),
            tv: BTreeMap::new(),
            activities: Activities::default(),
        }
    }
}

impl Default for Web {
    fn default() -> Self {
        Web { port: 8780, allowed_hosts: Vec::new(), password: String::new() }
    }
}

impl Default for Mqtt {
    fn default() -> Self {
        Mqtt {
            enabled: true,
            host: "localhost".into(),
            port: 1883,
            username: String::new(),
            password: String::new(),
            discovery_prefix: "homeassistant".into(),
        }
    }
}

impl Default for Bluetooth {
    fn default() -> Self {
        Bluetooth {
            enabled: true,
            adapter: "hci0".into(),
            agent: "auto".into(),
            restart_adapter: false,
            pairing_window_secs: 120,
            max_bitpool: 35,
            multipoint: true,
            reconnect_on_start: true,
        }
    }
}

impl Default for Keys {
    fn default() -> Self {
        Keys { enabled: true, target: "tv".into(), devices: Vec::new(), keymap: BTreeMap::new() }
    }
}

impl Default for Audio {
    fn default() -> Self {
        Audio {
            enabled: true,
            outputs: vec![Output::default()],
            groups: Vec::new(),
            phones_play_on: String::new(),
            latency_ms: 200,
            max_volume: 100,
            resume_bluetooth: true,
            restore_default_volumes: true,
            keep_hdmi_on: false,
        }
    }
}

impl Default for Output {
    fn default() -> Self {
        Output {
            device: "default".into(),
            name: "Default".into(),
            enabled: true,
            delay_ms: 0,
            volume: 100,
            default_volume: 100,
            mixer: String::new(),
            use_for: "audio".into(),
            lip_sync_ms: 0,
            share: false,
        }
    }
}

impl Default for Cec {
    fn default() -> Self {
        Cec { enabled: true }
    }
}

impl Default for Dlna {
    fn default() -> Self {
        Dlna { enabled: true }
    }
}

impl Default for TvPort {
    fn default() -> Self {
        TvPort {
            enabled: true,
            device_type: "playback".into(),
            physical_address: String::new(),
            audio_system: false,
            report_events: true,
            mqtt_controls: true,
            monitor_all: false,
            allow_raw: false,
            power_poll_secs: 30,
            power_poll: vec!["tv".into(), "audio".into()],
            settle_secs: 10,
            key_buttons: ["up", "down", "left", "right", "ok", "back", "home"].map(String::from).to_vec(),
            quirks: BTreeMap::new(),
            disabled: Vec::new(),
        }
    }
}

/// Something `sanitize` dropped or changed, for the log.
#[derive(Debug, PartialEq)]
pub enum Correction {
    UnsafeOutput(String),
    UnsafeMixer(String),
}

impl Settings {
    /// Bring every value into its allowed range. Returns what had to be dropped.
    pub fn sanitize(&mut self) -> Vec<Correction> {
        self.name = self.name.trim().chars().take(MAX_NAME_CHARS).collect();
        if self.name.is_empty() {
            self.name = DEFAULT_NAME.into();
        }
        self.bluetooth.sanitize();
        let corrections = self.audio.sanitize();
        self.tv.values_mut().for_each(TvPort::sanitize);
        self.activities.sanitize();
        // Below 1024 the board would have to keep root for the page; 0 would be a random port.
        if self.web.port < 1024 {
            self.web.port = Web::default().port;
        }
        corrections
    }

    /// Name in the TV's input list: 14 ASCII characters at most.
    pub fn tv_name(&self) -> String {
        self.name.chars().filter(char::is_ascii).take(TV_NAME_CHARS).collect()
    }

    /// The settings of one HDMI port; defaults for a port seen for the first time.
    pub fn tv_port(&self, key: &str) -> TvPort {
        self.tv.get(key).cloned().unwrap_or_default()
    }
}

impl Bluetooth {
    fn sanitize(&mut self) {
        if !AGENTS.contains(&self.agent.as_str()) {
            self.agent = Bluetooth::default().agent;
        }
        self.pairing_window_secs = self.pairing_window_secs.clamp(10, 600);
        self.max_bitpool = self.max_bitpool.clamp(2, 53);
    }
}

impl Audio {
    fn sanitize(&mut self) -> Vec<Correction> {
        self.max_volume = self.max_volume.clamp(1, 100);
        self.latency_ms = self.latency_ms.clamp(40, 1000);
        let mut corrections = Vec::new();
        self.outputs.retain(|o| {
            let ok = safe_alsa_device(o.device.trim());
            if !ok {
                corrections.push(Correction::UnsafeOutput(o.device.clone()));
            }
            ok
        });
        let mut seen = std::collections::HashSet::new();
        self.outputs.retain(|o| seen.insert(o.device.trim().to_string()));
        self.outputs.truncate(MAX_OUTPUTS);
        for o in &mut self.outputs {
            if let Some(c) = o.sanitize() {
                corrections.push(c);
            }
        }
        if self.outputs.is_empty() {
            self.outputs.push(Output::default());
        }
        // One output shows video: choosing another changes only that one.
        let mut video = false;
        for o in self.outputs.iter_mut().filter(|o| o.use_for == "video") {
            if std::mem::replace(&mut video, true) {
                o.use_for = "audio".into();
            }
        }
        players::sanitize_groups(self);
        corrections
    }

    pub fn output(&self, device: &str) -> Option<&Output> {
        self.outputs.iter().find(|o| o.device == device)
    }

    pub fn output_mut(&mut self, device: &str) -> Option<&mut Output> {
        self.outputs.iter_mut().find(|o| o.device == device)
    }

    /// The output that shows photos and video, if one is on and set to "Video & Audio".
    pub fn video_output(&self) -> Option<&Output> {
        self.outputs.iter().find(|o| o.enabled && o.use_for == "video")
    }
}

impl Output {
    fn sanitize(&mut self) -> Option<Correction> {
        self.volume = self.volume.min(100);
        self.default_volume = self.default_volume.min(100);
        self.delay_ms = self.delay_ms.min(MAX_OUTPUT_DELAY_MS);
        self.lip_sync_ms = self.lip_sync_ms.clamp(-MAX_LIP_SYNC_MS, MAX_LIP_SYNC_MS);
        self.device = self.device.trim().to_string();
        self.mixer = self.mixer.trim().to_string();
        if !crate::domain::screen::USE_FOR.contains(&self.use_for.as_str()) {
            self.use_for = "audio".into();
        }
        if self.name.trim().is_empty() {
            self.name = self.device.clone();
        }
        if self.mixer.is_empty() || safe_alsa_mixer(&self.mixer) {
            return None;
        }
        Some(Correction::UnsafeMixer(std::mem::take(&mut self.mixer)))
    }

    /// It plays sound: on, and not "Control only".
    pub fn plays(&self) -> bool {
        self.enabled && self.use_for != "control"
    }

    /// The ALSA device as it is opened: through dmix when shared and it names a card.
    pub fn pcm_name(&self) -> String {
        shared_pcm(&self.device).filter(|_| self.share).unwrap_or_else(|| self.device.clone())
    }

    /// Same output, ignoring what changes live without reopening the device.
    pub fn same_device_setup(&self, other: &Output) -> bool {
        let live = |o: &Output| Output { volume: 0, default_volume: 0, name: String::new(), ..o.clone() };
        live(self) == live(other)
    }
}

impl TvPort {
    fn sanitize(&mut self) {
        if !DEVICE_TYPES.contains(&self.device_type.as_str()) {
            self.device_type = TvPort::default().device_type;
        }
        self.power_poll_secs = self.power_poll_secs.clamp(5, 3600);
        self.settle_secs = self.settle_secs.clamp(1, 120);
        self.disabled.retain(|id| !id.is_empty() && id.len() <= 64);
        self.disabled.sort();
        self.disabled.dedup();
        self.disabled.truncate(32);
    }

    /// Whether the user turned this device off.
    pub fn disabled(&self, id: &str) -> bool {
        self.disabled.iter().any(|d| d == id)
    }

    /// Settings that only take effect when the adapter opens again.
    pub fn needs_reopen(&self, other: &TvPort) -> bool {
        let opened = |p: &TvPort| TvPort {
            report_events: true,
            mqtt_controls: true,
            enabled: true,
            key_buttons: Vec::new(),
            ..p.clone()
        };
        opened(self) != opened(other)
    }
}

/// A plain ALSA device name such as `plughw:CARD=rockchipes8316,DEV=0`.
pub fn safe_alsa_device(s: &str) -> bool {
    let (plugin, args) = s.split_once(':').unwrap_or((s, ""));
    s.len() <= MAX_ALSA_DEVICE_LEN
        && ALSA_PLUGINS.contains(&plugin)
        && args.chars().all(|c| c.is_ascii_alphanumeric() || "_-.:=,".contains(c))
}

/// A card's device opened through dmix, which mixes it with other programs that open the card
/// the same way; plug converts the rate and format to dmix's. "plughw:CARD=x,DEV=0" →
/// "plug:'dmix:CARD=x,DEV=0'". None: not a card's device (`default`, `pulse`...).
pub fn shared_pcm(device: &str) -> Option<String> {
    let args = device.strip_prefix("plughw:").or_else(|| device.strip_prefix("hw:"))?;
    Some(format!("plug:'dmix:{args}'"))
}

/// The card's device of a shared one: "plug:'dmix:CARD=x,DEV=0'" → "plughw:CARD=x,DEV=0".
pub fn unshared_pcm(name: &str) -> Option<String> {
    let args = name.strip_prefix("plug:'dmix:")?.strip_suffix('\'')?;
    Some(format!("plughw:{args}"))
}

/// A plain mixer control name such as `DAC` or `Headphone Mixer`.
pub fn safe_alsa_mixer(s: &str) -> bool {
    s.len() <= MAX_ALSA_MIXER_LEN && s.chars().all(|c| c.is_ascii_alphanumeric() || " _-.".contains(c))
}

/// Values from the deployment (environment, app options). They win over the saved settings
/// and are never written back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    pub adapter: Option<String>,
    pub web_port: Option<u16>,
    pub web_password: Option<String>,
    pub mqtt_enabled: Option<bool>,
    pub mqtt_host: Option<String>,
    pub mqtt_port: Option<u16>,
    pub mqtt_username: Option<String>,
    pub mqtt_password: Option<String>,
    /// Outputs for the first start only; afterwards the user owns the list.
    pub first_outputs: Option<Vec<String>>,
    /// Name when the user has set none, such as the board model.
    pub default_name: Option<String>,
}

impl Overrides {
    /// Settings for the very first start, before any file exists.
    pub fn first_settings(&self) -> Settings {
        let mut s = Settings::default();
        if let Some(name) = &self.default_name {
            s.name = name.clone();
        }
        if let Some(devices) = &self.first_outputs {
            s.audio.outputs =
                devices.iter().map(|d| Output { device: d.clone(), name: d.clone(), ..Default::default() }).collect();
        }
        s
    }

    /// The settings in use: the saved ones with the deployment values on top.
    pub fn apply(&self, saved: &Settings) -> Settings {
        let mut s = saved.clone();
        set(&mut s.bluetooth.adapter, &self.adapter);
        set(&mut s.web.port, &self.web_port);
        set(&mut s.web.password, &self.web_password);
        if self.mqtt_host.is_some() {
            s.mqtt.enabled = true;
        }
        set(&mut s.mqtt.enabled, &self.mqtt_enabled);
        set(&mut s.mqtt.host, &self.mqtt_host);
        set(&mut s.mqtt.port, &self.mqtt_port);
        set(&mut s.mqtt.username, &self.mqtt_username);
        set(&mut s.mqtt.password, &self.mqtt_password);
        s
    }

    /// The deployment turns MQTT on or off: the page cannot.
    pub fn mqtt_switched(&self) -> bool {
        self.mqtt_enabled.is_some() || self.mqtt_host.is_some()
    }

    /// Settings to save after a change: `edited` with the deployment values put back to
    /// what `saved` had, so they never reach the file.
    pub fn to_save(&self, edited: &Settings, saved: &Settings) -> Settings {
        let mut s = edited.clone();
        keep(&mut s.bluetooth.adapter, &saved.bluetooth.adapter, &self.adapter);
        keep(&mut s.web.port, &saved.web.port, &self.web_port);
        s.web.password.clear();
        if self.mqtt_switched() {
            s.mqtt.enabled = saved.mqtt.enabled;
        }
        keep(&mut s.mqtt.host, &saved.mqtt.host, &self.mqtt_host);
        keep(&mut s.mqtt.port, &saved.mqtt.port, &self.mqtt_port);
        keep(&mut s.mqtt.username, &saved.mqtt.username, &self.mqtt_username);
        keep(&mut s.mqtt.password, &saved.mqtt.password, &self.mqtt_password);
        s
    }
}

fn set<T: Clone>(field: &mut T, value: &Option<T>) {
    if let Some(v) = value {
        *field = v.clone();
    }
}

fn keep<T: Clone, U>(field: &mut T, saved: &T, overridden: &Option<U>) {
    if overridden.is_some() {
        *field = saved.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_output_opens_its_card_through_dmix() {
        let mut o = Output { device: "plughw:CARD=Jack,DEV=0".into(), ..Default::default() };
        assert_eq!(o.pcm_name(), "plughw:CARD=Jack,DEV=0");
        o.share = true;
        assert_eq!(o.pcm_name(), "plug:'dmix:CARD=Jack,DEV=0'");
        assert_eq!(unshared_pcm(&o.pcm_name()).as_deref(), Some("plughw:CARD=Jack,DEV=0"));
        o.device = "default".into();
        assert_eq!(o.pcm_name(), "default", "not a card's device: as it is");
    }

    #[test]
    fn alsa_names() {
        assert!(safe_alsa_device("default"));
        assert!(safe_alsa_device("plughw:CARD=rockchipes8316,DEV=0"));
        assert!(safe_alsa_device("plug:dmix:CARD=x"));
        assert!(!safe_alsa_device("file:'|sh -c id'"));
        assert!(!safe_alsa_device("file:FILE=/data/x"));
        assert!(!safe_alsa_device("plughw:{type hooks}"));
        assert!(!safe_alsa_device("plughw:CARD=x DEV=0"));
        assert!(safe_alsa_mixer("Headphone Mixer"));
        assert!(!safe_alsa_mixer("DAC'"));
    }

    #[test]
    fn sanitize_drops_unsafe_outputs_and_mixers() {
        let mut s = Settings::default();
        s.audio.outputs = vec![
            Output { device: "file:'|touch /tmp/x'".into(), ..Default::default() },
            Output { device: "hw:1,0".into(), mixer: "x;y".into(), ..Default::default() },
        ];
        let corrections = s.sanitize();
        assert_eq!(s.audio.outputs.len(), 1);
        assert_eq!(s.audio.outputs[0].mixer, "");
        assert_eq!(corrections.len(), 2);
    }

    #[test]
    fn sanitize_keeps_values_in_range() {
        let mut s = Settings { name: "  ".into(), ..Default::default() };
        s.audio.outputs[0].volume = 200;
        s.bluetooth.agent = "always".into();
        s.tv.insert("p".into(), TvPort { device_type: "tv".into(), ..Default::default() });
        s.sanitize();
        assert_eq!(s.name, DEFAULT_NAME);
        assert_eq!(s.audio.outputs[0].volume, 100);
        assert_eq!(s.bluetooth.agent, "auto");
        assert_eq!(s.tv_port("p").device_type, "playback");
    }

    #[test]
    fn tv_name_is_short_ascii() {
        let s = Settings { name: "Living room speaker".into(), ..Default::default() };
        assert_eq!(s.tv_name(), "Living room sp");
    }

    #[test]
    fn deployment_values_are_used_but_never_saved() {
        let o =
            Overrides { mqtt_host: Some("broker".into()), web_password: Some("secret".into()), ..Default::default() };
        let saved = Settings { mqtt: Mqtt { enabled: false, ..Default::default() }, ..Default::default() };
        let mut used = o.apply(&saved);
        assert!(used.mqtt.enabled);
        assert_eq!((used.mqtt.host.as_str(), used.web.password.as_str()), ("broker", "secret"));
        used.name = "Kitchen".into();
        let to_save = o.to_save(&used, &saved);
        assert_eq!(to_save.name, "Kitchen");
        assert_eq!(to_save.mqtt, saved.mqtt);
        assert!(to_save.web.password.is_empty());
    }

    #[test]
    fn first_start_uses_the_deployment_outputs_and_name() {
        let o = Overrides {
            first_outputs: Some(vec!["hw:1,0".into()]),
            default_name: Some("ROCK 5B".into()),
            ..Default::default()
        };
        let s = o.first_settings();
        assert_eq!((s.name.as_str(), s.audio.outputs[0].device.as_str()), ("ROCK 5B", "hw:1,0"));
    }

    #[test]
    fn reopen_only_for_settings_read_at_open() {
        let p = TvPort::default();
        assert!(!p.needs_reopen(&TvPort { mqtt_controls: false, ..p.clone() }));
        assert!(p.needs_reopen(&TvPort { audio_system: true, ..p.clone() }));
    }
}
