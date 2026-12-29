//! Phone keys: a phone acting as a Bluetooth keyboard or remote appears as an input device
//! through the host's BlueZ; its keys become CEC remote keys.

use crate::application::bluetooth::Bluetooth;
use crate::application::discovery::Discovery;
use crate::bluetooth::input::{Candidate, InputDevices, Presses};
use crate::cec::messages::{Action, Command, Key, Target, Volume};
use crate::cec::port::{HdmiPort, Level, Problem};
use evdev::KeyCode;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Bluetooth addresses (lower case) of paired phones.
fn paired_phones(bluetooth: &Bluetooth) -> HashSet<String> {
    bluetooth.phones().into_iter().filter(|p| p.is_phone).map(|p| p.address.to_lowercase()).collect()
}

/// How long an input device that is not a paired phone is left alone.
const RECHECK: Duration = Duration::from_secs(60);
/// The wait after a device event, before its node is opened.
const SETTLE: Duration = Duration::from_millis(300);

pub async fn run(
    app: Arc<HdmiPort>,
    bluetooth: Arc<Bluetooth>,
    inputs: Arc<dyn InputDevices>,
    discovery: Arc<Discovery>,
) {
    let mut devices = discovery.watch(&["input"]);
    // In the Home Assistant app phone keys can never work: said at once, and the page hides them.
    let in_app = crate::infrastructure::environment::home_assistant();
    while !app.cfg().keys.enabled && !(in_app && !inputs.present()) {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    if !inputs.present() {
        let problem = if in_app {
            Problem::new("hid", Level::Info, "Phone keys are off", "Home Assistant apps get no input devices.")
                .help("phone-keys-are-off")
        } else {
            Problem::new("hid", Level::Info, "Phone keys are off", "/dev/input is not available in the container.")
                .fix(&["# Docker: mount /dev/input read-only", "# or set hid.enabled to false"])
                .help("phone-keys-are-off")
        };
        return app.set_board_problem(problem);
    }
    let open: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
    // Devices that are not paired phones (a keyboard, the TV's own remote input): checked
    // again only now and then, so BlueZ is not asked every few seconds.
    let mut rejected: HashMap<PathBuf, Instant> = HashMap::new();
    loop {
        if !app.cfg().keys.enabled {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        rejected.retain(|_, at| at.elapsed() < RECHECK);
        let candidates: Vec<Candidate> = inputs
            .scan()
            .into_iter()
            .filter(|c| !open.lock().unwrap().contains(&c.path) && !rejected.contains_key(&c.path))
            .collect();
        let phones = paired_phones(&bluetooth);
        for Candidate { path, name, unique, bluetooth } in candidates {
            if !wanted(&app, &name, &unique, bluetooth, &phones) {
                rejected.insert(path, Instant::now());
                continue;
            }
            let presses = match inputs.open(&path) {
                Ok(p) => p,
                Err(e) => {
                    log::warn!("{name}: {e}");
                    continue;
                }
            };
            log::info!("phone keys from \"{name}\" ({})", path.display());
            keyboard_event(&app, &name, true);
            open.lock().unwrap().insert(path.clone());
            let (app, open) = (app.clone(), open.clone());
            tokio::spawn(async move {
                read(&app, presses).await;
                log::info!("\"{name}\" disconnected");
                keyboard_event(&app, &name, false);
                open.lock().unwrap().remove(&path);
            });
        }
        // Look again when an input device comes; without device events, every few seconds.
        if discovery.watching() {
            let next = rejected.values().map(|at| RECHECK.saturating_sub(at.elapsed())).min().unwrap_or(RECHECK);
            tokio::select! {
                _ = devices.next() => {
                    // The new node may not be readable for a moment.
                    tokio::time::sleep(SETTLE).await;
                }
                _ = tokio::time::sleep(next) => {}
            }
        } else {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }
}

/// A phone's keyboard connected or disconnected, as an event of the port that gets the keys.
fn keyboard_event(app: &Arc<HdmiPort>, name: &str, connected: bool) {
    let value = serde_json::json!({ "phone": name, "connected": connected });
    let event = crate::cec::messages::Event { kind: "phone_keyboard".into(), value: Some(value), ..Default::default() };
    app.keys_port().emit(vec![event]);
}

/// Devices listed in `hid.devices`, and Bluetooth input devices of paired phones. Not the host's own Bluetooth keyboards, and not the "(AVRCP)" input BlueZ creates
/// for a phone that streams to a speaker: those keys belong to the host.
fn wanted(app: &HdmiPort, name: &str, unique: &str, bluetooth: bool, phones: &HashSet<String>) -> bool {
    if app.cfg().keys.devices.iter().any(|d| d.to_lowercase() == unique) {
        return true;
    }
    let avrcp = name.ends_with("(AVRCP)");
    bluetooth && !avrcp && phones.contains(unique)
}

async fn read(app: &Arc<HdmiPort>, mut presses: Presses) {
    while let Some(code) = presses.recv().await {
        if !app.cfg().keys.enabled {
            return; // phone keys turned off: let the device go
        }
        let app = &app.keys_port();
        if let Some(target) = target_for(app, code) {
            // For the web UI's events and MQTT: what the phone sent and where it went. Not
            // a `key` event of a device, so Home Assistant's device triggers stay the TV's.
            log::info!("phone key {code:?} to {}", target.device);
            let value = serde_json::json!({ "key": format!("{code:?}"), "to": target.device });
            app.emit(vec![crate::cec::messages::Event {
                kind: "phone_key".into(),
                value: Some(value),
                ..Default::default()
            }]);
            let mut cmd = Command::new(format!("hid-{}", crate::cec::port::now_millis()), "phone", Action::Apply);
            cmd.targets.push(target);
            let reply = crate::cec::command::execute(app, cmd).await;
            if !reply.ok {
                log::debug!("phone key {code:?}: {:?}", reply.results.first().and_then(|r| r.message.clone()));
            }
        }
    }
}

fn target_for(app: &HdmiPort, code: KeyCode) -> Option<Target> {
    let cfg = app.cfg();
    let evdev_name = format!("{code:?}");
    let key = cfg.keys.keymap.get(&evdev_name).map(String::as_str).or_else(|| default_key(code))?;
    let (volume_device, target_device) = app.key_targets(&cfg.keys.target);
    let mut t = Target::default();
    match key {
        "volume_up" | "volume_down" | "mute" => {
            t.device = volume_device.into();
            t.volume = Some(Volume::Step(key.trim_start_matches("volume_").into()));
        }
        "power" => {
            t.device = target_device;
            t.power = Some("toggle".into());
        }
        k => {
            t.device = target_device;
            t.key = Some(Key::Name(k.into()));
        }
    }
    Some(t)
}

/// Keys a phone remote or keyboard sends, as CEC key names. Letters have no CEC key.
fn default_key(code: KeyCode) -> Option<&'static str> {
    Some(match code {
        KeyCode::KEY_UP => "up",
        KeyCode::KEY_DOWN => "down",
        KeyCode::KEY_LEFT => "left",
        KeyCode::KEY_RIGHT => "right",
        KeyCode::KEY_ENTER | KeyCode::KEY_SELECT | KeyCode::KEY_OK | KeyCode::KEY_KPENTER => "ok",
        KeyCode::KEY_BACK | KeyCode::KEY_ESC | KeyCode::KEY_BACKSPACE => "back",
        KeyCode::KEY_HOMEPAGE | KeyCode::KEY_HOME => "home",
        KeyCode::KEY_MENU | KeyCode::KEY_COMPOSE => "menu",
        KeyCode::KEY_INFO => "info",
        KeyCode::KEY_PLAY | KeyCode::KEY_PLAYPAUSE | KeyCode::KEY_PLAYCD => "play",
        KeyCode::KEY_PAUSE | KeyCode::KEY_PAUSECD => "pause",
        KeyCode::KEY_STOP | KeyCode::KEY_STOPCD => "stop",
        KeyCode::KEY_NEXTSONG => "next",
        KeyCode::KEY_PREVIOUSSONG => "previous",
        KeyCode::KEY_FASTFORWARD => "fast_forward",
        KeyCode::KEY_REWIND => "rewind",
        KeyCode::KEY_CHANNELUP | KeyCode::KEY_PAGEUP => "channel_up",
        KeyCode::KEY_CHANNELDOWN | KeyCode::KEY_PAGEDOWN => "channel_down",
        KeyCode::KEY_VOLUMEUP => "volume_up",
        KeyCode::KEY_VOLUMEDOWN => "volume_down",
        KeyCode::KEY_MUTE => "mute",
        KeyCode::KEY_POWER => "power",
        KeyCode::KEY_RED => "red",
        KeyCode::KEY_GREEN => "green",
        KeyCode::KEY_YELLOW => "yellow",
        KeyCode::KEY_BLUE => "blue",
        KeyCode::KEY_0 | KeyCode::KEY_KP0 => "0",
        KeyCode::KEY_1 | KeyCode::KEY_KP1 => "1",
        KeyCode::KEY_2 | KeyCode::KEY_KP2 => "2",
        KeyCode::KEY_3 | KeyCode::KEY_KP3 => "3",
        KeyCode::KEY_4 | KeyCode::KEY_KP4 => "4",
        KeyCode::KEY_5 | KeyCode::KEY_KP5 => "5",
        KeyCode::KEY_6 | KeyCode::KEY_KP6 => "6",
        KeyCode::KEY_7 | KeyCode::KEY_KP7 => "7",
        KeyCode::KEY_8 | KeyCode::KEY_KP8 => "8",
        KeyCode::KEY_9 | KeyCode::KEY_KP9 => "9",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keys_are_cec_keys() {
        for code in [KeyCode::KEY_UP, KeyCode::KEY_ENTER, KeyCode::KEY_BACK, KeyCode::KEY_RED, KeyCode::KEY_9] {
            assert!(crate::domain::cec::msg::key_code(default_key(code).unwrap()).is_some());
        }
        assert_eq!(default_key(KeyCode::KEY_A), None);
    }
}
