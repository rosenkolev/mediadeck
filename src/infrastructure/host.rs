//! The host this container runs on.

use zbus::Connection;

const BUS_DAEMON: (&str, &str) = ("org.freedesktop.DBus", "/org/freedesktop/DBus");
const BLUEZ: (&str, &str) = ("org.bluez", "/");

/// The host's machine id, the same in every container that mounts /run/dbus. Asked from the
/// bus daemon, else from BlueZ: some hosts let only root ask the bus daemon, and every D-Bus
/// peer answers with the same id.
pub async fn machine_id() -> Option<String> {
    let conn = Connection::system().await.ok()?;
    let ask = |(dest, path): (&'static str, &'static str)| {
        let conn = conn.clone();
        async move {
            let reply = conn
                .call_method(Some(dest), path, Some("org.freedesktop.DBus.Peer"), "GetMachineId", &())
                .await
                .ok()?;
            reply.body().deserialize::<String>().ok()
        }
    };
    match ask(BUS_DAEMON).await {
        Some(id) => Some(id),
        None => ask(BLUEZ).await,
    }
}
