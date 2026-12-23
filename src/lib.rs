//! MediaDeck: sound, screen and TV for a Linux board.
//!
//! One process: the sound (Bluetooth speaker, DLNA, sound cards) and TV control (HDMI-CEC, one
//! gateway per HDMI port) share one settings file, one web page and one MQTT connection.
//! `main.rs` reads the real board with [`board`] and calls [`run`]; the whole-program tests
//! call [`run`] with their own [`Start`].

/// Release version: APP_VERSION at build time (set by CI from the git tag), else Cargo.toml.
pub const VERSION: &str = match option_env!("APP_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

mod application;
mod audio;
mod bluetooth;
mod cec;
mod checks;
mod dlna;
mod domain;
mod infrastructure;
mod mqtt;
mod net;
mod privilege;
mod web;

pub use audio::fake_cards::FakeCards;
pub use bluetooth::fake_bluez::{FakeBluez, FakePhones};
pub use bluetooth::input::FakeKeyboards;
pub use cec::fake_tv::FakeTv;
pub use cec::sys::Found as CecAdapter;
pub use domain::settings::Overrides;
pub use privilege::Privilege;

use std::path::{Path, PathBuf};

/// What MediaDeck starts with: where its data is, the deployment values and the hardware.
pub struct Start {
    pub data_dir: PathBuf,
    pub overrides: Overrides,
    pub privilege: Privilege,
    pub cec: Cec,
    pub bluez: Bluez,
    pub sound: Sound,
    pub input: Input,
}

/// Where phone keyboards are read from.
pub enum Input {
    /// The board's input devices (`/dev/input`).
    Evdev,
    /// Fake phone keyboards, for tests.
    Fake(FakeKeyboards),
}

/// The sound cards MediaDeck plays on.
pub enum Sound {
    /// The board's cards, through ALSA.
    Alsa,
    /// Fake cards, for tests.
    Fake(FakeCards),
}

/// The HDMI-CEC adapters, one per HDMI port.
pub enum Cec {
    /// The kernel's `/dev/cecN`, as found at start.
    Kernel(Vec<CecAdapter>),
    /// Fake ports, each with a TV, for tests.
    Fake(Vec<FakeTv>),
}

/// The Bluetooth stack MediaDeck talks to.
pub enum Bluez {
    /// BlueZ on the system D-Bus.
    System,
    /// Fake phones, for tests.
    Fake(FakeBluez),
}

/// The real board: the environment, the HDMI-CEC adapters, the "Keep HDMI on" helper (it keeps
/// root), then a normal user when that is safe. Call before any thread starts.
pub fn board(data_dir: PathBuf) -> Start {
    let cec_adapters = cec_adapters(&data_dir.join("cec"));
    audio::hdmi::start_helper();
    let paths: Vec<String> = cec_adapters.iter().map(|a| a.path.clone()).collect();
    let overrides = infrastructure::environment::overrides(&data_dir);
    let peeked = infrastructure::settings_file::SettingsFile::new(&data_dir).peek();
    let web_port = overrides.web_port.or(peeked.map(|s| s.web.port)).unwrap_or(8780);
    let privilege = privilege::drop_root(&data_dir, web_port, &paths);
    Start {
        data_dir,
        overrides,
        privilege,
        cec: Cec::Kernel(cec_adapters),
        bluez: Bluez::System,
        sound: Sound::Alsa,
        input: Input::Evdev,
    }
}

/// Run until `stop` completes, then save and stop. Needs a tokio runtime with time and I/O.
pub async fn run(start: Start, stop: impl std::future::Future<Output = ()>) {
    let Start { data_dir, overrides, privilege, cec, bluez, sound, input } = start;
    let (adapters, cec_devices) = cec_ports(cec);
    // Each part keeps its own data folder.
    let (audio_dir, cec_dir) = (data_dir.join("audio"), data_dir.join("cec"));
    for dir in [&audio_dir, &cec_dir] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            log::error!("cannot create {}: {e}", dir.display());
        }
    }
    log::info!("MediaDeck {VERSION} starting");
    let settings_file = infrastructure::settings_file::SettingsFile::new(&data_dir);
    let settings = application::settings::SettingsService::open(Box::new(settings_file), overrides);
    let (bluetooth, bt_rx) = application::bluetooth::Bluetooth::new();
    let bluetooth = std::sync::Arc::new(bluetooth);
    let cards: std::sync::Arc<dyn audio::cards::SoundCards> = match sound {
        Sound::Alsa => std::sync::Arc::new(audio::cards::Alsa),
        Sound::Fake(fake) => std::sync::Arc::new(fake),
    };
    let app = audio::app::App::new(audio_dir, settings.clone(), bluetooth.clone(), privilege.clone(), cards);
    app.restore_default_volumes();
    audio::hdmi::sync(&app);

    let ports: Vec<_> = adapters
        .into_iter()
        .map(|a| {
            let dir = cec_dir.join(&a.key);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                log::error!("cannot create {}: {e}", dir.display());
            }
            let on = settings.get().tv_port(&a.key).enabled;
            log::info!("HDMI {}: {} ({}), {}", a.number + 1, a.path, a.key, if on { "on" } else { "disabled" });
            (a, dir)
        })
        .collect();

    tokio::spawn(settings.clone().run_saver());
    let parts = infrastructure::bluez::Parts {
        audio: std::sync::Arc::new(audio::phone_audio::SoundForPhones(app.clone())),
        settings: settings.clone(),
        bluetooth: bluetooth.clone(),
        last_phone_file: app.data_dir.join("last_device"),
    };
    match bluez {
        Bluez::System => tokio::spawn(infrastructure::bluez::run(parts, bt_rx)),
        Bluez::Fake(fake) => tokio::spawn(bluetooth::fake_bluez::run(parts, bt_rx, fake)),
    };
    let audio = app.clone();
    tokio::spawn(on_change(bluetooth.watch(), move || audio.notify()));
    // One MQTT connection for the sound and every HDMI port; its last will marks the board offline.
    let hub = mqtt::hub::Hub::new(&audio::tv_link::node(&app), &format!("{}/availability", mqtt::audio::base(&app)));
    tokio::spawn(hub.clone().run(app.cfg().mqtt.clone()));
    tokio::spawn(mqtt::audio::run(app.clone(), hub.clone()));
    tokio::spawn(audio::tv_link::run(app.clone()));
    tokio::spawn(checks::run(app.clone()));
    if settings.get().dlna.enabled {
        tokio::spawn(dlna::ssdp::run(app.clone()));
    }

    let gateways: Vec<_> = ports
        .into_iter()
        .map(|(a, dir)| cec::gateway::App::new(a.number, a.path, a.key, dir, settings.clone(), cec_devices.clone()))
        .collect();
    for gw in &gateways {
        let _ = gw.hub.set(hub.clone());
        if let privilege::Privilege::Root { reason } = &privilege {
            gw.set_problem(cec::gateway::Problem::new(
                "root",
                cec::gateway::Level::Info,
                "Runs as root",
                reason.text(),
            ));
        }
        let _ = gw.board.set(gateways.clone());
        tokio::spawn(gw.clone().run_saver());
        if gw.port().enabled {
            gw.start();
        } else {
            // Remove what an earlier run left on the broker for this port.
            tokio::spawn(mqtt::cec::retire(gw.clone()));
        }
    }
    if !gateways.is_empty() {
        let _ = app.tv.set(std::sync::Arc::new(cec::tv_ports::LocalPorts(gateways.clone())));
        tokio::spawn(audio::tv_link::listen(app.clone()));
    }
    // Phone keys go to the first running HDMI port.
    if let Some(main) = gateways.first().cloned() {
        let inputs: std::sync::Arc<dyn bluetooth::input::InputDevices> = match input {
            Input::Evdev => std::sync::Arc::new(bluetooth::input::Evdev),
            Input::Fake(fake) => std::sync::Arc::new(fake),
        };
        tokio::spawn(bluetooth::keys::run(main.clone(), bluetooth.clone(), inputs));
        tokio::spawn(cec::gateway::report_phones(main.clone(), bluetooth.subscribe()));
        let ports = gateways.clone();
        tokio::spawn(on_change(bluetooth.watch(), move || ports.iter().for_each(|gw| gw.notify())));
    }

    let pages = web::Pages {
        audio: web::audio::router(app.clone()),
        tv: gateways.first().map(|main| web::cec::router(gateways.clone(), main.clone(), bluetooth.clone())),
        dlna: settings.get().dlna.enabled.then(|| dlna::renderer::router(app.clone())),
    };
    let ports = gateways.clone();
    let on_new_address = std::sync::Arc::new(move || ports.iter().for_each(|gw| gw.notify()));
    tokio::spawn(web::serve(settings.clone(), pages, on_new_address));

    stop.await;
    log::info!("stopping");
    if settings.get().dlna.enabled {
        dlna::ssdp::goodbye(&app).await;
    }
    app.players.stop_source(audio::app::Source::Bluetooth);
    app.players.stop_source(audio::app::Source::Network);
    if let Err(e) = settings.flush() {
        log::warn!("cannot save the settings: {e}");
    }
    for gw in &gateways {
        gw.flush();
    }
}

/// Run `notify` on every change `changes` reports.
async fn on_change(mut changes: tokio::sync::watch::Receiver<u64>, notify: impl Fn()) {
    while changes.changed().await.is_ok() {
        notify();
    }
}

/// The HDMI-CEC adapters, with unique port keys. None: the CEC part stays off.
/// The ports, and what opens their adapters.
fn cec_ports(cec: Cec) -> (Vec<CecAdapter>, std::sync::Arc<dyn cec::device::CecDevices>) {
    match cec {
        Cec::Kernel(found) => (found, std::sync::Arc::new(cec::device::Kernel)),
        Cec::Fake(tvs) => {
            let port =
                |n: usize| CecAdapter { number: n as u32, path: format!("/dev/cec{n}"), key: format!("fake-hdmi{n}") };
            ((0..tvs.len()).map(port).collect(), std::sync::Arc::new(cec::fake_tv::FakeTvs(tvs)))
        }
    }
}

fn cec_adapters(dir: &Path) -> Vec<cec::sys::Found> {
    let mut found = cec::sys::adapters();
    if found.is_empty() {
        log::info!("no HDMI-CEC adapter (/dev/cecN): TV control is off ({})", dir.display());
    }
    let mut seen = std::collections::HashSet::new();
    for a in &mut found {
        if !seen.insert(a.key.clone()) {
            a.key = format!("{}-cec{}", a.key, a.number);
        }
    }
    found
}
