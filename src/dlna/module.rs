//! The DLNA Module: a renderer per player, found by SSDP. Its web routes stay mounted and
//! answer 404 while it is off.

use crate::application::modules::{Inbox, Module, Running};
use crate::audio::app::App;
use crate::domain::modules::{Contribution, ContributionKind, ModuleId, PagePart, Place};
use crate::domain::settings::Settings;
use std::sync::Arc;

pub struct Dlna {
    pub app: Arc<App>,
}

impl Module for Dlna {
    fn id(&self) -> ModuleId {
        ModuleId::Dlna
    }

    fn run(&self, inbox: Inbox) -> Running {
        let app = self.app.clone();
        Box::pin(async move {
            inbox.until_stopped(crate::dlna::ssdp::run(app.clone())).await?;
            // Controllers forget the renderers at once.
            crate::dlna::ssdp::goodbye(&app).await;
            Ok(())
        })
    }

    /// A renderer per player.
    fn contributions(&self, cfg: &Settings) -> Vec<Contribution> {
        let players = crate::domain::players::players(&cfg.audio);
        let renderer = |p: crate::domain::players::Player| {
            Contribution::new(ContributionKind::Source, format!("dlna:{}", p.id), format!("{} (DLNA)", p.name))
        };
        players.into_iter().map(renderer).collect()
    }

    fn page_parts(&self) -> Vec<PagePart> {
        vec![PagePart { place: Place::Settings, part: "dlna" }]
    }

    fn stopped(&self) {
        self.app.stop_network();
        self.app.notify();
    }
}
