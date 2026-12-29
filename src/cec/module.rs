//! The HDMI-CEC Module: every HDMI port that is turned on runs while the Module is on.

use crate::application::modules::{Inbox, Module, Running};
use crate::cec::port::HdmiPort;
use crate::domain::modules::{Contribution, ContributionKind, ModuleId, PagePart, Place};
use crate::domain::settings::Settings;
use std::sync::Arc;

pub struct HdmiCec {
    /// One gateway per HDMI port found at start.
    pub ports: Vec<Arc<HdmiPort>>,
}

impl Module for HdmiCec {
    fn id(&self) -> ModuleId {
        ModuleId::HdmiCec
    }

    fn missing(&self) -> Option<String> {
        self.ports.is_empty().then(|| "No HDMI-CEC adapter (/dev/cecN) was found at start.".to_string())
    }

    fn run(&self, mut inbox: Inbox) -> Running {
        for port in self.ports.iter().filter(|p| p.port().enabled) {
            port.start();
        }
        Box::pin(async move {
            inbox.stopped().await;
            Ok(())
        })
    }

    /// A Device control and the TV remote's keys per running port.
    fn contributions(&self, _cfg: &Settings) -> Vec<Contribution> {
        let running = self.ports.iter().filter(|p| p.running());
        running
            .flat_map(|p| {
                let hdmi = format!("HDMI {}", p.hdmi() + 1);
                [
                    Contribution::new(ContributionKind::DeviceControl, p.key(), format!("{hdmi}: TV and receiver")),
                    Contribution::new(
                        ContributionKind::Trigger,
                        format!("{}:remote", p.key()),
                        format!("{hdmi}: TV remote"),
                    ),
                ]
            })
            .collect()
    }

    fn page_parts(&self) -> Vec<PagePart> {
        vec![PagePart { place: Place::Settings, part: "hdmi_cec" }]
    }

    /// The ports close. Their Home Assistant entities go unavailable and stay, so automations
    /// keep working when the Module is turned on again.
    fn stopped(&self) {
        for port in self.ports.iter().filter(|p| p.running()) {
            port.stop(false);
        }
    }
}
