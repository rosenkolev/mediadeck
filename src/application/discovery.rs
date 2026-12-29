//! Shared discovery (ADR 0003): one watcher per kind of hardware for the whole program. Parts
//! that look for a device subscribe to the subsystems they care about and get *found* and *lost*
//! events, instead of each scanning on a timer.
//!
//! Discovery only listens (ADR 0005): it never starts a scan of its own.

use crate::domain::discovery::DeviceEvent;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;

pub struct Discovery {
    events: broadcast::Sender<DeviceEvent>,
    /// A watcher reports devices. Without one, the parts keep looking on their own timers.
    watching: AtomicBool,
}

impl Discovery {
    pub fn new() -> Arc<Discovery> {
        Arc::new(Discovery { events: broadcast::channel(64).0, watching: AtomicBool::new(false) })
    }

    /// A watcher runs from now on.
    pub fn set_watching(&self) {
        self.watching.store(true, Ordering::Relaxed);
    }

    /// Devices are reported: the parts may wait for events instead of looking on a timer.
    pub fn watching(&self) -> bool {
        self.watching.load(Ordering::Relaxed)
    }

    /// A watcher saw a device come or go.
    pub fn publish(&self, event: DeviceEvent) {
        log::debug!("device {:?}: {} {}", event.change, event.subsystem, event.node);
        let _ = self.events.send(event);
    }

    /// Events of these subsystems from now on.
    pub fn watch(&self, subsystems: &'static [&'static str]) -> Watch {
        Watch { events: self.events.subscribe(), subsystems }
    }
}

/// The events of some subsystems.
pub struct Watch {
    events: broadcast::Receiver<DeviceEvent>,
    subsystems: &'static [&'static str],
}

impl Watch {
    /// The next event of the subsystems. After a burst too long to keep, one made-up event
    /// stands for the ones missed, so the part looks again. Never ends while the program runs.
    pub async fn next(&mut self) -> DeviceEvent {
        loop {
            match self.events.recv().await {
                Ok(e) if self.subsystems.contains(&e.subsystem.as_str()) => return e,
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    return DeviceEvent {
                        change: crate::domain::discovery::Change::Found,
                        subsystem: self.subsystems[0].into(),
                        node: String::new(),
                    }
                }
                Err(broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::discovery::Change;

    fn event(subsystem: &str, node: &str) -> DeviceEvent {
        DeviceEvent { change: Change::Found, subsystem: subsystem.into(), node: node.into() }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_watch_gets_only_its_subsystems() {
        let discovery = Discovery::new();
        let mut watch = discovery.watch(&["sound"]);
        discovery.publish(event("input", "input/event3"));
        discovery.publish(event("sound", "snd/controlC1"));
        assert_eq!(watch.next().await.node, "snd/controlC1");
    }
}
