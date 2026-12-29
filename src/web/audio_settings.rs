//! The settings as the audio page shows and sends them.

use crate::domain::settings::{Output, Settings};
use serde::{Deserialize, Serialize};

const MASK: &str = "********";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioPage {
    pub name: String,
    pub adapter: String,
    pub outputs: Vec<Output>,
    pub latency_ms: u32,
    pub volume: u8,
    pub max_volume: u8,
    pub pairing_window_secs: u64,
    pub agent: String,
    pub restart_adapter: bool,
    pub max_bitpool: u8,
    pub multipoint: bool,
    pub reconnect_on_start: bool,
    pub resume_bluetooth: bool,
    pub restore_default_volumes: bool,
    pub keep_hdmi_on: bool,
    pub http_port: u16,
    pub mqtt: MqttView,
}

/// Shown only: MQTT comes from the environment or the settings file.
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

impl Default for AudioPage {
    fn default() -> Self {
        AudioPage::from(&Settings::default())
    }
}

impl From<&Settings> for AudioPage {
    fn from(s: &Settings) -> Self {
        let m = &s.mqtt;
        AudioPage {
            name: s.name.clone(),
            adapter: s.bluetooth.adapter.clone(),
            outputs: s.audio.outputs.clone(),
            latency_ms: s.audio.latency_ms,
            volume: crate::domain::players::volume(&s.audio, &s.audio.phones_play_on).unwrap_or_default(),
            max_volume: s.audio.max_volume,
            pairing_window_secs: s.bluetooth.pairing_window_secs,
            agent: s.bluetooth.agent.clone(),
            restart_adapter: s.bluetooth.restart_adapter,
            max_bitpool: s.bluetooth.max_bitpool,
            multipoint: s.bluetooth.multipoint,
            reconnect_on_start: s.bluetooth.reconnect_on_start,
            resume_bluetooth: s.audio.resume_bluetooth,
            restore_default_volumes: s.audio.restore_default_volumes,
            keep_hdmi_on: s.audio.keep_hdmi_on,
            http_port: s.web.port,
            mqtt: MqttView {
                enabled: m.enabled,
                host: m.host.clone(),
                port: m.port,
                username: m.username.clone(),
                password: if m.password.is_empty() { String::new() } else { MASK.into() },
                discovery_prefix: m.discovery_prefix.clone(),
            },
        }
    }
}

impl AudioPage {
    /// Copy what the page may change. The name, MQTT, the outputs and the volume have their
    /// own paths.
    pub fn apply_to(&self, s: &mut Settings) {
        s.bluetooth.adapter = self.adapter.clone();
        s.bluetooth.pairing_window_secs = self.pairing_window_secs;
        s.bluetooth.agent = self.agent.clone();
        s.bluetooth.restart_adapter = self.restart_adapter;
        s.bluetooth.max_bitpool = self.max_bitpool;
        s.bluetooth.multipoint = self.multipoint;
        s.bluetooth.reconnect_on_start = self.reconnect_on_start;
        s.audio.latency_ms = self.latency_ms;
        s.audio.max_volume = self.max_volume;
        s.audio.resume_bluetooth = self.resume_bluetooth;
        s.audio.restore_default_volumes = self.restore_default_volumes;
        s.audio.keep_hdmi_on = self.keep_hdmi_on;
        s.web.port = self.http_port;
    }

    /// Changes that need MediaDeck to start again. (The Modules start again by themselves.)
    pub fn needs_restart(&self, old: &Settings) -> bool {
        self.http_port != old.web.port
    }

    /// The outputs to use: the page's list, with the live volumes kept (a form loaded
    /// earlier must not undo slider changes).
    pub fn outputs_with_live_volumes(&self, old: &Settings) -> Vec<Output> {
        let mut outputs = self.outputs.clone();
        for o in &mut outputs {
            if let Some(live) = old.audio.output(&o.device) {
                o.volume = live.volume;
            }
        }
        outputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_never_sees_the_mqtt_password() {
        let mut s = Settings::default();
        s.mqtt.password = "secret".into();
        assert_eq!(AudioPage::from(&s).mqtt.password, MASK);
    }

    #[test]
    fn the_page_cannot_change_the_name_or_mqtt() {
        let mut page = AudioPage::from(&Settings::default());
        page.name = "Other".into();
        page.mqtt.host = "elsewhere".into();
        page.latency_ms = 300;
        let mut s = Settings::default();
        page.apply_to(&mut s);
        assert_eq!((s.name.as_str(), s.mqtt.host.as_str(), s.audio.latency_ms), ("MediaDeck", "localhost", 300));
    }

    #[test]
    fn live_volumes_win_over_an_old_form() {
        let mut s = Settings::default();
        s.audio.outputs[0].volume = 30;
        let page = AudioPage::from(&Settings::default());
        assert_eq!(page.outputs_with_live_volumes(&s)[0].volume, 30);
    }
}
