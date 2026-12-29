//! The CEC bus: sending with acknowledgement, requests with replies, the reader task, the
//! board's own answers as a playback device (and virtual audio system), polling and probing.
//!
//! The reader never waits on anyone: it completes waiters and hands work to new tasks, so a
//! request (which needs the reader for its reply) can never wait on itself.

use crate::cec::catalog::{Found, Model, BOARD_AUDIO, PHYS_INVALID};
use crate::cec::device::CecDevice;
use crate::cec::port::{HdmiPort, Level, Problem};
use crate::cec::sys::{self, AdapterEvent, Msg};
use crate::domain::cec::msg::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Notify};

#[derive(Debug, Clone, PartialEq)]
pub enum CecError {
    Offline,
    Nack,
    NoResponse,
    FeatureAbort(u8),
    Io(String),
}

impl CecError {
    /// Error code in replies (design 3.6).
    pub fn code(&self) -> &'static str {
        match self {
            CecError::Offline => "offline",
            CecError::Nack => "nack",
            CecError::NoResponse => "no_response",
            CecError::FeatureAbort(_) => "feature_abort",
            CecError::Io(_) => "busy",
        }
    }

    pub fn message(&self) -> String {
        match self {
            CecError::Offline => "The CEC adapter is not ready".into(),
            CecError::Nack => "The device did not acknowledge".into(),
            CecError::NoResponse => "The device did not answer".into(),
            CecError::FeatureAbort(r) => format!("The device refused the command (reason {r})"),
            CecError::Io(e) => e.clone(),
        }
    }
}

struct Waiter {
    from: Option<u8>,
    opcode: u8,
    asked: u8,
    tx: oneshot::Sender<Msg>,
}

#[derive(Default)]
pub struct Bus {
    adapter: Mutex<Option<Arc<dyn CecDevice>>>,
    /// Serializes transmits; holds the last send time per destination.
    tx_lock: tokio::sync::Mutex<HashMap<u8, Instant>>,
    pending: Mutex<HashMap<u32, oneshot::Sender<u8>>>,
    waiters: Mutex<Vec<Waiter>>,
    own_la: AtomicU8,
    probing: Mutex<HashSet<u8>>,
    pub rescan: Notify,
    caps: AtomicU8,
    /// The monitor-mode reader runs once, across adapter reopens.
    monitor_started: std::sync::atomic::AtomicBool,
    /// The addresses were logged once at info level; later changes at debug level.
    addresses_logged: std::sync::atomic::AtomicBool,
    /// Last rescan caused by an address change.
    address_scan: Mutex<Option<Instant>>,
}

const CAPS_NEEDS_HPD: u8 = 1;
const CAPS_PHYS_ADDR: u8 = 2;

impl Bus {
    pub fn is_up(&self) -> bool {
        self.adapter.lock().unwrap().is_some()
    }

    pub fn own_la(&self) -> u8 {
        self.own_la.load(Ordering::Relaxed)
    }

    fn adapter(&self) -> Result<Arc<dyn CecDevice>, CecError> {
        self.adapter.lock().unwrap().clone().ok_or(CecError::Offline)
    }

    /// Send one frame and wait for the acknowledgement. `gap_ms`: minimum time since the
    /// previous frame to the same destination (vendor quirk).
    pub async fn send_as(&self, from: u8, to: u8, data: &[u8], gap_ms: u64) -> Result<(), CecError> {
        let adapter = self.adapter()?;
        let (seq, status_rx) = loop {
            let mut last = self.tx_lock.lock().await;
            // Wait for the gap without the lock: frames to other devices go meanwhile.
            if let Some(wait) = last.get(&to).and_then(|t| Duration::from_millis(gap_ms).checked_sub(t.elapsed())) {
                drop(last);
                tokio::time::sleep(wait).await;
                continue;
            }
            let seq = adapter.transmit(from, to, data).map_err(|e| CecError::Io(e.to_string()))?;
            // No await between transmit and insert: the reader cannot see the result first.
            let (tx, rx) = oneshot::channel();
            self.pending.lock().unwrap().insert(seq, tx);
            last.insert(to, Instant::now());
            break (seq, rx);
        };
        // Removed however this ends: result lost (adapter reopened), or the caller gave up.
        let _pending = OnDrop(|| {
            self.pending.lock().unwrap().remove(&seq);
        });
        let result = tokio::time::timeout(Duration::from_secs(3), status_rx).await;
        match result {
            Ok(Ok(status)) if status & sys::TX_OK != 0 => Ok(()),
            Ok(Ok(status)) if status & sys::TX_NACK != 0 => Err(CecError::Nack),
            Ok(Ok(status)) => Err(CecError::Io(format!("transmit failed (status {status:#x})"))),
            _ => Err(CecError::Io("no transmit result".into())),
        }
    }

    /// Send and wait for a reply with `reply` (or a Feature Abort of the request).
    pub async fn request_as(
        &self,
        from: u8,
        to: u8,
        data: &[u8],
        reply: u8,
        gap_ms: u64,
        timeout: Duration,
    ) -> Result<Msg, CecError> {
        let (tx, rx) = oneshot::channel();
        let asked = data.first().copied().unwrap_or(0);
        let reply_from = (to != LA_BROADCAST).then_some(to);
        self.waiters.lock().unwrap().push(Waiter { from: reply_from, opcode: reply, asked, tx });
        // Closed waiters (this one, once `rx` is dropped) go however this ends.
        let _waiters = OnDrop(|| self.waiters.lock().unwrap().retain(|w| !w.tx.is_closed()));
        self.send_as(from, to, data, gap_ms).await?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(m)) if m.opcode() == Some(FEATURE_ABORT) => {
                Err(CecError::FeatureAbort(m.params().get(1).copied().unwrap_or(0)))
            }
            Ok(Ok(m)) => Ok(m),
            _ => Err(CecError::NoResponse),
        }
    }

    /// Hand a received message to whoever waits for it. True for transmit results.
    fn complete(&self, m: &Msg) -> bool {
        if m.is_tx_result() {
            if let Some(tx) = self.pending.lock().unwrap().remove(&m.sequence) {
                let _ = tx.send(m.tx_status);
            }
            return true;
        }
        let Some(op) = m.opcode() else { return false };
        let abort_of = (op == FEATURE_ABORT).then(|| m.params().first().copied()).flatten();
        let mut waiters = self.waiters.lock().unwrap();
        let matches =
            |w: &Waiter| w.from.is_none_or(|f| f == m.initiator()) && (w.opcode == op || abort_of == Some(w.asked));
        while let Some(i) = waiters.iter().position(matches) {
            let _ = waiters.swap_remove(i).tx.send(*m);
        }
        false
    }
}

/// Runs a closure when dropped: clean-up that also happens when a future is cancelled.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

// ---------------------------------------------------------------- sending helpers

fn gap_for(app: &HdmiPort, la: u8) -> u64 {
    let port = app.port();
    let model = app.model.lock().unwrap();
    let vendor = model.id_of(la).and_then(|id| model.devices.get(&id).and_then(|d| d.vendor));
    crate::domain::cec::quirks::for_vendor(vendor, &port.quirks).min_gap_ms
}

pub async fn send(app: &HdmiPort, to: u8, data: &[u8]) -> Result<(), CecError> {
    app.bus.send_as(app.bus.own_la(), to, data, gap_for(app, to)).await
}

pub async fn request(app: &HdmiPort, to: u8, data: &[u8], reply: u8) -> Result<Msg, CecError> {
    app.bus.request_as(app.bus.own_la(), to, data, reply, gap_for(app, to), Duration::from_secs(1)).await
}

/// Press and release a remote key on a device.
pub async fn key(app: &HdmiPort, to: u8, code: u8, operand: Option<u8>) -> Result<(), CecError> {
    let mut press = vec![USER_CONTROL_PRESSED, code];
    press.extend(operand);
    send(app, to, &press).await?;
    send(app, to, &[USER_CONTROL_RELEASED]).await
}

// ---------------------------------------------------------------- tasks

/// Give up the logical addresses and close the adapter (the port is stopped).
pub fn close(app: &HdmiPort) {
    if let Some(adapter) = app.bus.adapter.lock().unwrap().take() {
        let _ = adapter.claim("", &[]);
    }
    app.bus.monitor_started.store(false, Ordering::Relaxed);
    // Probes stopped half way: their addresses can be probed again.
    app.bus.probing.lock().unwrap().clear();
    app.model.lock().unwrap().own_las.clear();
}

pub async fn run(app: Arc<HdmiPort>) {
    app.spawn(poll_power(app.clone()));
    app.spawn(rescan(app.clone()));
    let mut adapters = app.discovery.get().map(|d| d.watch(&["cec"]));
    loop {
        let device = app.device.clone();
        let mut wait = Duration::from_secs(10);
        match open(&app, &device) {
            Ok(adapter) => {
                app.clear_problem("cec");
                app.clear_problem("cec_busy");
                *app.bus.adapter.lock().unwrap() = Some(adapter.clone());
                app.bus.rescan.notify_one();
                app.notify();
                if let Err(e) = read(&app, adapter.as_ref()).await {
                    log::warn!("CEC adapter {device}: {e}");
                }
                *app.bus.adapter.lock().unwrap() = None;
                app.notify();
            }
            // Another program uses the port (ADR 0005): leave it as it is and look again later.
            Err(e) if e.kind() == std::io::ErrorKind::ResourceBusy => {
                log::info!("CEC adapter {device} is used by another program: {e}");
                app.set_problem(busy_problem(app.hdmi(), &device, &e.to_string()));
                wait = BUSY_RETRY;
            }
            Err(e) => app.set_problem(
                Problem::new("cec", Level::Error, format!("Cannot open the CEC adapter {device}"), e.to_string())
                    .fix(&["# The adapter was found at start; it went away or the driver failed.", "ls -l /dev/cec*"])
                    .help("cannot-open-the-cec-adapter"),
            ),
        }
        // Look again after a while, or at once when this adapter comes back (a USB adapter
        // plugged in again).
        let name = device.trim_start_matches("/dev/");
        let back = async {
            match adapters.as_mut() {
                Some(watch) => loop {
                    let e = watch.next().await;
                    if e.change == crate::domain::discovery::Change::Found && (e.node == name || e.node.is_empty()) {
                        break;
                    }
                },
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = back => {}
        }
    }
}

fn open(app: &Arc<HdmiPort>, device: &str) -> std::io::Result<Arc<dyn CecDevice>> {
    let cfg = app.cfg();
    let port = app.port();
    let adapter = app.devices.open(device)?;
    let caps = adapter.caps()?;
    let mut flags = 0;
    if caps.capabilities & sys::CAP_NEEDS_HPD != 0 {
        flags |= CAPS_NEEDS_HPD;
    }
    if caps.capabilities & sys::CAP_PHYS_ADDR != 0 {
        flags |= CAPS_PHYS_ADDR;
    }
    app.bus.caps.store(flags, Ordering::Relaxed);
    log::info!("CEC adapter {device}: driver {}", caps.driver());
    // Addresses another program set stay as they are: claiming would clear them.
    if let Some(other) = held_by_other(&adapter.log_addrs()?, &cfg.tv_name()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::ResourceBusy,
            format!("its logical addresses are set as \"{other}\""),
        ));
    }
    adapter.set_mode(sys::MODE_INITIATOR | sys::MODE_EXCL_FOLLOWER).map_err(|e| {
        if e.raw_os_error() == Some(libc::EBUSY) {
            std::io::Error::new(std::io::ErrorKind::ResourceBusy, "another program follows its messages")
        } else {
            e
        }
    })?;
    let own = match port.device_type.as_str() {
        "recorder" => (sys::LOG_ADDR_TYPE_RECORD, sys::PRIM_DEV_RECORD),
        "tuner" => (sys::LOG_ADDR_TYPE_TUNER, sys::PRIM_DEV_TUNER),
        _ => (sys::LOG_ADDR_TYPE_PLAYBACK, sys::PRIM_DEV_PLAYBACK),
    };
    let mut types = vec![own];
    if port.audio_system && caps.available_log_addrs >= 2 {
        types.push((sys::LOG_ADDR_TYPE_AUDIOSYSTEM, sys::PRIM_DEV_AUDIOSYSTEM));
    } else if port.audio_system {
        log::warn!("the adapter can claim only one logical address: no virtual audio system");
    }
    // Silent start (design 7.1): only claim addresses; never announce a source.
    adapter.claim(&cfg.tv_name(), &types)?;
    if port.monitor_all {
        if caps.capabilities & sys::CAP_MONITOR_ALL == 0 {
            app.set_problem(Problem::new(
                "monitor_all",
                Level::Warning,
                "Monitor mode is not supported",
                format!("The {} driver cannot see messages between other devices.", caps.driver()),
            ));
        } else if !app.bus.monitor_started.swap(true, Ordering::Relaxed) {
            app.spawn(monitor(app.clone(), device.to_string()));
        }
    }
    Ok(adapter)
}

/// How often a port that another program uses is looked at again.
const BUSY_RETRY: Duration = Duration::from_secs(60);

/// The name another program set the adapter's logical addresses under, if it did. Addresses
/// under our own name are left from an earlier MediaDeck run that stopped without clearing them.
fn held_by_other(la: &sys::LogAddrs, ours: &str) -> Option<String> {
    if la.num_log_addrs == 0 {
        return None;
    }
    let end = la.osd_name.iter().position(|&b| b == 0).unwrap_or(la.osd_name.len());
    let name = String::from_utf8_lossy(&la.osd_name[..end]).into_owned();
    (name != ours).then(|| if name.is_empty() { "no name".into() } else { name })
}

fn busy_problem(hdmi: u32, device: &str, why: &str) -> Problem {
    Problem::new(
        "cec_busy",
        Level::Warning,
        format!("HDMI {} is used by another program", hdmi + 1),
        format!(
            "Another program on this board controls the TV on this port ({why}), for example Home Assistant's \
             HDMI-CEC integration or cec-ctl. MediaDeck leaves it alone and looks again every minute. One \
             adapter can't serve two programs: use MediaDeck's HDMI-CEC entities in Home Assistant instead, \
             or turn this port off here."
        ),
    )
    .fix_owned(vec![
        "# To give this port to MediaDeck: stop the other program (in Home Assistant, remove hdmi_cec:),".into(),
        "# then clear the addresses it left:".into(),
        format!("cec-ctl -d {device} --clear"),
    ])
    .help("hdmi-is-used-by-another-program")
}

/// Read messages and adapter events until the adapter fails.
async fn read(app: &Arc<HdmiPort>, adapter: &dyn CecDevice) -> std::io::Result<()> {
    update_addresses(app, adapter);
    loop {
        tokio::select! {
            m = adapter.receive() => on_receive(app, &m?),
            ev = adapter.event() => match ev? {
                AdapterEvent::StateChange => update_addresses(app, adapter),
                AdapterEvent::LostMsgs(n) => log::warn!("CEC: the kernel dropped {n} messages"),
            },
        }
    }
}

fn on_receive(app: &Arc<HdmiPort>, m: &Msg) {
    if app.bus.complete(m) {
        return;
    }
    log::debug!("CEC rx {:x?}", &m.msg[..(m.len as usize).min(16)]);
    let port = app.port();
    let (events, answers, mut to_probe) = {
        let mut model = app.model.lock().unwrap();
        let events = model.on_message(m, |v| crate::domain::cec::quirks::for_vendor(v, &port.quirks).power_debounce);
        let answers = answers(&model, m);
        let from = m.initiator();
        let unknown = from != LA_BROADCAST && !model.own_las.contains(&from) && model.id_of(from).is_none();
        let mut to_probe = std::mem::take(&mut model.reprobe);
        if unknown {
            to_probe.push(from);
        }
        (events, answers, to_probe)
    };
    to_probe.dedup();
    app.emit(events);
    for (from, to, data) in answers {
        let app = app.clone();
        tokio::spawn(async move {
            let gap = gap_for(&app, to);
            if let Err(e) = app.bus.send_as(from, to, &data, gap).await {
                log::debug!("CEC answer {data:x?} to {to}: {}", e.message());
            }
        });
    }
    for la in to_probe {
        tokio::spawn(probe(app.clone(), la));
    }
}

/// Opcodes that answer something or need no answer: never Feature Abort them.
const NO_ABORT: &[u8] = &[
    FEATURE_ABORT,
    USER_CONTROL_PRESSED,
    USER_CONTROL_RELEASED,
    DECK_CONTROL,
    PLAY,
    STANDBY,
    REPORT_POWER_STATUS,
    SET_OSD_NAME,
    REPORT_AUDIO_STATUS,
    SYSTEM_AUDIO_MODE_STATUS,
    SET_SYSTEM_AUDIO_MODE,
    REPORT_ARC_INITIATED,
    REPORT_ARC_TERMINATED,
    DECK_STATUS,
    MENU_STATUS,
    0x9e, // CEC Version
    REPORT_FEATURES,
];

/// The board's answers as a playback device and, when on, as the virtual audio system.
fn answers(model: &Model, m: &Msg) -> Vec<(u8, u8, Vec<u8>)> {
    let Some(op) = m.opcode() else { return Vec::new() };
    let (from, to) = (m.initiator(), m.destination());
    let me = model.own_la;
    let audio = model.own_las.contains(&LA_AUDIO_SYSTEM).then_some(LA_AUDIO_SYSTEM);
    let phys = model.own_phys.to_be_bytes();
    let mut out = Vec::new();
    // The kernel never aborts for the unregistered address, nor do we.
    let abort = |op: u8, reason: u8| (from != LA_BROADCAST).then(|| vec![FEATURE_ABORT, op, reason]);
    if to == LA_BROADCAST {
        // Without an address of its own the board cannot be the active source.
        let Some(la) = me.filter(|_| model.own_phys != PHYS_INVALID) else { return out };
        match op {
            REQUEST_ACTIVE_SOURCE if model.board_active => {
                out.push((la, LA_BROADCAST, vec![ACTIVE_SOURCE, phys[0], phys[1]]))
            }
            SET_STREAM_PATH if phys_param(m.params()) == Some(model.own_phys) => {
                out.push((la, LA_BROADCAST, vec![ACTIVE_SOURCE, phys[0], phys[1]]))
            }
            _ => {}
        }
        return out;
    }
    if Some(to) == audio {
        let board = model.devices.get(BOARD_AUDIO).map(|d| &d.live);
        let status = board.map(|l| l.volume.unwrap_or(0) | if l.muted == Some(true) { 0x80 } else { 0 }).unwrap_or(0);
        // The model already applied a System Audio Mode Request to this flag.
        let system_audio = u8::from(board.and_then(|l| l.system_audio).unwrap_or(false));
        match op {
            GIVE_AUDIO_STATUS => out.push((to, from, vec![REPORT_AUDIO_STATUS, status])),
            GIVE_SYSTEM_AUDIO_MODE_STATUS => out.push((to, from, vec![SYSTEM_AUDIO_MODE_STATUS, system_audio])),
            SYSTEM_AUDIO_MODE_REQUEST => out.push((to, LA_BROADCAST, vec![SET_SYSTEM_AUDIO_MODE, system_audio])),
            GIVE_DEVICE_POWER_STATUS => out.push((to, from, vec![REPORT_POWER_STATUS, POWER_ON])),
            // The board has no ARC: the TV keeps its own output.
            REQUEST_ARC_INITIATION | REQUEST_ARC_TERMINATION => {
                out.extend(abort(op, ABORT_REFUSED).map(|d| (to, from, d)))
            }
            _ if !NO_ABORT.contains(&op) => out.extend(abort(op, ABORT_UNRECOGNIZED).map(|d| (to, from, d))),
            _ => {}
        }
        return out;
    }
    if Some(to) != me {
        return out; // between other devices (monitor mode)
    }
    match op {
        GIVE_DEVICE_POWER_STATUS => out.push((to, from, vec![REPORT_POWER_STATUS, POWER_ON])),
        GIVE_DECK_STATUS => out.push((to, from, vec![DECK_STATUS, 0x1a])), // stop
        MENU_REQUEST => out.push((to, from, vec![MENU_STATUS, 1])),        // deactivated
        _ if !NO_ABORT.contains(&op) => out.extend(abort(op, ABORT_UNRECOGNIZED).map(|d| (to, from, d))),
        _ => {}
    }
    out
}

/// Physical and logical addresses changed (TV on or off, claim finished). Some adapters see
/// the hot-plug signal flap every few seconds: that rescans at most once a minute, logs at
/// debug level after the first time, and reports a problem only when it lasts.
fn update_addresses(app: &Arc<HdmiPort>, adapter: &dyn CecDevice) {
    let phys = adapter.phys().unwrap_or(PHYS_INVALID);
    let log_addrs = adapter.log_addrs().ok();
    let las = log_addrs.as_ref().map(|l| l.claimed()).unwrap_or_default();
    let primary = log_addrs.as_ref().and_then(|l| l.primary());
    let port = app.port();
    let caps = app.bus.caps.load(Ordering::Relaxed);
    let (substitute, was_valid, had_las) = {
        let mut model = app.model.lock().unwrap();
        let was_valid = model.own_phys != PHYS_INVALID;
        let had_las = !model.own_las.is_empty();
        // The adapter reports back an address the gateway set itself: still a substitute.
        let own_echo = model.phys_substituted && phys == model.own_phys;
        if phys != PHYS_INVALID && !own_echo {
            model.own_phys = phys;
            model.phys_substituted = false;
            if model.learned.last_phys != Some(phys) {
                model.learned.last_phys = Some(phys);
                model.catalog_dirty = true;
            }
        } else if phys == PHYS_INVALID && !model.phys_substituted {
            model.own_phys = PHYS_INVALID;
        }
        model.own_las = las.clone();
        model.own_la = primary;
        // Adapters that take a physical address from userspace: the configured one always,
        // else the last one read while the TV is off.
        let configured = parse_phys(&port.physical_address);
        let wanted = configured.filter(|&c| c != phys).or(model.learned.last_phys.filter(|_| phys == PHYS_INVALID));
        let substitute = (caps & CAPS_PHYS_ADDR != 0 && !own_echo).then_some(wanted).flatten();
        (substitute, was_valid, had_las)
    };
    if let Some(la) = primary {
        app.bus.own_la.store(la, Ordering::Relaxed);
    }
    if primary == Some(LA_BROADCAST) {
        app.set_problem(Problem::new(
            "claim",
            Level::Warning,
            "No free logical address",
            "Every address for this device type is taken, so the board is \"unregistered\": many devices ignore it. Change \"Shows up on the TV as\" in Settings.",
        ));
    } else if primary.is_some() {
        app.clear_problem("claim");
    }
    if let Some(p) = substitute {
        match adapter.set_phys(p) {
            Ok(()) => {
                let mut model = app.model.lock().unwrap();
                model.own_phys = p;
                model.phys_substituted = true;
                log::info!("using the physical address {}", phys_to_string(p));
            }
            Err(e) => log::debug!("cannot set the physical address: {e}"),
        }
    }
    let valid = app.model.lock().unwrap().own_phys != PHYS_INVALID;
    if !valid && caps & CAPS_NEEDS_HPD != 0 {
        // Only if it lasts: a flapping signal must not log a problem every few seconds.
        let app = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(HPD_GRACE).await;
            if app.model.lock().unwrap().own_phys == PHYS_INVALID {
                app.set_problem(hpd_problem());
            }
        });
    } else {
        app.clear_problem("hpd");
    }
    let text = format!(
        "CEC addresses: physical {}, logical {las:?}",
        if valid { phys_to_string(phys) } else { "none".into() }
    );
    if app.bus.addresses_logged.swap(true, Ordering::Relaxed) {
        log::debug!("{text}");
    } else {
        log::info!("{text}");
    }
    // The claim finishes after `claim()` returns: scan once the board has an address.
    if (valid && !was_valid) || (!las.is_empty() && !had_las) {
        let mut last = app.bus.address_scan.lock().unwrap();
        if last.is_none_or(|t| t.elapsed() >= ADDRESS_RESCAN_GAP) {
            *last = Some(Instant::now());
            app.bus.rescan.notify_one();
        }
    }
    app.notify();
}

const HPD_GRACE: Duration = Duration::from_secs(10);
/// Rescans caused by address changes, at most this often.
const ADDRESS_RESCAN_GAP: Duration = Duration::from_secs(60);

fn hpd_problem() -> Problem {
    Problem::new(
        "hpd",
        Level::Info,
        "Nothing connected, or the TV is off",
        "This adapter needs the HDMI hot-plug signal. Commands such as \"TV on\" fail until it is back.",
    )
    .fix(&[
        "# Raspberry Pi (KMS): add to /boot/firmware/cmdline.txt: video=HDMI-A-1:D",
        "# older firmware: hdmi_force_hotplug=1 in config.txt",
    ])
    .help("nothing-connected-or-the-tv-is-off")
}

/// Poll every logical address: find new devices, notice gone ones. At start, every 10
/// minutes and when asked.
async fn rescan(app: Arc<HdmiPort>) {
    loop {
        tokio::select! {
            _ = app.bus.rescan.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(600)) => {}
        }
        if !app.bus.is_up() || app.model.lock().unwrap().own_las.is_empty() {
            continue; // scanned again when the claim finishes
        }
        for la in 0..LA_BROADCAST {
            if app.model.lock().unwrap().own_las.contains(&la) {
                continue;
            }
            match send(&app, la, &[]).await {
                Ok(()) => {
                    let seen = app.model.lock().unwrap().seen(la);
                    match seen {
                        Some(event) => app.emit(event.into_iter().collect()),
                        None => probe(app.clone(), la).await,
                    }
                }
                Err(CecError::Nack) => {
                    let event = app.model.lock().unwrap().missed(la);
                    app.emit(event.into_iter().collect());
                }
                Err(_) => {}
            }
        }
    }
}

/// Ask the power of `cec.power_poll` devices, and a receiver's volume and mute. A device that
/// does not answer is asked for its power only every fifth round until it answers (design 7.2).
async fn poll_power(app: Arc<HdmiPort>) {
    let mut round = 0u64;
    loop {
        round = round.wrapping_add(1);
        let port = app.port();
        tokio::time::sleep(Duration::from_secs(port.power_poll_secs)).await;
        for id in &port.power_poll {
            let (la, misses) = {
                let model = app.model.lock().unwrap();
                (model.la_of(id), model.devices.get(id).map(|d| d.live.misses).unwrap_or(0))
            };
            let Some(la) = la else { continue };
            if misses >= 2 && round % 5 != 0 {
                continue;
            }
            if let Err(CecError::Nack) = request(&app, la, &[GIVE_DEVICE_POWER_STATUS], REPORT_POWER_STATUS).await {
                let event = app.model.lock().unwrap().missed(la);
                app.emit(event.into_iter().collect());
            }
        }
        // The TV sends volume and mute keys straight to the receiver: only asking shows them.
        // The reader applies the answer.
        let audio = app.model.lock().unwrap().audio_to_poll();
        if let Some(la) = audio {
            let _ = request(&app, la, &[GIVE_AUDIO_STATUS], REPORT_AUDIO_STATUS).await;
        }
    }
}

/// Identify a device and test what it can do.
pub async fn probe(app: Arc<HdmiPort>, la: u8) {
    if !app.bus.probing.lock().unwrap().insert(la) {
        return;
    }
    let phys =
        request(&app, la, &[GIVE_PHYSICAL_ADDR], REPORT_PHYSICAL_ADDR).await.ok().and_then(|m| phys_param(m.params()));
    let osd_name = request(&app, la, &[GIVE_OSD_NAME], SET_OSD_NAME)
        .await
        .ok()
        .map(|m| String::from_utf8_lossy(m.params()).trim().to_string())
        .filter(|n| !n.is_empty());
    let vendor =
        request(&app, la, &[GIVE_DEVICE_VENDOR_ID], DEVICE_VENDOR_ID).await.ok().and_then(|m| match m.params() {
            [a, b, c, ..] => Some(u32::from_be_bytes([0, *a, *b, *c])),
            _ => None,
        });
    let id = app.model.lock().unwrap().bind(Found { la, phys, osd_name, vendor });
    log::info!("CEC device {id} at logical address {la}");
    app.emit(vec![crate::cec::catalog::event(&id, "device_added", serde_json::json!(la), "cec")]);

    probe_cap(&app, &id, la, &[GIVE_DEVICE_POWER_STATUS], REPORT_POWER_STATUS, "power").await;
    if la == LA_AUDIO_SYSTEM {
        probe_cap(&app, &id, la, &[GIVE_AUDIO_STATUS], REPORT_AUDIO_STATUS, "volume").await;
        probe_cap(&app, &id, la, &[GIVE_SYSTEM_AUDIO_MODE_STATUS], SYSTEM_AUDIO_MODE_STATUS, "system_audio").await;
        probe_absolute_volume(&app, &id, la).await;
    }
    app.bus.probing.lock().unwrap().remove(&la);
    app.emit(Vec::new());
}

async fn probe_cap(app: &HdmiPort, id: &str, la: u8, ask: &[u8], reply: u8, cap: &str) {
    match request(app, la, ask, reply).await {
        Ok(_) => app.model.lock().unwrap().confirm_cap(id, cap),
        Err(CecError::FeatureAbort(ABORT_UNRECOGNIZED)) => app.model.lock().unwrap().remove_cap(id, cap),
        Err(_) => {} // asleep or busy: keep what we have (design 7.3)
    }
}

/// CEC 2.0 "Set Audio Volume Level" support, from Report Features. CEC 1.4 receivers do
/// not answer: steps only.
async fn probe_absolute_volume(app: &HdmiPort, id: &str, la: u8) {
    if let Ok(m) = request(app, la, &[GIVE_FEATURES], REPORT_FEATURES).await {
        if has_set_audio_volume_level(m.params()) {
            app.model.lock().unwrap().confirm_cap(id, "volume_absolute");
        }
    }
}

/// Report Features operands: CEC version, all device types, RC profile (bytes with bit 7
/// set continue), device features. Bit 0 of the first device features byte is
/// "has Set Audio Volume Level" (CEC_OP_FEAT_DEV_HAS_SET_AUDIO_VOLUME_LEVEL).
fn has_set_audio_volume_level(params: &[u8]) -> bool {
    let rc_profile = params.iter().skip(2).position(|b| b & 0x80 == 0);
    rc_profile.and_then(|i| params.get(2 + i + 1)).is_some_and(|features| features & 0x01 != 0)
}

/// Second handle in monitor mode: messages between other devices (design 8.1).
async fn monitor(app: Arc<HdmiPort>, device: String) {
    // Started again with the adapter after this ends.
    let _restart = OnDrop(|| app.bus.monitor_started.store(false, Ordering::Relaxed));
    let adapter = match app.devices.open(&device).and_then(|a| a.set_mode(sys::MODE_MONITOR_ALL).map(|_| a)) {
        Ok(a) => a,
        Err(e) => {
            log::warn!("monitor mode on {device}: {e} (needs CAP_NET_ADMIN)");
            return;
        }
    };
    while let Ok(m) = adapter.receive().await {
        let to = m.destination();
        let ours = to == LA_BROADCAST || app.model.lock().unwrap().own_las.contains(&to);
        if !ours && !m.is_tx_result() {
            let port = app.port();
            let events = app
                .model
                .lock()
                .unwrap()
                .on_message(&m, |v| crate::domain::cec::quirks::for_vendor(v, &port.quirks).power_debounce);
            app.emit(events);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(from: u8, to: u8, data: &[u8]) -> Msg {
        let mut m = Msg::default();
        m.msg[0] = (from << 4) | to;
        m.msg[1..=data.len()].copy_from_slice(data);
        m.len = data.len() as u32 + 1;
        m
    }

    fn addresses(name: &str, count: u8) -> sys::LogAddrs {
        let mut la: sys::LogAddrs = unsafe { std::mem::zeroed() };
        la.num_log_addrs = count;
        la.osd_name[..name.len()].copy_from_slice(name.as_bytes());
        la
    }

    #[test]
    fn addresses_under_another_name_belong_to_another_program() {
        assert_eq!(held_by_other(&addresses("HomeAssistant", 1), "MediaDeck"), Some("HomeAssistant".into()));
        assert_eq!(held_by_other(&addresses("", 1), "MediaDeck"), Some("no name".into()));
        assert_eq!(held_by_other(&addresses("MediaDeck", 1), "MediaDeck"), None, "left from our last run");
        assert_eq!(held_by_other(&addresses("HomeAssistant", 0), "MediaDeck"), None, "nothing claimed");
    }

    #[test]
    fn playback_answers() {
        let model = Model { own_phys: 0x2000, own_las: vec![4], own_la: Some(4), ..Default::default() };
        assert_eq!(answers(&model, &msg(0, 4, &[GIVE_DECK_STATUS, 1])), vec![(4, 0, vec![DECK_STATUS, 0x1a])]);
        assert!(answers(&model, &msg(0, 15, &[REQUEST_ACTIVE_SOURCE])).is_empty());
        assert_eq!(answers(&model, &msg(0, 4, &[0x99])), vec![(4, 0, vec![FEATURE_ABORT, 0x99, 0])]);
        assert!(answers(&model, &msg(0, 4, &[FEATURE_ABORT, 0x8f, 0])).is_empty());
        let stream = answers(&model, &msg(0, 15, &[SET_STREAM_PATH, 0x20, 0x00]));
        assert_eq!(stream, vec![(4, 15, vec![ACTIVE_SOURCE, 0x20, 0x00])]);
    }

    #[test]
    fn report_features_volume_level_flag() {
        // CEC 2.0, audio system, RC profile byte, device features with bit 0 set.
        assert!(has_set_audio_volume_level(&[6, 0x08, 0x00, 0x01]));
        // Two RC profile bytes (bit 7 continues), feature bit not set.
        assert!(!has_set_audio_volume_level(&[6, 0x08, 0x80, 0x00, 0x02]));
        assert!(!has_set_audio_volume_level(&[6, 0x08]));
    }

    #[test]
    fn virtual_audio_system_answers() {
        let mut model = Model { own_phys: 0x2000, own_las: vec![4, 5], own_la: Some(4), ..Default::default() };
        let mut board = crate::cec::catalog::board_audio();
        board.live.volume = Some(42);
        model.devices.insert(BOARD_AUDIO.into(), board);
        assert_eq!(answers(&model, &msg(0, 5, &[GIVE_AUDIO_STATUS])), vec![(5, 0, vec![REPORT_AUDIO_STATUS, 42])]);
        let refused = vec![(5, 0, vec![FEATURE_ABORT, REQUEST_ARC_INITIATION, ABORT_REFUSED])];
        assert_eq!(answers(&model, &msg(0, 5, &[REQUEST_ARC_INITIATION])), refused);
        // Never a Feature Abort to the unregistered address.
        assert!(answers(&model, &msg(15, 5, &[0x99])).is_empty());
    }
}
