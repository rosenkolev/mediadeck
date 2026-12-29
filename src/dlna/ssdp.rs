//! SSDP announcements so Home Assistant and Music Assistant discover the DLNA renderers,
//! one per player.
//! Needs host networking (multicast 239.255.255.250:1900).

use crate::audio::app::App;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const PORT: u16 = 1900;

/// What one renderer announces: (notification type, unique service name).
fn targets(udn: &str) -> Vec<(String, String)> {
    let udn = udn.to_string();
    let mut v = vec![("upnp:rootdevice".to_string(), format!("{udn}::upnp:rootdevice")), (udn.clone(), udn.clone())];
    for t in [
        "urn:schemas-upnp-org:device:MediaRenderer:1",
        "urn:schemas-upnp-org:service:AVTransport:1",
        "urn:schemas-upnp-org:service:RenderingControl:1",
        "urn:schemas-upnp-org:service:ConnectionManager:1",
    ] {
        v.push((t.to_string(), format!("{udn}::{t}")));
    }
    v
}

fn listen_socket() -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.bind(&SocketAddr::from(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT)).into())?;
    s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

/// One renderer's announcement: its player, notification type and unique service name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Announcement {
    player: String,
    nt: String,
    usn: String,
}

/// Seconds an announcement stays valid; renewed well before.
const MAX_AGE_SECS: u64 = 1800;
const RENEW_SECS: u64 = 60;

/// An `ssdp:alive` message: where the renderer's description is.
fn alive(a: &Announcement, ip: &str, port: u16, server: &str) -> String {
    format!(
        "NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nCACHE-CONTROL: max-age={MAX_AGE_SECS}\r\n\
LOCATION: http://{ip}:{port}/dlna/{}/description.xml\r\nNT: {}\r\nNTS: ssdp:alive\r\nSERVER: {server}\r\nUSN: {}\r\n\r\n",
        a.player, a.nt, a.usn
    )
}

/// An `ssdp:byebye` message: the renderer is gone, controllers forget it at once.
fn byebye(a: &Announcement) -> String {
    format!(
        "NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nNT: {}\r\nNTS: ssdp:byebye\r\nUSN: {}\r\n\r\n",
        a.nt, a.usn
    )
}

/// What changed since the last announcements: (gone, new).
fn diff(before: &[Announcement], now: &[Announcement]) -> (Vec<Announcement>, Vec<Announcement>) {
    let gone = before.iter().filter(|a| !now.contains(a)).cloned().collect();
    let new = now.iter().filter(|a| !before.contains(a)).cloned().collect();
    (gone, new)
}

/// Announce the renderers and answer searches. Ends with an error when the SSDP port cannot be
/// used, and with `Ok` when MediaDeck stops.
pub async fn run(app: Arc<App>) -> Result<(), String> {
    let sock = listen_socket().map_err(|e| format!("SSDP needs host networking: {e}"))?;
    let port = app.cfg().web.port;
    let server = format!("Linux UPnP/1.0 MediaDeck/{}", crate::VERSION);
    let group: SocketAddr = SocketAddrV4::new(GROUP, PORT).into();
    log::info!("SSDP announcing DLNA renderer");
    let local_ip = || crate::net::local_ip().map(|i| i.to_string()).unwrap_or_default();

    let mut changed = app.watch();
    let mut announced = renderers(&app);
    let mut renew = tokio::time::interval(Duration::from_secs(RENEW_SECS));
    let mut buf = [0u8; 2048];
    loop {
        tokio::select! {
            _ = renew.tick() => {
                let ip = local_ip();
                for a in &announced {
                    let _ = sock.send_to(alive(a, &ip, port, &server).as_bytes(), group).await;
                }
            }
            // Players come and go with outputs and groups: say so at once.
            r = changed.changed() => {
                if r.is_err() {
                    return Ok(());
                }
                let now = renderers(&app);
                let (gone, new) = diff(&announced, &now);
                let ip = local_ip();
                for a in &gone {
                    let _ = sock.send_to(byebye(a).as_bytes(), group).await;
                }
                for a in &new {
                    let _ = sock.send_to(alive(a, &ip, port, &server).as_bytes(), group).await;
                }
                announced = now;
            }
            r = sock.recv_from(&mut buf) => {
                let Ok((n, src)) = r else { continue };
                // Answer only the local network: SSDP replies can be abused to flood a spoofed
                // address (reflection) if the port is reachable from outside.
                if !is_local(src.ip()) {
                    continue;
                }
                let msg = String::from_utf8_lossy(&buf[..n]);
                if !msg.starts_with("M-SEARCH") {
                    continue;
                }
                let st = header(&msg, "ST").unwrap_or_default();
                let ip = crate::net::local_ip_for(src).map(|i| i.to_string()).unwrap_or_default();
                for a in announced.iter().filter(|a| st == "ssdp:all" || st == a.nt) {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age={MAX_AGE_SECS}\r\nEXT:\r\n\
        LOCATION: http://{ip}:{port}/dlna/{}/description.xml\r\nSERVER: {server}\r\nST: {}\r\nUSN: {}\r\n\r\n",
                        a.player, a.nt, a.usn
                    );
                    let _ = sock.send_to(resp.as_bytes(), src).await;
                }
            }
        }
    }
}

/// MediaDeck stops: every renderer says goodbye, so controllers drop it at once.
pub async fn goodbye(app: &App) {
    let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await else { return };
    let group: SocketAddr = SocketAddrV4::new(GROUP, PORT).into();
    for a in renderers(app) {
        let _ = sock.send_to(byebye(&a).as_bytes(), group).await;
    }
}

/// Every renderer's announcements.
fn renderers(app: &App) -> Vec<Announcement> {
    let all = crate::domain::players::players(&app.cfg().audio);
    let each = all.into_iter().flat_map(|p| {
        let udn = crate::dlna::renderer::udn(app, &p.id);
        targets(&udn).into_iter().map(move |(nt, usn)| Announcement { player: p.id.clone(), nt, usn })
    });
    each.collect()
}

fn is_local(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_link_local()
                || v4.is_loopback()
                || v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || (v6.segments()[0] & 0xffc0) == 0xfe80 || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

fn header(msg: &str, name: &str) -> Option<String> {
    msg.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announcement(player: &str) -> Announcement {
        Announcement {
            player: player.into(),
            nt: "upnp:rootdevice".into(),
            usn: format!("uuid:{player}::upnp:rootdevice"),
        }
    }

    #[test]
    fn a_removed_player_says_goodbye_and_a_new_one_hello() {
        let (gone, new) =
            diff(&[announcement("g1"), announcement("jack")], &[announcement("jack"), announcement("usb")]);
        assert_eq!(gone, vec![announcement("g1")]);
        assert_eq!(new, vec![announcement("usb")]);
    }

    #[test]
    fn a_goodbye_names_the_renderer_but_not_where_it_was() {
        let m = byebye(&announcement("g1"));
        assert!(m.contains("NTS: ssdp:byebye\r\n") && m.contains("USN: uuid:g1::upnp:rootdevice\r\n"));
        assert!(!m.contains("LOCATION"));
        let m = alive(&announcement("g1"), "10.0.0.2", 8780, "x");
        assert!(m.contains("LOCATION: http://10.0.0.2:8780/dlna/g1/description.xml\r\n"));
    }
}
