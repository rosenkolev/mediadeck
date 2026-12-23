//! Web UI and JSON API.

use crate::application::bluetooth::{Bluetooth, Command};
use crate::audio::app::App;
use crate::domain::players::{Group, GroupError};
use crate::domain::settings::{safe_alsa_device, safe_alsa_mixer};
use crate::web::audio_settings::AudioPage;
use axum::extract::{FromRef, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use std::sync::Arc;

const INDEX: &str = include_str!("../../web/index.html");

/// What the handlers use: the sound, and the Bluetooth handle for pairing and phones.
#[derive(Clone)]
struct Page {
    sound: Arc<App>,
    bluetooth: Arc<Bluetooth>,
}

impl FromRef<Page> for Arc<App> {
    fn from_ref(page: &Page) -> Self {
        page.sound.clone()
    }
}

impl FromRef<Page> for Arc<Bluetooth> {
    fn from_ref(page: &Page) -> Self {
        page.bluetooth.clone()
    }
}

/// The audio page and its API.
pub fn router(app: Arc<App>, bluetooth: Arc<Bluetooth>) -> Router {
    Router::new()
        .route("/", get(|| async { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], INDEX) }))
        .route("/api/state", get(state))
        .route("/api/outputs", get(outputs))
        .route("/api/outputs/enable", post(enable_output))
        .route("/api/outputs/volume", post(output_volume))
        .route("/api/outputs/restore", post(restore_volumes))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/pair", post(pair))
        .route("/api/pair/cancel", post(pair_cancel))
        .route("/api/volume", post(volume))
        .route("/api/groups", post(save_group))
        .route("/api/groups/{id}", axum::routing::delete(remove_group))
        .route("/api/players/{id}/volume", post(player_volume))
        .route("/api/phones/player", post(phones_player))
        .route("/api/media/{action}", post(media))
        .route("/api/devices/{addr}/{action}", post(device))
        .route("/api/checks", post(run_checks))
        .route("/api/bluetooth-name", post(bluetooth_name))
        .route("/api/links", get(links).put(put_links))
        .with_state(Page { sound: app, bluetooth })
}

async fn state(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    Json(app.snapshot())
}

async fn outputs(State(app): State<Arc<App>>) -> Response {
    // Opens every sound card's mixer: blocking work, kept off the async thread.
    match tokio::task::spawn_blocking(move || app.cards().list()).await {
        Ok(list) => Json(list).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn get_config(State(app): State<Arc<App>>) -> Json<AudioPage> {
    Json(AudioPage::from(&*app.cfg()))
}

async fn put_config(State(app): State<Arc<App>>, Json(page): Json<AudioPage>) -> Response {
    if let Some(o) = page
        .outputs
        .iter()
        .find(|o| !safe_alsa_device(o.device.trim()) || !(o.mixer.trim().is_empty() || safe_alsa_mixer(o.mixer.trim())))
    {
        let msg = format!("output \"{}\": not a plain ALSA device or mixer name", o.device);
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": msg }))).into_response();
    }
    let old = app.cfg();
    let restart_needed = page.needs_restart(&old);
    let keep_changed = page.keep_hdmi_on != old.audio.keep_hdmi_on;
    app.update_settings(|s| page.apply_to(s));
    app.set_outputs(page.outputs_with_live_volumes(&old));
    if keep_changed {
        crate::audio::hdmi::sync(&app);
    }
    app.set_volume(page.volume, false);
    app.notify();
    Json(serde_json::json!({ "ok": true, "restart_needed": restart_needed })).into_response()
}

/// Linked gateways and the rules for them.
async fn links(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let gateways = crate::audio::tv_link::gateways(&app);
    let gateways: Vec<serde_json::Value> = gateways
        .iter()
        .map(|g| {
            let mut v = serde_json::to_value(g).unwrap_or_default();
            v["plays_on"] = crate::audio::tv_link::plays_on(&app, g).into();
            v
        })
        .collect();
    let links = app.links();
    Json(serde_json::json!({ "links": links, "gateways": gateways }))
}

async fn put_links(State(app): State<Arc<App>>, Json(links): Json<Vec<crate::audio::tv_link::Link>>) -> StatusCode {
    if links.iter().any(|l| !crate::mqtt::peerlink::valid_node(&l.gateway)) {
        return StatusCode::BAD_REQUEST;
    }
    let writer = app.clone();
    if !tokio::task::spawn_blocking(move || crate::audio::tv_link::save_links(&writer, links)).await.unwrap_or(false) {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    app.notify();
    // TV volume keys just turned on: the TV shows the speaker's level at once.
    crate::audio::tv_link::show_volumes(&app);
    StatusCode::NO_CONTENT
}

/// "Check again": run the setup checks now.
#[derive(Deserialize)]
struct NameReq {
    name: String,
}

/// Rename the Bluetooth adapter. BlueZ keeps the name; the speaker and
/// the TV page both show it.
async fn bluetooth_name(State(bluetooth): State<Arc<Bluetooth>>, Json(req): Json<NameReq>) -> StatusCode {
    let name: String = req.name.trim().chars().take(248).collect();
    if name.is_empty() {
        return StatusCode::BAD_REQUEST;
    }
    bluetooth.send(Command::Rename(name));
    StatusCode::NO_CONTENT
}

async fn run_checks(State(app): State<Arc<App>>) -> StatusCode {
    app.request_checks();
    StatusCode::NO_CONTENT
}

async fn pair(State(bluetooth): State<Arc<Bluetooth>>) -> StatusCode {
    bluetooth.send(Command::OpenPairing);
    StatusCode::NO_CONTENT
}

async fn pair_cancel(State(bluetooth): State<Arc<Bluetooth>>) -> StatusCode {
    bluetooth.send(Command::ClosePairing);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct VolumeReq {
    volume: u8,
}

async fn volume(State(app): State<Arc<App>>, Json(req): Json<VolumeReq>) -> StatusCode {
    app.set_volume(req.volume.min(100), false); // saved by the saver task
    StatusCode::NO_CONTENT
}

async fn player_volume(State(app): State<Arc<App>>, Path(id): Path<String>, Json(req): Json<VolumeReq>) -> StatusCode {
    if app.set_player_volume(&id, req.volume.min(100), false) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

/// The group dialog: a title, a default volume and the outputs. Empty id: a new group.
#[derive(Deserialize)]
struct GroupForm {
    #[serde(default)]
    id: String,
    name: String,
    default_volume: u8,
    outputs: Vec<String>,
}

async fn save_group(State(app): State<Arc<App>>, Json(form): Json<GroupForm>) -> Response {
    let current = app.cfg().audio.groups.iter().find(|g| g.id == form.id).map(|g| g.volume);
    let group = Group {
        id: form.id,
        name: form.name,
        volume: current.unwrap_or(form.default_volume),
        default_volume: form.default_volume,
        outputs: form.outputs,
    };
    match app.save_group(group) {
        Ok((id, removed)) => Json(serde_json::json!({ "id": id, "removed": removed })).into_response(),
        Err(e) => group_error(e),
    }
}

async fn remove_group(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.remove_group(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => group_error(e),
    }
}

fn group_error(e: GroupError) -> Response {
    let (status, msg) = match e {
        GroupError::NoName => (StatusCode::BAD_REQUEST, "A group needs a title.".to_string()),
        GroupError::TooFewOutputs => (StatusCode::BAD_REQUEST, "A group needs two or more outputs.".to_string()),
        GroupError::UnknownOutput(d) => (StatusCode::BAD_REQUEST, format!("No output \"{d}\".")),
        GroupError::UnknownGroup(id) => (StatusCode::NOT_FOUND, format!("No group \"{id}\".")),
    };
    (status, Json(serde_json::json!({ "error": msg }))).into_response()
}

#[derive(Deserialize)]
struct PlayerReq {
    player: String,
}

async fn phones_player(State(app): State<Arc<App>>, Json(req): Json<PlayerReq>) -> StatusCode {
    if app.set_phones_player(&req.player) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

#[derive(Deserialize)]
struct EnableReq {
    device: String,
    enabled: bool,
}

async fn enable_output(State(app): State<Arc<App>>, Json(req): Json<EnableReq>) -> StatusCode {
    app.enable_output(&req.device, req.enabled);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct OutputVolumeReq {
    device: String,
    volume: u8,
}

async fn output_volume(State(app): State<Arc<App>>, Json(req): Json<OutputVolumeReq>) -> StatusCode {
    if app.set_output_volume(&req.device, req.volume) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn restore_volumes(State(app): State<Arc<App>>) -> StatusCode {
    app.restore_default_volumes();
    StatusCode::NO_CONTENT
}

async fn media(State(bluetooth): State<Arc<Bluetooth>>, Path(action): Path<String>) -> StatusCode {
    match action.as_str() {
        "play" | "pause" | "next" | "previous" => {
            bluetooth.send(Command::Media(action));
            StatusCode::NO_CONTENT
        }
        _ => StatusCode::NOT_FOUND,
    }
}

async fn device(State(bluetooth): State<Arc<Bluetooth>>, Path((addr, action)): Path<(String, String)>) -> StatusCode {
    let valid = addr.len() == 17 && addr.chars().all(|c| c.is_ascii_hexdigit() || c == ':');
    if !valid {
        return StatusCode::BAD_REQUEST;
    }
    let cmd = match action.as_str() {
        "connect" => Command::Connect(addr),
        "disconnect" => Command::Disconnect(addr),
        "remove" => Command::Remove(addr),
        // Ask that phone to play (AVRCP); its stream then takes over the speaker.
        "play" => Command::Resume(addr),
        _ => return StatusCode::NOT_FOUND,
    };
    bluetooth.send(cmd);
    StatusCode::NO_CONTENT
}
