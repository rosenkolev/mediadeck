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

/// Remember the address an accepted request used to reach the web UI. Only a private IPv4
/// address outside the container's own network counts. True when it changed.
pub fn seen(ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = ip else { return false };
    let own = route_ip();
    let same_net = |o: IpAddr| matches!(o, IpAddr::V4(o) if o.octets()[..2] == v4.octets()[..2]);
    if !v4.is_private() || own.is_some_and(same_net) {
        return false;
    }
    SEEN.lock().unwrap().replace(ip) != Some(ip)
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
