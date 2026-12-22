//! MediaDeck as a whole: the real program, used through its web page API, without hardware.
//! Bluetooth, sound cards and HDMI-CEC are missing here, as on a fresh install without them.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const START_TIMEOUT: Duration = Duration::from_secs(20);

struct Deck {
    child: Child,
    port: u16,
    data: PathBuf,
}

impl Deck {
    fn start(name: &str, env: &[(&str, &str)]) -> Deck {
        let data = std::env::temp_dir().join(format!("mediadeck-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        Deck::start_in(data, env)
    }

    fn start_in(data: PathBuf, env: &[(&str, &str)]) -> Deck {
        let port = free_port();
        let mut command = Command::new(env!("CARGO_BIN_EXE_mediadeck"));
        command
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("DATA_DIR", &data)
            .env("HTTP_PORT", port.to_string())
            .env("MQTT_ENABLED", "false")
            .env("RUN_AS_ROOT", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in env {
            command.env(k, v);
        }
        let deck = Deck { child: command.spawn().unwrap(), port, data };
        deck.wait_until_up();
        deck
    }

    fn wait_until_up(&self) {
        let started = Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", self.port)).is_err() {
            assert!(started.elapsed() < START_TIMEOUT, "MediaDeck did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// A call as MediaDeck's own page makes it.
    fn page_call(&self, method: &str, path: &str) -> ureq::Request {
        ureq::request(method, &self.url(path)).set("X-Web-UI", "1").set("Sec-Fetch-Site", "same-origin")
    }

    fn json(&self, path: &str) -> serde_json::Value {
        read_json(self.page_call("GET", path).call().unwrap())
    }

    /// The status, and the reply when it is JSON.
    fn put_json(&self, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
        let call = self.page_call("PUT", path).set("Content-Type", "application/json");
        match call.send_string(&body.to_string()) {
            Ok(r) => (r.status(), read_json(r)),
            Err(ureq::Error::Status(code, _)) => (code, serde_json::Value::Null),
            Err(e) => panic!("{e}"),
        }
    }

    /// Stop it the way Docker does, so pending settings are written.
    fn stop(mut self) -> PathBuf {
        let _ = Command::new("kill").arg("-TERM").arg(self.child.id().to_string()).status();
        let _ = self.child.wait();
        std::mem::take(&mut self.data)
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.data.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.data);
        }
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn read_json(response: ureq::Response) -> serde_json::Value {
    serde_json::from_str(&response.into_string().unwrap()).unwrap()
}

fn status(result: Result<ureq::Response, ureq::Error>) -> u16 {
    match result {
        Ok(r) => r.status(),
        Err(ureq::Error::Status(code, _)) => code,
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn both_pages_are_served() {
    let deck = Deck::start("pages", &[]);
    let audio = ureq::get(&deck.url("/")).call().unwrap().into_string().unwrap();
    assert!(audio.contains("<title>MediaDeck</title>"));
    let tv = ureq::get(&deck.url("/tv/")).call().unwrap().into_string().unwrap(); // redirected to /tv
    assert!(tv.contains("No HDMI-CEC adapter"), "without an adapter the TV page says so");
}

#[test]
fn the_api_answers_only_its_own_page() {
    let deck = Deck::start("access", &[]);
    assert_eq!(status(ureq::get(&deck.url("/api/state")).call()), 403);
    let state = deck.json("/api/state");
    assert_eq!(state["status"]["bluez_ok"], false);
    assert_eq!(state["source"], "idle");
    assert_eq!(state["name"], "MediaDeck");
}

#[test]
fn a_password_protects_the_api() {
    let deck = Deck::start("password", &[("WEB_PASSWORD", "open sesame")]);
    assert_eq!(status(deck.page_call("GET", "/api/state").call()), 401);
    let with_password = deck.page_call("GET", "/api/state").set("Authorization", "Bearer open%20sesame").call();
    assert_eq!(status(with_password), 200);
}

#[test]
fn settings_are_saved_and_survive_a_restart() {
    let deck = Deck::start("settings", &[("MQTT_PASSWORD", "from-environment")]);
    let mut page = deck.json("/api/config");
    page["latency_ms"] = 300.into();
    page["keep_hdmi_on"] = true.into();
    let (_, reply) = deck.put_json("/api/config", page);
    assert_eq!(reply["ok"], true);
    assert_eq!(deck.json("/api/config")["latency_ms"], 300);

    let data = deck.stop();
    let saved =
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(data.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved["audio"]["latency_ms"], 300);
    assert_eq!(saved["mqtt"]["password"], "", "values from the environment are never saved");

    let again = Deck::start_in(data, &[]);
    assert_eq!(again.json("/api/config")["latency_ms"], 300);
    assert_eq!(again.json("/api/config")["keep_hdmi_on"], true);
}

#[test]
fn unsafe_sound_devices_are_refused() {
    let deck = Deck::start("outputs", &[]);
    let mut page = deck.json("/api/config");
    page["outputs"][0]["device"] = "file:'|sh -c id'".into();
    assert_eq!(deck.put_json("/api/config", page).0, 400);
    assert_eq!(deck.json("/api/config")["outputs"][0]["device"], "default");
}

#[test]
fn pairing_without_bluetooth_does_not_open_a_window() {
    let deck = Deck::start("pairing", &[]);
    assert_eq!(status(deck.page_call("POST", "/api/pair").call()), 204);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(deck.json("/api/state")["pairing_secs_left"], 0);
}
