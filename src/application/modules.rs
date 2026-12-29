//! The Module host: starts and stops each Module when its switch changes, and starts one that
//! failed again, up to `MAX_FAILURES` times (ADR 0003).
//!
//! The host talks to a running Module in messages (`Message`), plain data a Plugin will get
//! the same way. Each Module has its own supervisor task; Modules know nothing of each other.

use crate::application::settings::SettingsService;
use crate::domain::modules::{count_failure, Contribution, ModuleId, ModuleState, PagePart, MAX_FAILURES};
use crate::domain::settings::Settings;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// What the host tells a running Module.
#[derive(Clone, Debug)]
pub enum Message {
    /// The settings changed, and the Module keeps running with them.
    Settings(Arc<Settings>),
    /// Stop: end the run.
    Stop,
}

/// A running Module's messages from the host.
pub struct Inbox(mpsc::UnboundedReceiver<Message>);

impl Inbox {
    pub async fn next(&mut self) -> Option<Message> {
        self.0.recv().await
    }

    /// Waits for `Stop`; other messages are skipped. Also returns when the host is gone.
    pub async fn stopped(&mut self) {
        while let Some(m) = self.0.recv().await {
            if matches!(m, Message::Stop) {
                return;
            }
        }
    }

    /// Runs `work` until it ends, or until `Stop` comes, which ends it with `Ok`.
    pub async fn until_stopped(mut self, work: impl Future<Output = Result<(), String>>) -> Result<(), String> {
        tokio::select! {
            r = work => r,
            _ = self.stopped() => Ok(()),
        }
    }
}

/// A Module's run: `Ok` after `Stop`, `Err` when it failed.
pub type Running = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// One part of MediaDeck that is turned on and off on its own.
pub trait Module: Send + Sync {
    fn id(&self) -> ModuleId;

    /// What the Module needs and the board lacks, such as an adapter. It does not start then.
    fn missing(&self) -> Option<String> {
        None
    }

    /// Start. The run ends with `Ok` after `Stop`, or with `Err` when the Module fails. A run
    /// that does not end soon after `Stop` is cut off.
    fn run(&self, inbox: Inbox) -> Running;

    /// After the run ended or was cut off: nothing of the Module may still play, listen or show.
    fn stopped(&self) {}

    /// A settings change the Module takes only by starting again.
    fn restart_on(&self, _old: &Settings, _new: &Settings) -> bool {
        false
    }

    /// What the Module adds while it runs: its Sources, Outputs, Device controls and so on.
    fn contributions(&self, _cfg: &Settings) -> Vec<Contribution> {
        Vec::new()
    }

    /// Its parts of the page, shown only while it is on.
    fn page_parts(&self) -> Vec<PagePart> {
        Vec::new()
    }
}

/// What the page shows of one Module.
#[derive(Clone, Debug)]
pub struct ModuleView {
    pub id: ModuleId,
    pub state: ModuleState,
    /// Empty unless the Module is on.
    pub contributions: Vec<Contribution>,
    /// Listed also while the Module is off: the page then hides them.
    pub parts: Vec<PagePart>,
}

/// How long the host waits.
#[derive(Clone, Copy, Debug)]
struct Timing {
    /// For a Module to end its run after `Stop`.
    grace: Duration,
    /// Before a Module that failed starts again.
    restart_delay: Duration,
    /// Failures within this window count together.
    failure_window: Duration,
}

const TIMING: Timing = Timing {
    grace: Duration::from_secs(3),
    restart_delay: Duration::from_secs(2),
    failure_window: Duration::from_secs(300),
};

pub struct Modules {
    settings: Arc<SettingsService>,
    timing: Timing,
    states: Mutex<Vec<(ModuleId, ModuleState)>>,
    changed: watch::Sender<u64>,
    /// Set when MediaDeck stops: every Module stops.
    closing: watch::Sender<bool>,
    supervisors: Mutex<Vec<JoinHandle<()>>>,
    /// Every Module, in the order they were added.
    modules: Mutex<Vec<Arc<dyn Module>>>,
}

/// How one run of a Module ended.
enum Ended {
    /// Stopped by the host: the switch, a restart or MediaDeck stopping.
    Stopped,
    Failed(String),
}

impl Modules {
    pub fn new(settings: Arc<SettingsService>) -> Arc<Modules> {
        Modules::with_timing(settings, TIMING)
    }

    fn with_timing(settings: Arc<SettingsService>, timing: Timing) -> Arc<Modules> {
        Arc::new(Modules {
            settings,
            timing,
            states: Mutex::new(Vec::new()),
            changed: watch::channel(0).0,
            closing: watch::channel(false).0,
            supervisors: Mutex::new(Vec::new()),
            modules: Mutex::new(Vec::new()),
        })
    }

    /// Supervise `module` from now on: it starts when its switch is on.
    pub fn add(self: &Arc<Self>, module: Arc<dyn Module>) {
        self.states.lock().unwrap().push((module.id(), ModuleState::Off));
        self.modules.lock().unwrap().push(module.clone());
        let task = tokio::spawn(supervise(self.clone(), module));
        self.supervisors.lock().unwrap().push(task);
    }

    /// Every Module and how it is doing, in the page's order.
    pub fn states(&self) -> Vec<(ModuleId, ModuleState)> {
        let mut states = self.states.lock().unwrap().clone();
        states.sort_by_key(|(id, _)| *id);
        states
    }

    /// Every Module with its state, and what it adds while it is on.
    pub fn views(&self) -> Vec<ModuleView> {
        let cfg = self.settings.get();
        let mut modules = self.modules.lock().unwrap().clone();
        modules.sort_by_key(|m| m.id());
        modules
            .iter()
            .map(|m| {
                let state = self.state(m.id());
                let on = state == ModuleState::On;
                ModuleView {
                    id: m.id(),
                    contributions: if on { m.contributions(&cfg) } else { Vec::new() },
                    parts: m.page_parts(),
                    state,
                }
            })
            .collect()
    }

    pub fn state(&self, id: ModuleId) -> ModuleState {
        let states = self.states.lock().unwrap();
        states.iter().find(|(m, _)| *m == id).map(|(_, s)| s.clone()).unwrap_or(ModuleState::Off)
    }

    /// Ticks on every change of a state.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The settings a Module's switch lives in.
    pub fn settings(&self) -> &Arc<SettingsService> {
        &self.settings
    }

    /// Stop every Module and wait until they have stopped (MediaDeck stops).
    pub async fn shutdown(&self) {
        self.closing.send_replace(true);
        let tasks: Vec<JoinHandle<()>> = self.supervisors.lock().unwrap().drain(..).collect();
        for task in tasks {
            let _ = task.await;
        }
    }

    fn set(&self, id: ModuleId, state: ModuleState) {
        {
            let mut states = self.states.lock().unwrap();
            let Some(slot) = states.iter_mut().find(|(m, _)| *m == id) else { return };
            if slot.1 == state {
                return;
            }
            slot.1 = state;
        }
        self.changed.send_modify(|n| *n += 1);
    }
}

/// One Module's supervisor, for as long as MediaDeck runs.
async fn supervise(host: Arc<Modules>, module: Arc<dyn Module>) {
    let id = module.id();
    let mut settings = host.settings.watch();
    let mut closing = host.closing.subscribe();
    let mut failures: Vec<u64> = Vec::new();
    let born = Instant::now();
    loop {
        if *closing.borrow() {
            return;
        }
        let cfg = settings.borrow_and_update().clone();
        let wait = if !id.enabled(&cfg) {
            failures.clear();
            host.set(id, ModuleState::Off);
            true
        } else if let Some(why) = module.missing() {
            host.set(id, ModuleState::NotFound(why));
            true
        } else {
            // A failed Module waits until it is turned off and on again.
            matches!(host.state(id), ModuleState::Failed(_))
        };
        if wait {
            tokio::select! {
                r = settings.changed() => if r.is_err() { return },
                _ = closing.changed() => {}
            }
            continue;
        }
        match run_once(&host, &*module, &mut settings, &mut closing, cfg).await {
            Ended::Stopped => {}
            Ended::Failed(e) => {
                log::warn!("{}: {e}", id.title());
                if count_failure(&mut failures, born.elapsed().as_secs(), host.timing.failure_window.as_secs()) {
                    log::error!(
                        "{} stopped {MAX_FAILURES} times: it stays off until it is turned off and on",
                        id.title()
                    );
                    host.set(id, ModuleState::Failed(e));
                } else {
                    tokio::select! {
                        _ = tokio::time::sleep(host.timing.restart_delay) => {}
                        _ = closing.changed() => {}
                    }
                }
            }
        }
    }
}

/// Run the Module until it ends, its switch goes off, a change needs a restart, or MediaDeck
/// stops. Then make sure nothing of it is left.
async fn run_once(
    host: &Modules,
    module: &dyn Module,
    settings: &mut watch::Receiver<Arc<Settings>>,
    closing: &mut watch::Receiver<bool>,
    mut cfg: Arc<Settings>,
) -> Ended {
    let id = module.id();
    let (tx, rx) = mpsc::unbounded_channel();
    let mut work = module.run(Inbox(rx));
    host.set(id, ModuleState::On);
    log::info!("{}: on", id.title());
    let ended = loop {
        tokio::select! {
            r = &mut work => break Ended::Failed(r.err().unwrap_or_else(|| "it stopped by itself".into())),
            r = settings.changed() => {
                let new = settings.borrow().clone();
                let stop = r.is_err() || !id.enabled(&new) || module.restart_on(&cfg, &new);
                if stop {
                    break stop_run(host, id, &tx, &mut work).await;
                }
                let _ = tx.send(Message::Settings(new.clone()));
                cfg = new;
            }
            _ = closing.changed() => break stop_run(host, id, &tx, &mut work).await,
        }
    };
    drop(work);
    module.stopped();
    log::info!("{}: off", id.title());
    ended
}

async fn stop_run(host: &Modules, id: ModuleId, tx: &mpsc::UnboundedSender<Message>, work: &mut Running) -> Ended {
    let _ = tx.send(Message::Stop);
    if tokio::time::timeout(host.timing.grace, work).await.is_err() {
        log::warn!("{}: did not stop within {:?}, cut off", id.title(), host.timing.grace);
    }
    Ended::Stopped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::settings::in_memory;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const QUICK: Timing = Timing {
        grace: Duration::from_millis(200),
        restart_delay: Duration::from_millis(10),
        failure_window: Duration::from_secs(60),
    };
    const WAIT: Duration = Duration::from_secs(2);

    /// A Module that counts its runs and stops, and fails at once while `fail` is set.
    #[derive(Default)]
    struct Probe {
        runs: AtomicUsize,
        stops: AtomicUsize,
        fail: std::sync::atomic::AtomicBool,
        restart_on_name: bool,
        missing: Option<String>,
    }

    impl Module for Arc<Probe> {
        fn id(&self) -> ModuleId {
            ModuleId::Dlna
        }

        fn missing(&self) -> Option<String> {
            self.missing.clone()
        }

        fn run(&self, inbox: Inbox) -> Running {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let fail = self.fail.load(Ordering::SeqCst);
            Box::pin(async move {
                if fail {
                    return Err("broken".into());
                }
                inbox.until_stopped(std::future::pending()).await
            })
        }

        fn stopped(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }

        fn restart_on(&self, old: &Settings, new: &Settings) -> bool {
            self.restart_on_name && old.name != new.name
        }
    }

    fn host(probe: &Arc<Probe>) -> Arc<Modules> {
        let host = Modules::with_timing(in_memory(Settings::default()), QUICK);
        host.add(Arc::new(probe.clone()));
        host
    }

    async fn state_becomes(host: &Modules, want: impl Fn(&ModuleState) -> bool) {
        let mut changes = host.watch();
        let deadline = tokio::time::sleep(WAIT);
        tokio::pin!(deadline);
        while !want(&host.state(ModuleId::Dlna)) {
            tokio::select! {
                _ = changes.changed() => {}
                _ = &mut deadline => panic!("state is {:?}", host.state(ModuleId::Dlna)),
            }
        }
    }

    fn switch(host: &Modules, on: bool) {
        host.settings().update(|s| s.dlna.enabled = on);
    }

    #[tokio::test]
    async fn a_module_follows_its_switch() {
        let probe = Arc::new(Probe::default());
        let host = host(&probe);
        state_becomes(&host, |s| *s == ModuleState::On).await;
        switch(&host, false);
        state_becomes(&host, |s| *s == ModuleState::Off).await;
        assert_eq!(probe.stops.load(Ordering::SeqCst), 1);
        switch(&host, true);
        state_becomes(&host, |s| *s == ModuleState::On).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn some_changes_start_a_module_again() {
        let probe = Arc::new(Probe { restart_on_name: true, ..Default::default() });
        let host = host(&probe);
        state_becomes(&host, |s| *s == ModuleState::On).await;
        host.settings().update(|s| s.audio.max_volume = 50);
        host.settings().update(|s| s.name = "Kitchen".into());
        let started = Instant::now();
        while probe.runs.load(Ordering::SeqCst) < 2 {
            assert!(started.elapsed() < WAIT, "not started again");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(probe.stops.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_module_that_keeps_failing_waits_to_be_turned_on_again() {
        let probe = Arc::new(Probe { fail: true.into(), ..Default::default() });
        let host = host(&probe);
        state_becomes(&host, |s| matches!(s, ModuleState::Failed(e) if e == "broken")).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), MAX_FAILURES);
        probe.fail.store(false, Ordering::SeqCst);
        switch(&host, false);
        state_becomes(&host, |s| *s == ModuleState::Off).await;
        switch(&host, true);
        state_becomes(&host, |s| *s == ModuleState::On).await;
    }

    #[tokio::test]
    async fn a_module_without_its_hardware_does_not_start() {
        let probe = Arc::new(Probe { missing: Some("No adapter".into()), ..Default::default() });
        let host = host(&probe);
        state_becomes(&host, |s| *s == ModuleState::NotFound("No adapter".into())).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn shutdown_stops_every_module() {
        let probe = Arc::new(Probe::default());
        let host = host(&probe);
        state_becomes(&host, |s| *s == ModuleState::On).await;
        tokio::time::timeout(WAIT, host.shutdown()).await.unwrap();
        assert_eq!(probe.stops.load(Ordering::SeqCst), 1);
    }
}
