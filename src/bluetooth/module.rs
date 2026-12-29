//! The Bluetooth Module: phones play here, pair, and their keys work the TV.

use crate::application::modules::{Inbox, Module, Running};
use crate::bluetooth::fake_bluez::FakeBluez;
use crate::domain::modules::{Contribution, ContributionKind, ModuleId, PagePart, Place};
use crate::domain::settings::Settings;
use crate::infrastructure::bluez::Parts;

/// Where the BlueZ session goes.
pub enum Backend {
    /// BlueZ on the system D-Bus.
    System,
    /// Fake phones, for tests.
    Fake(FakeBluez),
}

pub struct Bluetooth {
    pub parts: Parts,
    pub backend: Backend,
}

impl Module for Bluetooth {
    fn id(&self) -> ModuleId {
        ModuleId::Bluetooth
    }

    /// The session reconnects to BlueZ by itself; it ends only when stopped. Closing its D-Bus
    /// connection makes BlueZ drop the board's audio endpoint and pairing agent.
    fn run(&self, inbox: Inbox) -> Running {
        let (parts, commands) = (self.parts.clone(), self.parts.bluetooth.open_commands());
        let session: Running = match &self.backend {
            Backend::System => Box::pin(async move {
                crate::infrastructure::bluez::run(parts, commands).await;
                Ok(())
            }),
            Backend::Fake(fake) => {
                let fake = fake.clone();
                Box::pin(async move {
                    crate::bluetooth::fake_bluez::run(parts, commands, fake).await;
                    Ok(())
                })
            }
        };
        Box::pin(inbox.until_stopped(session))
    }

    fn stopped(&self) {
        self.parts.audio.stop_phones();
        self.parts.bluetooth.reset();
        for id in ["bluez", "bluez_denied", "adapter"] {
            self.parts.audio.solve(id);
        }
    }

    /// Another adapter, or another quality offered to phones: a new session.
    fn restart_on(&self, old: &Settings, new: &Settings) -> bool {
        old.bluetooth.adapter != new.bluetooth.adapter
            || old.bluetooth.max_bitpool != new.bluetooth.max_bitpool
            || old.bluetooth.agent != new.bluetooth.agent
    }

    fn contributions(&self, cfg: &Settings) -> Vec<Contribution> {
        let mut list = vec![Contribution::new(ContributionKind::Source, "phones", "Phones")];
        if cfg.keys.enabled {
            list.push(Contribution::new(ContributionKind::Trigger, "phone_keys", "Phone keys"));
        }
        list
    }

    fn page_parts(&self) -> Vec<PagePart> {
        vec![PagePart { place: Place::Menu, part: "phones" }, PagePart { place: Place::Settings, part: "bluetooth" }]
    }
}
