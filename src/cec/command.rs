//! Commands: targets to CEC messages, confirmation, replies (design 3.6 and 7.5).

use crate::cec::bus::{self, CecError};
use crate::cec::catalog::{BOARD_AUDIO, BUS};
use crate::cec::messages::{Action, Choice, Command, FieldResult, Reply, Target, Volume};
use crate::cec::port::HdmiPort;
use crate::domain::cec::msg::*;
use futures_util::future::{join_all, BoxFuture};
use futures_util::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub async fn execute(app: &Arc<HdmiPort>, cmd: Command) -> Reply {
    match cmd.action {
        Action::Rescan => {
            app.bus.rescan.notify_one();
            Reply::new(&cmd.id, None, Vec::new())
        }
        Action::LearnInput => {
            let mut results = Vec::new();
            for t in &cmd.targets {
                results.push(learn_input(app, t).await);
            }
            Reply::new(&cmd.id, None, results)
        }
        Action::Apply if cmd.session.is_none() => {
            Reply::new(&cmd.id, None, run_targets(app, &cmd, |_| async {}.boxed()).await)
        }
        Action::Apply | Action::SessionStart => crate::cec::session::start(app, &cmd).await,
        Action::SessionEnd => crate::cec::session::end(app, &cmd).await,
    }
}

/// Run the targets in order. `before` runs before each target (sessions save the current
/// values there).
pub async fn run_targets<'a>(
    app: &Arc<HdmiPort>,
    cmd: &'a Command,
    mut before: impl FnMut(&'a Target) -> BoxFuture<'a, ()>,
) -> Vec<FieldResult> {
    let timeout = Duration::from_millis(cmd.timeout_ms.unwrap_or(5000).clamp(500, 60_000));
    let mut results = Vec::new();
    let mut confirms = Vec::new();
    let mut failed = false;
    for t in &cmd.targets {
        if failed && cmd.stop_on_error {
            for (field, _) in t.fields() {
                results.push(FieldResult::error(&t.device, field, "skipped", "An earlier target failed"));
            }
            continue;
        }
        before(t).await;
        let (r, c) = apply_target(app, t, &cmd.from, timeout).await;
        failed |= r.iter().any(|r| !r.ok);
        let first = results.len();
        results.extend(r);
        confirms.extend(c.into_iter().map(|(i, f)| (first + i, f)));
    }
    let (index, futures): (Vec<usize>, Vec<_>) = confirms.into_iter().unzip();
    for (i, confirmed) in index.into_iter().zip(join_all(futures).await) {
        results[i].confirmed = confirmed;
    }
    results
}

type Confirm = BoxFuture<'static, bool>;

/// Apply the fields of one target in their fixed order. Commands to one device run one at a
/// time. Returns the results and the confirmations still running (by result index).
pub async fn apply_target(
    app: &Arc<HdmiPort>,
    t: &Target,
    origin: &str,
    timeout: Duration,
) -> (Vec<FieldResult>, Vec<(usize, Confirm)>) {
    // No lock for a device that does not exist: names from MQTT must not grow the lock map.
    let known = t.device == crate::cec::catalog::BUS || app.model.lock().unwrap().devices.contains_key(&t.device);
    if !known {
        let message = format!("No device \"{}\"", t.device);
        let results = t.fields().into_iter().map(|(f, _)| FieldResult::error(&t.device, f, "unknown_device", &message));
        return (results.collect(), Vec::new());
    }
    // Before waiting for the device: a newer level stops the steps toward an older one.
    let generation = matches!(t.volume, Some(Volume::Level(_)))
        .then(|| app.model.lock().unwrap().next_volume_generation(&t.device))
        .unwrap_or(0);
    let lock = app.device_lock(&t.device);
    let _guard = lock.lock().await;
    let mut results = Vec::new();
    let mut confirms = Vec::new();
    for (field, value) in t.fields() {
        match apply_with_retry(app, &t.device, field, &value, origin, timeout, generation).await {
            Ok((value, Some(mut confirm))) if field == "power" && value == json!("on") => {
                // Devices ignore most commands while they start: wait for "on" or the settle
                // time before the next field; the confirmation keeps running after that.
                let settle = Duration::from_millis(quirk(app, &t.device).power_settle_ms);
                tokio::select! {
                    confirmed = &mut confirm => results.push(FieldResult::ok(&t.device, field, value, confirmed)),
                    _ = tokio::time::sleep(settle) => {
                        confirms.push((results.len(), confirm));
                        results.push(FieldResult::ok(&t.device, field, value, false));
                    }
                }
            }
            Ok((value, confirm)) => {
                if let Some(c) = confirm {
                    confirms.push((results.len(), c));
                }
                // Keys cannot be read back; they count as done once acknowledged.
                results.push(FieldResult::ok(&t.device, field, value, field == "key"));
            }
            Err((code, message)) => {
                results.push(FieldResult::error(&t.device, field, code, message));
                break;
            }
        }
    }
    (results, confirms)
}

type FieldError = (&'static str, String);

/// Fields that may be sent again without changing the result (design 3.6): not toggles,
/// steps or keys.
fn safe_to_repeat(field: &str, value: &Value) -> bool {
    match field {
        "power" => value != &json!("toggle"),
        "source" | "audio_input" | "system_audio" => true,
        "volume" => value.is_number(),
        _ => false,
    }
}

/// Up to 2 retries of safe fields when the bus did not acknowledge.
async fn apply_with_retry(
    app: &Arc<HdmiPort>,
    device: &str,
    field: &str,
    value: &Value,
    origin: &str,
    timeout: Duration,
    generation: u64,
) -> Result<(Value, Option<Confirm>), FieldError> {
    let mut attempt = 0;
    loop {
        let result = apply_field(app, device, field, value, origin, timeout, generation).await;
        let transient = matches!(&result, Err(("nack" | "busy", _)));
        if !transient || attempt == 2 || !safe_to_repeat(field, value) {
            return result;
        }
        attempt += 1;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

fn cec_err(e: CecError) -> FieldError {
    (e.code(), e.message())
}

fn invalid(msg: impl Into<String>) -> FieldError {
    ("invalid", msg.into())
}

fn quirk(app: &HdmiPort, device: &str) -> crate::domain::cec::quirks::Quirk {
    let vendor = app.model.lock().unwrap().devices.get(device).and_then(|d| d.vendor);
    crate::domain::cec::quirks::for_vendor(vendor, &app.port().quirks)
}

/// Logical address of an online device.
fn la_of(app: &HdmiPort, device: &str) -> Result<u8, FieldError> {
    let model = app.model.lock().unwrap();
    let dev = model.devices.get(device).ok_or(("unknown_device", format!("No device \"{device}\"")))?;
    match dev.live.la {
        Some(la) if dev.live.online => Ok(la),
        _ => Err(("offline", format!("{} does not answer", dev.name()))),
    }
}

fn has(app: &HdmiPort, device: &str, field: &str) -> bool {
    if device == BUS {
        return field == "source";
    }
    let model = app.model.lock().unwrap();
    let Some(c) = model.devices.get(device).map(|d| &d.caps) else { return false };
    match field {
        "power" => c.power.is_some(),
        "system_audio" => c.system_audio.is_some(),
        "volume" => c.volume.is_some(),
        "key" => c.key.is_some() || device == "audio",
        "audio_input" => device == "audio",
        _ => false,
    }
}

/// Apply one field. Returns the value set and, when it can be read back, a confirmation.
async fn apply_field(
    app: &Arc<HdmiPort>,
    device: &str,
    field: &str,
    value: &Value,
    origin: &str,
    timeout: Duration,
    generation: u64,
) -> Result<(Value, Option<Confirm>), FieldError> {
    if !app.model.lock().unwrap().devices.contains_key(device) && device != BUS {
        return Err(("unknown_device", format!("No device \"{device}\"")));
    }
    if !has(app, device, field) {
        return Err(("unsupported", format!("{device} has no {field}")));
    }
    let text = value.as_str().unwrap_or_default();
    let settle = app.port().settle_secs;
    match field {
        "power" => {
            let la = la_of(app, device)?;
            let current = app.model.lock().unwrap().value(device, "power");
            let target = match text {
                "toggle" if current == Some(json!("on")) => "standby",
                "toggle" | "on" => "on",
                "standby" => "standby",
                _ => return Err(invalid("power is on, standby or toggle")),
            };
            app.model.lock().unwrap().expect(device, "power", json!(target), origin, settle);
            if target == "on" {
                power_on(app, la).await.map_err(cec_err)?;
            } else {
                standby(app, device, la).await.map_err(cec_err)?;
            }
            let confirm = confirm_power(app.clone(), device.to_string(), la, target, timeout);
            Ok((json!(target), Some(confirm)))
        }
        "source" => {
            let phys = app
                .model
                .lock()
                .unwrap()
                .source_phys(text)
                .ok_or_else(|| invalid(format!("unknown source \"{text}\"")))?;
            app.model.lock().unwrap().expect(BUS, "source", json!(text), origin, settle);
            set_source(app, text, phys).await.map_err(cec_err)?;
            let confirm = (text != "board").then(|| confirm_source(app.clone(), text.to_string(), phys, timeout));
            Ok((json!(text), confirm))
        }
        "audio_input" => {
            let la = la_of(app, device)?;
            let n = text
                .strip_prefix("input:")
                .and_then(|n| n.parse::<u8>().ok())
                .ok_or_else(|| invalid("audio_input is input:<n>"))?;
            bus::key(app, la, UC_SELECT_AUDIO_INPUT_FUNCTION, Some(n)).await.map_err(cec_err)?;
            let events = {
                let mut model = app.model.lock().unwrap();
                model.expect(device, "audio_input", json!(text), origin, settle);
                model.set_audio_input(device, text)
            };
            app.emit(events);
            Ok((json!(text), None))
        }
        "system_audio" => {
            let la = la_of(app, device)?;
            let on = match text {
                "on" => true,
                "off" => false,
                _ => return Err(invalid("system_audio is on or off")),
            };
            app.model.lock().unwrap().expect(device, "system_audio", json!(text), origin, settle);
            system_audio(app, la, on).await.map_err(cec_err)?;
            let confirm = confirm_system_audio(app.clone(), la, on, timeout);
            Ok((json!(text), Some(confirm)))
        }
        "volume" if device == BOARD_AUDIO => board_volume(app, value).map(|v| (v, None)),
        "volume" => {
            let la = la_of(app, device)?;
            let volume: Volume = serde_json::from_value(value.clone()).map_err(|_| invalid("bad volume"))?;
            let level = match volume {
                Volume::Level(l) => Some(l.min(100)),
                Volume::Step(_) => None,
            };
            if let Some(l) = level {
                app.model.lock().unwrap().expect(device, "volume", json!(l), origin, settle);
            }
            set_volume(app, device, la, &volume, generation).await.map_err(cec_err)?;
            let confirm = confirm_volume(app.clone(), la, level, timeout);
            Ok((value.clone(), Some(confirm)))
        }
        "key" => {
            let la = la_of(app, device)?;
            let key: crate::cec::messages::Key =
                serde_json::from_value(value.clone()).map_err(|_| invalid("bad key"))?;
            let code = key_code(key.name()).ok_or_else(|| invalid(format!("unknown key \"{}\"", key.name())))?;
            let hold = match key {
                crate::cec::messages::Key::Hold { hold_ms, .. } => hold_ms.min(10_000),
                crate::cec::messages::Key::Name(_) => 0,
            };
            press(app, la, code, hold).await.map_err(cec_err)?;
            Ok((json!(key.name()), None))
        }
        _ => Err(("unsupported", "No CEC device can type text".into())),
    }
}

async fn power_on(app: &HdmiPort, la: u8) -> Result<(), CecError> {
    if la == LA_TV {
        bus::send(app, LA_TV, &[IMAGE_VIEW_ON]).await
    } else {
        bus::key(app, la, UC_POWER_ON_FUNCTION, None).await
    }
}

async fn standby(app: &Arc<HdmiPort>, device: &str, la: u8) -> Result<(), CecError> {
    let q = quirk(app, device);
    bus::send(app, la, &[STANDBY]).await?;
    if q.standby_extra_key {
        let _ = bus::key(app, la, UC_POWER_OFF_FUNCTION, None).await;
    }
    if q.rewake_guard_secs > 0 {
        tokio::spawn(rewake_guard(app.clone(), device.to_string(), la, q.rewake_guard_secs));
    }
    Ok(())
}

/// Some receivers acknowledge Standby and stay on, but obey the "Power Off Function" key, the
/// counterpart of the key that turns them on. TVs get it only by quirk.
fn retry_with_power_off_key(la: u8, extra_key: bool) -> bool {
    la != LA_TV || extra_key
}

/// LG TVs turn themselves back on a few seconds after standby: send standby once more.
async fn rewake_guard(app: Arc<HdmiPort>, device: String, la: u8, secs: u64) {
    let mut events = app.events.subscribe();
    let until = tokio::time::Instant::now() + Duration::from_secs(secs);
    while let Ok(Ok(e)) = tokio::time::timeout_at(until, events.recv()).await {
        if e.device.as_deref() == Some(&device) && e.kind == "power" && e.value == Some(json!("on")) {
            log::info!("{device} woke up again after standby: sending standby once more (quirk)");
            let _ = bus::send(&app, la, &[STANDBY]).await;
            return;
        }
    }
}

async fn set_source(app: &HdmiPort, id: &str, phys: u16) -> Result<(), CecError> {
    let [hi, lo] = phys.to_be_bytes();
    if id == "board" {
        bus::send(app, LA_BROADCAST, &[ACTIVE_SOURCE, hi, lo]).await?;
        // Our own broadcast is not received back: update the model as if it were.
        let events = app.model.lock().unwrap().set_own_source();
        app.emit(events);
        Ok(())
    } else {
        bus::send(app, LA_BROADCAST, &[SET_STREAM_PATH, hi, lo]).await
    }
}

/// System Audio Mode Request with the board's address (the current source only when the
/// board has none), so the receiver turns on and plays the board without waking the TV
/// (design 8.5).
async fn system_audio(app: &HdmiPort, la: u8, on: bool) -> Result<(), CecError> {
    let data = if on {
        let phys = {
            let m = app.model.lock().unwrap();
            Some(m.own_phys).filter(|&p| p != crate::cec::catalog::PHYS_INVALID).or(m.source).unwrap_or(0)
        };
        let [hi, lo] = phys.to_be_bytes();
        vec![SYSTEM_AUDIO_MODE_REQUEST, hi, lo]
    } else {
        vec![SYSTEM_AUDIO_MODE_REQUEST]
    };
    bus::send(app, la, &data).await
}

async fn press(app: &HdmiPort, la: u8, code: u8, hold_ms: u64) -> Result<(), CecError> {
    let end = Instant::now() + Duration::from_millis(hold_ms);
    loop {
        bus::send(app, la, &[USER_CONTROL_PRESSED, code]).await?;
        if Instant::now() >= end {
            break;
        }
        tokio::time::sleep(Duration::from_millis(400).min(end - Instant::now())).await;
    }
    bus::send(app, la, &[USER_CONTROL_RELEASED]).await
}

async fn audio_status(app: &HdmiPort, la: u8) -> Option<(u8, bool)> {
    let m = bus::request(app, la, &[GIVE_AUDIO_STATUS], REPORT_AUDIO_STATUS).await.ok()?;
    let s = *m.params().first()?;
    Some((s & 0x7f, s & 0x80 != 0)).filter(|(v, _)| *v <= 100)
}

/// A level becomes Set Audio Volume Level when the receiver supports it, else up/down steps
/// at most 4 per second. A newer level for the same device stops the steps toward an older
/// one (`generation`).
async fn set_volume(app: &HdmiPort, device: &str, la: u8, volume: &Volume, generation: u64) -> Result<(), CecError> {
    let code = match volume {
        Volume::Step(s) if s == "up" => 0x41,
        Volume::Step(s) if s == "down" => 0x42,
        Volume::Step(s) if s == "mute" || s == "unmute" => {
            // The key toggles: without the current state it could do the opposite.
            let (_, muted) = audio_status(app, la).await.ok_or(CecError::NoResponse)?;
            if muted == (s == "mute") {
                return Ok(());
            }
            0x43
        }
        Volume::Step(_) => return Err(CecError::Io("volume is a level, up, down, mute or unmute".into())),
        Volume::Level(level) => {
            let level = (*level).min(100);
            let absolute = app
                .model
                .lock()
                .unwrap()
                .devices
                .get(device)
                .and_then(|d| d.caps.volume.as_ref())
                .is_some_and(|v| v.absolute);
            if absolute {
                return bus::send(app, la, &[SET_AUDIO_VOLUME_LEVEL, level]).await;
            }
            let mut last: Option<(u8, bool)> = None;
            for _ in 0..100 {
                let Some((now, _)) = audio_status(app, la).await else { break };
                let up = now < level;
                // Reached, overshot (the direction flipped), stuck, or a newer level came.
                let stuck = last.is_some_and(|(prev, prev_up)| prev == now || prev_up != up);
                if now.abs_diff(level) <= 1
                    || stuck
                    || app.model.lock().unwrap().volume_generation(device) != generation
                {
                    break;
                }
                bus::key(app, la, if up { 0x41 } else { 0x42 }, None).await?;
                last = Some((now, up));
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            return Ok(());
        }
    };
    bus::key(app, la, code, None).await
}

/// The virtual audio system's volume is set by a consumer and reported to the TV.
fn board_volume(app: &Arc<HdmiPort>, value: &Value) -> Result<Value, FieldError> {
    let (events, status) = {
        let mut model = app.model.lock().unwrap();
        let live = &model.devices.get(BOARD_AUDIO).ok_or(("unknown_device", "No virtual audio system".into()))?.live;
        let (mut level, mut muted) = (live.volume.unwrap_or(50), live.muted.unwrap_or(false));
        match value {
            Value::Number(n) => {
                level = n.as_f64().ok_or_else(|| invalid("bad volume"))?.clamp(0.0, 100.0).round() as u8
            }
            Value::String(s) if s == "up" => level = (level + 2).min(100),
            Value::String(s) if s == "down" => level = level.saturating_sub(2),
            Value::String(s) if s == "mute" => muted = true,
            Value::String(s) if s == "unmute" => muted = false,
            _ => return Err(invalid("bad volume")),
        }
        let status = level | if muted { 0x80 } else { 0 };
        (model.set_volume(BOARD_AUDIO, status), status)
    };
    app.emit(events);
    let app = app.clone();
    tokio::spawn(async move {
        let _ = app.bus.send_as(LA_AUDIO_SYSTEM, LA_TV, &[REPORT_AUDIO_STATUS, status], 150).await;
    });
    Ok(value.clone())
}

// ---------------------------------------------------------------- confirmation

type Resend = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// Ask every second until `check` is true or the time is up. When the value has not
/// arrived after 2 s, `resend` sends the command once more (design 3.6).
fn poll_until<F>(timeout: Duration, mut check: F, resend: Option<Resend>) -> Confirm
where
    F: FnMut() -> BoxFuture<'static, bool> + Send + 'static,
{
    async move {
        let start = Instant::now();
        let mut resend = resend;
        while start.elapsed() < timeout {
            if check().await {
                return true;
            }
            if start.elapsed() >= Duration::from_secs(2) {
                if let Some(r) = resend.take() {
                    r().await;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        false
    }
    .boxed()
}

fn confirm_power(app: Arc<HdmiPort>, device: String, la: u8, target: &'static str, timeout: Duration) -> Confirm {
    let q = quirk(&app, &device);
    let resend_system_audio = device == "tv" && q.resend_system_audio_after_tv_on;
    let extra_key = q.standby_extra_key;
    async move {
        let resend: Resend = {
            let app = app.clone();
            Box::new(move || {
                async move {
                    if target == "on" {
                        let _ = power_on(&app, la).await;
                        return;
                    }
                    let _ = bus::send(&app, la, &[STANDBY]).await;
                    if retry_with_power_off_key(la, extra_key) {
                        let _ = bus::key(&app, la, UC_POWER_OFF_FUNCTION, None).await;
                    }
                }
                .boxed()
            })
        };
        let check = {
            let app = app.clone();
            move || {
                let app = app.clone();
                async move {
                    let m = bus::request(&app, la, &[GIVE_DEVICE_POWER_STATUS], REPORT_POWER_STATUS).await;
                    m.ok().and_then(|m| m.params().first().copied()).map(power_name) == Some(target)
                }
                .boxed()
            }
        };
        let ok = poll_until(timeout, check, Some(resend)).await;
        if ok && target == "on" && resend_system_audio {
            // Samsung moves the sound to its own speakers after a CEC power on.
            let audio = app.model.lock().unwrap().la_of("audio");
            if let Some(la) = audio {
                let _ = system_audio(&app, la, true).await;
            }
        }
        ok
    }
    .boxed()
}

fn confirm_source(app: Arc<HdmiPort>, id: String, phys: u16, timeout: Duration) -> Confirm {
    let resend: Resend = {
        let (app, id) = (app.clone(), id.clone());
        Box::new(move || {
            async move {
                let _ = set_source(&app, &id, phys).await;
            }
            .boxed()
        })
    };
    let check = move || {
        let (app, id) = (app.clone(), id.clone());
        async move {
            if app.model.lock().unwrap().value(BUS, "source") == Some(json!(id)) {
                return true;
            }
            let _ = bus::request(&app, LA_BROADCAST, &[REQUEST_ACTIVE_SOURCE], ACTIVE_SOURCE).await;
            app.model.lock().unwrap().value(BUS, "source") == Some(json!(id))
        }
        .boxed()
    };
    poll_until(timeout, check, Some(resend))
}

fn confirm_system_audio(app: Arc<HdmiPort>, la: u8, on: bool, timeout: Duration) -> Confirm {
    let resend: Resend = {
        let app = app.clone();
        Box::new(move || {
            async move {
                let _ = system_audio(&app, la, on).await;
            }
            .boxed()
        })
    };
    let check = move || {
        let app = app.clone();
        async move {
            let m = bus::request(&app, la, &[GIVE_SYSTEM_AUDIO_MODE_STATUS], SYSTEM_AUDIO_MODE_STATUS).await;
            m.ok().and_then(|m| m.params().first().copied()) == Some(u8::from(on))
        }
        .boxed()
    };
    poll_until(timeout, check, Some(resend))
}

/// Confirmed when the receiver reports the level (within one step); for steps, any report.
fn confirm_volume(app: Arc<HdmiPort>, la: u8, level: Option<u8>, timeout: Duration) -> Confirm {
    let check = move || {
        let app = app.clone();
        async move {
            match (audio_status(&app, la).await, level) {
                (Some((now, _)), Some(want)) => now.abs_diff(want) <= 1,
                (Some(_), None) => true,
                (None, _) => false,
            }
        }
        .boxed()
    };
    poll_until(timeout, check, None)
}

// ---------------------------------------------------------------- reading

/// Read the current value of a restorable field from the device (sessions, design 3.7).
pub async fn read_value(app: &HdmiPort, device: &str, field: &str) -> Option<Value> {
    let la = if device == BUS || device == BOARD_AUDIO { None } else { la_of(app, device).ok() };
    match (field, la) {
        ("power", Some(la)) => bus::request(app, la, &[GIVE_DEVICE_POWER_STATUS], REPORT_POWER_STATUS)
            .await
            .ok()
            .and_then(|m| m.params().first().map(|&s| json!(power_name(s)))),
        ("source", _) => {
            // The board does not receive its own answer: when it is the source, it knows.
            if !app.model.lock().unwrap().board_active {
                let _ = bus::request(app, LA_BROADCAST, &[REQUEST_ACTIVE_SOURCE], ACTIVE_SOURCE).await;
            }
            app.model.lock().unwrap().value(BUS, "source")
        }
        ("system_audio", Some(la)) => bus::request(app, la, &[GIVE_SYSTEM_AUDIO_MODE_STATUS], SYSTEM_AUDIO_MODE_STATUS)
            .await
            .ok()
            .and_then(|m| m.params().first().map(|&s| json!(if s == 1 { "on" } else { "off" }))),
        ("volume", Some(la)) => audio_status(app, la).await.map(|(v, _)| json!(v)),
        _ => app.model.lock().unwrap().value(device, field),
    }
}

/// `learn_input`: with `audio_input` set, store that input under the name; else store the
/// current active source.
async fn learn_input(app: &HdmiPort, t: &Target) -> FieldResult {
    let name = t.name.clone().unwrap_or_else(|| "Learned input".into());
    if let Some(input) = &t.audio_input {
        if !input.starts_with("input:") {
            return FieldResult::error(&t.device, "audio_input", "invalid", "audio_input is input:<n>");
        }
        app.model.lock().unwrap().set_learned(true, Choice { id: input.clone(), name });
        app.emit(Vec::new());
        return FieldResult::ok(&t.device, "audio_input", json!(input), true);
    }
    if app.model.lock().unwrap().board_active {
        let message = "The board itself is the active source: select the HDMI input to learn first";
        return FieldResult::error(BUS, "source", "invalid", message);
    }
    match bus::request(app, LA_BROADCAST, &[REQUEST_ACTIVE_SOURCE], ACTIVE_SOURCE).await {
        Ok(m) => {
            let Some(phys) = phys_param(m.params()) else {
                return FieldResult::error(BUS, "source", "invalid", "Bad Active Source answer");
            };
            let id = format!("hdmi:{}", phys_to_string(phys));
            app.model.lock().unwrap().set_learned(false, Choice { id: id.clone(), name });
            app.emit(Vec::new());
            FieldResult::ok(BUS, "source", json!(id), true)
        }
        Err(e) => FieldResult::error(
            BUS,
            "source",
            "no_response",
            format!("{}. No HDMI device is active: an analog input can be learned as audio_input.", e.message()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standby_retry_uses_the_power_off_key_for_receivers() {
        assert!(retry_with_power_off_key(LA_AUDIO_SYSTEM, false));
        assert!(!retry_with_power_off_key(LA_TV, false));
        assert!(retry_with_power_off_key(LA_TV, true));
    }
}
