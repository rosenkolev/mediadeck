//! The Sound cards Module: players play on the board's sound cards.

use crate::application::modules::{Inbox, Module, Running};
use crate::audio::app::App;
use crate::domain::modules::{Contribution, ContributionKind, ModuleId};
use crate::domain::problems::{Level, Problem};
use crate::domain::settings::Settings;
use std::sync::Arc;

const PROBLEM: &str = "sound_cards_off";

pub struct SoundCards {
    pub app: Arc<App>,
}

impl Module for SoundCards {
    fn id(&self) -> ModuleId {
        ModuleId::SoundCards
    }

    fn run(&self, mut inbox: Inbox) -> Running {
        self.app.clear_problem(PROBLEM);
        self.app.sound_cards_switched();
        Box::pin(async move {
            inbox.stopped().await;
            Ok(())
        })
    }

    /// Each output that is on.
    fn contributions(&self, cfg: &Settings) -> Vec<Contribution> {
        let outputs = cfg.audio.outputs.iter().filter(|o| o.plays());
        outputs.map(|o| Contribution::new(ContributionKind::Output, &o.device, &o.name)).collect()
    }

    /// Turned off: every card closes. Phones and DLNA can still play, on nothing. (When
    /// MediaDeck stops, the players stop on their own.)
    fn stopped(&self) {
        let cfg = self.app.cfg();
        if cfg.audio.enabled {
            return;
        }
        self.app.sound_cards_switched();
        if cfg.bluetooth.enabled || cfg.dlna.enabled {
            self.app.set_problem(
                Problem::new(
                    PROBLEM,
                    Level::Warning,
                    "Sound cards are off",
                    "Phones and DLNA can play, but no output plays their sound.",
                )
                .fix(&["# Settings > Modules: turn Sound cards on"]),
            );
        }
    }
}
