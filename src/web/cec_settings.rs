//! The settings as the HDMI-CEC page shows and sends them.

use crate::domain::cec::quirks::QuirkOverride;
use crate::domain::settings::{Keys, Settings, TvPort};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MASK: &str = "********";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TvPage {
    pub name: String,
    pub http: HttpView,
    pub cec: CecView,
    pub hid: Keys,
    pub bluetooth: BluetoothView,
    pub mqtt: MqttView,
    pub ha: HaView,
    pub quirks: BTreeMap<String, QuirkOverride>,
}

/// Shown only: these come from the environment or the settings file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpView {
    pub port: u16,
    pub allowed_hosts: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BluetoothView {
    pub adapter: String,
    pub agent: String,
    pub pairing_window_secs: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttView {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub discovery_prefix: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HaView {
    pub key_buttons: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CecView {
    pub enabled: bool,
    pub device_type: String,
    pub physical_address: String,
    pub audio_system: bool,
    pub report_events: bool,
    pub mqtt_controls: bool,
    pub monitor_all: bool,
    pub allow_raw: bool,
    pub power_poll_secs: u64,
    pub power_poll: Vec<String>,
    pub settle_secs: u64,
    pub orphan_timeout_secs: u64,
}

impl Default for TvPage {
    fn default() -> Self {
        TvPage::new(&Settings::default(), &TvPort::default())
    }
}

impl Default for CecView {
    fn default() -> Self {
        CecView::from(&TvPort::default())
    }
}

impl From<&TvPort> for CecView {
    fn from(p: &TvPort) -> Self {
        CecView {
            enabled: p.enabled,
            device_type: p.device_type.clone(),
            physical_address: p.physical_address.clone(),
            audio_system: p.audio_system,
            report_events: p.report_events,
            mqtt_controls: p.mqtt_controls,
            monitor_all: p.monitor_all,
            allow_raw: p.allow_raw,
            power_poll_secs: p.power_poll_secs,
            power_poll: p.power_poll.clone(),
            settle_secs: p.settle_secs,
            orphan_timeout_secs: p.orphan_timeout_secs,
        }
    }
}

impl TvPage {
    pub fn new(s: &Settings, port: &TvPort) -> TvPage {
        let m = &s.mqtt;
        TvPage {
            name: s.name.clone(),
            http: HttpView { port: s.web.tv_port, allowed_hosts: s.web.allowed_hosts.clone() },
            cec: CecView::from(port),
            hid: s.keys.clone(),
            bluetooth: BluetoothView {
                adapter: s.bluetooth.adapter.clone(),
                agent: s.bluetooth.agent.clone(),
                pairing_window_secs: s.bluetooth.pairing_window_secs,
            },
            mqtt: MqttView {
                enabled: m.enabled,
                host: m.host.clone(),
                port: m.port,
                username: m.username.clone(),
                password: if m.password.is_empty() { String::new() } else { MASK.into() },
                discovery_prefix: m.discovery_prefix.clone(),
            },
            ha: HaView { key_buttons: port.key_buttons.clone() },
            quirks: port.quirks.clone(),
        }
    }

    /// Copy what the page may change on one port.
    pub fn apply_to_port(&self, p: &mut TvPort) {
        let c = &self.cec;
        p.enabled = c.enabled;
        p.device_type = c.device_type.clone();
        p.physical_address = c.physical_address.clone();
        p.audio_system = c.audio_system;
        p.report_events = c.report_events;
        p.mqtt_controls = c.mqtt_controls;
        p.monitor_all = c.monitor_all;
        p.allow_raw = c.allow_raw;
        p.power_poll_secs = c.power_poll_secs;
        p.power_poll = c.power_poll.clone();
        p.settle_secs = c.settle_secs;
        p.orphan_timeout_secs = c.orphan_timeout_secs;
        p.key_buttons = self.ha.key_buttons.clone();
        p.quirks = self.quirks.clone();
    }

    /// Copy what the page may change for the whole board: the name, phone keys and the
    /// device type of every port.
    pub fn apply_to_board(&self, s: &mut Settings, ports: &[String]) {
        if !self.name.trim().is_empty() {
            s.name = self.name.clone();
        }
        s.keys = self.hid.clone();
        for key in ports {
            s.tv.entry(key.clone()).or_default().device_type = self.cec.device_type.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_changes_stay_on_the_port() {
        let mut page = TvPage::default();
        page.cec.audio_system = true;
        page.name = "Other".into();
        let mut port = TvPort::default();
        page.apply_to_port(&mut port);
        assert!(port.audio_system);
    }

    #[test]
    fn board_changes_reach_every_port() {
        let mut page = TvPage::default();
        page.cec.device_type = "recorder".into();
        page.name = "Kitchen".into();
        let mut s = Settings::default();
        page.apply_to_board(&mut s, &["a".into(), "b".into()]);
        assert_eq!(s.name, "Kitchen");
        assert!(s.tv.values().all(|p| p.device_type == "recorder") && s.tv.len() == 2);
    }

    #[test]
    fn the_page_never_sees_the_mqtt_password() {
        let mut s = Settings::default();
        s.mqtt.password = "secret".into();
        assert_eq!(TvPage::new(&s, &TvPort::default()).mqtt.password, MASK);
    }
}
