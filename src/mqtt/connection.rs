//! What both MQTT clients share: finding the broker, the connection options and what a
//! failed connection means.

use crate::domain::mqtt::{choose_broker, BrokerChoice};
use crate::domain::problems::{Level, Problem};
use crate::domain::settings::Mqtt;
use rumqttc::{ConnectReturnCode, ConnectionError, LastWill, MqttOptions, QoS};
use std::time::Duration;

const KEEP_ALIVE: Duration = Duration::from_secs(30);
/// How often to ask the Supervisor again for a broker.
const WAIT_FOR_BROKER: Duration = Duration::from_secs(60);
const RETRY_AFTER_LOGIN_REFUSED: Duration = Duration::from_secs(5);
const RETRY_AFTER_NO_BROKER: Duration = Duration::from_secs(30);

/// The broker to use; None: MQTT is off. As a Home Assistant app without a broker yet, keeps
/// asking, and reports that through `report`.
pub async fn broker(configured: &Mqtt, report: impl Fn(Problem)) -> Option<Mqtt> {
    loop {
        match look(configured).await {
            BrokerChoice::Use(m) => return Some(m),
            BrokerChoice::Off => return None,
            BrokerChoice::Wait => {
                report(
                    Problem::new(
                        "mqtt",
                        Level::Info,
                        "MQTT broker not found",
                        "Home Assistant entities need an MQTT broker.",
                    )
                    .fix(&["# Home Assistant: install the Mosquitto app and the MQTT integration"]),
                );
                tokio::time::sleep(WAIT_FOR_BROKER).await;
            }
        }
    }
}

/// One look for the broker; None also when there is none yet.
pub async fn broker_now(configured: &Mqtt) -> Option<Mqtt> {
    match look(configured).await {
        BrokerChoice::Use(m) => Some(m),
        _ => None,
    }
}

async fn look(configured: &Mqtt) -> BrokerChoice {
    let home_assistant = crate::infrastructure::environment::home_assistant();
    let supervisor = tokio::task::spawn_blocking(crate::infrastructure::supervisor::mqtt_service).await.ok().flatten();
    let choice = choose_broker(configured, supervisor, home_assistant);
    if matches!(&choice, BrokerChoice::Use(m) if m.host != configured.host) {
        log::info!("mqtt: using the broker from the Home Assistant Supervisor");
    }
    choice
}

/// Options for one client, with `availability` set to "offline" when it drops.
pub fn options(client_id: &str, mqtt: &Mqtt, availability: &str) -> MqttOptions {
    let mut opts = MqttOptions::new(client_id, mqtt.host.clone(), mqtt.port);
    opts.set_keep_alive(KEEP_ALIVE);
    // Clean session: commands sent while MediaDeck was offline never run late.
    opts.set_clean_session(true);
    if !mqtt.username.is_empty() {
        opts.set_credentials(mqtt.username.clone(), mqtt.password.clone());
    }
    opts.set_last_will(LastWill::new(availability, "offline", QoS::AtLeastOnce, true));
    opts
}

/// The problem a failed connection shows, and when to try again.
pub fn failure(e: &ConnectionError, mqtt: &Mqtt) -> (Problem, Duration) {
    let refused = [ConnectReturnCode::BadUserNamePassword, ConnectReturnCode::NotAuthorized];
    let login = matches!(e, ConnectionError::ConnectionRefused(code) if refused.contains(code));
    // MQTT is on by default: no broker is a normal setup, not an error.
    let (level, title, fix, retry) = if login {
        (
            Level::Warning,
            "MQTT broker refuses the login",
            "# check MQTT_USERNAME and MQTT_PASSWORD",
            RETRY_AFTER_LOGIN_REFUSED,
        )
    } else {
        (
            Level::Info,
            "MQTT broker not found",
            "# set MQTT_HOST and MQTT_PORT, or MQTT_ENABLED=false",
            RETRY_AFTER_NO_BROKER,
        )
    };
    let detail = format!(
        "{}:{}: {e}. Home Assistant entities need an MQTT broker (for example Mosquitto); DLNA playback works \
         without one.",
        mqtt.host, mqtt.port
    );
    (Problem::new("mqtt", level, title, detail).fix(&[fix]).help("home-assistant-entities-are-missing"), retry)
}
