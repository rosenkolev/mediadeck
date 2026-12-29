//! Home Assistant's Supervisor, when MediaDeck runs as a Home Assistant app.

use crate::domain::settings::Mqtt;
use std::time::Duration;

const MQTT_SERVICE: &str = "http://supervisor/services/mqtt";
const TIMEOUT: Duration = Duration::from_secs(5);
const MQTT_PORT: u16 = 1883;

/// The MQTT broker the Supervisor offers (the Mosquitto app). Blocking.
pub fn mqtt_service() -> Option<Mqtt> {
    let token = crate::infrastructure::environment::var("SUPERVISOR_TOKEN")?;
    let body = ureq::get(MQTT_SERVICE)
        .set("Authorization", &format!("Bearer {token}"))
        .timeout(TIMEOUT)
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    let d = v.get("data")?;
    let text = |k: &str| d.get(k).and_then(|s| s.as_str()).unwrap_or_default().to_string();
    Some(Mqtt {
        host: d.get("host")?.as_str()?.to_string(),
        port: d.get("port").and_then(|p| p.as_u64()).and_then(|p| u16::try_from(p).ok()).unwrap_or(MQTT_PORT),
        username: text("username"),
        password: text("password"),
        ..Default::default()
    })
}
