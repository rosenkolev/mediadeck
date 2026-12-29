//! The MQTT Module: one connection to the broker for the whole board.

use crate::application::modules::{Inbox, Module, Running};
use crate::application::settings::SettingsService;
use crate::domain::modules::{Contribution, ContributionKind, ModuleId};
use crate::domain::settings::Settings;
use crate::mqtt::hub::Hub;
use std::sync::Arc;

pub struct Mqtt {
    pub hub: Hub,
    pub settings: Arc<SettingsService>,
}

impl Module for Mqtt {
    fn id(&self) -> ModuleId {
        ModuleId::Mqtt
    }

    fn run(&self, mut inbox: Inbox) -> Running {
        let (hub, configured) = (self.hub.clone(), self.settings.get().mqtt.clone());
        Box::pin(async move {
            hub.run(configured, async move { inbox.stopped().await }).await;
            Ok(())
        })
    }

    fn stopped(&self) {
        self.hub.clear();
    }

    fn contributions(&self, _cfg: &Settings) -> Vec<Contribution> {
        vec![Contribution::new(ContributionKind::Integration, "home_assistant", "Home Assistant (MQTT)")]
    }

    /// Another broker or login: connect again.
    fn restart_on(&self, old: &Settings, new: &Settings) -> bool {
        old.mqtt != new.mqtt
    }
}
