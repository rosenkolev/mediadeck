//! Web UI and JSON API.

use crate::application::activities::{Activities, ActivityError};
use crate::application::bluetooth::{Bluetooth, Command};
use crate::application::modules::Modules;
use crate::audio::app::App;
use crate::domain::activities::{Activity, Connection};
use crate::domain::modules::{ModuleId, ModuleState};
use crate::domain::players::{Group, GroupError};
use crate::domain::rules::Rule;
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

/// The page's scripts under app/, by file name.
macro_rules! scripts {
    ($($file:literal),*) => { &[$(($file, include_str!(concat!("../../web/app/", $file)))),*] };
}
const SCRIPTS: &[(&str, &str)] = scripts!(
    "lit.js",
    "api.js",
    "store.js",
    "base.js",
    "controls.js",
    "dialogs.js",
    "tv.js",
    "home.js",
    "phones.js",
    "outputs.js",
    "groups.js",
    "activities.js",
    "settings.js",
    "system.js",
    "main.js"
);

/// What the handlers use: the sound, the Bluetooth handle for pairing and phones, and the
/// Modules.
#[derive(Clone)]
struct Page {
    sound: Arc<App>,
    bluetooth: Arc<Bluetooth>,
    modules: Arc<Modules>,
    activities: Arc<Activities>,
}

impl FromRef<Page> for Arc<Activities> {
    fn from_ref(page: &Page) -> Self {
        page.activities.clone()
    }
}

impl FromRef<Page> for Arc<Modules> {
    fn from_ref(page: &Page) -> Self {
        page.modules.clone()
    }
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
pub fn router(app: Arc<App>, bluetooth: Arc<Bluetooth>, modules: Arc<Modules>, activities: Arc<Activities>) -> Router {
    Router::new()
        .route("/", get(|| async { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], INDEX) }))
        .route("/app/{file}", get(script))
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
        .route("/api/modules", get(module_switches).put(put_module_switches))
        .route("/api/activities/own", get(own_activities).put(put_own_activities))
        .route("/api/activities/rules", get(rules).put(put_rules))
        .route("/api/activities/connections", get(drawn_connections).put(put_drawn_connections))
        .route("/api/activities/{id}/{action}", post(activity))
        .route("/api/screen", post(show_on_screen))
        .route("/api/screen/{action}", post(screen_action))
        .with_state(Page { sound: app, bluetooth, modules, activities })
}

async fn script(Path(file): Path<String>) -> Response {
    match SCRIPTS.iter().find(|(name, _)| *name == file) {
        Some((_, body)) => ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], *body).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn state(State(page): State<Page>) -> Json<serde_json::Value> {
    let mut snapshot = page.sound.snapshot();
    snapshot["modules"] = modules_view(&page.modules);
    snapshot["activities"] = activities_view(&page.activities);
    snapshot["screen"] =
        serde_json::to_value(page.sound.screen().map(|s| s.view()).unwrap_or_default()).unwrap_or_default();
    Json(snapshot)
}

/// A photo or a video to show: `{"uri": …, "kind": "photo"|"video", "title": …}`; without a
/// kind, the URL's extension decides.
#[derive(Deserialize)]
struct ShowForm {
    uri: String,
    kind: Option<crate::domain::screen::Kind>,
    #[serde(default)]
    title: String,
}

async fn show_on_screen(State(app): State<Arc<App>>, Json(form): Json<ShowForm>) -> Response {
    let kind = form.kind.unwrap_or_else(|| crate::domain::screen::kind_of("", "", &form.uri));
    let media = crate::domain::screen::Media { kind, uri: form.uri, title: form.title };
    screen_done(app.screen().map(|s| s.show(media)))
}

async fn screen_action(State(app): State<Arc<App>>, Path(action): Path<String>) -> Response {
    let Some(screen) = app.screen() else { return screen_done(None) };
    let done = match action.as_str() {
        "stop" => screen.stop(),
        "pause" => screen.pause(),
        "resume" => screen.resume(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    screen_done(Some(done))
}

fn screen_done(done: Option<Result<(), crate::application::screen::ScreenError>>) -> Response {
    match done {
        Some(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Some(Err(e)) => (StatusCode::CONFLICT, Json(serde_json::json!({ "error": e.text() }))).into_response(),
        None => (StatusCode::CONFLICT, Json(serde_json::json!({ "error": "no screen" }))).into_response(),
    }
}

/// Each Module: its switch and how it is doing. `locked`: the deployment sets the switch.
fn modules_view(modules: &Modules) -> serde_json::Value {
    let settings = modules.settings();
    let cfg = settings.get();
    let list = modules.views().into_iter().map(|view| {
        let id = view.id;
        let (state, detail) = match view.state {
            ModuleState::Off => ("off", String::new()),
            ModuleState::On => ("on", String::new()),
            ModuleState::NotFound(why) => ("not_found", why),
            ModuleState::Failed(why) => ("failed", why),
        };
        serde_json::json!({
            "id": id.key(),
            "title": id.title(),
            "hint": id.hint(),
            "contributions": view.contributions,
            "parts": view.parts,
            "enabled": id.enabled(&cfg),
            "state": state,
            "detail": detail,
            "locked": id == ModuleId::Mqtt && settings.overrides().mqtt_switched(),
        })
    });
    serde_json::Value::Array(list.collect())
}

/// The Activities with whether each runs, the Devices they set, and how the Devices are cabled.
fn activities_view(activities: &Activities) -> serde_json::Value {
    let list: Vec<_> = activities
        .list()
        .into_iter()
        .map(|(a, active)| serde_json::json!({ "id": a.id, "name": a.name, "active": active }))
        .collect();
    serde_json::json!({
        "list": list,
        "devices": activities.devices(),
        "connections": activities.connections(),
    })
}

/// Start or end an Activity: `start` switches to it, `end` puts back what it changed.
async fn activity(State(activities): State<Arc<Activities>>, Path((id, action)): Path<(String, String)>) -> Response {
    let done = match action.as_str() {
        "start" => activities.start(&id).await,
        "end" => activities.end(&id).await,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    match done {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(ActivityError::Unknown(id)) => {
            let msg = format!("No activity \"{id}\" runs or can run now.");
            (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": msg }))).into_response()
        }
        Err(ActivityError::Failed(why)) => {
            (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": why }))).into_response()
        }
    }
}

/// What a replace of a list says: 204, or 400 naming how many entries could not be kept.
fn replaced(dropped: usize, what: &str) -> Response {
    if dropped == 0 {
        return StatusCode::NO_CONTENT.into_response();
    }
    let msg = format!("{dropped} {what} could not be kept: check the names, ids and values.");
    (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": msg }))).into_response()
}

/// The user's own Activities.
async fn own_activities(State(activities): State<Arc<Activities>>) -> Json<Vec<Activity>> {
    Json(activities.own())
}

/// Replace the user's own Activities. The valid ones are kept even when others are refused.
async fn put_own_activities(State(activities): State<Arc<Activities>>, Json(list): Json<Vec<Activity>>) -> Response {
    replaced(activities.set_own(list), "activities")
}

async fn rules(State(activities): State<Arc<Activities>>) -> Json<Vec<Rule>> {
    Json(activities.rules())
}

async fn put_rules(State(activities): State<Arc<Activities>>, Json(list): Json<Vec<Rule>>) -> Response {
    replaced(activities.set_rules(list), "rules")
}

/// The Connections the user drew (optical, analog, ...).
async fn drawn_connections(State(page): State<Page>) -> Json<Vec<Connection>> {
    Json(page.sound.cfg().activities.connections.clone())
}

async fn put_drawn_connections(
    State(activities): State<Arc<Activities>>,
    Json(list): Json<Vec<Connection>>,
) -> Response {
    replaced(activities.set_drawn(list), "connections")
}

/// The Modules' switches, by key: `{"bluetooth": true, ...}`.
async fn module_switches(State(modules): State<Arc<Modules>>) -> Json<std::collections::BTreeMap<&'static str, bool>> {
    let cfg = modules.settings().get();
    Json(ModuleId::ALL.into_iter().map(|id| (id.key(), id.enabled(&cfg))).collect())
}

/// Turn Modules on or off. Each one starts or stops at once.
async fn put_module_switches(
    State(modules): State<Arc<Modules>>,
    Json(switches): Json<std::collections::BTreeMap<String, bool>>,
) -> Response {
    let mut changes = Vec::new();
    for (key, on) in switches {
        let Some(id) = ModuleId::from_key(&key) else {
            let msg = format!("No module \"{key}\".");
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": msg }))).into_response();
        };
        changes.push((id, on));
    }
    modules.settings().update(|s| changes.into_iter().for_each(|(id, on)| id.set_enabled(s, on)));
    StatusCode::NO_CONTENT.into_response()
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

#[cfg(test)]
mod tests {
    #[test]
    fn every_script_of_the_page_is_served() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/web/app");
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(super::SCRIPTS.iter().any(|(file, _)| *file == name), "web/app/{name} is not in SCRIPTS");
        }
    }
}
