//! Who may use the web API. It serves MediaDeck's own pages only; Home Assistant and other
//! apps use MQTT.
//!
//! - Web page only, same origin: every API call carries the `X-Web-UI` header (a browser
//!   sends a custom header to another site only after a CORS preflight, which this server
//!   never answers) and comes from MediaDeck's own page: `Sec-Fetch-Site: same-origin`, or,
//!   in browsers without it, an `Origin` equal to the host. The event stream cannot carry
//!   headers: it is refused when `Sec-Fetch-Site` names another site. Reads are checked too,
//!   so a page on the internet can neither change nor read anything through a browser at home.
//! - Home Assistant ingress: only requests from the ingress proxy's address, and only when
//!   running as a Home Assistant app. The rules above still apply.
//! - Host header: an IP address, `localhost`, `*.local` or an allowed host name, so a web
//!   page cannot reach the API by pointing its own domain at the board (DNS rebinding).
//! - Password: when set, every API call needs it, as `Authorization: Bearer` or, for the
//!   event stream, `?token=`.

use axum::http::{HeaderMap, Method, StatusCode};
use std::net::{IpAddr, Ipv4Addr};

/// Home Assistant's ingress proxy on the Supervisor network: its users are logged in already.
pub const INGRESS_PROXY: IpAddr = IpAddr::V4(Ipv4Addr::new(172, 30, 32, 2));
/// Header the web page sends with every API call.
const UI_HEADER: &str = "x-web-ui";
const EVENTS_PATH: &str = "/api/events";

pub struct Request<'a> {
    pub method: &'a Method,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub headers: &'a HeaderMap,
    pub peer: Option<IpAddr>,
}

pub struct Rules<'a> {
    pub password: &'a str,
    pub allowed_hosts: &'a [String],
    /// Running as a Home Assistant app: the ingress proxy is trusted.
    pub ingress: bool,
    /// The settings could not be read: the password is unknown, so the API is closed.
    pub closed: bool,
}

/// Ok: the Host header's IP address, if it is one.
pub fn check(r: &Request, rules: &Rules) -> Result<Option<IpAddr>, (StatusCode, &'static str)> {
    let text = |name: &str| r.headers.get(name).and_then(|v| v.to_str().ok());
    let ingress = rules.ingress && r.peer == Some(INGRESS_PROXY);
    let api = r.path.contains("/api/");
    if api {
        from_own_page(r, ingress)?;
    }
    if ingress {
        return Ok(None);
    }
    let host = text("host").map(host_name).unwrap_or_default();
    let host_ip = host.parse::<IpAddr>().ok();
    let known_host = host_ip.is_some()
        || host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".local")
        || rules.allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host));
    if !known_host {
        return Err((StatusCode::FORBIDDEN, "unknown host name: add it to web.allowed_hosts"));
    }
    if api && rules.closed {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "the settings file could not be read; fix it and restart"));
    }
    if api && !rules.password.is_empty() && !has_password(r, rules.password) {
        return Err((StatusCode::UNAUTHORIZED, "password required"));
    }
    // Only the page's own calls teach the board its address: they passed the password.
    Ok(host_ip.filter(|_| api))
}

fn from_own_page(r: &Request, ingress: bool) -> Result<(), (StatusCode, &'static str)> {
    let text = |name: &str| r.headers.get(name).and_then(|v| v.to_str().ok());
    let site = text("sec-fetch-site");
    let events = r.method == Method::GET && r.path.ends_with(EVENTS_PATH);
    let from_page = if events { site.is_none_or(|s| s == "same-origin") } else { text(UI_HEADER) == Some("1") };
    if !from_page {
        return Err((StatusCode::FORBIDDEN, "this API serves the web page only; use MQTT"));
    }
    let same_origin = match site {
        Some(site) => site == "same-origin",
        // Behind ingress the page is Home Assistant's, so its Origin is not our host.
        None => ingress || text("origin").is_none_or(|o| o.split("://").nth(1) == text("host")),
    };
    if same_origin {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "only MediaDeck's own page may call this API"))
    }
}

/// The page sends the password percent-encoded (header values carry only ASCII); older pages
/// send it as typed.
fn has_password(r: &Request, password: &str) -> bool {
    let matches = |given: &str| same(given, password) || same(percent_decode(given).trim(), password);
    let header = r.headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    let query = r.query.into_iter().flat_map(|q| q.split('&')).filter_map(|p| p.strip_prefix("token="));
    header.is_some_and(matches) || query.map(percent_decode).any(|t| same(&t, password))
}

/// Compare secrets in time that does not depend on where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `%XX` escapes and `+`, as browsers write URL values.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |j: usize| bytes.get(j).and_then(|b| (*b as char).to_digit(16));
        match (bytes[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b'+', _, _) => {
                out.push(b' ');
                i += 1;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// "pi.local:8780" -> "pi.local", "[::1]:8780" -> "::1".
fn host_name(host: &str) -> String {
    match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default().to_string(),
        None => host.split(':').next().unwrap_or_default().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap())).collect()
    }

    fn run(
        path: &str,
        query: Option<&str>,
        h: &[(&'static str, &str)],
        peer: Option<IpAddr>,
        rules: &Rules,
    ) -> Result<Option<IpAddr>, StatusCode> {
        let h = headers(h);
        let r = Request { method: &Method::GET, path, query, headers: &h, peer };
        check(&r, rules).map_err(|e| e.0)
    }

    const OPEN: Rules = Rules { password: "", allowed_hosts: &[], ingress: false, closed: false };
    const PAGE: [(&str, &str); 3] =
        [("host", "192.168.1.5:8780"), ("x-web-ui", "1"), ("sec-fetch-site", "same-origin")];

    #[test]
    fn the_own_page_may_call_the_api() {
        assert!(run("/api/state", None, &PAGE, None, &OPEN).is_ok());
        assert!(run("/tv/cec0/api/state", None, &PAGE, None, &OPEN).is_ok());
    }

    #[test]
    fn other_sites_and_scripts_may_not() {
        let other_site = [("host", "192.168.1.5"), ("x-web-ui", "1"), ("sec-fetch-site", "cross-site")];
        assert_eq!(run("/api/state", None, &other_site, None, &OPEN), Err(StatusCode::FORBIDDEN));
        let script = [("host", "192.168.1.5")];
        assert_eq!(run("/api/state", None, &script, None, &OPEN), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn unknown_host_names_are_refused() {
        let rebound = [("host", "evil.example"), ("x-web-ui", "1"), ("sec-fetch-site", "same-origin")];
        assert_eq!(run("/", None, &rebound, None, &OPEN), Err(StatusCode::FORBIDDEN));
        let allowed = Rules { allowed_hosts: &["evil.example".to_string()], ..OPEN };
        assert!(run("/", None, &rebound, None, &allowed).is_ok());
    }

    #[test]
    fn the_password_is_needed_in_any_encoding() {
        let rules = Rules { password: "a b%", ..OPEN };
        assert_eq!(run("/api/state", None, &PAGE, None, &rules), Err(StatusCode::UNAUTHORIZED));
        let encoded = [PAGE[0], PAGE[1], PAGE[2], ("authorization", "Bearer a%20b%25")];
        assert!(run("/api/state", None, &encoded, None, &rules).is_ok());
        let typed = [PAGE[0], PAGE[1], PAGE[2], ("authorization", "Bearer a b%")];
        assert!(run("/api/state", None, &typed, None, &rules).is_ok());
        assert!(run("/tv/cec0/api/events", Some("token=a+b%25"), &PAGE, None, &rules).is_ok());
    }

    #[test]
    fn ingress_needs_the_supervisor_and_the_proxy_address() {
        let rules = Rules { password: "x", ingress: true, ..OPEN };
        let page = [("x-web-ui", "1"), ("sec-fetch-site", "same-origin")];
        assert!(run("/api/state", None, &page, Some(INGRESS_PROXY), &rules).is_ok());
        assert!(run("/api/state", None, &page, Some(INGRESS_PROXY), &Rules { ingress: false, ..rules }).is_err());
    }

    #[test]
    fn a_closed_api_still_serves_the_page() {
        let rules = Rules { closed: true, ..OPEN };
        assert!(run("/", None, &PAGE, None, &rules).is_ok());
        assert_eq!(run("/api/state", None, &PAGE, None, &rules), Err(StatusCode::SERVICE_UNAVAILABLE));
    }
}
