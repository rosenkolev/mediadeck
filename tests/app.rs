//! MediaDeck as a whole: the real program, in this process, used through its web page API.
//! Bluetooth, sound cards and HDMI-CEC are missing here, as on a fresh install without them.

use mediadeck::{Overrides, Privilege, Start};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const START_TIMEOUT: Duration = Duration::from_secs(20);
const NO_CONTENT: u16 = 204;
/// A user id that is not root.
const TEST_UID: u32 = 1000;

/// One running MediaDeck, on its own thread and runtime.
struct Deck {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    port: u16,
    data: PathBuf,
}

impl Deck {
    fn start(name: &str, overrides: Overrides) -> Deck {
        let data = std::env::temp_dir().join(format!("mediadeck-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        Deck::start_in(data, overrides)
    }

    fn start_in(data: PathBuf, overrides: Overrides) -> Deck {
        let port = free_port();
        let overrides = Overrides { web_port: Some(port), mqtt_enabled: Some(false), ..overrides };
        let start = Start {
            data_dir: data.clone(),
            overrides,
            privilege: Privilege::Started { uid: TEST_UID },
            cec_adapters: Vec::new(),
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(mediadeck::run(start, async {
                let _ = stopped.await;
            }));
        });
        let deck = Deck { stop: Some(stop), thread: Some(thread), port, data };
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

    fn put_json(&self, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
        self.send_json("PUT", path, body)
    }

    /// The status, and the reply when it is JSON.
    fn send_json(&self, method: &str, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
        let call = self.page_call(method, path).set("Content-Type", "application/json");
        match call.send_string(&body.to_string()) {
            Ok(r) if r.status() == NO_CONTENT => (r.status(), serde_json::Value::Null),
            Ok(r) => (r.status(), read_json(r)),
            Err(ureq::Error::Status(code, _)) => (code, serde_json::Value::Null),
            Err(e) => panic!("{e}"),
        }
    }

    /// Stop it the way Docker does, so pending settings are written.
    fn stop(mut self) -> PathBuf {
        self.halt();
        std::mem::take(&mut self.data)
    }

    fn halt(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        self.halt();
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
fn one_page_for_sound_and_tv() {
    let deck = Deck::start("pages", Overrides::default());
    for path in ["/", "/tv", "/tv/"] {
        let page = ureq::get(&deck.url(path)).call().unwrap().into_string().unwrap(); // redirected to /
        assert!(page.contains("<title>MediaDeck</title>"), "{path}");
    }
    assert_eq!(status(deck.page_call("GET", "/tv/api/ports").call()), 404, "without an adapter there is no TV control");
}

#[test]
fn the_api_answers_only_its_own_page() {
    let deck = Deck::start("access", Overrides::default());
    assert_eq!(status(ureq::get(&deck.url("/api/state")).call()), 403);
    let state = deck.json("/api/state");
    assert_eq!(state["status"]["bluez_ok"], false);
    assert_eq!(state["source"], "idle");
    assert_eq!(state["name"], "MediaDeck");
}

#[test]
fn a_password_protects_the_api() {
    let deck = Deck::start("password", Overrides { web_password: Some("open sesame".into()), ..Default::default() });
    assert_eq!(status(deck.page_call("GET", "/api/state").call()), 401);
    let with_password = deck.page_call("GET", "/api/state").set("Authorization", "Bearer open%20sesame").call();
    assert_eq!(status(with_password), 200);
}

#[test]
fn settings_are_saved_and_survive_a_restart() {
    let deck =
        Deck::start("settings", Overrides { mqtt_password: Some("from-environment".into()), ..Default::default() });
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

    let again = Deck::start_in(data, Overrides::default());
    assert_eq!(again.json("/api/config")["latency_ms"], 300);
    assert_eq!(again.json("/api/config")["keep_hdmi_on"], true);
}

#[test]
fn unsafe_sound_devices_are_refused() {
    let deck = Deck::start("outputs", Overrides::default());
    let mut page = deck.json("/api/config");
    page["outputs"][0]["device"] = "file:'|sh -c id'".into();
    assert_eq!(deck.put_json("/api/config", page).0, 400);
    assert_eq!(deck.json("/api/config")["outputs"][0]["device"], "default");
}

#[test]
fn pairing_without_bluetooth_does_not_open_a_window() {
    let deck = Deck::start("pairing", Overrides::default());
    assert_eq!(status(deck.page_call("POST", "/api/pair").call()), 204);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(deck.json("/api/state")["pairing_secs_left"], 0);
}

#[test]
fn groups_make_players_of_their_own() {
    let deck = Deck::start("groups", Overrides::default());
    let mut page = deck.json("/api/config");
    let output = |device: &str| serde_json::json!({ "device": device, "name": device, "enabled": true });
    page["outputs"] = serde_json::json!([output("null"), output("hw:CARD=a,DEV=0"), output("hw:CARD=b,DEV=0")]);
    assert_eq!(deck.put_json("/api/config", page).0, 200);

    let group = serde_json::json!({ "name": "Speakers", "default_volume": 40, "outputs": ["hw:CARD=a,DEV=0", "hw:CARD=b,DEV=0"] });
    let (code, reply) = deck.send_json("POST", "/api/groups", group);
    assert_eq!((code, reply["id"].as_str()), (200, Some("g1")));
    let players = |deck: &Deck| deck.json("/api/state")["players"].as_array().unwrap().clone();
    let ids: Vec<_> = players(&deck).iter().map(|p| p["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["null", "g1"]);

    assert_eq!(deck.send_json("POST", "/api/players/g1/volume", serde_json::json!({ "volume": 70 })).0, NO_CONTENT);
    assert_eq!(players(&deck)[1]["volume"], 70);
    assert_eq!(deck.send_json("POST", "/api/phones/player", serde_json::json!({ "player": "g1" })).0, NO_CONTENT);
    assert_eq!(deck.json("/api/state")["phones_play_on"], "g1");

    let renderer = ureq::get(&deck.url("/dlna/g1/description.xml")).call().unwrap().into_string().unwrap();
    assert!(renderer.contains("<friendlyName>Speakers</friendlyName>"));

    assert_eq!(deck.send_json("DELETE", "/api/groups/g1", serde_json::Value::Null).0, NO_CONTENT);
    assert_eq!(deck.json("/api/state")["phones_play_on"], "hw_card_a_dev_0", "phones stay on an output they played on");
    assert_eq!(status(ureq::get(&deck.url("/dlna/g1/description.xml")).call()), 404);
}

#[test]
fn a_group_needs_two_outputs() {
    let deck = Deck::start("small-group", Overrides::default());
    let group = serde_json::json!({ "name": "Alone", "default_volume": 40, "outputs": ["default"] });
    assert_eq!(deck.send_json("POST", "/api/groups", group).0, 400);
}
