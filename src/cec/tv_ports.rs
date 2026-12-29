//! The HDMI ports as the sound's TV link sees them.

use crate::audio::tv_link::{Gateway, TvPorts};
use crate::cec::messages::{Command, Event, Reply};
use crate::cec::port::HdmiPort;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

pub struct LocalPorts(pub Vec<Arc<HdmiPort>>);

impl TvPorts for LocalPorts {
    fn ports(&self) -> Vec<Gateway> {
        self.0
            .iter()
            .filter(|hdmi| hdmi.running())
            .map(|hdmi| {
                let model = hdmi.model.lock().unwrap();
                Gateway {
                    info: hdmi.info(),
                    online: hdmi.bus.is_up(),
                    devices: Some(hdmi.shown(model.catalog()).0),
                    state: Some(model.state(hdmi.bus.is_up())),
                    last_error: None,
                }
            })
            .collect()
    }

    fn run(&self, node: &str, cmd: Command) -> Pin<Box<dyn Future<Output = Option<Reply>> + Send>> {
        let port = self.0.iter().find(|hdmi| hdmi.node == node && hdmi.running()).cloned();
        Box::pin(async move {
            let port = port?;
            Some(crate::cec::command::execute(&port, cmd).await)
        })
    }

    fn events(&self) -> tokio::sync::mpsc::UnboundedReceiver<(String, Event)> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for hdmi in &self.0 {
            let (mut events, tx, node) = (hdmi.events.subscribe(), tx.clone(), hdmi.node.clone());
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
