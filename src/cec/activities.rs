//! The HDMI ports as Device controls for the Activities: their Devices, and Sessions through the
//! gateway's own command interface (design 3.6 and 3.7).

use crate::application::activities::{DeviceControls, Done};
use crate::cec::catalog::{BOARD_AUDIO, BUS};
use crate::cec::messages::{Action, Command, Reply, Target};
use crate::cec::port::HdmiPort;
use crate::domain::activities::{Device, DeviceKind, Field, Setting, StateSource};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub struct CecControls {
    pub ports: Vec<Arc<HdmiPort>>,
    sequence: AtomicU64,
}

impl CecControls {
    pub fn new(ports: Vec<Arc<HdmiPort>>) -> CecControls {
        CecControls { ports, sequence: AtomicU64::new(0) }
    }

    fn running(&self) -> impl Iterator<Item = &Arc<HdmiPort>> {
        self.ports.iter().filter(|p| p.running())
    }

    fn command(&self, owner: &str, action: Action, session: &str) -> Command {
        let n = self.sequence.fetch_add(1, Ordering::Relaxed);
        let mut cmd = Command::new(format!("activity-{n}"), owner, action);
        cmd.session = Some(session.into());
        cmd
    }
}

/// What failed in a reply, as one line.
fn failures(port: &HdmiPort, reply: &Reply) -> Option<String> {
    let failed: Vec<String> = reply
        .results
        .iter()
        .filter(|r| !r.ok && r.skipped.is_none())
        .map(|r| format!("{} {}: {}", r.device, r.field, r.message.clone().unwrap_or_default()))
        .collect();
    (!failed.is_empty()).then(|| format!("HDMI {}: {}", port.hdmi() + 1, failed.join(", ")))
}

/// The targets of one port: the settings of each Device in one target, Devices in the order
/// the settings name them.
fn targets(settings: &[&Setting]) -> Vec<Target> {
    let mut targets: Vec<Target> = Vec::new();
    for s in settings {
        let i = match targets.iter().position(|t| t.device == s.device) {
            Some(i) => i,
            None => {
                targets.push(Target { device: s.device.clone(), ..Default::default() });
                targets.len() - 1
            }
        };
        let value = Some(s.value.clone());
        match s.field {
            Field::Power => targets[i].power = value,
            Field::Source => targets[i].source = value,
            Field::SystemAudio => targets[i].system_audio = value,
        }
    }
    targets
}

impl DeviceControls for CecControls {
    fn devices(&self) -> Vec<Device> {
        let mut list = Vec::new();
        for port in self.running() {
            let model = port.model.lock().unwrap();
            let own = Some(model.own_phys).filter(|&p| p != crate::cec::catalog::PHYS_INVALID);
            list.push(Device {
                port: port.key().into(),
                id: "board".into(),
                name: port.name(),
                kind: DeviceKind::Board,
                power: Some(true),
                state: StateSource::Reported,
                address: own,
            });
            let cfg = port.port();
            for d in model
                .devices
                .values()
                .filter(|d| d.id != BUS && d.id != BOARD_AUDIO && d.live.online && !cfg.disabled(&d.id))
            {
                let kind = match d.kind.as_str() {
                    "tv" => DeviceKind::Tv,
                    "audio_system" => DeviceKind::AudioSystem,
                    _ => DeviceKind::Source,
                };
                list.push(Device {
                    port: port.key().into(),
                    id: d.id.clone(),
                    name: d.name().into(),
                    kind,
                    power: d.live.power.as_deref().map(|p| p == "on"),
                    state: StateSource::Reported,
                    address: d.phys,
                });
            }
        }
        list
    }

    fn sessions(&self, owner: &str) -> Vec<String> {
        let held = self.running().flat_map(|p| p.sessions.lock().unwrap().list());
        held.filter(|s| s.owner == owner).map(|s| s.name).collect()
    }

    fn start<'a>(&'a self, owner: &'a str, session: &'a str, settings: &'a [Setting]) -> Done<'a> {
        Box::pin(async move {
            let mut failed = Vec::new();
            for port in self.running() {
                let on_port: Vec<&Setting> = settings.iter().filter(|s| s.port == port.key()).collect();
                if on_port.is_empty() {
                    continue;
                }
                let mut cmd = self.command(owner, Action::SessionStart, session);
                cmd.targets = targets(&on_port);
                // One Device that does not answer must not keep the others from their settings.
                cmd.stop_on_error = false;
                let reply = crate::cec::command::execute(port, cmd).await;
                failed.extend(failures(port, &reply));
            }
            if failed.is_empty() {
                Ok(())
            } else {
                Err(failed.join("; "))
            }
        })
    }

    fn end<'a>(&'a self, owner: &'a str, session: &'a str, restore: bool) -> Done<'a> {
        Box::pin(async move {
            let mut failed = Vec::new();
            for port in self.running() {
                let holds = port.sessions.lock().unwrap().list().iter().any(|s| s.owner == owner && s.name == session);
                if !holds {
                    continue;
                }
                let mut cmd = self.command(owner, Action::SessionEnd, session);
                cmd.restore = Some(restore);
                let reply = crate::cec::command::execute(port, cmd).await;
                failed.extend(failures(port, &reply));
            }
            if failed.is_empty() {
                Ok(())
            } else {
                Err(failed.join("; "))
            }
        })
    }
}
