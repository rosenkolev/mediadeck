//! MediaDeck: sound, screen and TV for a Linux board.
//!
//! One process. The audio part (Bluetooth speaker, DLNA, sound cards) and the HDMI-CEC part
//! (one gateway per HDMI port) share one settings file; each still has its own web page and
//! MQTT client (docs/plan.md).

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

use std::path::{Path, PathBuf};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).format_timestamp_secs().init();
    let data_dir = PathBuf::from(std::env::var("DATA_DIR").unwrap_or_else(|_| "/data".into()));
    // Each part keeps its own settings for now, in its own folder.
    let (audio_dir, cec_dir) = (data_dir.join("audio"), data_dir.join("cec"));
    for dir in [&audio_dir, &cec_dir] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            log::error!("cannot create {}: {e}", dir.display());
        }
    }
    log::info!("MediaDeck {VERSION} starting");
    let adapters = cec_adapters(&cec_dir);

    // Before any thread starts: the "Keep HDMI on" helper keeps root; then the app becomes a
    // normal user when that is safe, and reads its settings as that user.
    audio::hdmi::start_helper();
    let paths: Vec<String> = adapters.iter().map(|a| a.path.clone()).collect();
    let overrides = infrastructure::environment::overrides(&data_dir);
    let settings_file = infrastructure::settings_file::SettingsFile::new(&data_dir);
    let web_port = overrides.web_port.or(settings_file.peek().map(|s| s.web.port)).unwrap_or(8780);
    let privilege = privilege::drop_root(&data_dir, web_port, &paths);

    let settings = application::settings::SettingsService::open(Box::new(settings_file), overrides);
    let (bluetooth, bt_rx) = application::bluetooth::Bluetooth::new();
    let bluetooth = std::sync::Arc::new(bluetooth);
    let app = audio::app::App::new(audio_dir, settings.clone(), bluetooth.clone(), privilege.clone());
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

    // One thread for all control work; audio runs on its own threads.
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    rt.block_on(async move {
        tokio::spawn(settings.clone().run_saver());
        let parts = infrastructure::bluez::Parts {
            audio: std::sync::Arc::new(audio::phone_audio::SoundForPhones(app.clone())),
            settings: settings.clone(),
            bluetooth: bluetooth.clone(),
            last_phone_file: app.data_dir.join("last_device"),
        };
        tokio::spawn(infrastructure::bluez::run(parts, bt_rx));
        let audio = app.clone();
        tokio::spawn(on_change(bluetooth.watch(), move || audio.notify()));
        // One MQTT connection for the sound and every HDMI port; its last will marks the board offline.
        let hub =
            mqtt::hub::Hub::new(&audio::tv_link::node(&app), &format!("{}/availability", mqtt::audio::base(&app)));
        tokio::spawn(hub.clone().run(app.cfg().mqtt.clone()));
        tokio::spawn(mqtt::audio::run(app.clone(), hub.clone()));
        tokio::spawn(audio::tv_link::run(app.clone()));
        tokio::spawn(checks::run(app.clone()));
        if settings.get().dlna.enabled {
            tokio::spawn(dlna::ssdp::run(app.clone()));
        }

        let gateways: Vec<_> = ports
            .into_iter()
            .map(|(a, dir)| cec::gateway::App::new(a.number, a.path, a.key, dir, settings.clone()))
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
            tokio::spawn(bluetooth::keys::run(main.clone(), bluetooth.clone()));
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

        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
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
    });
}

/// Run `notify` on every change `changes` reports.
async fn on_change(mut changes: tokio::sync::watch::Receiver<u64>, notify: impl Fn()) {
    while changes.changed().await.is_ok() {
        notify();
    }
}

/// The HDMI-CEC adapters, with unique port keys. None: the CEC part stays off.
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
