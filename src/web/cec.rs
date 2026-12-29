//! The HDMI-CEC API. The page at `/` shows it.

use crate::application::bluetooth::{Bluetooth, Command};
use crate::cec::gateway::App;
use crate::domain::bluetooth::Phone;
use crate::web::cec_settings::TvPage;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::convert::Infallible;
use std::sync::Arc;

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
        self.gateways.iter().map(|g| g.key().to_string()).collect()
    }
}

/// The HDMI-CEC API. Each port's API is under `/cec{N}/api/...`; the board's own
/// calls (ports, settings, pairing) are under `/api/...`.
pub fn router(gateways: Vec<Arc<App>>, main: Arc<App>, bluetooth: Arc<Bluetooth>) -> Router {
    let board = Arc::new(Board { gateways: gateways.clone(), main, bluetooth });
    let mut router = Router::new()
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
        router = router.nest(&format!("/cec{}", app.hdmi()), gateway_routes(app));
    }
    router
}

fn gateway_routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/info", get(|State(app): State<Arc<App>>| async move { Json(app.info()) }))
        .route("/api/devices", get(|State(app): State<Arc<App>>| async move { Json(app.catalog()) }))
        .route("/api/state", get(|State(app): State<Arc<App>>| async move { Json(app.snapshot()) }))
        .route("/api/events", get(events))
        .route("/api/cmd", post(command))
        .route("/api/devices/{id}/forget", post(forget))
        .route("/api/devices/{id}/name", post(rename))
        .route("/api/devices/{id}/{turn}", post(turn_device))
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
            json!({
                "id": format!("cec{}", app.hdmi()),
                "hdmi": app.hdmi() + 1,
                "device": app.device(),
                "name": app.name(),
                "enabled": app.port().enabled,
                "started": app.running(),
                "up": app.bus_up(),
                "tv": app.tv_name(),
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
        "keys_port": main.keys_port().hdmi() + 1,
        "mqtt": { "enabled": cfg.mqtt.enabled, "broker": live.mqtt().broker() },
        "bluetooth_adapter": cfg.bluetooth.adapter,
        "bluetooth_name": cfg.name,
        "password": !cfg.web.password.is_empty(),
        "peers": live.peers(),
    }))
}

#[derive(Deserialize)]
struct EnabledReq {
    enabled: bool,
}

/// Enable or disable an HDMI port (`cecN`): its adapter opens or closes at once.
async fn set_enabled(State(board): State<Arc<Board>>, Path(id): Path<String>, Json(req): Json<EnabledReq>) -> Response {
    let Some(app) = board.gateways.iter().find(|a| format!("cec{}", a.hdmi()) == id) else {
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
        // With the HDMI-CEC Module off, the port starts when the Module does.
        if app.cfg().cec.enabled {
            app.start();
        }
    } else {
        app.stop(true);
    }
    reply
}

/// Change a port's settings and write them; refused when the settings file was unreadable.
async fn save_port(app: &Arc<App>, change: impl FnOnce(&mut crate::domain::settings::TvPort)) -> Response {
    if app.settings().unreadable().is_some() {
        return refused("The settings file could not be read at start; fix it and restart");
    }
    let old = app.port();
    app.update_port(change);
    if let Err(e) = flush(app).await {
        return refused(&e);
    }
    app.catalog_changed(); // names, key buttons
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

async fn events(State(app): State<Arc<App>>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = app.subscribe_events();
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
    let Some(device) = app.forget_device(&id) else { return StatusCode::NOT_FOUND };
    crate::mqtt::cec::forget(&app, &device).await;
    app.catalog_changed();
    StatusCode::NO_CONTENT
}

/// Turn a device off or on again (`turn`: disable or enable), saved. A device that is off
/// leaves Home, Activities and Home Assistant.
async fn turn_device(State(app): State<Arc<App>>, Path((id, turn)): Path<(String, String)>) -> Response {
    let off = match turn.as_str() {
        "disable" => true,
        "enable" => false,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if off && !app.has_device(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    save_port(&app, |p| {
        p.disabled.retain(|d| *d != id);
        if off {
            p.disabled.push(id.clone());
        }
    })
    .await
}

#[derive(Deserialize)]
struct NameReq {
    name: String,
}

async fn rename(State(app): State<Arc<App>>, Path(id): Path<String>, Json(req): Json<NameReq>) -> StatusCode {
    if app.rename_device(&id, &req.name) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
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
        app.catalog_changed(); // the name in Home Assistant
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
