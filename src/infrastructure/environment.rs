//! Deployment values: environment variables, Home Assistant app options and the board model.

use crate::domain::settings::Overrides;
use std::path::Path;

const OPTIONS_FILE: &str = "options.json";
const BOARD_MODEL: &str = "/proc/device-tree/model";
/// Home Assistant ingress expects the ports in the app's config.yaml.
const INGRESS_WEB_PORT: u16 = 8780;
const INGRESS_TV_PORT: u16 = 8781;
const OFF_WORDS: [&str; 4] = ["false", "0", "no", "off"];

/// An environment variable; empty counts as unset, as app stores fill in blank fields.
pub fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Runs as a Home Assistant app (add-on).
pub fn home_assistant() -> bool {
    var("SUPERVISOR_TOKEN").is_some()
}

pub fn overrides(data_dir: &Path) -> Overrides {
    let ingress = home_assistant();
    let port = |key: &str, ingress_port: u16| var(key).and_then(|v| v.parse().ok()).or(ingress.then_some(ingress_port));
    Overrides {
        adapter: var("BT_ADAPTER"),
        web_port: port("HTTP_PORT", INGRESS_WEB_PORT),
        tv_port: port("CEC_HTTP_PORT", INGRESS_TV_PORT),
        web_password: var("WEB_PASSWORD").or_else(|| app_option(data_dir, "web_password")),
        mqtt_enabled: var("MQTT_ENABLED").map(|v| !OFF_WORDS.contains(&v.to_lowercase().as_str())),
        mqtt_host: var("MQTT_HOST"),
        mqtt_port: var("MQTT_PORT").and_then(|v| v.parse().ok()),
        mqtt_username: var("MQTT_USERNAME"),
        mqtt_password: var("MQTT_PASSWORD"),
        first_outputs: var("BT_OUTPUT").map(|v| split_devices(&v)),
        default_name: board_model(),
    }
}

/// ALSA devices separated by ';' (device names contain commas).
fn split_devices(list: &str) -> Vec<String> {
    list.split(';').map(str::trim).filter(|d| !d.is_empty()).map(String::from).collect()
}

/// A Home Assistant app option; empty counts as unset.
fn app_option(data_dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(data_dir.join(OPTIONS_FILE)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get(key)?.as_str().map(str::trim).filter(|v| !v.is_empty()).map(String::from)
}

/// "Raspberry Pi 4 Model B". Not the host name: in a container that is the container id.
fn board_model() -> Option<String> {
    let model = std::fs::read_to_string(BOARD_MODEL).ok()?;
    Some(shorten_model(model.trim_end_matches('\0').trim()).to_string()).filter(|m| !m.is_empty())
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
    fn device_lists() {
        assert_eq!(split_devices("hw:0,0; plughw:CARD=x,DEV=0;"), ["hw:0,0", "plughw:CARD=x,DEV=0"]);
    }
}
