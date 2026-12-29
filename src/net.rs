use std::net::{IpAddr, SocketAddr, UdpSocket};

/// Local IP used to reach `target` (no packet is sent).
pub fn local_ip_for(target: SocketAddr) -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(target).ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// Name of the network interface that has this IPv4 address ("eth0", "end1").
pub fn interface_of(ip: IpAddr) -> Option<String> {
    let IpAddr::V4(want) = ip else { return None };
    let mut found = None;
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut cur = list;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                if u32::from_be(sin.sin_addr.s_addr) == u32::from(want) {
                    found = Some(std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned());
                    break;
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    found
}

/// The address the web UI was last opened with. On a Docker bridge network the container's
/// own address is not reachable from the LAN, but this one is.
static SEEN: std::sync::Mutex<Option<IpAddr>> = std::sync::Mutex::new(None);

/// Remember the address an accepted request used to reach the web UI. Only on a Docker bridge
/// network (the container's address in 172.16.0.0/12): on a host network the board knows its
/// address, and a made-up Host header must not move what SSDP announces. Only a private IPv4
/// address outside the container's own network counts. True when it changed.
pub fn seen(ip: IpAddr) -> bool {
    learns(route_ip(), ip) && SEEN.lock().unwrap().replace(ip) != Some(ip)
}

fn learns(own: Option<IpAddr>, ip: IpAddr) -> bool {
    let (Some(IpAddr::V4(own)), IpAddr::V4(v4)) = (own, ip) else { return false };
    let bridge = own.octets()[0] == 172 && (16..32).contains(&own.octets()[1]);
    bridge && v4.is_private() && own.octets()[..2] != v4.octets()[..2]
}

#[cfg(test)]
#[test]
fn only_a_bridge_network_learns_the_host_address() {
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    assert!(learns(Some(ip("172.17.0.2")), ip("192.168.0.96")), "bridge: the LAN address of the host");
    assert!(!learns(Some(ip("192.168.0.96")), ip("10.6.6.6")), "host network: never");
    assert!(!learns(Some(ip("172.17.0.2")), ip("172.17.0.1")), "the bridge's own network");
    assert!(!learns(Some(ip("172.17.0.2")), ip("8.8.8.8")), "public");
    assert!(!learns(None, ip("192.168.0.96")));
}

/// The address of the default route: the host's on a host network, the container's on a
/// bridge network.
fn route_ip() -> Option<IpAddr> {
    local_ip_for("239.255.255.250:1900".parse().unwrap())
        .filter(|ip| !ip.is_unspecified())
        .or_else(|| local_ip_for("192.0.2.1:80".parse().unwrap()))
}

/// Main LAN IP of this host: ADVERTISE_IP, else the address the web UI was opened with,
/// else the address of the default route.
pub fn local_ip() -> Option<IpAddr> {
    if let Some(ip) = std::env::var("ADVERTISE_IP").ok().and_then(|ip| ip.parse().ok()) {
        return Some(ip);
    }
    if let Some(ip) = *SEEN.lock().unwrap() {
        return Some(ip);
    }
    route_ip()
}
