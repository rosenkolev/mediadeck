//! Web UI and JSON API (design section 12).

use crate::application::bluetooth::{Bluetooth, Command};
use crate::cec::gateway::App;
use crate::domain::bluetooth::Phone;
use crate::web::cec_settings::TvPage;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

/// Home Assistant's ingress proxy on the Supervisor network.
const INGRESS_PROXY: IpAddr = IpAddr::V4(Ipv4Addr::new(172, 30, 32, 2));

const INDEX: &str = include_str!("../../web/cec.html");
/// BlueZ limit for an adapter name.
const MAX_BLUETOOTH_NAME: usize = 248;

/// The HDMI ports, each with its gateway, and the one that handles pairing.
struct Board {
    gateways: Vec<Arc<App>>,
    main: Arc<App>,
    bluetooth: Arc<Bluetooth>,
}

impl Board {
    /// The settings file could not be read: the password is unknown, so the API is closed.
    fn closed(&self) -> bool {
        self.main.settings().unreadable().is_some()
    }

    fn port_keys(&self) -> Vec<String> {
        self.gateways.iter().map(|g| g.key.clone()).collect()
    }
}

/// One web server for the board. Each port's API is under `/cec{N}/api/...`; the board's
/// own calls (ports, settings, pairing, the health check) are under `/api/...`.
pub async fn run(gateways: Vec<Arc<App>>, main: Arc<App>, bluetooth: Arc<Bluetooth>) {
    let port = main.cfg().web.tv_port;
    let board = Arc::new(Board { gateways: gateways.clone(), main, bluetooth });
    let mut router = Router::new()
        .route("/", get(|| async { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], INDEX) }))
        .route("/api/info", get(|State(b): State<Arc<Board>>| async move { Json(b.main.info()) }))
        .route("/api/ports", get(ports))
        .route("/api/ports/{id}/enabled", post(set_enabled))
        .route("/api/config", get(get_board_config).put(put_board_config))
        .route("/api/pair", post(pair))
        .route("/api/phones", get(phones))
        .route("/api/phones/{address}/{action}", post(phone_action))
        .route("/api/pair/cancel", post(stop_pairing))
        .route("/api/bluetooth-name", post(bluetooth_name))
        .with_state(board.clone());
    for app in gateways {
        router = router.nest(&format!("/cec{}", app.hdmi), gateway_routes(app));
    }
    let router = router.layer(axum::middleware::from_fn_with_state(board, guard));
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
        Ok(l) => l,
        Err(e) => return log::error!("web UI cannot bind port {port}: {e}"),
    };
    log::info!("web UI on http://0.0.0.0:{port}");
    if let Err(e) = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await {
        log::error!("web server: {e}");
    }
}

fn gateway_routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/info", get(|State(app): State<Arc<App>>| async move { Json(app.info()) }))
        .route(
            "/api/devices",
            get(|State(app): State<Arc<App>>| async move { Json(app.model.lock().unwrap().catalog()) }),
        )
        .route("/api/state", get(|State(app): State<Arc<App>>| async move { Json(app.snapshot()) }))
        .route("/api/events", get(events))
        .route("/api/cmd", post(command))
        .route("/api/devices/{id}/forget", post(forget))
        .route("/api/devices/{id}/name", post(rename))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/raw", post(raw))
        .with_state(app)
}

async fn ports(State(board): State<Arc<Board>>) -> Json<serde_json::Value> {
    let ports: Vec<_> = board
        .gateways
        .iter()
        .map(|app| {
            // The tab names the port after its TV, else after another device on it.
            let tv = {
                let model = app.model.lock().unwrap();
                let other = model.devices.values().find(|d| d.id != crate::cec::catalog::BOARD_AUDIO);
                model.devices.get("tv").or(other).map(|d| d.name().to_string())
            };
            json!({
                "id": format!("cec{}", app.hdmi),
                "hdmi": app.hdmi + 1,
                "device": app.device,
                "name": app.name(),
                "enabled": app.port().enabled,
                "started": app.running(),
                "up": app.bus.is_up(),
                "tv": tv,
            })
        })
        .collect();
    let main = &board.main;
    // MQTT and peers are seen through a running port.
    let live = main.keys_port();
    let cfg = main.cfg();
    Json(json!({
        "name": cfg.name,
        "version": crate::VERSION,
        "ports": ports,
        "pairing_secs_left": board.bluetooth.pairing_secs_left(crate::cec::gateway::now()),
        "keys_port": main.keys_port().hdmi + 1,
        "mqtt": { "enabled": cfg.mqtt.enabled, "broker": live.mqtt_broker.lock().unwrap().clone() },
        "bluetooth_adapter": cfg.bluetooth.adapter,
        "bluetooth_name": cfg.name,
        "password": !cfg.web.password.is_empty(),
        "peers": live.peers.lock().unwrap().values().cloned().collect::<Vec<_>>(),
    }))
}

#[derive(Deserialize)]
struct EnabledReq {
    enabled: bool,
}

/// Enable or disable an HDMI port (`cecN`): its adapter opens or closes at once.
async fn set_enabled(State(board): State<Arc<Board>>, Path(id): Path<String>, Json(req): Json<EnabledReq>) -> Response {
    let Some(app) = board.gateways.iter().find(|a| format!("cec{}", a.hdmi) == id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if app.port().enabled == req.enabled {
        return ok();
    }
    let reply = save_port(app, |p| p.enabled = req.enabled).await;
    if !reply.status().is_success() {
        return reply;
    }
    if req.enabled {
        app.start();
    } else {
        app.stop(true);
    }
    reply
}

/// Change a port's settings and write them; refused when the settings file was unreadable.
async fn save_port(app: &Arc<App>, change: impl FnOnce(&mut crate::domain::settings::TvPort)) -> Response {
    let old = app.port();
    app.update_port(change);
    if let Err(e) = flush(app).await {
        return refused(&e);
    }
    app.model.lock().unwrap().catalog_dirty = true; // names, key buttons
    app.emit(Vec::new());
    if app.port().needs_reopen(&old) {
        app.reopen();
    }
    ok()
}

/// Write the settings now, so the page learns whether they were saved.
async fn flush(app: &Arc<App>) -> Result<(), String> {
    let settings = app.settings().clone();
    tokio::task::spawn_blocking(move || settings.flush()).await.unwrap_or_else(|e| Err(e.to_string()))
}

fn ok() -> Response {
    Json(json!({ "ok": true })).into_response()
}

fn refused(error: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": error }))).into_response()
}

async fn guard(State(board): State<Arc<Board>>, req: Request, next: Next) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let cfg = board.main.cfg();
    let request =
        Incoming { method: req.method(), path: req.uri().path(), query: req.uri().query(), headers: req.headers() };
    let access = Access {
        token: &cfg.web.password,
        allowed_hosts: &cfg.web.allowed_hosts,
        ingress: std::env::var("SUPERVISOR_TOKEN").is_ok(),
        closed: board.closed(),
    };
    match check(&request, peer, &access) {
        Ok(host_ip) => {
            // The address the UI was opened with is the host's LAN address (bridge network).
            if host_ip.is_some_and(crate::net::seen) {
                board.gateways.iter().for_each(|a| a.notify());
            }
            next.run(req).await
        }
        Err((status, why)) => (status, why).into_response(),
    }
}

struct Incoming<'a> {
    method: &'a Method,
    path: &'a str,
    query: Option<&'a str>,
    headers: &'a HeaderMap,
}

struct Access<'a> {
    token: &'a str,
    allowed_hosts: &'a [String],
    /// Running as a Home Assistant app: the ingress proxy is trusted.
    ingress: bool,
    /// The board settings could not be read: the API answers only through the ingress.
    closed: bool,
}

/// Header the web UI sends with every API call.
const UI_HEADER: &str = "x-web-ui";

/// Who may use the API (design 3.8). The API serves the web UI only; Home Assistant and
/// other apps use MQTT.
/// - Web UI only, same origin: every API call carries the `X-Web-UI` header (a browser
///   sends a custom header to another site only after a CORS preflight, which this server
///   never answers) and comes from the app's own page: `Sec-Fetch-Site: same-origin`, or,
///   in browsers without it, an `Origin` equal to the host. The event stream cannot carry
///   headers: it is refused when `Sec-Fetch-Site` names another site. Browsers send that
///   header only to HTTPS and localhost, so on a LAN address over HTTP it is missing; another
///   site still cannot read the stream (no CORS). Reads are checked too.
/// - Home Assistant ingress: only requests from the ingress proxy's address, and only when
///   running as a Home Assistant app. The web UI rules above still apply.
/// - Host header: an IP address, `localhost`, `*.local` or `http.allowed_hosts`, so a web
///   page cannot reach the API by pointing its own domain at the board (DNS rebinding).
/// - Token: when set, every API call needs it, as `Authorization: Bearer` or, for the event
///   stream, `?token=`.
///
/// Ok: the Host header's IP address, if it is one.
fn check(r: &Incoming, peer: Option<IpAddr>, a: &Access) -> Result<Option<IpAddr>, (StatusCode, &'static str)> {
    let text = |name: &str| r.headers.get(name).and_then(|v| v.to_str().ok());
    let ingress = a.ingress && peer == Some(INGRESS_PROXY);
    let api = r.path.contains("/api/");
    if api {
        let site = text("sec-fetch-site");
        let events = r.method == Method::GET && r.path.ends_with("/api/events");
        let from_ui = if events { site.is_none_or(|s| s == "same-origin") } else { text(UI_HEADER) == Some("1") };
        if !from_ui {
            return Err((StatusCode::FORBIDDEN, "this API serves the web UI only; use MQTT"));
        }
        let same_origin = match site {
            Some(site) => site == "same-origin",
            // Behind ingress the page is Home Assistant's, so its Origin is not our host.
            None => ingress || text("origin").is_none_or(|o| o.split("://").nth(1) == text("host")),
        };
        if !same_origin {
            return Err((StatusCode::FORBIDDEN, "only the web UI of this app may call this API"));
        }
    }
    if ingress {
        return Ok(None);
    }
    let host = text("host").map(host_name).unwrap_or_default();
    let host_ip = host.parse::<IpAddr>().ok();
    let known_host = host_ip.is_some()
        || host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".local")
        || a.allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host));
    if !known_host {
        return Err((StatusCode::FORBIDDEN, "unknown host name: add it to http.allowed_hosts"));
    }
    if api {
        if a.closed {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "the settings file could not be read; fix it and restart"));
        }
        if !a.token.is_empty() {
            let bearer =
                text("authorization").and_then(|v| v.strip_prefix("Bearer ")).is_some_and(|t| same(t, a.token));
            let query = r
                .query
                .into_iter()
                .flat_map(|q| q.split('&'))
                .filter_map(|p| p.strip_prefix("token="))
                .any(|t| same(&percent_decode(t), a.token));
            if !bearer && !query {
                return Err((StatusCode::UNAUTHORIZED, "token required"));
            }
        }
    }
    Ok(host_ip)
}

/// Compare secrets in time that does not depend on where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// URL query value: `%XX` and `+`.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |j: usize| bytes.get(j).and_then(|b| (*b as char).to_digit(16));
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if hex(i + 1).is_some() && hex(i + 2).is_some() => {
                out.push((hex(i + 1).unwrap_or(0) * 16 + hex(i + 2).unwrap_or(0)) as u8);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// "pi.local:8781" -> "pi.local", "[::1]:8781" -> "::1".
fn host_name(host: &str) -> String {
    match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default().to_string(),
        None => host.split(':').next().unwrap_or_default().to_string(),
    }
}

async fn events(State(app): State<Arc<App>>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = app.events.subscribe();
    let stream = stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(e) => return Some((Ok(SseEvent::default().json_data(e).unwrap_or_default()), rx)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn command(State(app): State<Arc<App>>, Json(cmd): Json<crate::mqtt::peerlink::Command>) -> Response {
    if !crate::mqtt::peerlink::valid_node(&cmd.from) {
        return (StatusCode::BAD_REQUEST, "from must be [a-z0-9_-]{1,64}").into_response();
    }
    Json(crate::cec::command::execute(&app, cmd).await).into_response()
}

async fn forget(State(app): State<Arc<App>>, Path(id): Path<String>) -> StatusCode {
    let removed = {
        let mut model = app.model.lock().unwrap();
        let catalog = model.catalog();
        model.devices.remove(&id).and_then(|_| catalog.devices.into_iter().find(|d| d.id == id))
    };
    let Some(device) = removed else { return StatusCode::NOT_FOUND };
    crate::mqtt::cec::forget(&app, &device).await;
    app.model.lock().unwrap().catalog_dirty = true;
    app.emit(Vec::new());
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct NameReq {
    name: String,
}

async fn rename(State(app): State<Arc<App>>, Path(id): Path<String>, Json(req): Json<NameReq>) -> StatusCode {
    {
        let mut model = app.model.lock().unwrap();
        let Some(dev) = model.devices.get_mut(&id) else { return StatusCode::NOT_FOUND };
        dev.user_name = req.name.trim().chars().take(40).collect();
        model.catalog_dirty = true;
    }
    app.emit(Vec::new());
    StatusCode::NO_CONTENT
}

/// A port's settings; the board settings are shown but only change through `/api/config`.
async fn get_config(State(app): State<Arc<App>>) -> Json<TvPage> {
    Json(TvPage::new(&app.cfg(), &app.port()))
}

async fn put_config(State(app): State<Arc<App>>, Json(page): Json<TvPage>) -> Response {
    save_port(&app, |p| page.apply_to_port(p)).await
}

async fn get_board_config(State(board): State<Arc<Board>>) -> Json<TvPage> {
    Json(TvPage::new(&board.main.cfg(), &board.main.port()))
}

/// The board settings the web UI changes: the name, phone keys and the device type.
async fn put_board_config(State(board): State<Arc<Board>>, Json(page): Json<TvPage>) -> Response {
    if board.closed() {
        return refused("The settings file could not be read at start; fix it and restart");
    }
    let old: Vec<_> = board.gateways.iter().map(|g| (g.cfg().tv_name(), g.port())).collect();
    let keys = board.port_keys();
    board.main.settings().update(|s| page.apply_to_board(s, &keys));
    if let Err(e) = flush(&board.main).await {
        return refused(&e);
    }
    for (app, (tv_name, port)) in board.gateways.iter().zip(old) {
        app.model.lock().unwrap().catalog_dirty = true; // the name in Home Assistant
        app.notify();
        if app.cfg().tv_name() != tv_name || app.port().device_type != port.device_type {
            app.reopen();
        }
    }
    ok()
}

/// A paired phone as the page shows it.
#[derive(Serialize)]
struct PhoneView {
    /// Lower case.
    address: String,
    name: String,
    connected: bool,
    keyboard: bool,
}

impl From<Phone> for PhoneView {
    fn from(p: Phone) -> Self {
        let name = if p.name.is_empty() { p.address.clone() } else { p.name };
        PhoneView { address: p.address.to_lowercase(), name, connected: p.connected, keyboard: p.keyboard }
    }
}

/// Paired phones: the only devices whose keys go to the TV.
async fn phones(State(board): State<Arc<Board>>) -> Json<Vec<PhoneView>> {
    Json(board.bluetooth.phones().into_iter().filter(|p| p.is_phone).map(PhoneView::from).collect())
}

async fn phone_action(State(board): State<Arc<Board>>, Path((address, action)): Path<(String, String)>) -> Response {
    let Some(phone) = board.bluetooth.phone(&address) else { return StatusCode::NOT_FOUND.into_response() };
    let command = match action.as_str() {
        "connect" => Command::Connect(phone.address),
        "disconnect" => Command::Disconnect(phone.address),
        "remove" => Command::Remove(phone.address),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    board.bluetooth.send(command);
    StatusCode::NO_CONTENT.into_response()
}

/// Rename the Bluetooth adapter: the name everywhere.
async fn bluetooth_name(State(board): State<Arc<Board>>, Json(req): Json<NameReq>) -> Response {
    let name: String = req.name.trim().chars().take(MAX_BLUETOOTH_NAME).collect();
    if name.is_empty() {
        return refused("Enter a name");
    }
    board.bluetooth.send(Command::Rename(name));
    ok()
}

async fn stop_pairing(State(board): State<Arc<Board>>) -> StatusCode {
    board.bluetooth.send(Command::ClosePairing);
    StatusCode::NO_CONTENT
}

async fn pair(State(board): State<Arc<Board>>) -> StatusCode {
    board.bluetooth.send(Command::OpenPairing);
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (axum::http::HeaderName::from_static(k), v.parse().unwrap())).collect()
    }

    fn run(
        method: Method,
        path: &str,
        query: Option<&str>,
        h: &HeaderMap,
        peer: [u8; 4],
        token: &str,
    ) -> Result<(), StatusCode> {
        let r = Incoming { method: &method, path, query, headers: h };
        let hosts = ["tv.example.org".to_string()];
        let a = Access { token, allowed_hosts: &hosts, ingress: true, closed: false };
        check(&r, Some(IpAddr::from(peer)), &a).map(|_| ()).map_err(|e| e.0)
    }

    #[test]
    fn query_token_is_decoded_and_ingress_needs_the_supervisor() {
        let h = headers(&[("host", "192.168.1.20"), ("sec-fetch-site", "same-origin"), ("x-web-ui", "1")]);
        let r = Incoming { method: &Method::GET, path: "/cec0/api/events", query: Some("token=a%2Bb+c"), headers: &h };
        let a = Access { token: "a+b c", allowed_hosts: &[], ingress: false, closed: false };
        assert!(check(&r, None, &a).is_ok());
        let r = Incoming { method: &Method::GET, path: "/cec0/api/state", query: None, headers: &h };
        let proxy = Some(INGRESS_PROXY);
        assert_eq!(check(&r, proxy, &a).map_err(|e| e.0), Err(StatusCode::UNAUTHORIZED));
        let closed = Access { token: "", allowed_hosts: &[], ingress: false, closed: true };
        assert_eq!(check(&r, None, &closed).map_err(|e| e.0), Err(StatusCode::SERVICE_UNAVAILABLE));
    }

    #[test]
    fn api_access_rules() {
        let lan = [192, 168, 1, 5];
        let ui = |host: &'static str| headers(&[("host", host), ("sec-fetch-site", "same-origin"), ("x-web-ui", "1")]);
        let ip_host = ui("192.168.1.20:8781");
        assert!(run(Method::GET, "/api/state", None, &ip_host, lan, "").is_ok());
        // DNS rebinding: a foreign host name.
        assert_eq!(
            run(Method::GET, "/api/state", None, &ui("evil.example.com:8781"), lan, ""),
            Err(StatusCode::FORBIDDEN)
        );
        assert!(run(Method::GET, "/api/state", None, &ui("tv.example.org"), lan, "").is_ok());
        // Token: header, or query for the event stream; the old health check is no exception.
        assert_eq!(run(Method::GET, "/api/state", None, &ip_host, lan, "hunter2"), Err(StatusCode::UNAUTHORIZED));
        assert!(run(Method::GET, "/api/events", Some("token=hunter2"), &ip_host, lan, "hunter2").is_ok());
        assert_eq!(run(Method::GET, "/cec1/api/info", None, &ip_host, lan, "hunter2"), Err(StatusCode::UNAUTHORIZED));
        let bearer = headers(&[("host", "pi.local"), ("x-web-ui", "1"), ("authorization", "Bearer hunter2")]);
        assert!(run(Method::POST, "/api/cmd", None, &bearer, lan, "hunter2").is_ok());
        // A forged ingress header does not help; the ingress proxy's address does.
        let forged = headers(&[("host", "pi.local"), ("x-web-ui", "1"), ("x-ingress-path", "/x")]);
        assert_eq!(run(Method::GET, "/api/state", None, &forged, lan, "hunter2"), Err(StatusCode::UNAUTHORIZED));
        let ha_page = headers(&[("host", "172.30.33.1:8781"), ("x-web-ui", "1"), ("origin", "http://ha:8123")]);
        assert!(run(Method::GET, "/api/state", None, &ha_page, [172, 30, 32, 2], "hunter2").is_ok());
        // Web UI only: no header (scripts, Home Assistant REST) is refused, reads too.
        for path in ["/api/info", "/cec0/api/state", "/api/pair"] {
            let plain = headers(&[("host", "192.168.1.20:8781")]);
            assert_eq!(run(Method::GET, path, None, &plain, lan, ""), Err(StatusCode::FORBIDDEN));
        }
        let no_site = headers(&[("host", "192.168.1.20:8781"), ("x-web-ui", "1")]);
        // Plain HTTP on a LAN address: browsers send no Sec-Fetch-Site; another site is refused.
        assert!(run(Method::GET, "/api/events", None, &no_site, lan, "").is_ok());
        let other = headers(&[("host", "192.168.1.20:8781"), ("sec-fetch-site", "cross-site")]);
        assert_eq!(run(Method::GET, "/api/events", None, &other, lan, ""), Err(StatusCode::FORBIDDEN));
        assert_eq!(run(Method::GET, "/api/ports", None, &ui("pi.local"), [172, 30, 32, 2], ""), Ok(()));
        // Same origin only: another site, a sibling host, a typed address, a foreign Origin.
        for site in ["cross-site", "same-site", "none"] {
            let h = headers(&[("host", "pi.local"), ("x-web-ui", "1"), ("sec-fetch-site", site)]);
            assert_eq!(run(Method::POST, "/api/pair", None, &h, lan, ""), Err(StatusCode::FORBIDDEN));
            assert_eq!(run(Method::GET, "/api/state", None, &h, lan, ""), Err(StatusCode::FORBIDDEN));
        }
        let foreign = headers(&[("host", "pi.local"), ("x-web-ui", "1"), ("origin", "http://evil.example")]);
        assert_eq!(run(Method::POST, "/api/pair", None, &foreign, lan, ""), Err(StatusCode::FORBIDDEN));
        let own = headers(&[("host", "[::1]:8781"), ("x-web-ui", "1"), ("origin", "http://[::1]:8781")]);
        assert!(run(Method::POST, "/api/pair", None, &own, lan, "").is_ok());
        // The page itself needs nothing.
        assert!(run(Method::GET, "/", None, &headers(&[("host", "192.168.1.20")]), lan, "hunter2").is_ok());
    }
}

#[derive(Deserialize)]
struct RawReq {
    to: u8,
    /// Opcode and operands as hex, e.g. "8f" or "44 41".
    data: String,
}

async fn raw(State(app): State<Arc<App>>, Json(req): Json<RawReq>) -> Response {
    if !app.port().allow_raw {
        return (StatusCode::FORBIDDEN, "raw frames are off (cec.allow_raw)").into_response();
    }
    let data: Option<Vec<u8>> = req.data.split_whitespace().map(|b| u8::from_str_radix(b, 16).ok()).collect();
    let Some(data) = data.filter(|d| d.len() < 15 && req.to <= 15) else {
        return (StatusCode::BAD_REQUEST, "data: hex bytes, at most 14").into_response();
    };
    match crate::cec::bus::send(&app, req.to, &data).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => Json(json!({ "ok": false, "error": e.code(), "message": e.message() })).into_response(),
    }
}
