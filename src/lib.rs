//! MediaDeck: sound, screen and TV for a Linux board.
//!
//! One process: the sound (Bluetooth speaker, DLNA, sound cards) and TV control (HDMI-CEC, on
//! every HDMI port) share one settings file, one web page and one MQTT connection.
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
mod display;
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
pub use display::fake_player::FakePlayer;
/// The words MediaDeck and its player process speak, for `mediadeck-player`.
pub mod player_protocol {
    pub use crate::domain::screen::{PlayerCommand, PlayerEvent, SOUND_CHANNELS, SOUND_FD, SOUND_RATE};
}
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
    pub player: Player,
}

/// What shows photos and video.
pub enum Player {
    /// The `mediadeck-player` program, when this build has it.
    Program,
    /// A player without GStreamer, for tests.
    Fake(FakePlayer),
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
    let mut paths: Vec<String> = cec_adapters.iter().map(|a| a.path.clone()).collect();
    // The screens, for the video player: their group, like the sound cards'.
    paths.extend(display::process::drm_cards());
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
        player: Player::Program,
    }
}

/// Run until `stop` completes, then save and stop. Needs a tokio runtime with time and I/O.
pub async fn run(start: Start, stop: impl std::future::Future<Output = ()>) {
    let Start { data_dir, overrides, privilege, cec, bluez, sound, input, player } = start;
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
    let bluetooth = std::sync::Arc::new(application::bluetooth::Bluetooth::new());
    // One watcher for devices that come and go, shared by every part (ADR 0003).
    let discovery = application::discovery::Discovery::new();
    match &input {
        Input::Evdev => {
            infrastructure::uevents::start(discovery.clone());
        }
        Input::Fake(keyboards) => keyboards.announce_to(discovery.clone()),
    }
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
        last_phone_file: app.data_dir().join("last_device"),
    };
    let backend = match bluez {
        Bluez::System => bluetooth::module::Backend::System,
        Bluez::Fake(fake) => bluetooth::module::Backend::Fake(fake),
    };
    let audio = app.clone();
    tokio::spawn(on_change(bluetooth.watch(), move || audio.notify()));
    // One MQTT connection for the sound and every HDMI port; its last will marks the board offline.
    let hub = mqtt::hub::Hub::new(&audio::tv_link::node(&app), &format!("{}/availability", mqtt::audio::base(&app)));
    tokio::spawn(audio::tv_link::run(app.clone()));
    tokio::spawn(checks::run(app.clone()));
    tokio::spawn(check_cards_when_plugged(app.clone(), discovery.watch(&["sound"])));

    let hdmi_ports: Vec<_> = ports
        .into_iter()
        .map(|(a, dir)| cec::port::HdmiPort::new(a.number, a.path, a.key, dir, settings.clone(), cec_devices.clone()))
        .collect();
    for hdmi in &hdmi_ports {
        hdmi.watch_devices(discovery.clone());
        if let privilege::Privilege::Root { reason } = &privilege {
            hdmi.set_problem(cec::port::Problem::new("root", cec::port::Level::Info, "Runs as root", reason.text()));
        }
        hdmi.connect(hub.clone(), hdmi_ports.clone());
        tokio::spawn(hdmi.clone().run_saver());
        if !hdmi.port().enabled {
            // Remove what an earlier run left on the broker for this port.
            tokio::spawn(mqtt::cec::retire(hdmi.clone()));
        }
    }
    if !hdmi_ports.is_empty() {
        app.connect_tv(std::sync::Arc::new(cec::tv_ports::LocalPorts(hdmi_ports.clone())));
        tokio::spawn(audio::tv_link::listen(app.clone()));
    }
    // Phone keys go to the first running HDMI port.
    if let Some(main) = hdmi_ports.first().cloned() {
        let inputs: std::sync::Arc<dyn bluetooth::input::InputDevices> = match input {
            Input::Evdev => std::sync::Arc::new(bluetooth::input::Evdev),
            Input::Fake(fake) => std::sync::Arc::new(fake),
        };
        tokio::spawn(bluetooth::keys::run(main.clone(), bluetooth.clone(), inputs, discovery.clone()));
        tokio::spawn(cec::port::report_phones(main.clone(), bluetooth.subscribe()));
        let ports = hdmi_ports.clone();
        tokio::spawn(on_change(bluetooth.watch(), move || ports.iter().for_each(|hdmi| hdmi.notify())));
    }

    // Each part that is turned on and off on its own (ADR 0003). The host starts the ones that
    // are on as soon as this task waits.
    let modules = application::modules::Modules::new(settings.clone());
    modules.add(std::sync::Arc::new(bluetooth::module::Bluetooth { parts, backend }));
    modules.add(std::sync::Arc::new(audio::module::SoundCards { app: app.clone() }));
    modules.add(std::sync::Arc::new(dlna::module::Dlna { app: app.clone() }));
    modules.add(std::sync::Arc::new(cec::module::HdmiCec { ports: hdmi_ports.clone() }));
    modules.add(std::sync::Arc::new(mqtt::module::Mqtt { hub: hub.clone(), settings: settings.clone() }));
    tokio::spawn(mqtt::audio::run(app.clone(), hub.clone(), bluetooth.clone(), modules.clone()));
    let audio = app.clone();
    tokio::spawn(on_change(modules.watch(), move || audio.notify()));

    // Activities over the HDMI ports' TVs and receivers, and the Rules that start them (ADR 0004).
    let controls: std::sync::Arc<dyn application::activities::DeviceControls> =
        std::sync::Arc::new(cec::activities::CecControls::new(hdmi_ports.clone()));
    let activities = application::activities::Activities::new(controls.clone(), settings.clone());

    // Photos and video on the output set to "Video & Audio", through the player process.
    let process: std::sync::Arc<dyn application::screen::PlayerProcess> = match player {
        Player::Program => std::sync::Arc::new(display::process::ChildPlayer::find()),
        Player::Fake(fake) => std::sync::Arc::new(fake),
    };
    let host = std::sync::Arc::new(display::host::Host { app: app.clone(), controls });
    let screen = application::screen::Screen::new(host, process);
    app.set_screen(screen.clone());
    modules.add(std::sync::Arc::new(display::module::Display { screen }));
    let triggers = application::triggers::Triggers::new();
    app.publish_triggers_to(triggers.clone());
    tokio::spawn(application::activities::follow_rules(triggers, activities.clone()));
    let (base, node) = (mqtt::audio::base(&app), audio::tv_link::node(&app));
    tokio::spawn(mqtt::activities::run(activities.clone(), hub.clone(), settings.clone(), base, node));
    let pages = web::Pages {
        audio: web::audio::router(app.clone(), bluetooth.clone(), modules.clone(), activities),
        tv: hdmi_ports.first().map(|main| web::cec::router(hdmi_ports.clone(), main.clone(), bluetooth.clone())),
        dlna: dlna::renderer::router(app.clone()),
    };
    let ports = hdmi_ports.clone();
    let on_new_address = std::sync::Arc::new(move || ports.iter().for_each(|hdmi| hdmi.notify()));
    tokio::spawn(web::serve(settings.clone(), pages, on_new_address));

    stop.await;
    log::info!("stopping");
    modules.shutdown().await;
    app.stop_all();
    if let Err(e) = settings.flush() {
        log::warn!("cannot save the settings: {e}");
    }
    for hdmi in &hdmi_ports {
        hdmi.flush();
    }
}

/// A sound card plugged in or out: check the outputs at once, not at the next minute.
async fn check_cards_when_plugged(app: std::sync::Arc<audio::app::App>, mut cards: application::discovery::Watch) {
    loop {
        cards.next().await;
        // A card brings several nodes at once: check once they are all there.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        app.request_checks();
    }
}

/// Run `notify` on every change `changes` reports.
async fn on_change(mut changes: tokio::sync::watch::Receiver<u64>, notify: impl Fn()) {
    while changes.changed().await.is_ok() {
        notify();
    }
}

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

/// The HDMI-CEC adapters, with unique port keys.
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
