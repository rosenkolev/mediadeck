//! The Display Module: it runs the screen (and with it the player process) while it is on.

use crate::application::modules::{Inbox, Module, Running};
use crate::application::screen::Screen;
use crate::domain::modules::{Contribution, ContributionKind, ModuleId};
use crate::domain::settings::Settings;
use std::sync::Arc;

pub struct Display {
    pub screen: Arc<Screen>,
}

impl Module for Display {
    fn id(&self) -> ModuleId {
        ModuleId::Display
    }

    fn missing(&self) -> Option<String> {
        self.screen.missing()
    }

    fn run(&self, inbox: Inbox) -> Running {
        let screen = self.screen.clone();
        Box::pin(async move {
            inbox
                .until_stopped(async move {
                    screen.run().await;
                    Ok(())
                })
                .await
        })
    }

    fn stopped(&self) {
        if let Some(tv_back) = self.screen.stopped() {
            tokio::spawn(tv_back);
        }
    }

    /// The output that shows photos and video.
    fn contributions(&self, cfg: &Settings) -> Vec<Contribution> {
        cfg.audio
            .video_output()
            .map(|o| {
                Contribution::new(
                    ContributionKind::Output,
                    format!("screen:{}", o.device),
                    format!("{} (picture)", o.name),
                )
            })
            .into_iter()
            .collect()
    }
}
