//! Phone keys: a phone acting as a Bluetooth keyboard or remote appears as an input device
//! through the host's BlueZ; its keys become CEC remote keys (design 8.3).

use crate::application::bluetooth::Bluetooth;
use crate::cec::gateway::{App, Level, Problem};
use crate::mqtt::peerlink::{Action, Command, Key, Target, Volume};
use evdev::{AttributeSetRef, BusType, EventSummary, KeyCode};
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

pub async fn run(app: Arc<App>, bluetooth: Arc<Bluetooth>) {
    while !app.cfg().keys.enabled {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    if std::fs::read_dir("/dev/input").is_err() {
        let problem = if crate::infrastructure::environment::home_assistant() {
            Problem::new("hid", Level::Info, "Phone keys are off", "Home Assistant apps get no input devices.")
        } else {
            Problem::new("hid", Level::Info, "Phone keys are off", "/dev/input is not available in the container.")
                .fix(&["# Docker: mount /dev/input read-only", "# or set hid.enabled to false"])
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
        let candidates: Vec<(PathBuf, evdev::Device)> = evdev::enumerate()
            .filter(|(path, d)| {
                !open.lock().unwrap().contains(path) && !rejected.contains_key(path) && has_remote_keys(d)
            })
            .collect();
        let phones = paired_phones(&bluetooth);
        for (path, mut device) in candidates {
            if !wanted(&app, &device, &phones) {
                rejected.insert(path, Instant::now());
                continue;
            }
            let name = device.name().unwrap_or("input device").to_string();
            if let Err(e) = device.grab() {
                log::warn!("{name}: cannot take the keys for this app only: {e}");
            }
            let stream = match device.into_event_stream() {
                Ok(s) => s,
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
                read(&app, stream).await;
                log::info!("\"{name}\" disconnected");
                keyboard_event(&app, &name, false);
                open.lock().unwrap().remove(&path);
            });
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// A phone's keyboard connected or disconnected, as an event of the port that gets the keys.
fn keyboard_event(app: &Arc<App>, name: &str, connected: bool) {
    let value = serde_json::json!({ "phone": name, "connected": connected });
    let event =
        crate::mqtt::peerlink::Event { kind: "phone_keyboard".into(), value: Some(value), ..Default::default() };
    app.keys_port().emit(vec![event]);
}

fn has_remote_keys(device: &evdev::Device) -> bool {
    device.supported_keys().is_some_and(takes_keys)
}

/// Also nodes with only power keys: Linux splits a phone's keyboard into several input devices,
/// and the host shuts down or sleeps on a power key from a "System Control" one left to it.
fn takes_keys(keys: &AttributeSetRef<KeyCode>) -> bool {
    [KeyCode::KEY_UP, KeyCode::KEY_VOLUMEUP, KeyCode::KEY_POWER, KeyCode::KEY_SLEEP, KeyCode::KEY_SUSPEND]
        .iter()
        .any(|k| keys.contains(*k))
}

/// Devices listed in `hid.devices`, and Bluetooth input devices of paired phones (design
/// 8.3). Not the host's own Bluetooth keyboards, and not the "(AVRCP)" input BlueZ creates
/// for a phone that streams to a speaker: those keys belong to the host.
fn wanted(app: &App, device: &evdev::Device, phones: &HashSet<String>) -> bool {
    let uniq = device.unique_name().unwrap_or_default().to_lowercase();
    if app.cfg().keys.devices.iter().any(|d| d.to_lowercase() == uniq) {
        return true;
    }
    let avrcp = device.name().is_some_and(|n| n.ends_with("(AVRCP)"));
    device.input_id().bus_type() == BusType::BUS_BLUETOOTH && !avrcp && phones.contains(&uniq)
}

async fn read(app: &Arc<App>, mut stream: evdev::EventStream) {
    while let Ok(ev) = stream.next_event().await {
        if !app.cfg().keys.enabled {
            return; // phone keys turned off: let the device go
        }
        // Presses only: the TV repeats a held key itself.
        if let EventSummary::Key(_, code, 1) = ev.destructure() {
            let app = &app.keys_port();
            if let Some(target) = target_for(app, code) {
                // For the web UI's events and MQTT: what the phone sent and where it went. Not
                // a `key` event of a device, so Home Assistant's device triggers stay the TV's.
                log::info!("phone key {code:?} to {}", target.device);
                let value = serde_json::json!({ "key": format!("{code:?}"), "to": target.device });
                app.emit(vec![crate::mqtt::peerlink::Event {
                    kind: "phone_key".into(),
                    value: Some(value),
                    ..Default::default()
                }]);
                let mut cmd =
                    Command::new(format!("hid-{}", crate::cec::gateway::now_millis()), "phone", Action::Apply);
                cmd.targets.push(target);
                let reply = crate::cec::command::execute(app, cmd).await;
                if !reply.ok {
                    log::debug!("phone key {code:?}: {:?}", reply.results.first().and_then(|r| r.message.clone()));
                }
            }
        }
    }
}

fn target_for(app: &App, code: KeyCode) -> Option<Target> {
    let cfg = app.cfg();
    let evdev_name = format!("{code:?}");
    let key = cfg.keys.keymap.get(&evdev_name).map(String::as_str).or_else(|| default_key(code))?;
    let model = app.model.lock().unwrap();
    let volume_device = if model.devices.contains_key("audio") { "audio" } else { "tv" };
    let target_device = match cfg.keys.target.as_str() {
        "source" => model
            .source
            .and_then(|p| model.devices.values().find(|d| d.phys == Some(p) && d.live.la.is_some()))
            .map(|d| d.id.clone())
            .unwrap_or_else(|| "tv".into()),
        other => other.to_string(),
    };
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

/// Keys a phone remote or keyboard sends, as CEC key names. Letters have no CEC key (design 8.4).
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

    #[test]
    fn power_only_devices_are_taken_from_the_host() {
        let set = |keys: &[KeyCode]| keys.iter().copied().collect::<evdev::AttributeSet<KeyCode>>();
        assert!(takes_keys(&set(&[KeyCode::KEY_POWER, KeyCode::KEY_SLEEP, KeyCode::KEY_WAKEUP])));
        assert!(takes_keys(&set(&[KeyCode::KEY_VOLUMEUP])));
        assert!(!takes_keys(&set(&[KeyCode::BTN_LEFT])));
    }
}
