//! Triggers (ADR 0004): things that happen, published by the parts that see them (playback,
//! phones, the TV remote) for the Rules that react to them.

use crate::domain::rules::Trigger;
use std::sync::Arc;
use tokio::sync::broadcast;

pub struct Triggers {
    events: broadcast::Sender<Trigger>,
}

impl Triggers {
    pub fn new() -> Arc<Triggers> {
        Arc::new(Triggers { events: broadcast::channel(64).0 })
    }

    pub fn publish(&self, trigger: Trigger) {
        log::debug!("trigger {:?} {} {} ({})", trigger.event, trigger.player, trigger.key, trigger.origin);
        let _ = self.events.send(trigger);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Trigger> {
        self.events.subscribe()
    }
}
