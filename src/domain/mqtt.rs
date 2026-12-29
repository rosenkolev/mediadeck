//! Which MQTT broker to use.

use crate::domain::settings::Mqtt;

#[derive(Debug, PartialEq)]
pub enum BrokerChoice {
    Use(Mqtt),
    /// MQTT is off.
    Off,
    /// A Home Assistant app without a broker yet: Mosquitto may be installed later.
    Wait,
}

/// The configured broker, unless it is the default host and Home Assistant's Supervisor
/// offers one (the Mosquitto app).
pub fn choose_broker(configured: &Mqtt, supervisor: Option<Mqtt>, home_assistant: bool) -> BrokerChoice {
    let default_host = configured.host == Mqtt::default().host;
    if configured.enabled && !default_host {
        return BrokerChoice::Use(configured.clone());
    }
    if let Some(found) = supervisor {
        return BrokerChoice::Use(Mqtt {
            enabled: true,
            discovery_prefix: configured.discovery_prefix.clone(),
            ..found
        });
    }
    if !configured.enabled {
        return BrokerChoice::Off;
    }
    if home_assistant {
        BrokerChoice::Wait
    } else {
        BrokerChoice::Use(configured.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broker(host: &str) -> Mqtt {
        Mqtt { host: host.into(), ..Default::default() }
    }

    #[test]
    fn a_configured_host_wins() {
        assert_eq!(choose_broker(&broker("nas"), Some(broker("core")), true), BrokerChoice::Use(broker("nas")));
    }

    #[test]
    fn the_supervisor_broker_replaces_the_default_host() {
        let BrokerChoice::Use(m) = choose_broker(&broker("localhost"), Some(broker("core")), true) else { panic!() };
        assert_eq!(m.host, "core");
        let off = Mqtt { enabled: false, ..Default::default() };
        assert!(matches!(choose_broker(&off, Some(broker("core")), true), BrokerChoice::Use(_)));
    }

    #[test]
    fn without_a_supervisor_broker() {
        assert_eq!(choose_broker(&Mqtt { enabled: false, ..Default::default() }, None, true), BrokerChoice::Off);
        assert_eq!(choose_broker(&broker("localhost"), None, true), BrokerChoice::Wait);
        assert_eq!(choose_broker(&broker("localhost"), None, false), BrokerChoice::Use(broker("localhost")));
    }
}
