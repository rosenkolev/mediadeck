//! Pairing through the host's BlueZ (design 11.4): a pairing agent that accepts phones only
//! while the pairing window is open. When bluetooth-to-speaker runs on the same host it owns
//! pairing, and the Pair button asks it to open its window.

use crate::cec::gateway::{now, App, Level, Problem};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use zbus::Connection;
use zbus::{ObjectPath, OwnedVariant, Variant};

const AGENT_PATH: &str = "/io/bluetooth_to_hdmi_cec/agent";

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

struct Agent {
    app: Arc<App>,
}

impl Agent {
    fn allow(&self) -> Result<(), AgentError> {
        if self.app.pairing_open() {
            Ok(())
        } else {
            Err(AgentError::Rejected("pairing window closed".into()))
        }
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn release(&self) {}
    async fn request_pin_code(&self, _device: ObjectPath<'_>) -> Result<String, AgentError> {
        self.allow().map(|_| "0000".into())
    }
    async fn display_pin_code(&self, _device: ObjectPath<'_>, _pincode: String) -> Result<(), AgentError> {
        self.allow()
    }
    async fn request_passkey(&self, _device: ObjectPath<'_>) -> Result<u32, AgentError> {
        self.allow().map(|_| 0)
    }
    async fn display_passkey(&self, _device: ObjectPath<'_>, _passkey: u32, _entered: u16) {}
    async fn request_confirmation(&self, _device: ObjectPath<'_>, _passkey: u32) -> Result<(), AgentError> {
        self.allow()
    }
    async fn request_authorization(&self, _device: ObjectPath<'_>) -> Result<(), AgentError> {
        self.allow()
    }
    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        _uuid: String,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(), AgentError> {
        let paired =
            get_prop(conn, device.as_str(), "org.bluez.Device1", "Paired").await.and_then(|v| bool::try_from(v).ok())
                == Some(true);
        if paired {
            Ok(())
        } else {
            self.allow()
        }
    }
    async fn cancel(&self) {}
}

pub async fn run(app: Arc<App>) {
    if app.cfg().bluetooth.agent == "off" {
        return;
    }
    loop {
        if let Err(e) = session(&app).await {
            log::debug!("bluez: {e}");
            app.set_board_problem(
                Problem::new("bluetooth", Level::Info, "Pairing is not available", format!("BlueZ: {e}"))
                    .fix(&["systemctl status bluetooth   # on the host", "# Docker: mount /run/dbus"]),
            );
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// Machine id of the host, from the system bus (shared by every container that mounts
/// /run/dbus): announced in `info.host`, so peers know who runs on the same host.
pub async fn share_host_id(gateways: Vec<Arc<App>>) {
    loop {
        if let Ok(id) = async { machine_id(&Connection::system().await?).await }.await {
            for app in &gateways {
                *app.host_id.lock().unwrap() = id.clone();
                app.notify();
            }
            return;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

/// The host's machine id: from the bus daemon, else from BlueZ (some hosts let only root ask
/// the bus daemon; every D-Bus peer answers with the same id).
async fn machine_id(conn: &Connection) -> zbus::Result<String> {
    let ask = |dest: &'static str, path: &'static str| async move {
        let reply = conn.call_method(Some(dest), path, Some("org.freedesktop.DBus.Peer"), "GetMachineId", &()).await?;
        reply.body().deserialize::<String>()
    };
    match ask("org.freedesktop.DBus", "/org/freedesktop/DBus").await {
        Ok(id) => Ok(id),
        Err(_) => ask("org.bluez", "/").await,
    }
}

async fn session(app: &Arc<App>) -> zbus::Result<()> {
    let conn = Connection::system().await?;
    conn.object_server().at(AGENT_PATH, Agent { app: app.clone() }).await?;
    let path = ObjectPath::try_from(AGENT_PATH)?;
    let manager = |method: &'static str| {
        let (conn, path) = (conn.clone(), path.clone());
        async move {
            match method {
                "RegisterAgent" => {
                    call(&conn, "/org/bluez", "org.bluez.AgentManager1", method, &(path, "NoInputNoOutput")).await
                }
                _ => call(&conn, "/org/bluez", "org.bluez.AgentManager1", method, &(path,)).await,
            }
        }
    };
    // Without it the gateway cannot tell that bluetooth-to-speaker runs on this host.
    let host = machine_id(&conn).await.unwrap_or_default();
    manager("RegisterAgent").await?;
    app.clear_board_problem("bluetooth");
    // A restarted bluetoothd has a new bus name and has forgotten the agent.
    let owner = bluez_owner(&conn).await?;
    let mut is_default = false;
    loop {
        let want_default = speaker_on_this_host(app, &host).is_none() && app.cfg().bluetooth.agent != "passive";
        if want_default != is_default {
            if want_default {
                manager("RequestDefaultAgent").await?;
            } else {
                // BlueZ has no "step down": register again without asking to be the default.
                let _ = manager("UnregisterAgent").await;
                manager("RegisterAgent").await?;
            }
            log::info!(
                "pairing agent: {}",
                if want_default { "default" } else { "passive (bluetooth-to-speaker pairs)" }
            );
            is_default = want_default;
        }
        tokio::select! {
            _ = app.pair_request.notified() => {
                // A click from before a BlueZ restart must not open the window now.
                let fresh = now().saturating_sub(app.pair_asked_at.load(Ordering::Relaxed)) <= 5;
                if fresh && !app.pairing_open() {
                    // Own task: the window must not stop the checks below.
                    tokio::spawn(pair(app.clone(), conn.clone(), is_default, host.clone()));
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(30)) => {
                if bluez_owner(&conn).await? != owner {
                    return Err(zbus::Error::Failure("BlueZ restarted".into())); // register again
                }
            }
        }
    }
}

/// The base of a bluetooth-to-speaker on this host (same machine id): it shares this host's
/// BlueZ and owns pairing.
/// bluetooth-to-speaker on this host has its pairing window open: its base topic.
pub fn speaker_pairing(app: &Arc<App>) -> Option<String> {
    let host = app.host_id.lock().unwrap().clone();
    app.ports().iter().filter(|port| port.running()).find_map(|port| {
        port.peers
            .lock()
            .unwrap()
            .values()
            .find(|p| {
                p.online && p.pairing && p.info.app == "bluetooth-to-speaker" && !host.is_empty() && p.info.host == host
            })
            .map(|p| p.info.base.clone())
    })
}

/// Peers are seen through the MQTT of every running port.
fn speaker_on_this_host(app: &Arc<App>, host: &str) -> Option<String> {
    app.ports().iter().filter(|port| port.running()).find_map(|port| {
        port.peers
            .lock()
            .unwrap()
            .values()
            .find(|p| p.online && p.info.app == "bluetooth-to-speaker" && !host.is_empty() && p.info.host == host)
            .map(|p| p.info.base.clone())
    })
}

async fn bluez_owner(conn: &Connection) -> zbus::Result<String> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &("org.bluez",),
        )
        .await?;
    reply.body().deserialize::<String>()
}

type ManagedObjects = std::collections::HashMap<
    zbus::OwnedObjectPath,
    std::collections::HashMap<String, std::collections::HashMap<String, OwnedVariant>>,
>;

/// A paired phone, for the web UI.
#[derive(serde::Serialize)]
pub struct Phone {
    /// Bluetooth address, lower case.
    pub address: String,
    pub name: String,
    pub connected: bool,
    /// The phone had its keyboard app (HID) when it paired: BlueZ accepts its keys.
    pub keyboard: bool,
    #[serde(skip)]
    path: String,
}

/// Paired phones: the only devices whose keys go to the TV (design 8.3).
pub async fn phones() -> Vec<Phone> {
    let objects = async {
        let conn = Connection::system().await?;
        let reply = conn
            .call_method(Some("org.bluez"), "/", Some("org.freedesktop.DBus.ObjectManager"), "GetManagedObjects", &())
            .await?;
        reply.body().deserialize::<ManagedObjects>()
    };
    let Ok(objects) = objects.await else { return Vec::new() };
    let text = |d: &std::collections::HashMap<String, OwnedVariant>, k: &str| {
        d.get(k).and_then(|v| String::try_from(v.clone()).ok()).unwrap_or_default()
    };
    let flag = |d: &std::collections::HashMap<String, OwnedVariant>, k: &str| {
        d.get(k).and_then(|v| bool::try_from(v.clone()).ok()) == Some(true)
    };
    let mut out: Vec<Phone> = objects
        .iter()
        .filter_map(|(path, ifaces)| Some((path, ifaces.get("org.bluez.Device1")?)))
        .filter(|(_, d)| flag(d, "Paired"))
        .filter(|(_, d)| {
            let class = d.get("Class").and_then(|v| u32::try_from(v.clone()).ok()).unwrap_or(0);
            text(d, "Icon").starts_with("phone") || (class >> 8) & 0x1f == 2 // major device class "phone"
        })
        .map(|(path, d)| Phone {
            address: text(d, "Address").to_lowercase(),
            name: Some(text(d, "Alias")).filter(|n| !n.is_empty()).unwrap_or_else(|| text(d, "Address")),
            connected: flag(d, "Connected"),
            keyboard: d
                .get("UUIDs")
                .and_then(|v| <Vec<String>>::try_from(v.clone()).ok())
                .is_some_and(|u| u.iter().any(|u| u.starts_with("00001124-"))),
            path: path.to_string(),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Bluetooth addresses (lower case) of paired phones.
pub async fn paired_phones() -> std::collections::HashSet<String> {
    phones().await.into_iter().map(|p| p.address).collect()
}

/// `connect`, `disconnect` or `remove` a paired phone. Removing also removes it from
/// bluetooth-to-speaker: both apps use the host's adapter. False: no such phone or action.
pub async fn phone_action(app: &App, address: &str, action: &str) -> zbus::Result<bool> {
    let Some(phone) = phones().await.into_iter().find(|p| p.address == address) else { return Ok(false) };
    let conn = Connection::system().await?;
    match action {
        "connect" => call(&conn, &phone.path, "org.bluez.Device1", "Connect", &()).await?,
        "disconnect" => call(&conn, &phone.path, "org.bluez.Device1", "Disconnect", &()).await?,
        "remove" => {
            let adapter = format!("/org/bluez/{}", app.cfg().bluetooth.adapter);
            let device = ObjectPath::try_from(phone.path.as_str())?;
            call(&conn, &adapter, "org.bluez.Adapter1", "RemoveDevice", &(device,)).await?
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Close the pairing window before its time.
pub async fn stop_pairing(app: &Arc<App>) {
    if let Some(base) = speaker_pairing(app) {
        let client = app.keys_port().mqtt.lock().unwrap().clone();
        if let Some(client) = client {
            let _ = client.publish(format!("{base}/cmd/pair_cancel"), rumqttc::QoS::AtLeastOnce, false, "").await;
        }
    }
    app.pair_gen.fetch_add(1, Ordering::Relaxed);
    if let Ok(conn) = Connection::system().await {
        let adapter = format!("/org/bluez/{}", app.cfg().bluetooth.adapter);
        for prop in ["Discoverable", "Pairable"] {
            let _ = set_prop(&conn, &adapter, prop, false).await;
        }
    }
    app.pairing_until.store(0, Ordering::Relaxed);
    app.notify();
}

async fn pair(app: Arc<App>, conn: Connection, is_default: bool, host: String) {
    let (app, conn) = (&app, &conn);
    if !is_default {
        let speaker = speaker_on_this_host(app, &host);
        let client = app.keys_port().mqtt.lock().unwrap().clone();
        if let (Some(base), Some(client)) = (speaker, client) {
            log::info!("pairing: asking bluetooth-to-speaker to open its pairing window");
            let _ = client.publish(format!("{base}/cmd/pair"), rumqttc::QoS::AtLeastOnce, false, "").await;
        }
        return;
    }
    let cfg = app.cfg();
    let adapter = format!("/org/bluez/{}", cfg.bluetooth.adapter);
    let window = app.pair_gen.fetch_add(1, Ordering::Relaxed) + 1;
    app.pairing_until.store(now() + cfg.bluetooth.pairing_window_secs, Ordering::Relaxed);
    app.notify();
    // Some controllers (Realtek) stop taking new connections after a while, while they still
    // look fine. Switching the adapter off and on brings them back. Only with no phone
    // connected, so no keys or audio are cut.
    if !phones().await.iter().any(|p| p.connected) {
        log::info!("pairing: restarting the Bluetooth adapter first");
        let _ = set_prop(conn, &adapter, "Powered", false).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        if let Err(e) = set_prop(conn, &adapter, "Powered", true).await {
            log::warn!("pairing: switching {adapter} on: {e}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    for (prop, on) in [("Pairable", true), ("Discoverable", true)] {
        if let Err(e) = set_prop(conn, &adapter, prop, on).await {
            log::warn!("pairing: {adapter} {prop}: {e}");
        }
    }
    log::info!("pairing window open for {}s", cfg.bluetooth.pairing_window_secs);
    tokio::time::sleep(Duration::from_secs(cfg.bluetooth.pairing_window_secs)).await;
    if app.pair_gen.load(Ordering::Relaxed) != window {
        return; // stopped, or a newer window is open
    }
    for prop in ["Discoverable", "Pairable"] {
        let _ = set_prop(conn, &adapter, prop, false).await;
    }
    app.pairing_until.store(0, Ordering::Relaxed);
    app.notify();
}

async fn call<B>(conn: &Connection, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<()>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    conn.call_method(Some("org.bluez"), path, Some(iface), method, body).await.map(|_| ())
}

async fn get_prop(conn: &Connection, path: &str, iface: &str, name: &str) -> Option<OwnedVariant> {
    let reply = conn
        .call_method(Some("org.bluez"), path, Some("org.freedesktop.DBus.Properties"), "Get", &(iface, name))
        .await
        .ok()?;
    reply.body().deserialize::<OwnedVariant>().ok()
}

/// Phones connecting and disconnecting (any profile: audio, keyboard), as `phone` events
/// of the port that gets the keys. From BlueZ's signals, so nothing is polled.
pub async fn watch_phones(app: Arc<App>) {
    loop {
        if let Err(e) = watch(&app).await {
            log::debug!("bluez phones: {e}");
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn watch(app: &Arc<App>) -> zbus::Result<()> {
    use futures_util::StreamExt;
    let conn = Connection::system().await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.bluez")
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .add_arg("org.bluez.Device1")
        .build()?;
    let mut stream = zbus::MessageStream::for_match_rule(rule, &conn, std::num::NonZeroUsize::new(64)).await?;
    let mut connected_at = std::collections::HashMap::new();
    let mut quick_drops = std::collections::HashMap::<String, u32>::new();
    while let Some(msg) = stream.next().await {
        let msg = msg?;
        type Changed = (String, std::collections::HashMap<String, OwnedVariant>, Vec<String>);
        let Ok((_, changed, _)) = msg.body().deserialize::<Changed>() else { continue };
        let Some(connected) = changed.get("Connected").and_then(|v| bool::try_from(v.clone()).ok()) else { continue };
        let path = msg.header().path().map(|p| p.to_string()).unwrap_or_default();
        let Some(phone) = phones().await.into_iter().find(|p| p.path == path) else { continue };
        log::info!("phone \"{}\" {}", phone.name, if connected { "connected" } else { "disconnected" });
        if connected {
            connected_at.insert(path.clone(), std::time::Instant::now());
        } else {
            // A paired phone that forgot us connects and drops at once, again and again: its
            // new pairing never starts while we keep the old one. Twice in our own pairing
            // window: remove ours (bluetooth-to-speaker does the same in its window).
            let quick = connected_at.remove(&path).is_some_and(|t| t.elapsed() < Duration::from_secs(5));
            if quick && app.pairing_until.load(Ordering::Relaxed) > now() {
                let drops = quick_drops.entry(path.clone()).or_default();
                *drops += 1;
                if *drops >= 2 {
                    quick_drops.remove(&path);
                    log::info!(
                        "phone \"{}\" drops at once: it forgot this board; removing the old pairing",
                        phone.name
                    );
                    let adapter = format!("/org/bluez/{}", app.cfg().bluetooth.adapter);
                    if let Ok(dev) = zbus::ObjectPath::try_from(path.as_str()) {
                        if let Err(e) = call(&conn, &adapter, "org.bluez.Adapter1", "RemoveDevice", &(dev,)).await {
                            log::warn!("remove {}: {e}", phone.name);
                        }
                    }
                }
            }
        }
        let value = serde_json::json!({ "phone": phone.name, "connected": connected });
        app.keys_port().emit(vec![crate::mqtt::peerlink::Event {
            kind: "phone".into(),
            value: Some(value),
            ..Default::default()
        }]);
    }
    Ok(())
}

/// The adapter's Bluetooth name. It belongs to the adapter (BlueZ keeps it), so
/// bluetooth-to-speaker shows the same one.
pub async fn name(app: &App) -> Option<String> {
    let conn = Connection::system().await.ok()?;
    let path = format!("/org/bluez/{}", app.cfg().bluetooth.adapter);
    let value = get_prop(&conn, &path, "org.bluez.Adapter1", "Alias").await?;
    String::try_from(value).ok()
}

/// Rename the adapter (the web UI's Change).
pub async fn rename(app: &App, name: &str) -> zbus::Result<()> {
    let conn = Connection::system().await?;
    let path = format!("/org/bluez/{}", app.cfg().bluetooth.adapter);
    conn.call_method(
        Some("org.bluez"),
        path.as_str(),
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &("org.bluez.Adapter1", "Alias", Variant::from(name)),
    )
    .await
    .map(|_| ())
}

async fn set_prop(conn: &Connection, path: &str, name: &str, value: bool) -> zbus::Result<()> {
    conn.call_method(
        Some("org.bluez"),
        path,
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &("org.bluez.Adapter1", name, Variant::Bool(value)),
    )
    .await
    .map(|_| ())
}
