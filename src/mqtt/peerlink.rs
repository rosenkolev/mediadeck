//! The HDMI-CEC messages: devices, their state, commands and replies. Other programs send
//! commands on a port's `cmd` topic ([ADR 0002](../../docs/adr/0002-tv-control-on-this-board-only.md)).
//!
//! Only data types and small pure helpers.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// Breaking protocol changes increase this.
pub const PEER_API: u32 = 1;
/// Retained `info` of every peer lives at `peerlink/<node>`.
pub const DISCOVERY_ROOT: &str = "peerlink";

pub fn discovery_topic(node: &str) -> String {
    format!("{DISCOVERY_ROOT}/{node}")
}

/// Topic a gateway replies on for the sender `from`.
pub fn reply_topic(base: &str, from: &str) -> String {
    format!("{base}/reply/{from}")
}

/// Node names and senders: `[a-z0-9_-]{1,64}`, safe as one MQTT topic level.
pub fn valid_node(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A peer's `base` is safe to subscribe under: one plain topic prefix (no wildcards, no empty
/// level at either end) that does not overlap `own`.
pub fn safe_base(base: &str, own: &str) -> bool {
    let plain = !base.is_empty() && !base.contains(['+', '#']) && !base.starts_with('/') && !base.ends_with('/');
    let overlaps = |a: &str, b: &str| a == b || a.starts_with(&format!("{b}/"));
    plain && (own.is_empty() || !(overlaps(base, own) || overlaps(own, base)))
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Gateway,
    Consumer,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub app: String,
    pub role: Role,
    pub node: String,
    pub base: String,
    pub name: String,
    pub version: String,
    pub peer_api: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Machine id of the host (D-Bus `GetMachineId`): two peers with the same id run on the
    /// same host, whatever their network addresses.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
}

// ---------------------------------------------------------------- commands

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    #[serde(rename = "apply")]
    Apply,
    #[serde(rename = "session.start")]
    SessionStart,
    #[serde(rename = "session.end")]
    SessionEnd,
    #[serde(rename = "learn_input")]
    LearnInput,
    #[serde(rename = "rescan")]
    Rescan,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub id: String,
    pub from: String,
    pub action: Action,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub stop_on_error: bool,
    /// `session.end` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<bool>,
    /// `session.end` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_secs: Option<u64>,
    /// Unix time in ms after which the command must not run (queued during a broker outage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

impl Command {
    pub fn new(id: impl Into<String>, from: impl Into<String>, action: Action) -> Command {
        Command {
            id: id.into(),
            from: from.into(),
            action,
            targets: Vec::new(),
            session: None,
            reply: true,
            timeout_ms: None,
            stop_on_error: true,
            restore: None,
            delay_secs: None,
            expires_ms: None,
        }
    }

    /// The command arrived after its `expires_ms`.
    pub fn expired(&self) -> bool {
        self.expires_ms.is_some_and(|e| now_ms() > e)
    }
}

/// One device plus the fields to apply. Field names are capability names.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_audio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<Volume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Key>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `learn_input` only: name for the learned option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Volume {
    Level(u8),
    Step(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Key {
    Name(String),
    Hold { key: String, hold_ms: u64 },
}

impl Key {
    pub fn name(&self) -> &str {
        match self {
            Key::Name(k) | Key::Hold { key: k, .. } => k,
        }
    }
}

/// Fields of a target in the order they run: power first, because devices ignore most
/// commands while in standby.
pub const FIELD_ORDER: [&str; 7] = ["power", "source", "audio_input", "system_audio", "volume", "key", "text"];

impl Target {
    /// The fields that are set, in run order, as JSON values.
    pub fn fields(&self) -> Vec<(&'static str, Value)> {
        let v = |o: &Option<String>| o.as_ref().map(|s| Value::String(s.clone()));
        let all = [
            v(&self.power),
            v(&self.source),
            v(&self.audio_input),
            v(&self.system_audio),
            self.volume.as_ref().and_then(|x| serde_json::to_value(x).ok()),
            self.key.as_ref().and_then(|x| serde_json::to_value(x).ok()),
            v(&self.text),
        ];
        FIELD_ORDER.into_iter().zip(all).filter_map(|(name, value)| value.map(|v| (name, v))).collect()
    }
}

// ---------------------------------------------------------------- replies

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default)]
    pub results: Vec<FieldResult>,
}

impl Reply {
    pub fn new(id: &str, session: Option<String>, results: Vec<FieldResult>) -> Reply {
        Reply { id: id.into(), ok: results.iter().all(|r| r.ok), session, results }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldResult {
    pub device: String,
    pub field: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// `session.end`: the field was put back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored: Option<bool>,
    /// `session.end`: why the field was not put back (`taken_over`, `shared`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

impl FieldResult {
    pub fn ok(device: &str, field: &str, value: Value, confirmed: bool) -> FieldResult {
        FieldResult {
            device: device.into(),
            field: field.into(),
            ok: true,
            value: Some(value),
            confirmed,
            ..Default::default()
        }
    }

    pub fn error(device: &str, field: &str, error: &str, message: impl Into<String>) -> FieldResult {
        FieldResult {
            device: device.into(),
            field: field.into(),
            error: Some(error.into()),
            message: Some(message.into()),
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------- catalog and state

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Devices {
    pub devices: Vec<Device>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default)]
    pub capabilities: Capabilities,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<Cap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Options>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_input: Option<Options>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_audio: Option<Cap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<VolumeCap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<KeysCap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Cap>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    #[default]
    Assumed,
    Confirmed,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cap {
    #[serde(default)]
    pub confidence: Confidence,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VolumeCap {
    pub absolute: bool,
    #[serde(default)]
    pub confidence: Confidence,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeysCap {
    pub keys: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Options {
    pub options: Vec<Choice>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub online: bool,
    pub bus: BusState,
    pub devices: BTreeMap<String, DeviceState>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BusState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceState {
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_audio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_input: Option<String>,
}

// ---------------------------------------------------------------- events

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

// ---------------------------------------------------------------- repeat filter

/// Drops a command delivered twice (MQTT QoS 1 may do that): remembers `(from, id)` for a
/// while, so `toggle` or `volume: "up"` never runs twice.
pub struct RepeatFilter {
    keep: Duration,
    seen: HashMap<(String, String), Instant>,
}

impl RepeatFilter {
    pub fn new(keep: Duration) -> RepeatFilter {
        RepeatFilter { keep, seen: HashMap::new() }
    }

    /// True the first time `(from, id)` is seen within the keep time.
    pub fn first(&mut self, from: &str, id: &str, now: Instant) -> bool {
        self.seen.retain(|_, at| now.duration_since(*at) < self.keep);
        let key = (from.to_string(), id.to_string());
        if self.seen.contains_key(&key) {
            return false;
        }
        self.seen.insert(key, now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn command_round_trip_and_defaults() {
        let text = r#"{"id":"a1","from":"mediadeck_9a0c","action":"session.start","session":"speaker-main",
            "targets":[{"device":"audio","power":"on","volume":40},{"device":"tv","key":{"key":"up","hold_ms":800}}]}"#;
        let cmd: Command = serde_json::from_str(text).unwrap();
        assert_eq!(cmd.action, Action::SessionStart);
        assert!(cmd.reply && cmd.stop_on_error);
        assert_eq!(cmd.targets[0].volume, Some(Volume::Level(40)));
        assert_eq!(cmd.targets[1].key.as_ref().unwrap().name(), "up");
        let back: Command = serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
        assert_eq!(back, cmd);
    }

    #[test]
    fn target_fields_run_power_first() {
        let t = Target {
            device: "audio".into(),
            volume: Some(Volume::Step("up".into())),
            source: Some("board".into()),
            power: Some("on".into()),
            ..Default::default()
        };
        let names: Vec<&str> = t.fields().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["power", "source", "volume"]);
        assert_eq!(t.fields()[2].1, json!("up"));
    }

    #[test]
    fn reply_ok_only_when_every_field_is_ok() {
        let ok = FieldResult::ok("audio", "power", json!("on"), true);
        let bad = FieldResult::error("tv", "power", "no_response", "TV did not acknowledge");
        assert!(Reply::new("x", None, vec![ok.clone()]).ok);
        assert!(!Reply::new("x", None, vec![ok, bad]).ok);
    }

    #[test]
    fn repeat_filter_drops_second_delivery() {
        let mut f = RepeatFilter::new(Duration::from_secs(60));
        let t = Instant::now();
        assert!(f.first("ha", "1", t));
        assert!(!f.first("ha", "1", t + Duration::from_secs(5)));
        assert!(f.first("other", "1", t));
        assert!(f.first("ha", "1", t + Duration::from_secs(61)));
    }

    #[test]
    fn bases() {
        assert!(safe_base("mediadeck/mediadeck_tv_1", "mediadeck/mediadeck_1"));
        assert!(!safe_base("#", ""));
        assert!(!safe_base("a/+/b", ""));
        assert!(!safe_base("", ""));
        assert!(!safe_base("a/b", "a"));
        assert!(!safe_base("a", "a/b"));
    }

    #[test]
    fn node_names() {
        assert!(valid_node("mediadeck_9a0c"));
        assert!(!valid_node("a/b"));
        assert!(!valid_node(""));
        assert!(!valid_node("Upper"));
    }

    #[test]
    fn event_uses_type_field() {
        let e =
            Event { device: Some("tv".into()), kind: "key".into(), key: Some("pause".into()), ..Default::default() };
        assert_eq!(serde_json::to_value(&e).unwrap(), json!({"device":"tv","type":"key","key":"pause"}));
    }
}
