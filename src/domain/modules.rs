//! Modules: the parts of MediaDeck that the user turns on and off on their own (ADR 0003).

use crate::domain::settings::Settings;
use serde::Serialize;

/// The built-in Modules, in the order the page lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleId {
    Bluetooth,
    SoundCards,
    Dlna,
    HdmiCec,
    Display,
    Mqtt,
}

impl ModuleId {
    pub const ALL: [ModuleId; 6] = [
        ModuleId::Bluetooth,
        ModuleId::SoundCards,
        ModuleId::Dlna,
        ModuleId::HdmiCec,
        ModuleId::Display,
        ModuleId::Mqtt,
    ];

    /// The id in the API and the settings page, such as "sound_cards".
    pub fn key(self) -> &'static str {
        match self {
            ModuleId::Bluetooth => "bluetooth",
            ModuleId::SoundCards => "sound_cards",
            ModuleId::Dlna => "dlna",
            ModuleId::HdmiCec => "hdmi_cec",
            ModuleId::Display => "display",
            ModuleId::Mqtt => "mqtt",
        }
    }

    pub fn from_key(key: &str) -> Option<ModuleId> {
        ModuleId::ALL.into_iter().find(|m| m.key() == key)
    }

    pub fn title(self) -> &'static str {
        match self {
            ModuleId::Bluetooth => "Bluetooth",
            ModuleId::SoundCards => "Sound cards",
            ModuleId::Dlna => "DLNA",
            ModuleId::HdmiCec => "HDMI-CEC",
            ModuleId::Display => "Display",
            ModuleId::Mqtt => "MQTT",
        }
    }

    /// What the Module does, in one line for its switch.
    pub fn hint(self) -> &'static str {
        match self {
            ModuleId::Bluetooth => "Phones play here, pair, and work the TV with their keys.",
            ModuleId::SoundCards => "Players play on the board's sound outputs.",
            ModuleId::Dlna => {
                "Home Assistant, Music Assistant and other DLNA apps can play here: each player is a renderer of its own."
            }
            ModuleId::HdmiCec => "TV and receiver control on the HDMI ports.",
            ModuleId::Display => "Photos and video on the output set to \"Video & Audio\".",
            ModuleId::Mqtt => "Home Assistant entities and controls, through an MQTT broker.",
        }
    }

    /// The switch, under the Module's own settings key.
    pub fn enabled(self, s: &Settings) -> bool {
        match self {
            ModuleId::Bluetooth => s.bluetooth.enabled,
            ModuleId::SoundCards => s.audio.enabled,
            ModuleId::Dlna => s.dlna.enabled,
            ModuleId::HdmiCec => s.cec.enabled,
            ModuleId::Display => s.display.enabled,
            ModuleId::Mqtt => s.mqtt.enabled,
        }
    }

    pub fn set_enabled(self, s: &mut Settings, on: bool) {
        match self {
            ModuleId::Bluetooth => s.bluetooth.enabled = on,
            ModuleId::SoundCards => s.audio.enabled = on,
            ModuleId::Dlna => s.dlna.enabled = on,
            ModuleId::HdmiCec => s.cec.enabled = on,
            ModuleId::Display => s.display.enabled = on,
            ModuleId::Mqtt => s.mqtt.enabled = on,
        }
    }
}

/// What a running Module adds to MediaDeck (ADR 0003).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContributionKind {
    /// Offers a stream: sound, picture or both.
    Source,
    /// Plays or shows a stream.
    Output,
    /// Commands a Device: power, input, volume, keys.
    DeviceControl,
    /// Something that happens, such as a remote key.
    Trigger,
    /// Shares state and actions with another system.
    Integration,
    /// Changes a live stream in place.
    Effect,
    /// Turns a stream from one format into another.
    Converter,
}

/// One thing a Module adds. Its id stays the same for as long as the thing exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Contribution {
    pub kind: ContributionKind,
    pub id: String,
    pub title: String,
}

impl Contribution {
    pub fn new(kind: ContributionKind, id: impl Into<String>, title: impl Into<String>) -> Contribution {
        Contribution { kind, id: id.into(), title: title.into() }
    }
}

/// The set places on the page where a Module adds its parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// A section of the menu.
    Menu,
    /// A card in Settings.
    Settings,
}

/// A part of the page that belongs to a Module: shown only while the Module is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PagePart {
    pub place: Place,
    /// The part's name on the page, such as "bluetooth" (a Settings card) or "phones" (a section).
    pub part: &'static str,
}

/// How a Module is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ModuleState {
    /// Turned off.
    Off,
    /// Turned on and running.
    On,
    /// Turned on, but what it needs is not there, such as an adapter.
    NotFound(String),
    /// Turned on, but it stopped too often. It waits until it is turned off and on again.
    Failed(String),
}

/// A Module stops this often within the window: it is failed.
pub const MAX_FAILURES: usize = 3;

/// Failures to keep after one more at `now` (seconds): the recent ones within `window_secs`.
/// The Module is failed when `MAX_FAILURES` remain.
pub fn count_failure(failures: &mut Vec<u64>, now: u64, window_secs: u64) -> bool {
    failures.retain(|t| now.saturating_sub(*t) < window_secs);
    failures.push(now);
    failures.len() >= MAX_FAILURES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_module_has_its_own_switch() {
        let mut s = Settings::default();
        for id in ModuleId::ALL {
            assert!(id.enabled(&s), "{id:?} is on by default");
            id.set_enabled(&mut s, false);
            assert!(!id.enabled(&s));
            assert_eq!(
                ModuleId::ALL.iter().filter(|m| !m.enabled(&s)).count(),
                ModuleId::ALL.iter().position(|m| *m == id).unwrap() + 1
            );
        }
    }

    #[test]
    fn keys_name_modules() {
        for id in ModuleId::ALL {
            assert_eq!(ModuleId::from_key(id.key()), Some(id));
        }
        assert_eq!(ModuleId::from_key("bluez"), None);
    }

    #[test]
    fn three_failures_close_together_fail_a_module() {
        let mut failures = Vec::new();
        assert!(!count_failure(&mut failures, 0, 300));
        assert!(!count_failure(&mut failures, 10, 300));
        assert!(count_failure(&mut failures, 20, 300));
    }

    #[test]
    fn old_failures_are_forgotten() {
        let mut failures = Vec::new();
        assert!(!count_failure(&mut failures, 0, 300));
        assert!(!count_failure(&mut failures, 10, 300));
        assert!(!count_failure(&mut failures, 400, 300));
    }

    #[test]
    fn older_settings_files_turn_every_module_on() {
        let s: Settings = serde_json::from_str(r#"{"name":"Old","bluetooth":{"adapter":"hci1"},"audio":{}}"#).unwrap();
        assert!(ModuleId::ALL.iter().all(|m| m.enabled(&s)));
    }
}
