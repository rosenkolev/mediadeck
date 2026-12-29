//! Keeps the settings: the saved ones, the ones in use, and when to write them.

use crate::domain::settings::{Correction, Overrides, Settings};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Notify};

/// Writes at most this often: a dragged slider causes one write, not dozens (SD cards wear).
const SAVE_DELAY: Duration = Duration::from_secs(2);

/// Where the settings are kept.
pub trait SettingsStore: Send + Sync {
    /// `Ok(None)`: nothing saved yet. `Err`: saved, but cannot be read.
    fn load(&self) -> Result<Option<Settings>, String>;
    fn save(&self, settings: &Settings) -> Result<(), String>;
}

pub struct SettingsService {
    store: Box<dyn SettingsStore>,
    overrides: Overrides,
    state: Mutex<State>,
    /// Saved settings that cannot be read: nothing is written, so they are never lost.
    unreadable: Option<String>,
    save_requested: Notify,
    /// The settings in use, for those that follow every change.
    changed: watch::Sender<Arc<Settings>>,
}

struct State {
    saved: Settings,
    used: Arc<Settings>,
    dirty: bool,
}

impl SettingsService {
    pub fn open(store: Box<dyn SettingsStore>, overrides: Overrides) -> Arc<SettingsService> {
        let (saved, unreadable, dirty) = match store.load() {
            Ok(Some(saved)) => (saved, None, false),
            Ok(None) => (overrides.first_settings(), None, true),
            Err(e) => (overrides.first_settings(), Some(e), false),
        };
        let mut saved = saved;
        log_corrections(saved.sanitize());
        let used = Arc::new(overrides.apply(&saved));
        Arc::new(SettingsService {
            store,
            overrides,
            changed: watch::channel(used.clone()).0,
            state: Mutex::new(State { saved, used, dirty }),
            unreadable,
            save_requested: Notify::new(),
        })
    }

    /// The settings in use.
    pub fn get(&self) -> Arc<Settings> {
        self.state.lock().unwrap().used.clone()
    }

    /// The settings in use, now and after every change.
    pub fn watch(&self) -> watch::Receiver<Arc<Settings>> {
        self.changed.subscribe()
    }

    /// Values from the deployment, which the page cannot change.
    pub fn overrides(&self) -> &Overrides {
        &self.overrides
    }

    /// Change the settings in use; they are saved a moment later. Values that come from the
    /// deployment stay as they are.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) {
        {
            let mut state = self.state.lock().unwrap();
            let mut edited = (*state.used).clone();
            change(&mut edited);
            let mut saved = self.overrides.to_save(&edited, &state.saved);
            log_corrections(saved.sanitize());
            let used = self.overrides.apply(&saved);
            if used == *state.used && saved == state.saved {
                return;
            }
            state.used = Arc::new(used);
            state.saved = saved;
            state.dirty = true;
            self.changed.send_replace(state.used.clone());
        }
        self.save_requested.notify_one();
    }

    /// Why the saved settings cannot be read, if so.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    /// Write pending changes now. Blocking file I/O.
    pub fn flush(&self) -> Result<(), String> {
        if let Some(e) = &self.unreadable {
            return Err(format!("the settings file could not be read at start ({e})"));
        }
        let pending = {
            let mut state = self.state.lock().unwrap();
            std::mem::take(&mut state.dirty).then(|| state.saved.clone())
        };
        let Some(saved) = pending else { return Ok(()) };
        self.store.save(&saved).inspect_err(|_| self.state.lock().unwrap().dirty = true)
    }

    /// Writes changes in the background, at most every `SAVE_DELAY`.
    pub async fn run_saver(self: Arc<Self>) {
        loop {
            self.save_requested.notified().await;
            tokio::time::sleep(SAVE_DELAY).await;
            let service = self.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || service.flush()).await {
                log::warn!("cannot save the settings: {e}");
            }
        }
    }
}

fn log_corrections(corrections: Vec<Correction>) {
    for c in corrections {
        match c {
            Correction::UnsafeOutput(d) => log::warn!("output \"{d}\" ignored: not a plain ALSA device name"),
            Correction::UnsafeMixer(m) => log::warn!("mixer \"{m}\" ignored: not a plain control name"),
        }
    }
}

/// Settings kept in memory, for tests.
#[cfg(test)]
#[derive(Clone, Default)]
pub struct MemoryStore {
    pub saved: Arc<Mutex<Option<Settings>>>,
    pub broken: bool,
}

#[cfg(test)]
impl SettingsStore for MemoryStore {
    fn load(&self) -> Result<Option<Settings>, String> {
        if self.broken {
            return Err("permission denied".into());
        }
        Ok(self.saved.lock().unwrap().clone())
    }

    fn save(&self, settings: &Settings) -> Result<(), String> {
        *self.saved.lock().unwrap() = Some(settings.clone());
        Ok(())
    }
}

/// A settings service that starts with `settings` and keeps changes in memory.
#[cfg(test)]
pub fn in_memory(settings: Settings) -> Arc<SettingsService> {
    let store = MemoryStore { saved: Arc::new(Mutex::new(Some(settings))), broken: false };
    SettingsService::open(Box::new(store), Overrides::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_name(store: &MemoryStore) -> Option<String> {
        store.saved.lock().unwrap().as_ref().map(|s| s.name.clone())
    }

    #[test]
    fn first_start_saves_the_first_settings() {
        let store = MemoryStore::default();
        let overrides = Overrides { default_name: Some("ROCK 5B".into()), ..Default::default() };
        let service = SettingsService::open(Box::new(store.clone()), overrides);
        service.flush().unwrap();
        assert_eq!(saved_name(&store).as_deref(), Some("ROCK 5B"));
    }

    #[test]
    fn changes_are_kept_and_saved_without_deployment_values() {
        let store = MemoryStore::default();
        let overrides = Overrides { mqtt_password: Some("env".into()), ..Default::default() };
        let service = SettingsService::open(Box::new(store.clone()), overrides);
        service.update(|s| {
            s.name = "Kitchen".into();
            s.mqtt.password = "typed".into();
        });
        assert_eq!(service.get().name, "Kitchen");
        assert_eq!(service.get().mqtt.password, "env");
        service.flush().unwrap();
        let saved = store.saved.lock().unwrap().clone().unwrap();
        assert_eq!((saved.name.as_str(), saved.mqtt.password.as_str()), ("Kitchen", ""));
    }

    #[test]
    fn changes_are_checked() {
        let service = SettingsService::open(Box::new(MemoryStore::default()), Overrides::default());
        service.update(|s| s.audio.max_volume = 250);
        assert_eq!(service.get().audio.max_volume, 100);
    }

    #[test]
    fn watchers_see_each_change() {
        let service = SettingsService::open(Box::new(MemoryStore::default()), Overrides::default());
        let mut changes = service.watch();
        service.update(|s| s.name = "Kitchen".into());
        assert!(changes.has_changed().unwrap());
        assert_eq!(changes.borrow_and_update().name, "Kitchen");
        service.update(|s| s.name = "Kitchen".into());
        assert!(!changes.has_changed().unwrap(), "nothing changed");
    }

    #[test]
    fn unreadable_settings_are_never_overwritten() {
        let store = MemoryStore { broken: true, ..Default::default() };
        let service = SettingsService::open(Box::new(store.clone()), Overrides::default());
        service.update(|s| s.name = "Kitchen".into());
        assert!(service.unreadable().is_some());
        assert!(service.flush().is_err());
        assert_eq!(saved_name(&store), None);
    }
}
