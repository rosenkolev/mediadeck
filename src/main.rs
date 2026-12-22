//! MediaDeck: sound, screen and TV for a Linux board.
//!
//! One process. The audio part (Bluetooth speaker, DLNA, sound cards) and the HDMI-CEC part
//! (one gateway per HDMI port) still run side by side, each with its own settings, web page
//! and MQTT client; merging them is the next step (docs/plan.md).

/// Release version: APP_VERSION at build time (set by CI from the git tag), else Cargo.toml.
pub const VERSION: &str = match option_env!("APP_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

mod audio;
mod bluetooth;
mod cec;
mod checks;
mod core;
mod dlna;
mod mqtt;
mod net;
mod privilege;
mod store;
mod video;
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
    let privilege = privilege::drop_root(&data_dir, audio::config::Config::peek_http_port(&audio_dir), &paths);

    let cfg = audio::config::Config::load(&audio_dir);
    cfg.save(&audio_dir);
    let (app, bt_rx) = audio::app::App::new(audio_dir, cfg.clone(), privilege.clone());
    app.restore_default_volumes();
    audio::hdmi::sync(&app);

    let mut board = cec::config::Config::load_board(&cec_dir);
    // The audio part pairs phones; the CEC part only watches them.
    if board.bluetooth.agent != "off" {
        board.bluetooth.agent = "passive".into();
    }
    board.save_board(&cec_dir);
    let ports: Vec<_> = adapters
        .into_iter()
        .map(|a| {
            let dir = cec_dir.join(&a.key);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                log::error!("cannot create {}: {e}", dir.display());
            }
            let cfg = cec::config::Config::load_port(&dir, &board);
            cfg.save_port(&dir);
            log::info!(
                "HDMI {}: {} ({}), {}",
                a.number + 1,
                a.path,
                a.key,
                if cfg.cec.enabled { "on" } else { "disabled" }
            );
            (a, dir, cfg)
        })
        .collect();

    // One thread for all control work; audio runs on its own threads.
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    rt.block_on(async move {
        tokio::spawn(app.clone().run_saver());
        tokio::spawn(bluetooth::a2dp::run(app.clone(), bt_rx));
        tokio::spawn(web::audio::run(app.clone()));
        tokio::spawn(mqtt::audio::run(app.clone()));
        tokio::spawn(mqtt::link::run(app.clone()));
        tokio::spawn(checks::run(app.clone()));
        if cfg.dlna.enabled {
            tokio::spawn(dlna::ssdp::run(app.clone()));
        }

        let gateways: Vec<_> =
            ports.into_iter().map(|(a, dir, cfg)| cec::gateway::App::new(a.number, a.path, dir, cfg)).collect();
        for gw in &gateways {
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
            if gw.cfg().cec.enabled {
                gw.start();
            } else {
                // Remove what an earlier run left on the broker for this port.
                tokio::spawn(mqtt::cec::retire(gw.clone()));
            }
        }
        // Phone keys go to the first running HDMI port.
        if let Some(main) = gateways.first().cloned() {
            tokio::spawn(bluetooth::keys::run(main.clone()));
            tokio::spawn(bluetooth::phones::run(main.clone()));
            tokio::spawn(bluetooth::phones::watch_phones(main.clone()));
            tokio::spawn(bluetooth::phones::share_host_id(gateways.clone()));
            tokio::spawn(web::cec::run(gateways.clone(), main, cec_dir, board.unreadable));
        }

        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        log::info!("stopping");
        app.output.stop_source(audio::app::Source::Bluetooth);
        app.output.stop_source(audio::app::Source::Network);
        app.flush_config();
        for gw in &gateways {
            gw.flush();
        }
    });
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
