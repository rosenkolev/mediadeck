//! MQTT: the peer protocol (design section 3) and Home Assistant discovery (section 9).

use crate::cec::catalog::BUS;
use crate::cec::gateway::{App, Level, Peer, Problem};
use crate::domain::settings::Mqtt as MqttConfig;
use crate::mqtt::peerlink::{Action, Command, Info, RepeatFilter, Target};
use rumqttc::{AsyncClient, Event, EventLoop, LastWill, MqttOptions, Packet, QoS};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Retained discovery configs of this node arrive within this time after connecting; those
/// no longer offered are removed then.
const RETAINED_WINDOW: Duration = Duration::from_secs(3);

/// The broker: from the settings. As a Home Assistant app with the default host, from the
/// Supervisor, where Mosquitto may be installed later, so keep asking. None: MQTT is off.
async fn broker(app: &App) -> Option<MqttConfig> {
    loop {
        if let Ok(found) = find_broker(app).await {
            return found;
        }
        app.set_problem(
            Problem::new(
                "mqtt",
                Level::Info,
                "MQTT broker not found",
                "Home Assistant entities and the link with bluetooth-to-speaker need an MQTT broker.",
            )
            .fix(&["# Home Assistant: install the Mosquitto app and the MQTT integration"]),
        );
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// One look for the broker. Err: none yet (a Home Assistant app without Mosquitto).
async fn find_broker(app: &App) -> Result<Option<MqttConfig>, ()> {
    let cfg = app.cfg();
    let default_host = cfg.mqtt.host == MqttConfig::default().host;
    if cfg.mqtt.enabled && !default_host {
        return Ok(Some(cfg.mqtt.clone()));
    }
    if let Some(m) = tokio::task::spawn_blocking(supervisor_mqtt).await.ok().flatten() {
        log::info!("mqtt: using the broker from the Home Assistant Supervisor");
        return Ok(Some(MqttConfig { enabled: true, discovery_prefix: cfg.mqtt.discovery_prefix.clone(), ..m }));
    }
    if !cfg.mqtt.enabled {
        return Ok(None);
    }
    if std::env::var("SUPERVISOR_TOKEN").is_err() {
        return Ok(Some(cfg.mqtt.clone()));
    }
    Err(())
}

fn connect(app: &App, mqtt: &MqttConfig) -> (AsyncClient, EventLoop) {
    let mut opts = MqttOptions::new(app.node.clone(), mqtt.host.clone(), mqtt.port);
    opts.set_keep_alive(Duration::from_secs(30));
    // Clean session: commands sent while the gateway was offline never run late (design 3.1).
    opts.set_clean_session(true);
    if !mqtt.username.is_empty() {
        opts.set_credentials(mqtt.username.clone(), mqtt.password.clone());
    }
    opts.set_last_will(LastWill::new(format!("{}/availability", app.base), "offline", QoS::AtLeastOnce, true));
    AsyncClient::new(opts, 128)
}

/// `<prefix>/<component>/<node>/<object>/config`: every discovery config of this node.
fn own_discovery(app: &App, prefix: &str) -> String {
    format!("{prefix}/+/{}/+/config", app.node)
}

pub async fn run(app: Arc<App>) {
    let Some(mqtt) = broker(&app).await else { return };
    let (client, mut eventloop) = connect(&app, &mqtt);
    *app.mqtt.lock().unwrap() = Some(client.clone());
    app.spawn(publisher(app.clone(), client.clone()));
    app.spawn(event_publisher(app.clone(), client.clone()));

    let mut repeats = RepeatFilter::new(Duration::from_secs(60));
    loop {
        match eventloop.poll().await {
            Ok(Event::Incoming(Packet::ConnAck(_))) => {
                log::info!("mqtt connected to {}:{}", mqtt.host, mqtt.port);
                app.clear_problem("mqtt");
                *app.mqtt_broker.lock().unwrap() = Some(format!("{}:{}", mqtt.host, mqtt.port));
                // Own task: publishing waits for room in the queue that only this loop empties.
                let (app, client, prefix) = (app.clone(), client.clone(), mqtt.discovery_prefix.clone());
                let task = app.clone();
                task.spawn(async move { announce(&app, &client, &prefix).await });
            }
            Ok(Event::Incoming(Packet::Publish(p))) => {
                on_publish(&app, &client, &mut repeats, &p.topic, &p.payload, p.retain);
            }
            Ok(_) => {}
            Err(e) => {
                log::debug!("mqtt: {e}");
                *app.mqtt_broker.lock().unwrap() = None;
                let auth = matches!(
                    &e,
                    rumqttc::ConnectionError::ConnectionRefused(
                        rumqttc::ConnectReturnCode::BadUserNamePassword | rumqttc::ConnectReturnCode::NotAuthorized
                    )
                );
                // MQTT is on by default: no broker is a normal setup, not an error.
                let (level, title, fix, wait) = if auth {
                    (Level::Warning, "MQTT broker refuses the login", "# check MQTT_USERNAME and MQTT_PASSWORD", 5)
                } else {
                    (Level::Info, "MQTT broker not found", "# set MQTT_HOST and MQTT_PORT, or MQTT_ENABLED=false", 30)
                };
                app.set_problem(
                    Problem::new(
                        "mqtt",
                        level,
                        title,
                        format!(
                            "{}:{}: {e}. Home Assistant entities and the link with bluetooth-to-speaker need an MQTT broker (for example Mosquitto).",
                            mqtt.host, mqtt.port
                        ),
                    )
                    .fix(&[fix]),
                );
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
        }
    }
}

/// A port that is turned off: remove what an earlier run left on the broker (its peer
/// announcement, state and Home Assistant entities), then disconnect.
pub async fn retire(app: Arc<App>) {
    let Ok(Some(mqtt)) = find_broker(&app).await else { return };
    let (client, mut eventloop) = connect(&app, &mqtt);
    let base = app.base.clone();
    let mut found: HashSet<String> = HashSet::new();
    let deadline = tokio::time::sleep(RETAINED_WINDOW * 2);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            ev = eventloop.poll() => match ev {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    let _ = client.subscribe(own_discovery(&app, &mqtt.discovery_prefix), QoS::AtMostOnce).await;
                }
                Ok(Event::Incoming(Packet::Publish(p))) if p.retain && !p.payload.is_empty() => {
                    found.insert(p.topic.clone());
                }
                Ok(_) => {}
                Err(_) => return, // no broker: nothing to clean now
            },
        }
    }
    let topics = [crate::mqtt::peerlink::discovery_topic(&app.node)]
        .into_iter()
        .chain(["availability", "state", "devices", "problems"].map(|t| format!("{base}/{t}")))
        .chain(found);
    for topic in topics {
        let _ = client.publish(topic, QoS::AtLeastOnce, true, "").await;
    }
    let _ = client.disconnect().await;
    // Send the queued messages and the disconnect.
    let _ = tokio::time::timeout(Duration::from_secs(5), async { while eventloop.poll().await.is_ok() {} }).await;
    log::info!("HDMI {}: turned off; its Home Assistant entities and peer announcement are removed", app.hdmi + 1);
}

async fn announce(app: &App, client: &AsyncClient, prefix: &str) {
    let base = &app.base;
    app.published.lock().unwrap().retained.clear();
    let _ = client.subscribe(format!("{base}/cmd"), QoS::AtLeastOnce).await;
    let _ = client.subscribe(format!("{base}/ha/#"), QoS::AtMostOnce).await;
    let _ = client.subscribe(format!("{}/+", crate::mqtt::peerlink::DISCOVERY_ROOT), QoS::AtLeastOnce).await;
    let _ = client.subscribe(own_discovery(app, prefix), QoS::AtMostOnce).await;
    let info = serde_json::to_string(&app.info()).unwrap_or_default();
    let _ = client.publish(crate::mqtt::peerlink::discovery_topic(&app.node), QoS::AtLeastOnce, true, info).await;
    let _ = client.publish(format!("{base}/availability"), QoS::AtLeastOnce, true, "online").await;
    // A restarted broker may have lost the retained topics.
    let state = serde_json::to_string(&app.model.lock().unwrap().state(app.bus.is_up())).unwrap_or_default();
    let _ = client.publish(format!("{base}/state"), QoS::AtLeastOnce, true, state).await;
    let problems: Vec<String> =
        app.problems().into_iter().filter(|p| p.level != Level::Info).map(|p| p.title).collect();
    let _ = client
        .publish(
            format!("{base}/problems"),
            QoS::AtLeastOnce,
            true,
            serde_json::to_string(&problems).unwrap_or_default(),
        )
        .await;
    publish_catalog(app, client, true).await;
    // Entities left by an earlier run (another prefix is not seen; a removed device is).
    tokio::time::sleep(RETAINED_WINDOW).await;
    let _ = client.unsubscribe(own_discovery(app, prefix)).await;
    let stale: Vec<String> = {
        let mut p = app.published.lock().unwrap();
        let retained = std::mem::take(&mut p.retained);
        retained.difference(&p.topics).cloned().collect()
    };
    for topic in stale {
        let _ = client.publish(topic, QoS::AtLeastOnce, true, "").await;
    }
}

fn on_publish(
    app: &Arc<App>,
    client: &AsyncClient,
    repeats: &mut RepeatFilter,
    topic: &str,
    payload: &[u8],
    retain: bool,
) {
    let base = &app.base;
    if topic == format!("{base}/cmd") {
        if retain {
            log::warn!("ignored a retained command (it would run again on every restart)");
            return;
        }
        let cmd: Command = match serde_json::from_slice(payload) {
            Ok(c) => c,
            Err(e) => return log::warn!("bad command: {e}"),
        };
        if !crate::mqtt::peerlink::valid_node(&cmd.from) || !repeats.first(&cmd.from, &cmd.id, Instant::now()) {
            return;
        }
        if cmd.expired() {
            return log::info!("dropped command {} from {}: it expired while queued", cmd.id, cmd.from);
        }
        let (app, client) = (app.clone(), client.clone());
        tokio::spawn(async move {
            let (from, wants_reply) = (cmd.from.clone(), cmd.reply);
            let reply = crate::cec::command::execute(&app, cmd).await;
            if wants_reply {
                let topic = crate::mqtt::peerlink::reply_topic(&app.base, &from);
                let _ = client
                    .publish(topic, QoS::AtLeastOnce, false, serde_json::to_string(&reply).unwrap_or_default())
                    .await;
            }
        });
    } else if let Some(rest) = topic.strip_prefix(&format!("{base}/ha/")) {
        if !retain {
            ha_command(app, rest, &String::from_utf8_lossy(payload));
        }
    } else if let Some(node) = topic.strip_prefix(&format!("{}/", crate::mqtt::peerlink::DISCOVERY_ROOT)) {
        on_peer_info(app, client, node, payload);
    } else if let Some(node) = peer_by_availability(app, topic) {
        let online = payload == b"online";
        if let Some(p) = app.peers.lock().unwrap().get_mut(&node) {
            p.online = online;
        }
        app.notify();
    } else if let Some(node) = topic.strip_suffix("/state").and_then(|b| peer_by_base(app, b)) {
        let pairing = serde_json::from_slice::<Value>(payload).ok().and_then(|v| v.get("pairing")?.as_bool());
        if let Some(p) = app.peers.lock().unwrap().get_mut(&node) {
            p.pairing = pairing.unwrap_or(false);
        }
        app.notify();
    } else if retain && !payload.is_empty() && topic.ends_with("/config") {
        app.published.lock().unwrap().retained.insert(topic.to_string());
    }
}

fn on_peer_info(app: &App, client: &AsyncClient, node: &str, payload: &[u8]) {
    if node == app.node || !crate::mqtt::peerlink::valid_node(node) {
        return;
    }
    let old_base = app.peers.lock().unwrap().get(node).map(|p| p.info.base.clone());
    let unsubscribe = |base: Option<String>| {
        let Some(base) = base else { return };
        let client = client.clone();
        tokio::spawn(async move {
            let _ = client.unsubscribe(format!("{base}/availability")).await;
            let _ = client.unsubscribe(format!("{base}/state")).await;
        });
    };
    if payload.is_empty() {
        app.peers.lock().unwrap().remove(node);
        unsubscribe(old_base);
        return app.notify();
    }
    let Ok(info) = serde_json::from_slice::<Info>(payload) else { return };
    if info.peer_api != crate::mqtt::peerlink::PEER_API || info.node != node {
        return log::info!("peer {node}: protocol {} not supported", info.peer_api);
    }
    // A wildcard or a base overlapping ours would break the subscription or steal our topics.
    if !crate::mqtt::peerlink::safe_base(&info.base, &app.base) {
        return log::warn!("peer {node}: ignored, its base {:?} is not a plain topic", info.base);
    }
    let same_base = old_base.as_deref() == Some(info.base.as_str());
    {
        let mut peers = app.peers.lock().unwrap();
        // A re-announcement keeps the known online state; the retained availability follows.
        let online = same_base && peers.get(node).is_some_and(|p| p.online);
        let pairing = same_base && peers.get(node).is_some_and(|p| p.pairing);
        peers.insert(node.into(), Peer { info: info.clone(), online, pairing });
    }
    if !same_base {
        unsubscribe(old_base);
        // Its state too: bluetooth-to-speaker says there when its pairing window is open.
        let (client, base) = (client.clone(), info.base.clone());
        tokio::spawn(async move {
            let _ = client.subscribe(format!("{base}/availability"), QoS::AtLeastOnce).await;
            let _ = client.subscribe(format!("{base}/state"), QoS::AtLeastOnce).await;
        });
    }
    app.notify();
}

fn peer_by_availability(app: &App, topic: &str) -> Option<String> {
    peer_by_base(app, topic.strip_suffix("/availability")?)
}

fn peer_by_base(app: &App, base: &str) -> Option<String> {
    app.peers.lock().unwrap().values().find(|p| p.info.base == base).map(|p| p.info.node.clone())
}

/// Home Assistant entities publish plain values to `<base>/ha/<device>/<field>`.
fn ha_command(app: &Arc<App>, path: &str, payload: &str) {
    let Some((device, field)) = path.split_once('/') else { return };
    if !app.port().mqtt_controls {
        return log::debug!("ignored {path}: device controls over MQTT are off");
    }
    let payload = payload.trim().to_string();
    let mut cmd = Command::new(format!("ha-{}", crate::cec::gateway::now_millis()), "homeassistant", Action::Apply);
    let mut t = Target { device: device.into(), ..Default::default() };
    match field {
        "rescan" => cmd.action = Action::Rescan,
        "power" => t.power = Some(payload),
        "source" => t.source = Some(payload),
        "audio_input" => t.audio_input = Some(payload),
        "system_audio" => t.system_audio = Some(payload),
        "volume" => {
            t.volume = Some(match payload.parse::<f64>() {
                Ok(v) => crate::mqtt::peerlink::Volume::Level(v.clamp(0.0, 100.0).round() as u8),
                Err(_) => crate::mqtt::peerlink::Volume::Step(payload),
            })
        }
        "key" => t.key = Some(crate::mqtt::peerlink::Key::Name(payload)),
        _ => return,
    }
    if cmd.action == Action::Apply {
        cmd.targets.push(t);
    }
    let (app, path) = (app.clone(), path.to_string());
    tokio::spawn(async move {
        let reply = crate::cec::command::execute(&app, cmd).await;
        if !reply.ok {
            log::info!("Home Assistant command {path}: {}", serde_json::to_string(&reply.results).unwrap_or_default());
        }
    });
}

/// State on every change (debounced); the catalog and HA discovery when they change.
async fn publisher(app: Arc<App>, client: AsyncClient) {
    let mut rx = app.changed.subscribe();
    let (mut last_state, mut last_info, mut last_problems) = (String::new(), String::new(), String::new());
    loop {
        if rx.changed().await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        publish_catalog(&app, &client, false).await;
        let state = serde_json::to_string(&app.model.lock().unwrap().state(app.bus.is_up())).unwrap_or_default();
        if state != last_state {
            let _ = client.publish(format!("{}/state", app.base), QoS::AtLeastOnce, true, state.clone()).await;
            last_state = state;
        }
        // A rename changes the announcement; problems feed the HA problem sensor.
        let info = serde_json::to_string(&app.info()).unwrap_or_default();
        if info != last_info {
            let _ = client
                .publish(crate::mqtt::peerlink::discovery_topic(&app.node), QoS::AtLeastOnce, true, info.clone())
                .await;
            last_info = info;
        }
        let problems: Vec<String> =
            app.problems().into_iter().filter(|p| p.level != Level::Info).map(|p| p.title).collect();
        let problems = serde_json::to_string(&problems).unwrap_or_default();
        if problems != last_problems {
            let _ = client.publish(format!("{}/problems", app.base), QoS::AtLeastOnce, true, problems.clone()).await;
            last_problems = problems;
        }
    }
}

async fn event_publisher(app: Arc<App>, client: AsyncClient) {
    let mut events = app.events.subscribe();
    loop {
        let e = match events.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                log::warn!("mqtt missed {n} events");
                continue;
            }
            Err(_) => return,
        };
        if !app.port().report_events {
            continue;
        }
        let text = serde_json::to_string(&e).unwrap_or_default();
        let _ = client.publish(format!("{}/event", app.base), QoS::AtLeastOnce, false, text).await;
        if let (Some(device), Some(key)) = (&e.device, &e.key) {
            let payload = json!({ "event_type": key }).to_string();
            let _ = client.publish(format!("{}/key/{device}", app.base), QoS::AtMostOnce, false, payload).await;
        }
    }
}

/// What was last published: the catalog with the settings that shape HA discovery, and the
/// discovery topics, so entities that are gone can be removed. `retained`: this node's
/// discovery configs found on the broker after connecting.
#[derive(Default)]
pub struct Published {
    key: String,
    topics: HashSet<String>,
    retained: HashSet<String>,
}

/// `devices` topic and HA discovery, when the catalog, the name, the address, the key buttons
/// or the prefix changed (or `force`). Entities no longer offered get an empty config (removed).
async fn publish_catalog(app: &App, client: &AsyncClient, force: bool) {
    let catalog = app.model.lock().unwrap().catalog();
    let text = serde_json::to_string(&catalog).unwrap_or_default();
    let cfg = app.cfg();
    let port = app.port();
    let key = format!(
        "{text}|{}|{}|{:?}|{}|{}",
        app.name(),
        app.info().url,
        port.key_buttons,
        cfg.mqtt.discovery_prefix,
        port.mqtt_controls
    );
    if !force && app.published.lock().unwrap().key == key {
        return;
    }
    let entities = discovery(app, &catalog, &cfg.mqtt.discovery_prefix, &port.key_buttons);
    let gone: Vec<String> = {
        let mut last = app.published.lock().unwrap();
        last.key = key;
        let now: HashSet<String> = entities.iter().map(|(t, _)| t.clone()).collect();
        let gone = last.topics.difference(&now).cloned().collect();
        last.topics = now;
        gone
    };
    let _ = client.publish(format!("{}/devices", app.base), QoS::AtLeastOnce, true, text).await;
    for (topic, payload) in entities {
        let _ = client.publish(topic, QoS::AtLeastOnce, true, payload.to_string()).await;
    }
    for topic in gone {
        let _ = client.publish(topic, QoS::AtLeastOnce, true, "").await;
    }
}

/// Remove a forgotten device's entities from Home Assistant.
pub async fn forget(app: &App, device: &crate::mqtt::peerlink::Device) {
    let Some(client) = app.mqtt.lock().unwrap().clone() else { return };
    let cfg = app.cfg();
    let port = app.port();
    let catalog = crate::mqtt::peerlink::Devices { devices: vec![device.clone()] };
    for (topic, _) in discovery(app, &catalog, &cfg.mqtt.discovery_prefix, &port.key_buttons) {
        let _ = client.publish(topic, QoS::AtLeastOnce, true, "").await;
    }
}

/// HA discovery messages. `unique_id` is `<node>_<device>_<capability>`: it never changes,
/// so entity ids and automations survive restarts and unplugged devices (design section 4).
/// Without `cec.mqtt_controls` only entities that show state are offered.
fn discovery(
    app: &App,
    catalog: &crate::mqtt::peerlink::Devices,
    prefix: &str,
    key_buttons: &[String],
) -> Vec<(String, Value)> {
    let (node, base) = (&app.node, &app.base);
    let controls = app.port().mqtt_controls;
    let state = format!("{base}/state");
    let gateway_name = app.name();
    let gateway = json!({
        "identifiers": [node],
        "name": gateway_name,
        "manufacturer": "bluetooth-to-hdmi-cec",
        "model": "HDMI-CEC gateway",
        "sw_version": crate::VERSION,
        "configuration_url": app.info().url,
    });
    let mut out = Vec::new();
    for d in &catalog.devices {
        let dev_ref = format!("devices['{}']", d.id);
        let device = if d.id == BUS {
            gateway.clone()
        } else {
            json!({
                "identifiers": [format!("{node}_{}", d.id)],
                "name": d.name,
                "manufacturer": d.vendor.clone().unwrap_or_else(|| "HDMI-CEC".into()),
                "model": crate::domain::cec::msg::kind_label(&d.kind),
                "via_device": node,
            })
        };
        let availability = if d.id == BUS {
            json!([{ "topic": format!("{base}/availability") }])
        } else {
            json!([
                { "topic": format!("{base}/availability") },
                { "topic": state, "value_template": format!("{{{{ 'online' if value_json.{dev_ref}.online else 'offline' }}}}") },
            ])
        };
        // Entity ids from names: the bus is named after the gateway, and devices on HDMI 2 and
        // up get the port, so two ports that see the same TV never ask for the same id.
        let label = if d.id == BUS { gateway_name.as_str() } else { d.name.as_str() };
        let label = if slug(label).is_empty() { d.id.as_str() } else { label };
        let port = if app.hdmi > 0 && d.id != BUS { format!("hdmi{}_", app.hdmi + 1) } else { String::new() };
        let mut entity = |component: &str, cap: &str, name: &str, extra: Value| {
            let id = format!("{node}_{}_{cap}", d.id);
            let mut e = json!({
                "unique_id": id,
                // Only used when HA first creates the entity; the unique id keeps it after that.
                "default_entity_id": format!("{component}.{}", slug(&format!("{port}{label}_{cap}"))),
                "name": name,
                "device": device,
                "availability": availability,
                "availability_mode": "all",
            });
            for (k, v) in extra.as_object().into_iter().flatten() {
                e[k] = v.clone();
            }
            out.push((format!("{prefix}/{component}/{node}/{}_{cap}/config", d.id), e));
        };
        let cmd = |field: &str| format!("{base}/ha/{}/{field}", d.id);
        let c = &d.capabilities;
        if c.power.is_some() && !controls {
            entity(
                "binary_sensor",
                "power",
                "Power",
                json!({
                    "state_topic": state, "payload_on": "on", "payload_off": "standby", "icon": "mdi:power",
                    "value_template": format!("{{{{ 'on' if value_json.{dev_ref}.power | default('') == 'on' else 'standby' }}}}"),
                }),
            );
        }
        if c.power.is_some() && controls {
            entity(
                "switch",
                "power",
                "Power",
                json!({
                    "command_topic": cmd("power"), "payload_on": "on", "payload_off": "standby",
                    "state_topic": state, "value_template": format!("{{{{ value_json.{dev_ref}.power | default('standby') }}}}"),
                    "state_on": "on", "state_off": "standby", "icon": "mdi:power",
                }),
            );
        }
        for (cap, opts, template) in [
            ("source", c.source.as_ref(), "value_json.bus.source"),
            ("audio_input", c.audio_input.as_ref(), &format!("value_json.{dev_ref}.audio_input") as &str),
        ] {
            let Some(opts) = opts else { continue };
            let names: Vec<&str> = opts.options.iter().map(|o| o.name.as_str()).collect();
            let to_id: serde_json::Map<String, Value> =
                opts.options.iter().map(|o| (o.name.clone(), json!(o.id))).collect();
            let to_name: serde_json::Map<String, Value> =
                opts.options.iter().map(|o| (o.id.clone(), json!(o.name))).collect();
            // "None": unknown, instead of keeping a stale option.
            let value_template = format!("{{{{ {}.get({template}, 'None') }}}}", Value::Object(to_name));
            if !controls {
                if cap == "source" {
                    entity(
                        "sensor",
                        cap,
                        "Source",
                        json!({ "state_topic": state, "value_template": value_template, "icon": "mdi:video-input-hdmi" }),
                    );
                }
                continue;
            }
            entity(
                "select",
                cap,
                if cap == "source" { "Source" } else { "Audio input" },
                json!({
                    "command_topic": cmd(cap),
                    "command_template": format!("{{{{ {}[value] }}}}", Value::Object(to_id)),
                    "state_topic": state,
                    "value_template": value_template,
                    "options": names,
                    "icon": "mdi:video-input-hdmi",
                }),
            );
        }
        if c.system_audio.is_some() && controls {
            entity(
                "switch",
                "system_audio",
                "System audio",
                json!({
                    "command_topic": cmd("system_audio"), "payload_on": "on", "payload_off": "off",
                    "state_topic": state, "value_template": format!("{{{{ value_json.{dev_ref}.system_audio | default('off') }}}}"),
                    "state_on": "on", "state_off": "off", "icon": "mdi:speaker",
                }),
            );
        }
        if let Some(v) = c.volume.as_ref().filter(|_| controls) {
            if v.absolute {
                entity(
                    "number",
                    "volume",
                    "Volume",
                    json!({
                        "command_topic": cmd("volume"), "min": 0, "max": 100,
                        "state_topic": state, "value_template": format!("{{{{ value_json.{dev_ref}.volume | default(0) }}}}"),
                        "icon": "mdi:volume-high",
                    }),
                );
            }
            for (step, label, icon) in [
                ("up", "Volume up", "mdi:volume-plus"),
                ("down", "Volume down", "mdi:volume-minus"),
                ("mute", "Mute", "mdi:volume-mute"),
            ] {
                entity(
                    "button",
                    &format!("volume_{step}"),
                    label,
                    json!({ "command_topic": cmd("volume"), "payload_press": step, "icon": icon }),
                );
            }
        }
        if let Some(keys) = c.key.as_ref().filter(|_| controls) {
            for k in key_buttons.iter().filter(|k| keys.keys.contains(k)) {
                entity(
                    "button",
                    &format!("key_{k}"),
                    &format!("Key {k}"),
                    json!({ "command_topic": cmd("key"), "payload_press": k, "icon": "mdi:remote" }),
                );
            }
        }
        if c.remote.is_some() {
            let types: Vec<&str> = crate::domain::cec::msg::KEYS.iter().map(|(n, _)| *n).collect();
            entity(
                "event",
                "remote_key",
                "Remote key",
                json!({
                    "state_topic": format!("{base}/key/{}", d.id), "event_types": types, "icon": "mdi:remote",
                }),
            );
        }
        if d.id == BUS {
            entity(
                "binary_sensor",
                "problem",
                "Setup problem",
                json!({
                    "state_topic": format!("{base}/problems"),
                    "value_template": "{{ 'ON' if value_json | length > 0 else 'OFF' }}",
                    "json_attributes_topic": format!("{base}/problems"),
                    "json_attributes_template": "{{ {'problems': value_json} | tojson }}",
                    "device_class": "problem",
                    "entity_category": "diagnostic",
                }),
            );
        }
    }
    out
}

/// "LG TV_power" -> "lg_tv_power".
fn slug(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    s.split('_').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("_")
}

/// MQTT broker from the Home Assistant Supervisor, when running as a Home Assistant app.
fn supervisor_mqtt() -> Option<MqttConfig> {
    let token = std::env::var("SUPERVISOR_TOKEN").ok()?;
    let body = ureq::get("http://supervisor/services/mqtt")
        .set("Authorization", &format!("Bearer {token}"))
        .timeout(Duration::from_secs(5))
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    let d = v.get("data")?;
    let text = |k: &str| d.get(k).and_then(|s| s.as_str()).unwrap_or_default().to_string();
    Some(MqttConfig {
        host: text("host"),
        port: d.get("port").and_then(|p| p.as_u64()).unwrap_or(1883) as u16,
        username: text("username"),
        password: text("password"),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cec::catalog::Found;

    fn components(controls: bool) -> (Vec<String>, bool) {
        let dir = std::env::temp_dir().join(format!("b2c-mqtt-{}-{controls}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut settings = crate::domain::settings::Settings::default();
        settings.tv.entry("p".into()).or_default().mqtt_controls = controls;
        let settings = crate::application::settings::in_memory(settings);
        let app = App::new(0, "/dev/cec0".into(), "p".into(), dir.clone(), settings);
        let catalog = {
            let mut m = app.model.lock().unwrap();
            m.bind(Found { la: 0, phys: Some(0), osd_name: Some("TV".into()), vendor: None });
            m.bind(Found { la: 5, phys: Some(0x1000), osd_name: Some("AVR".into()), vendor: None });
            m.catalog()
        };
        let entities = discovery(&app, &catalog, "homeassistant", &["ok".into()]);
        let _ = std::fs::remove_dir_all(dir);
        let commands = entities.iter().any(|(_, e)| e.get("command_topic").is_some());
        let topic = |t: &str| t.replace(&format!("/{}/", app.node), "/").replace("homeassistant/", "");
        (entities.iter().map(|(t, _)| topic(t).replace("/config", "")).collect(), commands)
    }

    #[test]
    fn without_controls_home_assistant_only_shows_state() {
        let (on, commands) = components(true);
        assert!(commands);
        for id in ["switch/audio_power", "button/audio_volume_mute", "button/tv_key_ok", "select/bus_source"] {
            assert!(on.iter().any(|t| t == id), "{id} in {on:?}");
        }
        let (mut off, commands) = components(false);
        assert!(!commands);
        off.sort();
        assert_eq!(
            off,
            [
                "binary_sensor/audio_power",
                "binary_sensor/bus_problem",
                "binary_sensor/tv_power",
                "event/tv_remote_key",
                "sensor/bus_source"
            ]
        );
    }
}
