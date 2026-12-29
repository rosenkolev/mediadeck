//! MQTT with Home Assistant discovery.

use crate::application::bluetooth::{Bluetooth, Command};
use crate::application::modules::Modules;
use crate::audio::app::App;
use crate::checks::Level;
use crate::domain::modules::{ModuleId, ModuleState};
use crate::domain::players::output_id;
use crate::mqtt::hub::{Hub, Link, Note};
use rumqttc::QoS;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// The sound's topics: `mediadeck/<node>`.
pub fn base(app: &App) -> String {
    format!("mediadeck/{}", crate::audio::tv_link::node(app))
}

pub async fn run(app: Arc<App>, hub: Hub, bluetooth: Arc<Bluetooth>, modules: Arc<Modules>) {
    let node = crate::audio::tv_link::node(&app);
    let base = base(&app);
    let (link, mut notes) = hub.join();
    let announced = Arc::new(std::sync::Mutex::new(Vec::new()));

    // Publish state on every change (debounced); re-announce entities when outputs change.
    {
        let app = app.clone();
        let link = link.clone();
        let topic = format!("{base}/state");
        let (node, base, announced) = (node.clone(), base.clone(), announced.clone());
        let (bluetooth, modules) = (bluetooth.clone(), modules.clone());
        tokio::spawn(async move {
            let mut rx = app.watch();
            let mut last = String::new();
            let mut shape = discovery_shape(&app);
            loop {
                if rx.changed().await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
                let now = discovery_shape(&app);
                if now != shape {
                    shape = now;
                    publish_discovery(&app, &link, &node, &base, &announced).await;
                }
                let payload = state_json(&app, &bluetooth, &modules);
                if payload != last {
                    link.publish(&topic, QoS::AtMostOnce, true, payload.clone()).await;
                    last = payload;
                }
            }
        });
    }

    while let Some(note) = notes.recv().await {
        match note {
            Note::Connected(broker) => {
                app.clear_problem("mqtt");
                app.set_mqtt_broker(Some(broker));
                let (app, link, bluetooth, modules) = (app.clone(), link.clone(), bluetooth.clone(), modules.clone());
                let (node, base, announced) = (node.clone(), base.clone(), announced.clone());
                tokio::spawn(async move {
                    publish_discovery(&app, &link, &node, &base, &announced).await;
                    link.subscribe(format!("{base}/cmd/#"), QoS::AtLeastOnce).await;
                    link.publish(
                        format!("{base}/state"),
                        QoS::AtMostOnce,
                        true,
                        state_json(&app, &bluetooth, &modules),
                    )
                    .await;
                });
            }
            Note::Lost(problem) => {
                app.set_mqtt_broker(None);
                app.set_problem(problem);
            }
            Note::Off => {
                app.set_mqtt_broker(None);
                app.clear_problem("mqtt");
            }
            Note::Message { topic, payload, .. } => {
                let payload = String::from_utf8_lossy(&payload).trim().to_string();
                if let Some(cmd) = topic.strip_prefix(&format!("{base}/cmd/")) {
                    on_command(&app, &bluetooth, cmd, payload);
                }
            }
        }
    }
}

/// A command from Home Assistant or a script: `<base>/cmd/<cmd>`.
fn on_command(app: &App, bluetooth: &Bluetooth, cmd: &str, payload: String) {
    if let Some(id) = cmd.strip_prefix("output_volume/") {
        let device = app.cfg().audio.outputs.iter().find(|o| output_id(&o.device) == id).map(|o| o.device.clone());
        if let (Some(device), Ok(v)) = (device, payload.parse::<f32>()) {
            if v.is_finite() {
                app.set_output_volume(&device, v.clamp(0.0, 100.0).round() as u8);
            }
        }
        return;
    }
    if let Some(id) = cmd.strip_prefix("group_volume/") {
        if let Ok(v) = payload.parse::<f32>() {
            if v.is_finite() {
                app.set_player_volume(id, v.clamp(0.0, 100.0).round() as u8, false);
            }
        }
        return;
    }
    if let Some(id) = cmd.strip_prefix("output/") {
        let device = app.cfg().audio.outputs.iter().find(|o| output_id(&o.device) == id).map(|o| o.device.clone());
        if let Some(device) = device {
            app.enable_output(&device, payload.eq_ignore_ascii_case("ON"));
        }
        return;
    }
    match cmd {
        // "pair" and "pair_cancel": Home Assistant and scripts.
        "pairing" | "pair" | "pair_cancel" => {
            let open = if cmd == "pairing" { payload.eq_ignore_ascii_case("ON") } else { cmd == "pair" };
            bluetooth.send(if open { Command::OpenPairing } else { Command::ClosePairing });
        }
        "volume" => {
            if let Ok(v) = payload.parse::<f32>() {
                if v.is_finite() {
                    app.set_volume(v.clamp(0.0, 100.0).round() as u8, false);
                }
            }
        }
        "media" => {
            if ["play", "pause", "next", "previous"].contains(&payload.as_str()) {
                bluetooth.send(Command::Media(payload));
            }
        }
        "disconnect" => {
            if let Some(a) = bluetooth.active() {
                bluetooth.send(Command::Disconnect(a));
            }
        }
        "screen" => on_screen(app, payload.trim()),
        _ => {}
    }
}

/// "Play on TV": a photo or video URL, `{"uri": …, "kind": "photo"|"video", "title": …}`, or
/// `stop`, `pause`, `resume`.
fn on_screen(app: &App, payload: &str) {
    use crate::domain::screen::{kind_of, Kind, Media};
    let Some(screen) = app.screen() else { return };
    let done = match payload {
        "stop" => screen.stop(),
        "pause" => screen.pause(),
        "resume" | "play" => screen.resume(),
        _ => {
            let media = if payload.starts_with('{') {
                #[derive(serde::Deserialize)]
                struct Asked {
                    uri: String,
                    kind: Option<Kind>,
                    #[serde(default)]
                    title: String,
                }
                match serde_json::from_str::<Asked>(payload) {
                    Ok(a) => {
                        Media { kind: a.kind.unwrap_or_else(|| kind_of("", "", &a.uri)), uri: a.uri, title: a.title }
                    }
                    Err(e) => return log::warn!("Home Assistant: screen: {e}"),
                }
            } else {
                Media { kind: kind_of("", "", payload), uri: payload.to_string(), title: String::new() }
            };
            screen.show(media)
        }
    };
    if let Err(e) = done {
        log::warn!("Home Assistant: screen: {}", e.text());
    }
}

fn state_json(app: &App, bluetooth: &Bluetooth, modules: &Modules) -> String {
    let player = app.phones_player();
    let st = player.status.lock().unwrap().clone();
    let phone_track = app.track();
    let phones = bluetooth.phones();
    let active = bluetooth.active();
    let phone = phones
        .iter()
        .find(|p| Some(&p.address) == active.as_ref())
        .or_else(|| phones.iter().find(|p| p.connected))
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "none".into());
    let track = match player.output.current() {
        crate::audio::app::Source::Network => st.network.map(|n| n.title).unwrap_or_default(),
        _ if !phone_track.title.is_empty() => {
            if phone_track.artist.is_empty() {
                phone_track.title
            } else {
                format!("{} — {}", phone_track.artist, phone_track.title)
            }
        }
        _ => String::new(),
    };
    let outputs: serde_json::Map<String, serde_json::Value> = app
        .cfg()
        .audio
        .outputs
        .iter()
        .map(|o| (output_id(&o.device), json!(if o.enabled { "ON" } else { "OFF" })))
        .collect();
    let output_volumes: serde_json::Map<String, serde_json::Value> =
        app.cfg().audio.outputs.iter().map(|o| (output_id(&o.device), json!(o.volume))).collect();
    let group_volumes: serde_json::Map<String, serde_json::Value> =
        app.cfg().audio.groups.iter().map(|g| (g.id.clone(), json!(g.volume))).collect();
    // Which Modules run: their entities are unavailable while they don't.
    let running: serde_json::Map<String, serde_json::Value> = modules
        .states()
        .into_iter()
        .map(|(id, state)| (json!(id).as_str().unwrap_or_default().to_string(), json!(state == ModuleState::On)))
        .collect();
    // Problems that need the user (info-level hints stay in the web UI).
    let problems: Vec<String> =
        app.problems().into_iter().filter(|p| p.level != Level::Info).map(|p| p.title).collect();
    json!({
        "problem": problems.first().cloned().unwrap_or_else(|| "none".into()),
        "problems": problems,
        "volume": app.volume(),
        "source": player.output.current(),
        "playback": crate::audio::tv_link::playback(app),
        "phone": phone,
        "track": track,
        "pairing": bluetooth.pairing_open(crate::audio::app::now()),
        "outputs": outputs,
        "output_volumes": output_volumes,
        "group_volumes": group_volumes,
        "screen": app.screen().map(|s| s.view().state).unwrap_or_default(),
        "screen_title": app.screen().map(|s| s.view().title).unwrap_or_default(),
        "modules": running,
    })
    .to_string()
}

/// What the discovery messages depend on; a change publishes them again.
fn discovery_shape(app: &App) -> (u64, String) {
    (app.outputs_generation(), app.cfg().name.clone())
}

/// Entities of earlier versions: settings and phone controls live in the web UI only now.
/// An empty config removes them from Home Assistant.
const REMOVED: [(&str, &str); 19] = [
    ("button", "pair"),
    ("binary_sensor", "pairing"),
    ("button", "pair_cancel"),
    ("sensor", "problem_text"),
    ("button", "restore_volumes"),
    ("button", "checks"),
    ("select", "phone_select"),
    ("button", "phone_connect"),
    ("button", "phone_play"),
    ("button", "phone_forget"),
    ("text", "setting_name"),
    ("switch", "setting_multipoint"),
    ("switch", "setting_reconnect_on_start"),
    ("switch", "setting_resume_bluetooth"),
    ("switch", "setting_restore_default_volumes"),
    ("switch", "setting_keep_hdmi_on"),
    ("number", "setting_max_volume"),
    ("number", "setting_pairing_window_secs"),
    ("number", "setting_latency_ms"),
];

/// `announced`: the groups announced last time, so the entities of removed ones are removed.
async fn publish_discovery(
    app: &App,
    client: &Link,
    node: &str,
    base: &str,
    announced: &std::sync::Mutex<Vec<String>>,
) {
    // Read each time: changing it restarts the MQTT Module, which announces everything again.
    let prefix = app.cfg().mqtt.discovery_prefix.clone();
    let name = app.cfg().name.clone();
    let device = json!({
        "identifiers": [node],
        "name": name,
        "manufacturer": "MediaDeck",
        "model": "Sound",
        "sw_version": crate::VERSION,
        "configuration_url": format!("http://{}:{}/", crate::net::local_ip().map(|i| i.to_string()).unwrap_or_default(), app.cfg().web.port),
    });
    let common = |id: &str, ent_name: &str| {
        json!({
            "unique_id": format!("{node}_{id}"),
            "name": ent_name,
            "availability_topic": format!("{base}/availability"),
            "device": device,
        })
    };
    let state = format!("{base}/state");
    let mut entities: Vec<(&str, &str, serde_json::Value)> = Vec::new();
    // Available while the board is online and `module` runs.
    let of = |module: ModuleId, mut e: serde_json::Value| {
        let id = json!(module);
        if let Some(m) = e.as_object_mut() {
            m.remove("availability_topic");
        }
        e["availability"] = json!([
            { "topic": format!("{base}/availability") },
            {
                "topic": state,
                "value_template": format!("{{{{ 'online' if value_json.modules.{} else 'offline' }}}}", id.as_str().unwrap_or_default()),
            },
        ]);
        e["availability_mode"] = json!("all");
        e
    };

    // On: visible to new phones for the pairing window. Off: hidden again.
    let mut e = common("pairing_switch", "Pairing");
    e["command_topic"] = json!(format!("{base}/cmd/pairing"));
    e["state_topic"] = json!(state);
    e["value_template"] = json!("{{ 'ON' if value_json.pairing else 'OFF' }}");
    e["icon"] = json!("mdi:bluetooth-connect");
    entities.push(("switch", "pairing_switch", of(ModuleId::Bluetooth, e)));

    let mut e = common("volume", "Volume");
    e["command_topic"] = json!(format!("{base}/cmd/volume"));
    e["state_topic"] = json!(state);
    e["value_template"] = json!("{{ value_json.volume }}");
    e["min"] = json!(0);
    e["max"] = json!(100);
    e["icon"] = json!("mdi:volume-high");
    entities.push(("number", "volume", e));

    for (id, label, tpl, icon) in [
        ("source", "Source", "{{ value_json.source }}", "mdi:speaker"),
        ("phone", "Connected phone", "{{ value_json.phone }}", "mdi:cellphone"),
        ("track", "Now playing", "{{ value_json.track }}", "mdi:music"),
    ] {
        let mut e = common(id, label);
        e["state_topic"] = json!(state);
        e["value_template"] = json!(tpl);
        e["icon"] = json!(icon);
        entities.push(("sensor", id, if id == "phone" { of(ModuleId::Bluetooth, e) } else { e }));
    }

    // Setup problems: on when something needs the user; the text says what (details in the web UI).
    let mut e = common("problem", "Setup problem");
    e["state_topic"] = json!(state);
    e["value_template"] = json!("{{ 'ON' if value_json.problems | length > 0 else 'OFF' }}");
    e["json_attributes_topic"] = json!(state);
    e["json_attributes_template"] = json!("{{ {'problems': value_json.problems} | tojson }}");
    e["device_class"] = json!("problem");
    e["entity_category"] = json!("diagnostic");
    entities.push(("binary_sensor", "problem", e));

    for (action, label, icon) in [
        ("play", "Play", "mdi:play"),
        ("pause", "Pause", "mdi:pause"),
        ("next", "Next track", "mdi:skip-next"),
        ("previous", "Previous track", "mdi:skip-previous"),
    ] {
        let mut e = common(action, label);
        e["command_topic"] = json!(format!("{base}/cmd/media"));
        e["payload_press"] = json!(action);
        e["icon"] = json!(icon);
        entities.push(("button", action, of(ModuleId::Bluetooth, e)));
    }

    let mut e = common("disconnect", "Disconnect phone");
    e["command_topic"] = json!(format!("{base}/cmd/disconnect"));
    e["icon"] = json!("mdi:bluetooth-off");
    entities.push(("button", "disconnect", of(ModuleId::Bluetooth, e)));

    // The screen: what it shows (off, black, starting, photo, playing, paused), and a way to clear it.
    let mut e = common("screen", "Screen");
    e["state_topic"] = json!(state);
    e["value_template"] = json!("{{ value_json.screen }}");
    e["json_attributes_topic"] = json!(state);
    e["json_attributes_template"] = json!("{{ {'title': value_json.screen_title} | tojson }}");
    e["icon"] = json!("mdi:television-play");
    entities.push(("sensor", "screen", of(ModuleId::Display, e)));
    let mut e = common("screen_off", "Screen off");
    e["command_topic"] = json!(format!("{base}/cmd/screen"));
    e["payload_press"] = json!("stop");
    e["icon"] = json!("mdi:television-stop");
    entities.push(("button", "screen_off", of(ModuleId::Display, e)));

    for (component, id) in REMOVED {
        let topic = format!("{prefix}/{component}/{node}/{id}/config");
        client.publish(topic, QoS::AtLeastOnce, true, "").await;
    }

    // One switch per output: play here on/off.
    let mut switches = Vec::new();
    let mut numbers = Vec::new();
    for o in app.cfg().audio.outputs.clone() {
        let id = output_id(&o.device);
        let mut e = common(&format!("output_{id}"), &format!("Output {}", o.name));
        e["command_topic"] = json!(format!("{base}/cmd/output/{id}"));
        e["state_topic"] = json!(state);
        e["value_template"] = json!(format!("{{{{ value_json.outputs['{id}'] | default('OFF') }}}}"));
        e["icon"] = json!("mdi:speaker-wireless");
        switches.push((format!("output_{id}"), e));

        let mut e = common(&format!("output_volume_{id}"), &format!("Volume {}", o.name));
        e["command_topic"] = json!(format!("{base}/cmd/output_volume/{id}"));
        e["state_topic"] = json!(state);
        e["value_template"] = json!(format!("{{{{ value_json.output_volumes['{id}'] | default(0) }}}}"));
        e["min"] = json!(0);
        e["max"] = json!(100);
        e["icon"] = json!("mdi:volume-medium");
        // Unavailable while the output is off: only outputs that play have a volume.
        if let Some(m) = e.as_object_mut() {
            m.remove("availability_topic");
        }
        e["availability"] = json!([
            { "topic": format!("{base}/availability") },
            {
                "topic": state,
                "value_template": format!("{{{{ 'online' if value_json.outputs['{id}'] == 'ON' else 'offline' }}}}"),
            },
        ]);
        e["availability_mode"] = json!("all");
        numbers.push((format!("output_volume_{id}"), e));
    }
    numbers.extend(group_volume_entities(app, &common, base, &state));
    for id in gone_groups(app, announced) {
        let topic = format!("{prefix}/number/{node}/group_volume_{id}/config");
        client.publish(topic, QoS::AtLeastOnce, true, "").await;
    }
    for (id, payload) in numbers {
        let topic = format!("{prefix}/number/{node}/{id}/config");
        client.publish(topic, QoS::AtLeastOnce, true, payload.to_string()).await;
    }

    for (component, id, payload) in entities {
        let topic = format!("{prefix}/{component}/{node}/{id}/config");
        client.publish(topic, QoS::AtLeastOnce, true, payload.to_string()).await;
    }
    for (id, payload) in switches {
        let topic = format!("{prefix}/switch/{node}/{id}/config");
        client.publish(topic, QoS::AtLeastOnce, true, payload.to_string()).await;
    }
}

/// Groups announced to Home Assistant, to remove the entities of a removed group.
/// Groups announced before that are gone now; remembers the groups there are now.
fn gone_groups(app: &App, announced: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
    let now: Vec<String> = app.cfg().audio.groups.iter().map(|g| g.id.clone()).collect();
    let before = std::mem::replace(&mut *announced.lock().unwrap(), now.clone());
    before.into_iter().filter(|id| !now.contains(id)).collect()
}

/// One volume per group. An output's own volume is its level in the group.
fn group_volume_entities(
    app: &App,
    common: &dyn Fn(&str, &str) -> serde_json::Value,
    base: &str,
    state: &str,
) -> Vec<(String, serde_json::Value)> {
    let groups = app.cfg().audio.groups.clone();
    groups
        .into_iter()
        .map(|g| {
            let id = format!("group_volume_{}", g.id);
            let mut e = common(&id, &format!("Volume {}", g.name));
            e["command_topic"] = json!(format!("{base}/cmd/group_volume/{}", g.id));
            e["state_topic"] = json!(state);
            e["value_template"] = json!(format!("{{{{ value_json.group_volumes['{}'] | default(0) }}}}", g.id));
            e["min"] = json!(0);
            e["max"] = json!(100);
            e["icon"] = json!("mdi:speaker-multiple");
            (id, e)
        })
        .collect()
}
