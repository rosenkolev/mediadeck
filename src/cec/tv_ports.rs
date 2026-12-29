//! The HDMI ports as the sound's TV link sees them.

use crate::audio::tv_link::{Gateway, TvPorts};
use crate::cec::gateway::App;
use crate::mqtt::peerlink::{Command, Event, Reply};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

pub struct LocalPorts(pub Vec<Arc<App>>);

impl TvPorts for LocalPorts {
    fn ports(&self) -> Vec<Gateway> {
        self.0
            .iter()
            .filter(|gw| gw.running())
            .map(|gw| {
                let model = gw.model.lock().unwrap();
                Gateway {
                    info: gw.info(),
                    online: gw.bus.is_up(),
                    devices: Some(gw.shown(model.catalog()).0),
                    state: Some(model.state(gw.bus.is_up())),
                    last_error: None,
                }
            })
            .collect()
    }

    fn run(&self, node: &str, cmd: Command) -> Pin<Box<dyn Future<Output = Option<Reply>> + Send>> {
        let port = self.0.iter().find(|gw| gw.node == node && gw.running()).cloned();
        Box::pin(async move {
            let port = port?;
            Some(crate::cec::command::execute(&port, cmd).await)
        })
    }

    fn events(&self) -> tokio::sync::mpsc::UnboundedReceiver<(String, Event)> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for gw in &self.0 {
            let (mut events, tx, node) = (gw.events.subscribe(), tx.clone(), gw.node.clone());
            tokio::spawn(async move {
                loop {
                    match events.recv().await {
                        Ok(e) => {
                            if tx.send((node.clone(), e)).is_err() {
                                return;
                            }
                        }
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => return,
                    }
                }
            });
        }
        rx
    }
}
