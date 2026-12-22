use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Gateway name for the whole board: Home Assistant, other apps and (first 14 characters)
    /// the TV's input list. HDMI 2 and up add " HDMI N". Default: `CEC_NAME`, else the board model.
    pub name: String,
    pub http: HttpConfig,
    pub cec: CecConfig,
    pub hid: HidConfig,
    pub bluetooth: BluetoothConfig,
    pub mqtt: MqttConfig,
    pub ha: HaConfig,
    /// Quirk overrides by vendor id, e.g. `"0000F0": {"min_gap_ms": 400}`.
    pub quirks: BTreeMap<String, crate::cec::quirks::QuirkOverride>,
    /// The file exists but could not be read: saving is off, so the defaults in use never
    /// replace it.
    #[serde(skip)]
    pub unreadable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpConfig {
    pub port: u16,
    /// Web UI password, from `WEB_PASSWORD` (or the Home Assistant app option `web_password`);
    /// never saved. Empty: no login (Home Assistant ingress never needs it).
    #[serde(skip)]
    pub token: String,
    /// Host names the web UI may be opened with, besides IP addresses, localhost and *.local.
    pub allowed_hosts: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CecConfig {
    /// Use this HDMI port. A turned off port is still found and shown, but not opened.
    pub enabled: bool,
    /// How the board shows up on the bus: playback, recorder or tuner.
    pub device_type: String,
    /// Physical address to use when the adapter has none (TV off), e.g. "2.0.0.0". Empty: from EDID.
    pub physical_address: String,
    /// Act as the audio system so TV volume keys reach consumers. The TV mutes its own speakers.
    pub audio_system: bool,
    /// Publish events (keys, power and source changes) over MQTT. Off: only the state.
    pub report_events: bool,
    /// Offer device controls to Home Assistant over MQTT. Off: read-only entities. The `cmd`
    /// topic for other apps works either way.
    pub mqtt_controls: bool,
    /// Also see messages between other devices (needs CAP_NET_ADMIN and driver support).
    pub monitor_all: bool,
    /// Allow raw CEC frames over HTTP (debugging).
    pub allow_raw: bool,
    pub power_poll_secs: u64,
    /// Devices whose power is polled.
    pub power_poll: Vec<String>,
    /// After a session's command, changes on that device are side effects for this long.
    pub settle_secs: u64,
    /// A session whose owner went offline is ended (with restore) after this long.
    pub orphan_timeout_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HidConfig {
    /// Read phone keys (Bluetooth keyboards) from /dev/input.
    pub enabled: bool,
    /// Device that receives the keys: a device id, or "source" for the current source.
    pub target: String,
    /// Extra input devices by Bluetooth address, besides Bluetooth keyboards.
    pub devices: Vec<String>,
    /// evdev key name (e.g. KEY_HOMEPAGE) to CEC key name (e.g. home).
    pub keymap: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BluetoothConfig {
    pub adapter: String,
    /// auto, default, passive or off (see design 11.4).
    pub agent: String,
    pub pairing_window_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub discovery_prefix: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HaConfig {
    /// Remote keys offered as Home Assistant buttons.
    pub key_buttons: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: String::new(),
            http: HttpConfig { port: 8781, token: String::new(), allowed_hosts: Vec::new() },
            cec: CecConfig::default(),
            hid: HidConfig::default(),
            bluetooth: BluetoothConfig { adapter: "hci0".into(), agent: "auto".into(), pairing_window_secs: 120 },
            mqtt: MqttConfig::default(),
            ha: HaConfig {
                key_buttons: ["up", "down", "left", "right", "ok", "back", "home"].map(String::from).to_vec(),
            },
            quirks: BTreeMap::new(),
            unreadable: false,
        }
    }
}

impl Default for HttpConfig {
    fn default() -> Self {
        Config::default().http
    }
}

impl Default for CecConfig {
    fn default() -> Self {
        CecConfig {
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
            orphan_timeout_secs: 600,
        }
    }
}

impl Default for HidConfig {
    fn default() -> Self {
        HidConfig { enabled: true, target: "tv".into(), devices: Vec::new(), keymap: BTreeMap::new() }
    }
}

impl Default for BluetoothConfig {
    fn default() -> Self {
        Config::default().bluetooth
    }
}

impl Default for MqttConfig {
    fn default() -> Self {
        MqttConfig {
            enabled: true,
            host: "localhost".into(),
            port: 1883,
            username: String::new(),
            password: String::new(),
            discovery_prefix: "homeassistant".into(),
        }
    }
}

impl Default for HaConfig {
    fn default() -> Self {
        Config::default().ha
    }
}

impl Config {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("config.json")
    }

    fn from_file(data_dir: &Path) -> std::io::Result<Config> {
        Ok(crate::store::load::<Config>(&Self::path(data_dir))?.unwrap_or_default())
    }

    fn read(dir: &Path) -> Config {
        Self::from_file(dir).unwrap_or_else(|e| {
            log::error!("cannot read {}: {e}; using defaults and not saving", Self::path(dir).display());
            Config { unreadable: true, ..Config::default() }
        })
    }

    /// The board settings (`BOARD_KEYS`) from `/data/config.json`, with the environment.
    pub fn load_board(data_dir: &Path) -> Config {
        let mut cfg = Self::read(data_dir);
        cfg.apply_env();
        if cfg.http.token.is_empty() {
            cfg.http.token = ha_option(data_dir, "web_password").unwrap_or_default();
        }
        cfg.sanitize();
        if cfg.name.is_empty() {
            cfg.name = env_var("CEC_NAME").unwrap_or_else(default_name);
        }
        cfg
    }

    /// Settings of the gateway on one HDMI port: its own file, plus the board settings.
    pub fn load_port(dir: &Path, board: &Config) -> Config {
        let mut cfg = Self::read(dir);
        cfg.set_board(board);
        cfg.sanitize();
        cfg
    }

    /// Take the board settings (not those of one HDMI port) from `board`.
    pub fn set_board(&mut self, board: &Config) {
        self.name = board.name.clone();
        self.http = board.http.clone();
        self.mqtt = board.mqtt.clone();
        self.bluetooth = board.bluetooth.clone();
        self.hid = board.hid.clone();
    }

    /// Deployment settings: the environment always wins (empty means unset, as app stores
    /// fill in blank fields), but is never written to the file.
    fn apply_env(&mut self) {
        let env = env_var;
        if let Some(v) = env("BT_ADAPTER") {
            self.bluetooth.adapter = v;
        }
        if let Some(v) = env("WEB_PASSWORD") {
            self.http.token = v;
        }
        if let Some(v) = env("MQTT_ENABLED") {
            self.mqtt.enabled = !matches!(v.trim().to_lowercase().as_str(), "false" | "0" | "no" | "off");
        }
        match env("CEC_HTTP_PORT").and_then(|v| v.parse().ok()) {
            Some(p) => self.http.port = p,
            // Home Assistant ingress expects the port in the app's config.yaml.
            None if env("SUPERVISOR_TOKEN").is_some() => self.http.port = HttpConfig::default().port,
            None => {}
        }
        if let Some(v) = env("MQTT_HOST") {
            self.mqtt.enabled = true;
            self.mqtt.host = v;
        }
        if let Some(p) = env("MQTT_PORT").and_then(|v| v.parse().ok()) {
            self.mqtt.port = p;
        }
        if let Some(v) = env("MQTT_USERNAME") {
            self.mqtt.username = v;
        }
        if let Some(v) = env("MQTT_PASSWORD") {
            self.mqtt.password = v;
        }
    }

    /// This config with the values that came from the environment put back to `file`.
    fn without_env(&self, file: &Config) -> Config {
        let env = |k: &str| env_var(k).is_some();
        let mut out = self.clone();
        if env("BT_ADAPTER") {
            out.bluetooth.adapter = file.bluetooth.adapter.clone();
        }
        if env("CEC_HTTP_PORT") || env("SUPERVISOR_TOKEN") {
            out.http.port = file.http.port;
        }
        if env("MQTT_HOST") || env("MQTT_ENABLED") {
            out.mqtt.enabled = file.mqtt.enabled;
        }
        if env("MQTT_HOST") {
            out.mqtt.host = file.mqtt.host.clone();
        }
        if env("MQTT_PORT") {
            out.mqtt.port = file.mqtt.port;
        }
        if env("MQTT_USERNAME") {
            out.mqtt.username = file.mqtt.username.clone();
        }
        if env("MQTT_PASSWORD") {
            out.mqtt.password = file.mqtt.password.clone();
        }
        out
    }

    pub fn sanitize(&mut self) {
        if !["playback", "recorder", "tuner"].contains(&self.cec.device_type.as_str()) {
            self.cec.device_type = "playback".into();
        }
        if !["auto", "default", "passive", "off"].contains(&self.bluetooth.agent.as_str()) {
            self.bluetooth.agent = "auto".into();
        }
        self.cec.power_poll_secs = self.cec.power_poll_secs.clamp(5, 3600);
        self.cec.settle_secs = self.cec.settle_secs.clamp(1, 120);
        self.bluetooth.pairing_window_secs = self.bluetooth.pairing_window_secs.clamp(10, 600);
        self.name = self.name.trim().chars().take(60).collect();
    }

    /// Name in the TV's input list: the gateway name, 14 ASCII characters at most.
    pub fn osd_name(&self) -> String {
        self.name.chars().filter(char::is_ascii).take(14).collect()
    }

    /// Write the board settings to `/data/config.json`. Blocking. False when the file was
    /// unreadable at start: the user's settings are there, defaults must not replace them.
    pub fn save_board(&self, data_dir: &Path) -> bool {
        let file = Self::from_file(data_dir).unwrap_or_default();
        self.save_keys(data_dir, &self.without_env(&file), true)
    }

    /// Write this port's settings to its own folder. Blocking.
    pub fn save_port(&self, dir: &Path) -> bool {
        self.save_keys(dir, self, false)
    }

    fn save_keys(&self, dir: &Path, cfg: &Config, board: bool) -> bool {
        if self.unreadable {
            return false;
        }
        let Ok(serde_json::Value::Object(mut map)) = serde_json::to_value(cfg) else { return false };
        map.retain(|k, _| BOARD_KEYS.contains(&k.as_str()) == board);
        crate::store::save(&Self::path(dir), &map)
    }
}

/// Settings of the whole board, in `/data/config.json`; the rest belongs to each HDMI port.
const BOARD_KEYS: [&str; 5] = ["name", "http", "mqtt", "bluetooth", "hid"];

/// An environment variable; empty counts as unset.
fn env_var(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// A Home Assistant app option (`/data/options.json`); empty counts as unset.
fn ha_option(data_dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(data_dir.join("options.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get(key)?.as_str().map(str::trim).filter(|v| !v.is_empty()).map(String::from)
}

/// The board model, "Raspberry Pi 4 Model B". Not the host name: in a container that is the
/// container id.
fn default_name() -> String {
    std::fs::read_to_string("/proc/device-tree/model")
        .map(|s| shorten_model(s.trim_end_matches('\0').trim()).to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "HDMI-CEC gateway".into())
}

/// "Raspberry Pi 4 Model B Rev 1.4" -> "Raspberry Pi 4 Model B".
fn shorten_model(model: &str) -> &str {
    model.split(" Rev ").next().unwrap_or(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names() {
        assert_eq!(shorten_model("Raspberry Pi 4 Model B Rev 1.4"), "Raspberry Pi 4 Model B");
        assert_eq!(shorten_model("Radxa ROCK 5B"), "Radxa ROCK 5B");
    }

    #[test]
    fn board_and_port_files_split_the_keys() {
        let dir = std::env::temp_dir().join(format!("b2c-cfg-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("port")).unwrap();
        let mut c = Config { name: "TV".into(), ..Default::default() };
        c.mqtt.password = "pw".into();
        assert!(c.save_board(&dir) && c.save_port(&dir.join("port")));
        let board = std::fs::read_to_string(dir.join("config.json")).unwrap();
        let port = std::fs::read_to_string(dir.join("port/config.json")).unwrap();
        assert!(board.contains("\"pw\"") && board.contains("\"TV\"") && !board.contains("audio_system"));
        assert!(!port.contains("\"TV\"") && !port.contains("\"mqtt\"") && !port.contains("\"pw\""));
        assert!(port.contains("audio_system"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_limits() {
        let mut c = Config::default();
        c.cec.device_type = "tv".into();
        c.name = " a very long name for a tv ".into();
        c.sanitize();
        assert_eq!(c.cec.device_type, "playback");
        assert_eq!(c.osd_name(), "a very long na");
    }
}
