//! Sessions: change now, put back later (design 3.7).

use crate::cec::catalog::BUS;
use crate::cec::command::{apply_target, read_value, run_targets};
use crate::cec::gateway::{now, App};
use crate::mqtt::peerlink::{Command, FieldResult, Reply, Target};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Restore order: the reverse of the apply order.
const RESTORE_ORDER: [&str; 5] = ["volume", "system_audio", "audio_input", "source", "power"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Held {
    pub device: String,
    pub field: String,
    /// Value before the session changed it; `None` when it could not be read.
    pub saved: Option<Value>,
    /// Value the session set last.
    pub set: Value,
    pub taken_over: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub owner: String,
    pub name: String,
    pub held: Vec<Held>,
    /// TV power when the session started: the source is restored only when it was on.
    pub tv_was_on: Option<bool>,
    /// Unix time of a pending delayed restore; kept across restarts (rule 9).
    #[serde(default)]
    pub restore_due: Option<u64>,
    /// The owner is a peer on MQTT: when it stays offline or disappears, the session is
    /// restored (rule 8). Home Assistant and the web UI are not peers.
    #[serde(default)]
    pub peer_owner: bool,
    #[serde(skip)]
    last_cmd: Vec<(String, Instant)>,
    #[serde(skip)]
    owner_offline_since: Option<Instant>,
    /// Being put back: a new start of the same session waits for that to finish.
    #[serde(skip)]
    restoring: bool,
}

#[derive(Default)]
pub struct Sessions {
    list: Vec<Session>,
    /// Changed since the last write; the app's saver writes sessions.json.
    dirty: bool,
}

impl Sessions {
    /// A restore that was stopped half way (the port stopped) can run again.
    pub fn clear_restoring(&mut self) {
        self.list.iter_mut().for_each(|s| s.restoring = false);
    }

    pub fn load(path: &Path) -> Sessions {
        Sessions { list: crate::infrastructure::files::load(path).ok().flatten().unwrap_or_default(), dirty: false }
    }

    /// Mark for saving; callers then call `App::request_save`.
    fn changed(&mut self) {
        self.dirty = true;
    }

    /// Content of sessions.json when it changed since the last call.
    pub fn take_json(&mut self) -> Option<String> {
        std::mem::take(&mut self.dirty).then(|| serde_json::to_string_pretty(&self.list).unwrap_or_default())
    }

    pub fn list(&self) -> Vec<Session> {
        self.list.clone()
    }

    fn find(&mut self, owner: &str, name: &str) -> Option<&mut Session> {
        self.list.iter_mut().find(|s| s.owner == owner && s.name == name)
    }

    /// First saved value of a field held by any session (design 3.7 rule 7).
    fn first_saved(&self, device: &str, field: &str) -> Option<Option<Value>> {
        self.list.iter().flat_map(|s| &s.held).find(|h| h.device == device && h.field == field).map(|h| h.saved.clone())
    }

    fn held_by_others(&self, owner: &str, name: &str, device: &str, field: &str) -> bool {
        self.list
            .iter()
            .filter(|s| !(s.owner == owner && s.name == name))
            .any(|s| s.held.iter().any(|h| h.device == device && h.field == field && !h.taken_over))
    }
}

fn restorable(field: &str) -> bool {
    RESTORE_ORDER.contains(&field)
}

fn unknown_session(cmd: &Command) -> Reply {
    let name = cmd.session.clone().unwrap_or_default();
    let result = FieldResult::error(BUS, "session", "unknown_session", format!("No open session \"{name}\""));
    Reply::new(&cmd.id, cmd.session.clone(), vec![result])
}

/// `session.start`, and `apply` with a session name.
pub async fn start(app: &Arc<App>, cmd: &Command) -> Reply {
    let Some(name) = cmd.session.clone().filter(|n| crate::mqtt::peerlink::valid_node(n)) else {
        let result = FieldResult::error(BUS, "session", "invalid", "session must be [a-z0-9_-]{1,64}");
        return Reply::new(&cmd.id, cmd.session.clone(), vec![result]);
    };
    let owner = cmd.from.clone();
    // A restore of this session still running: start fresh after it, never mid-restore.
    for _ in 0..300 {
        if !app.sessions.lock().unwrap().find(&owner, &name).is_some_and(|s| s.restoring) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let peer_owner = app.peers.lock().unwrap().contains_key(&owner);
    let need_tv = {
        let mut sessions = app.sessions.lock().unwrap();
        match sessions.find(&owner, &name) {
            Some(s) => {
                s.restore_due = None; // started again during the restore delay
                s.tv_was_on.is_none()
            }
            None if cmd.action == crate::mqtt::peerlink::Action::Apply => return unknown_session(cmd),
            None => {
                sessions.list.push(Session {
                    owner: owner.clone(),
                    name: name.clone(),
                    held: Vec::new(),
                    tv_was_on: None,
                    restore_due: None,
                    peer_owner,
                    last_cmd: Vec::new(),
                    owner_offline_since: None,
                    restoring: false,
                });
                true
            }
        }
    };
    // Read once per session: only its first value is kept.
    let tv_was_on = if need_tv { read_value(app, "tv", "power").await.map(|v| v == json!("on")) } else { None };
    // Values before the first change of each field, read just before its target runs.
    let saved: Arc<Mutex<Vec<Held>>> = Arc::default();
    let results = run_targets(app, cmd, |t: &Target| {
        let (app, saved, owner, name) = (app.clone(), saved.clone(), owner.clone(), name.clone());
        let t = t.clone();
        async move {
            for (field, value) in t.fields().into_iter().filter(|(f, _)| restorable(f)) {
                let earlier = {
                    let mut sessions = app.sessions.lock().unwrap();
                    if let Some(s) = sessions.find(&owner, &name) {
                        s.last_cmd.retain(|(d, _)| *d != t.device);
                        s.last_cmd.push((t.device.clone(), Instant::now()));
                        if s.held.iter().any(|h| h.device == t.device && h.field == field) {
                            continue; // keeps its first saved value; `set` is updated below
                        }
                    }
                    sessions.first_saved(&t.device, field)
                };
                let saved_value = match earlier {
                    Some(v) => v,
                    None => read_value(&app, &t.device, field).await,
                };
                let held = Held {
                    device: t.device.clone(),
                    field: field.into(),
                    saved: saved_value,
                    set: value,
                    taken_over: false,
                };
                saved.lock().unwrap().push(held);
            }
        }
        .boxed()
    })
    .await;

    // Record what was applied, with the value really set (a toggle, a volume step).
    let new: Vec<Held> = std::mem::take(&mut *saved.lock().unwrap());
    {
        let model = app.model.lock().unwrap();
        let mut sessions = app.sessions.lock().unwrap();
        if let Some(s) = sessions.find(&owner, &name) {
            // The settle window counts from the end of the commands: a long volume ramp's own
            // reports are not someone else's change.
            for t in &cmd.targets {
                s.last_cmd.retain(|(d, _)| *d != t.device);
                s.last_cmd.push((t.device.clone(), Instant::now()));
            }
            for r in results.iter().filter(|r| r.ok && restorable(&r.field)) {
                let set = match r.field.as_str() {
                    "volume" => model.value(&r.device, "volume").or(r.value.clone()),
                    _ => r.value.clone(),
                };
                let Some(set) = set else { continue };
                match s.held.iter_mut().find(|h| h.device == r.device && h.field == r.field) {
                    Some(h) => h.set = set, // set again in the same session: the saved value stays
                    None => {
                        if let Some(mut h) = new.iter().find(|h| h.device == r.device && h.field == r.field).cloned() {
                            h.set = set;
                            s.held.push(h);
                        }
                    }
                }
            }
            s.tv_was_on = s.tv_was_on.or(tv_was_on);
        }
        sessions.changed();
    }
    app.request_save();
    app.emit(vec![session_event(&owner, &name, "started", None, None)]);
    Reply::new(&cmd.id, Some(name), results)
}

pub async fn end(app: &Arc<App>, cmd: &Command) -> Reply {
    let name = cmd.session.clone().unwrap_or_default();
    let restore = cmd.restore.unwrap_or(true);
    let delay = cmd.delay_secs.unwrap_or(0).min(3600);
    {
        let mut sessions = app.sessions.lock().unwrap();
        let Some(s) = sessions.find(&cmd.from, &name) else { return unknown_session(cmd) };
        if !restore {
            sessions.list.retain(|s| !(s.owner == cmd.from && s.name == name));
            sessions.changed();
            drop(sessions);
            app.request_save();
            app.emit(vec![session_event(&cmd.from, &name, "ended", None, None)]);
            return Reply::new(&cmd.id, Some(name), Vec::new());
        }
        if delay > 0 {
            let due = now() + delay;
            s.restore_due = Some(due);
            sessions.changed();
            drop(sessions);
            app.request_save();
            app.spawn(restore_when_due(app.clone(), cmd.from.clone(), name.clone(), due));
            return Reply::new(&cmd.id, Some(name), Vec::new());
        }
    }
    let results = restore_session(app, &cmd.from, &name).await;
    Reply::new(&cmd.id, Some(name), results)
}

/// Restore at `due` (unix time) unless the session was started again in the meantime.
async fn restore_when_due(app: Arc<App>, owner: String, name: String, due: u64) {
    tokio::time::sleep(Duration::from_secs(due.saturating_sub(now()))).await;
    let still_due = app.sessions.lock().unwrap().find(&owner, &name).is_some_and(|s| s.restore_due == Some(due));
    if still_due {
        restore_session(&app, &owner, &name).await;
    }
}

/// Why a held field is not put back, or `None` to restore it (design 3.7 rules 3 to 7).
fn skip_reason(
    h: &Held,
    shared: bool,
    tv_was_on: Option<bool>,
    tv_to_standby: bool,
    current: Option<&Value>,
) -> Option<&'static str> {
    let saved = h.saved.as_ref()?;
    if h.taken_over {
        return Some("taken_over");
    }
    if shared {
        return Some("shared");
    }
    // Active Source and Set Stream Path wake many TVs: only when the TV was surely on.
    if h.field == "source" && (tv_was_on != Some(true) || tv_to_standby) {
        return Some("tv_off");
    }
    // Power goes back only to standby: a restore never turns a device on.
    if h.field == "power" && saved != &json!("standby") {
        return Some("stays");
    }
    // Changed without a CEC message (a receiver switched to its tuner): rule 4.
    if current.is_some_and(|c| c != &h.set) {
        return Some("taken_over");
    }
    None
}

/// Put back what the session changed and is still as the session left it.
async fn restore_session(app: &Arc<App>, owner: &str, name: &str) -> Vec<FieldResult> {
    let session = {
        let mut sessions = app.sessions.lock().unwrap();
        let Some(s) = sessions.find(owner, name).filter(|s| !s.restoring) else { return Vec::new() };
        s.restoring = true;
        s.clone()
    };
    let results = restore_fields(app, owner, name, &session).await;
    {
        let mut sessions = app.sessions.lock().unwrap();
        sessions.list.retain(|s| !(s.owner == owner && s.name == name));
        sessions.changed();
    }
    app.request_save();
    app.emit(vec![session_event(owner, name, "restored", None, None)]);
    results
}

async fn restore_fields(app: &Arc<App>, owner: &str, name: &str, session: &Session) -> Vec<FieldResult> {
    let mut held = session.held.clone();
    held.sort_by_key(|h| RESTORE_ORDER.iter().position(|f| *f == h.field));
    let tv_to_standby =
        held.iter().any(|h| h.device == "tv" && h.field == "power" && h.saved == Some(json!("standby")));
    let mut results = Vec::new();
    for h in held {
        let skip = |why: &str| FieldResult {
            device: h.device.clone(),
            field: h.field.clone(),
            ok: true,
            skipped: Some(why.into()),
            restored: Some(false),
            ..Default::default()
        };
        let shared = app.sessions.lock().unwrap().held_by_others(owner, name, &h.device, &h.field);
        if h.saved.is_none() {
            results.push(skip("unknown"));
            continue;
        }
        if let Some(why) = skip_reason(&h, shared, session.tv_was_on, tv_to_standby, None) {
            results.push(skip(why));
            continue;
        }
        let current = read_value(app, &h.device, &h.field).await;
        if let Some(why) = skip_reason(&h, shared, session.tv_was_on, tv_to_standby, current.as_ref()) {
            results.push(skip(why));
            continue;
        }
        let saved = h.saved.clone().unwrap_or_default();
        if current.as_ref() == Some(&saved) {
            results.push(FieldResult { restored: Some(true), ..FieldResult::ok(&h.device, &h.field, saved, true) });
            continue;
        }
        let target = target_for(&h.device, &h.field, saved);
        let (mut r, confirms) = apply_target(app, &target, owner, Duration::from_secs(5)).await;
        let confirmed = futures_util::future::join_all(confirms.into_iter().map(|(_, c)| c)).await;
        for (r, c) in r.iter_mut().zip(confirmed.into_iter().chain(std::iter::repeat(false))) {
            r.confirmed |= c;
            r.restored = Some(r.ok);
        }
        results.extend(r);
    }
    results
}

fn target_for(device: &str, field: &str, value: Value) -> Target {
    let text = value.as_str().map(String::from);
    let mut t = Target { device: device.into(), ..Default::default() };
    match field {
        "power" => t.power = text,
        "source" => t.source = text,
        "audio_input" => t.audio_input = text,
        "system_audio" => t.system_audio = text,
        "volume" => t.volume = value.as_u64().map(|v| crate::mqtt::peerlink::Volume::Level(v.min(100) as u8)),
        _ => {}
    }
    t
}

fn session_event(
    owner: &str,
    name: &str,
    what: &str,
    device: Option<&str>,
    field: Option<&str>,
) -> crate::mqtt::peerlink::Event {
    crate::mqtt::peerlink::Event {
        device: device.map(String::from),
        kind: "session".into(),
        value: Some(json!(what)),
        session: Some(name.into()),
        owner: Some(owner.into()),
        field: field.map(String::from),
        ..Default::default()
    }
}

/// Watches bus events for takeovers (design 3.7 rules 2 and 3) and owners that went away
/// (rule 8). Delayed restores saved before a restart are scheduled again.
pub async fn run(app: Arc<App>) {
    let pending: Vec<(String, String, u64)> = app
        .sessions
        .lock()
        .unwrap()
        .list
        .iter()
        .filter_map(|s| s.restore_due.map(|due| (s.owner.clone(), s.name.clone(), due)))
        .collect();
    for (owner, name, due) in pending {
        app.spawn(restore_when_due(app.clone(), owner, name, due));
    }
    let mut events = app.events.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            e = events.recv() => match e {
                Ok(e) => {
                    let taken = takeover(&app, &e);
                    app.emit(taken);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => log::warn!("sessions missed {n} events"),
                Err(_) => return,
            },
            _ = tick.tick() => orphans(&app).await,
        }
    }
}

fn takeover(app: &App, e: &crate::mqtt::peerlink::Event) -> Vec<crate::mqtt::peerlink::Event> {
    let (Some(device), Some(value)) = (&e.device, &e.value) else { return Vec::new() };
    if !restorable(&e.kind) && e.kind != "power" {
        return Vec::new();
    }
    let value = match e.kind.as_str() {
        "volume" => value.get("level").cloned().unwrap_or(Value::Null),
        _ => value.clone(),
    };
    let origin = e.origin.clone().unwrap_or_default();
    let settle = Duration::from_secs(app.port().settle_secs);
    let standby = e.kind == "power" && value == json!("standby");
    let mut out = Vec::new();
    let mut sessions = app.sessions.lock().unwrap();
    for s in sessions.list.iter_mut().filter(|s| s.owner != origin && !s.restoring) {
        // Side effects of the session's own commands on the bus are not someone else's change.
        let settling = s.last_cmd.iter().any(|(d, t)| (d == device || device == BUS) && t.elapsed() < settle);
        if settling && origin == "cec" {
            continue;
        }
        let session_turned_it_off =
            s.held.iter().any(|h| &h.device == device && h.field == "power" && h.set == json!("standby"));
        for h in s.held.iter_mut().filter(|h| &h.device == device && !h.taken_over) {
            let taken = if standby {
                !session_turned_it_off // someone else turned the device off: the whole device
            } else {
                h.field == e.kind && h.set != value
            };
            if taken {
                h.taken_over = true;
                out.push(session_event(&s.owner, &s.name, "taken_over", Some(device), Some(&h.field)));
            }
        }
    }
    if !out.is_empty() {
        sessions.changed();
        drop(sessions);
        app.request_save();
    }
    out
}

async fn orphans(app: &Arc<App>) {
    let timeout = Duration::from_secs(app.port().orphan_timeout_secs);
    let due: Vec<(String, String)> = {
        let peers = app.peers.lock().unwrap();
        let mut sessions = app.sessions.lock().unwrap();
        sessions
            .list
            .iter_mut()
            .filter(|s| !s.restoring)
            .filter_map(|s| {
                // An owner whose announcement is gone (uninstalled) counts as offline too.
                let offline = s.peer_owner && peers.get(&s.owner).is_none_or(|p| !p.online);
                s.owner_offline_since = if offline { s.owner_offline_since.or(Some(Instant::now())) } else { None };
                s.owner_offline_since.filter(|t| t.elapsed() >= timeout).map(|_| (s.owner.clone(), s.name.clone()))
            })
            .collect()
    };
    for (owner, name) in due {
        log::info!("session {owner}/{name}: owner gone for {}s, restoring", timeout.as_secs());
        restore_session(app, &owner, &name).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(device: &str, field: &str, saved: Value, set: Value) -> Held {
        Held { device: device.into(), field: field.into(), saved: Some(saved), set, taken_over: false }
    }

    fn app_with_session(last_cmd_ago: Duration) -> Arc<App> {
        let dir = std::env::temp_dir().join(format!(
            "mediadeck-session-{}-{}",
            std::process::id(),
            crate::cec::gateway::now_millis()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::application::settings::in_memory(Default::default());
        let app = App::new(
            0,
            "/dev/cec0".into(),
            "p".into(),
            dir,
            settings,
            Arc::new(crate::cec::fake_tv::FakeTvs(Vec::new())),
        );
        app.sessions.lock().unwrap().list.push(Session {
            owner: "speaker".into(),
            name: "main".into(),
            held: vec![
                held("audio", "power", json!("standby"), json!("on")),
                held(BUS, "source", json!("tv"), json!("board")),
            ],
            tv_was_on: Some(false),
            restore_due: None,
            peer_owner: true,
            restoring: false,
            last_cmd: vec![
                ("audio".into(), Instant::now() - last_cmd_ago),
                (BUS.into(), Instant::now() - last_cmd_ago),
            ],
            owner_offline_since: None,
        });
        app
    }

    fn ev(device: &str, kind: &str, value: Value, origin: &str) -> crate::mqtt::peerlink::Event {
        crate::cec::catalog::event(device, kind, value, origin)
    }

    fn taken(app: &App) -> Vec<String> {
        let sessions = app.sessions.lock().unwrap();
        sessions.list[0].held.iter().filter(|h| h.taken_over).map(|h| h.field.clone()).collect()
    }

    #[test]
    fn side_effects_in_the_settle_window_are_not_a_takeover() {
        let app = app_with_session(Duration::from_secs(1));
        assert!(takeover(&app, &ev(BUS, "source", json!("tv"), "cec")).is_empty());
        assert!(taken(&app).is_empty());
    }

    #[test]
    fn another_source_after_the_window_is_a_takeover() {
        let app = app_with_session(Duration::from_secs(60));
        assert!(takeover(&app, &ev(BUS, "source", json!("board"), "cec")).is_empty()); // same value
        assert_eq!(takeover(&app, &ev(BUS, "source", json!("tv"), "cec")).len(), 1);
        assert_eq!(taken(&app), ["source"]);
        assert!(app.sessions.lock().unwrap().take_json().is_some());
    }

    #[test]
    fn the_owner_never_takes_over_its_own_session() {
        let app = app_with_session(Duration::from_secs(60));
        assert!(takeover(&app, &ev("audio", "power", json!("standby"), "speaker")).is_empty());
    }

    #[test]
    fn standby_by_someone_else_takes_the_whole_device() {
        let app = app_with_session(Duration::from_secs(60));
        takeover(&app, &ev("audio", "power", json!("standby"), "homeassistant"));
        assert_eq!(taken(&app), ["power"]);
        let target = target_for("audio", "volume", json!(30));
        assert_eq!(target.volume, Some(crate::mqtt::peerlink::Volume::Level(30)));
    }

    #[test]
    fn restore_rules() {
        let volume = held("audio", "volume", json!(30), json!(50));
        assert_eq!(skip_reason(&volume, false, Some(true), false, Some(&json!(50))), None);
        // Set again in the session to 50: a report of 50 is still the session's value.
        assert_eq!(skip_reason(&volume, false, Some(true), false, Some(&json!(40))), Some("taken_over"));
        assert_eq!(skip_reason(&volume, true, Some(true), false, None), Some("shared"));
        // Power is restored only to standby; the source only when the TV was surely on.
        let power_on = held("tv", "power", json!("on"), json!("standby"));
        assert_eq!(skip_reason(&power_on, false, Some(true), false, None), Some("stays"));
        let source = held(BUS, "source", json!("tv"), json!("board"));
        assert_eq!(skip_reason(&source, false, None, false, None), Some("tv_off"));
        assert_eq!(skip_reason(&source, false, Some(true), true, None), Some("tv_off"));
        assert_eq!(skip_reason(&source, false, Some(true), false, Some(&json!("board"))), None);
    }
}
