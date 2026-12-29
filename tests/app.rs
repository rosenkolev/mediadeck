//! MediaDeck as a whole: the real program, in this process, used through its web page API.
//! Phones, their keyboards, sound cards and TVs are fake (`FakePhones`, `FakeKeyboards`,
//! `FakeCards`, `FakeTv`); MQTT goes to a small broker of the tests (`support/broker.rs`).

mod support;

use mediadeck::{
    Bluez, Cec, FakeBluez, FakeCards, FakeKeyboards, FakePhones, FakePlayer, FakeTv, Input, Overrides, Player,
    Privilege, Sound, Start,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use support::broker::Broker;

const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a change may take to show in the state.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
const PIXEL: &str = "A4:C3:F0:11:22:33";
const GALAXY: &str = "5C:CB:99:44:55:66";
/// The fake cards: the system default, a jack and a USB card.
const DEFAULT_CARD: &str = "default";
const JACK: &str = "plughw:CARD=Jack,DEV=0";
const USB: &str = "plughw:CARD=USB,DEV=0";
/// The pause key of a TV remote (HDMI-CEC user control code).
const REMOTE_PAUSE: u8 = 0x46;
/// A tone that plays is at least this loud on a card (RMS, 0..1).
const AUDIBLE: f64 = 0.01;
const NO_CONTENT: u16 = 204;
/// A user id that is not root.
const TEST_UID: u32 = 1000;

/// One running MediaDeck, on its own thread and runtime.
struct Deck {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    port: u16,
    data: PathBuf,
    phones: FakePhones,
    cards: FakeCards,
    keyboards: FakeKeyboards,
    player: FakePlayer,
}

impl Deck {
    fn start(name: &str, overrides: Overrides) -> Deck {
        Deck::start_with(name, overrides, FakePhones::new())
    }

    fn start_with(name: &str, overrides: Overrides, bluetooth: (FakePhones, FakeBluez)) -> Deck {
        let data = std::env::temp_dir().join(format!("mediadeck-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        Deck::start_in(data, overrides, bluetooth, Vec::new())
    }

    /// With a TV on HDMI 1 (/tv/cec0).
    fn start_with_tv(name: &str, tv: &FakeTv, overrides: Overrides) -> Deck {
        let data = std::env::temp_dir().join(format!("mediadeck-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        Deck::start_in(data, overrides, FakePhones::new(), vec![tv.clone()])
    }

    /// With these settings saved from an earlier run (JSON), and nothing set by the deployment.
    fn start_from_settings(name: &str, settings: serde_json::Value, tvs: Vec<FakeTv>) -> Deck {
        let data = std::env::temp_dir().join(format!("mediadeck-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        Deck::launch(data, Overrides::default(), FakePhones::new(), tvs)
    }

    /// MQTT stays off unless the test turns it on: no broker is looked for.
    fn start_in(data: PathBuf, overrides: Overrides, bluetooth: (FakePhones, FakeBluez), tvs: Vec<FakeTv>) -> Deck {
        let mqtt_enabled = overrides.mqtt_enabled.or(Some(false));
        Deck::launch(data, Overrides { mqtt_enabled, ..overrides }, bluetooth, tvs)
    }

    fn launch(data: PathBuf, overrides: Overrides, (phones, bluez): (FakePhones, FakeBluez), tvs: Vec<FakeTv>) -> Deck {
        let port = overrides.web_port.unwrap_or_else(free_port);
        let overrides = Overrides { web_port: Some(port), ..overrides };
        let keyboards = FakeKeyboards::new();
        let cards = FakeCards::new(&[(DEFAULT_CARD, "System default"), (JACK, "Jack"), (USB, "USB")]);
        let player = FakePlayer::default();
        let start = Start {
            data_dir: data.clone(),
            overrides,
            privilege: Privilege::Started { uid: TEST_UID },
            cec: Cec::Fake(tvs),
            bluez: Bluez::Fake(bluez),
            sound: Sound::Fake(cards.clone()),
            input: Input::Fake(keyboards.clone()),
            player: Player::Fake(player.clone()),
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(mediadeck::run(start, async {
                let _ = stopped.await;
            }));
        });
        let deck = Deck { stop: Some(stop), thread: Some(thread), port, data, phones, cards, keyboards, player };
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

    /// The state once `ready` holds; fails after a while.
    fn state_when(&self, what: &str, ready: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        let started = Instant::now();
        loop {
            let state = self.json("/api/state");
            if ready(&state) {
                return state;
            }
            assert!(started.elapsed() < SETTLE_TIMEOUT, "{what}: {state}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A phone pairs in the pairing window, as a user does.
    fn pair(&self, address: &str, name: &str) {
        assert_eq!(status(self.page_call("POST", "/api/pair").call()), NO_CONTENT);
        self.state_when("pairing opens", |s| s["pairing_secs_left"].as_u64() > Some(0));
        self.phones.pair(address, name);
        self.state_when("the phone shows up", |s| phone(s, address).is_some_and(|p| p["connected"] == true));
    }

    /// Wait until `ready` holds for the cards; fails after a while.
    fn cards_when(&self, what: &str, ready: impl Fn(&FakeCards) -> bool) {
        let started = Instant::now();
        while !ready(&self.cards) {
            assert!(started.elapsed() < SETTLE_TIMEOUT, "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A command to a device on HDMI 1, as the page sends it.
    fn tv_command(&self, target: serde_json::Value) {
        let cmd = serde_json::json!({ "id": "test", "from": "web", "action": "apply", "targets": [target] });
        assert_eq!(self.send_json("POST", "/tv/cec0/api/cmd", cmd).0, 200);
    }

    /// Wait until the port on HDMI 1 has found this device.
    fn tv_device(&self, id: &str) -> serde_json::Value {
        let started = Instant::now();
        loop {
            let state = self.json("/tv/cec0/api/state");
            if state["devices"].as_array().is_some_and(|d| d.iter().any(|x| x["id"] == id)) {
                return state;
            }
            assert!(started.elapsed() < SETTLE_TIMEOUT, "device {id} not found: {state}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Turn on "TV keys control the music" for HDMI 1, as the page does.
    fn link_tv(&self) {
        let node = self.json("/tv/cec0/api/state")["info"]["node"].clone();
        let links = serde_json::json!([{ "port": node, "tv_keys": true }]);
        assert_eq!(self.send_json("PUT", "/api/links", links).0, NO_CONTENT);
    }

    /// Turn on these cards as outputs.
    fn outputs(&self, devices: &[&str]) {
        let mut page = self.json("/api/config");
        let output = |device: &&str| serde_json::json!({ "device": device, "name": device, "enabled": true });
        page["outputs"] = devices.iter().map(output).collect();
        assert_eq!(self.put_json("/api/config", page).0, 200);
    }

    /// Turn Modules on or off, as Save on the Settings page does: `{"dlna": false}`.
    fn switch_modules(&self, switches: serde_json::Value) {
        assert_eq!(self.put_json("/api/modules", switches).0, NO_CONTENT);
    }

    /// Wait until a Module is in this state (on, off, not_found, failed).
    fn module_when(&self, id: &str, want: &str) -> serde_json::Value {
        self.state_when(&format!("{id} is {want}"), |s| module(s, id)["state"] == want)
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
            // MediaDeck panicked: fail the test with its panic, not a later timeout.
            if let Err(panic) = thread.join() {
                if !std::thread::panicking() {
                    std::panic::resume_unwind(panic);
                }
            }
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

/// A Module in the state's list.
fn module(state: &serde_json::Value, id: &str) -> serde_json::Value {
    let list = state["modules"].as_array().cloned().unwrap_or_default();
    list.into_iter().find(|m| m["id"] == id).unwrap_or_default()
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
    let script = ureq::get(&deck.url("/app/main.js")).call().unwrap();
    assert_eq!(script.content_type(), "text/javascript");
    assert_eq!(status(ureq::get(&deck.url("/app/nothing.js")).call()), 404);
    assert_eq!(status(deck.page_call("GET", "/tv/api/ports").call()), 404, "without an adapter there is no TV control");
}

#[test]
fn the_api_answers_only_its_own_page() {
    let deck = Deck::start("access", Overrides::default());
    assert_eq!(status(ureq::get(&deck.url("/api/state")).call()), 403);
    let state = deck.json("/api/state");
    assert_eq!(state["status"]["bluez_ok"], true, "the fake BlueZ answers");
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

    let again = Deck::start_in(data, Overrides::default(), FakePhones::new(), Vec::new());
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
    let deck = Deck::start_with("pairing", Overrides::default(), FakePhones::without_adapter());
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

/// A phone in the state's list of paired phones.
fn phone<'a>(state: &'a serde_json::Value, address: &str) -> Option<&'a serde_json::Value> {
    state["status"]["devices"].as_array()?.iter().find(|p| p["address"] == address)
}

#[test]
fn a_phone_pairs_only_while_the_board_is_visible() {
    let deck = Deck::start("pair-window", Overrides::default());
    deck.phones.pair(PIXEL, "Pixel 9");
    std::thread::sleep(Duration::from_millis(300));
    assert!(phone(&deck.json("/api/state"), PIXEL).is_none(), "hidden: no pairing");
    deck.pair(PIXEL, "Pixel 9");
    assert_eq!(status(deck.page_call("POST", "/api/pair/cancel").call()), NO_CONTENT);
    deck.state_when("pairing closes", |s| s["pairing_secs_left"] == 0);
}

#[test]
fn a_phone_plays_on_the_player_phones_play_on() {
    let deck = Deck::start("phone-plays", Overrides::default());
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    let state = deck.state_when("the phone's stream plays", |s| {
        s["source"] == "bluetooth" && s["status"]["stream"]["codec"].is_string()
    });
    assert_eq!(state["status"]["active_device"], PIXEL);
    assert_eq!(state["status"]["stream"]["sample_rate"], 44100);
    assert!(state["stats"]["packets"].as_u64() > Some(0));
    assert_eq!(state["stats"]["decode_errors"], 0, "the phone's SBC decodes");
    deck.phones.pause(PIXEL);
    deck.state_when("the stream ends", |s| s["source"] == "idle");
}

#[test]
fn the_phone_that_plays_last_gets_the_sound() {
    let deck = Deck::start("two-phones", Overrides::default());
    deck.pair(PIXEL, "Pixel 9");
    deck.pair(GALAXY, "Galaxy Tab");
    deck.phones.play(PIXEL);
    deck.state_when("the first phone plays", |s| s["status"]["active_device"] == PIXEL && s["source"] == "bluetooth");
    deck.phones.play(GALAXY);
    deck.state_when("the second phone takes over", |s| s["status"]["active_device"] == GALAXY);
    assert!(deck.phones.asked().contains(&format!("{PIXEL} pause")), "{:?}", deck.phones.asked());
}

#[test]
fn the_page_pauses_the_phone() {
    let deck = Deck::start("media-keys", Overrides::default());
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.state_when("the phone plays", |s| s["source"] == "bluetooth");
    assert_eq!(status(deck.page_call("POST", "/api/media/pause").call()), NO_CONTENT);
    deck.state_when("the stream stops", |s| s["source"] == "idle");
    assert!(deck.phones.asked().contains(&format!("{PIXEL} pause")));
}

#[test]
fn a_phone_is_heard_on_the_card() {
    let deck = Deck::start("heard", Overrides::default());
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.cards_when("the tone plays on the default card", |c| c.level(DEFAULT_CARD) > AUDIBLE);
    let state = deck.state_when("the output plays", |s| s["players"][0]["output_states"][0]["state"] == "playing");
    assert_eq!(state["players"][0]["output_states"][0]["device"], DEFAULT_CARD);
    deck.phones.pause(PIXEL);
    deck.cards_when("silence after the pause", |c| c.level(DEFAULT_CARD) < AUDIBLE);
}

#[test]
fn the_volume_changes_what_the_card_plays() {
    let deck = Deck::start("volume", Overrides::default());
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    let set = |volume: u8| {
        let body = serde_json::json!({ "volume": volume });
        assert_eq!(deck.send_json("POST", "/api/players/default/volume", body).0, NO_CONTENT);
    };
    set(100);
    deck.cards_when("loud", |c| c.level(DEFAULT_CARD) > AUDIBLE);
    std::thread::sleep(Duration::from_millis(300)); // the last 100 ms are all at this volume
    let loud = deck.cards.level(DEFAULT_CARD);
    set(30);
    deck.cards_when("quieter", |c| c.level(DEFAULT_CARD) < loud / 2.0);
    assert!(deck.cards.level(DEFAULT_CARD) > 0.0, "quieter, not silent");
}

#[test]
fn a_phone_is_told_how_late_the_sound_plays() {
    let deck = Deck::start("phone-delay", Overrides::default());
    let mut page = deck.json("/api/config");
    page["latency_ms"] = 250.into();
    page["outputs"][0]["delay_ms"] = 120.into();
    assert_eq!(deck.put_json("/api/config", page).0, 200);
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    tv_when("the phone hears it, to hold its video back", || {
        deck.phones.asked().contains(&format!("{PIXEL} delay 370 ms"))
    });
}

#[test]
fn a_group_plays_the_same_on_its_cards() {
    let deck = Deck::start("group-plays", Overrides::default());
    deck.outputs(&[JACK, USB]);
    let group = serde_json::json!({ "name": "Speakers", "default_volume": 60, "outputs": [JACK, USB] });
    assert_eq!(deck.send_json("POST", "/api/groups", group).0, 200);
    deck.state_when("phones play on the group", |s| s["phones_play_on"] == "g1");
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.cards_when("both cards play", |c| c.level(JACK) > AUDIBLE && c.level(USB) > AUDIBLE);
    assert!(!deck.cards.is_open(DEFAULT_CARD), "the default card is not an output");
}

#[test]
fn a_shared_card_plays_while_another_program_uses_it() {
    let deck = Deck::start("shared-card", Overrides::default());
    let mut page = deck.json("/api/config");
    page["outputs"] = serde_json::json!([{ "device": JACK, "name": "Jack", "enabled": true, "share": true }]);
    assert_eq!(deck.put_json("/api/config", page).0, 200);
    deck.cards.hold(JACK, true);
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.cards_when("the phone plays on it anyway", |c| c.level(JACK) > AUDIBLE);
}

#[test]
fn a_card_another_program_holds_is_reported() {
    let deck = Deck::start("held", Overrides::default());
    deck.outputs(&[JACK]);
    deck.cards.hold(JACK, true);
    assert_eq!(status(deck.page_call("POST", "/api/checks").call()), NO_CONTENT);
    let state = deck.state_when("the problem shows", |s| {
        s["problems"].as_array().is_some_and(|l| l.iter().any(|p| p["id"] == format!("output:{JACK}")))
    });
    let problem = state["problems"].as_array().unwrap().iter().find(|p| p["id"] == format!("output:{JACK}")).unwrap();
    assert!(problem["title"].as_str().unwrap().contains("used by another program"), "{problem}");
    deck.cards.hold(JACK, false);
    assert_eq!(status(deck.page_call("POST", "/api/checks").call()), NO_CONTENT);
    deck.state_when("the problem goes", |s| {
        !s["problems"].as_array().is_some_and(|l| l.iter().any(|p| p["id"] == format!("output:{JACK}")))
    });
}

/// Wait for something the fake TV shows.
fn tv_when(what: &str, ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < SETTLE_TIMEOUT, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_page_turns_the_tv_off() {
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("tv-off", &tv, Overrides::default());
    deck.tv_device("tv");
    tv_when("the page shows the TV on", || deck.json("/tv/cec0/api/state")["state"]["devices"]["tv"]["power"] == "on");
    let ports = deck.json("/tv/api/ports");
    assert_eq!(ports["ports"][0]["tv"], "Living room TV", "the port is named after its TV");
    deck.tv_command(serde_json::json!({ "device": "tv", "power": "standby" }));
    tv_when("the TV turns off", || !tv.tv_on());
}

fn port_problem(deck: &Deck, id: &str) -> bool {
    deck.json("/tv/cec0/api/state")["problems"].as_array().is_some_and(|list| list.iter().any(|p| p["id"] == id))
}

#[test]
fn an_hdmi_port_another_program_holds_is_left_alone() {
    let tv = FakeTv::new();
    tv.held_by("HomeAssistant");
    let deck = Deck::start_with_tv("cec-held", &tv, Overrides::default());
    tv_when("the port says another program uses it", || port_problem(&deck, "cec_busy"));
    assert_eq!(tv.board_name(), "HomeAssistant", "its addresses stay as the other program set them");
}

#[test]
fn an_hdmi_port_another_program_follows_is_left_alone() {
    let tv = FakeTv::new();
    tv.follower_taken();
    let deck = Deck::start_with_tv("cec-follower", &tv, Overrides::default());
    tv_when("the port says another program uses it", || port_problem(&deck, "cec_busy"));
    assert_eq!(tv.board_name(), "", "nothing is claimed");
}

/// Start or end an Activity as the page does, once the board offers it.
fn activity(deck: &Deck, id: &str, action: &str) {
    deck.state_when(&format!("{id} is offered"), |s| {
        s["activities"]["list"].as_array().is_some_and(|l| l.iter().any(|a| a["id"] == id))
    });
    let path = format!("/api/activities/{id}/{action}");
    assert_eq!(status(deck.page_call("POST", &path).call()), NO_CONTENT, "{path}");
}

fn active(deck: &Deck) -> Vec<String> {
    let state = deck.json("/api/state");
    let list = state["activities"]["list"].as_array().cloned().unwrap_or_default();
    list.iter().filter(|a| a["active"] == true).map(|a| a["id"].as_str().unwrap().to_string()).collect()
}

#[test]
fn music_turns_the_receiver_on_and_all_off_turns_everything_off() {
    let tv = FakeTv::with_receiver();
    let deck = Deck::start_with_tv("activities", &tv, Overrides::default());
    deck.tv_device("audio");
    activity(&deck, "music", "start");
    tv_when("the receiver turns on", || tv.receiver_on());
    assert_eq!(active(&deck), ["music"]);
    let connections = deck.json("/api/state")["activities"]["connections"].clone();
    assert!(
        connections
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["from"].as_str().unwrap().ends_with("/audio") && c["input"] == 1),
        "the receiver is on input 1 of the TV: {connections}"
    );

    activity(&deck, "all_off", "start");
    tv_when("everything turns off", || !tv.tv_on() && !tv.receiver_on());
    assert_eq!(active(&deck), ["all_off"], "switching ends Music");
    activity(&deck, "all_off", "end");
    assert!(active(&deck).is_empty());
    assert!(!tv.tv_on() && !tv.receiver_on(), "ending All off leaves things off");
}

#[test]
fn music_without_a_receiver_shows_the_board_on_the_tv() {
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("activities-tv", &tv, Overrides::default());
    deck.tv_device("tv");
    activity(&deck, "all_off", "start");
    tv_when("the TV turns off", || !tv.tv_on());
    activity(&deck, "music", "start");
    tv_when("the TV turns on and shows the board", || tv.tv_on() && tv.tv_input() == tv.board_address());
    assert_eq!(active(&deck), ["music"]);
}

/// The key of the first fake HDMI port, as Activities name it.
const PORT: &str = "fake-hdmi0";

#[test]
fn a_rule_starts_the_users_own_activity_when_a_phone_plays() {
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("own-activity", &tv, Overrides::default());
    deck.tv_device("tv");
    let own = serde_json::json!([{
        "id": "screen_off",
        "name": "Screen off",
        "settings": [{ "port": PORT, "device": "tv", "field": "power", "value": "standby" }],
        "restore_on_end": true,
    }]);
    assert_eq!(deck.send_json("PUT", "/api/activities/own", own.clone()).0, NO_CONTENT);
    let bad = serde_json::json!([{ "id": "Bad id", "name": "", "settings": [], "restore_on_end": true }]);
    assert_eq!(deck.send_json("PUT", "/api/activities/own", bad).0, 400, "an Activity that can't run is refused");
    assert_eq!(deck.send_json("PUT", "/api/activities/own", own).0, NO_CONTENT);
    let rules =
        serde_json::json!([{ "when": "playing", "source": "bluetooth", "then": "start", "activity": "screen_off" }]);
    assert_eq!(deck.send_json("PUT", "/api/activities/rules", rules).0, NO_CONTENT);
    assert_eq!(deck.json("/api/activities/rules")[0]["activity"], "screen_off");

    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    tv_when("the rule turns the TV off", || !tv.tv_on());
    assert_eq!(active(&deck), ["screen_off"]);
    activity(&deck, "screen_off", "end");
    assert!(active(&deck).is_empty());
    assert!(!tv.tv_on(), "putting things back never wakes the TV");
}

#[test]
fn drawn_connections_show_next_to_the_hdmi_ones() {
    let tv = FakeTv::with_receiver();
    let deck = Deck::start_with_tv("drawn", &tv, Overrides::default());
    let cable =
        serde_json::json!([{ "from": format!("{PORT}/board"), "to": "Amplifier", "input": 2, "cable": "optical" }]);
    assert_eq!(deck.send_json("PUT", "/api/activities/connections", cable).0, NO_CONTENT);
    deck.state_when("both kinds of Connection are listed", |s| {
        let list = s["activities"]["connections"].as_array().cloned().unwrap_or_default();
        list.iter().any(|c| c["drawn"] == true && c["to"] == "Amplifier" && c["cable"] == "optical")
            && list.iter().any(|c| c["drawn"] == false && c["cable"] == "hdmi")
    });
    let wrong = serde_json::json!([{ "from": "a", "to": "a", "input": 1, "cable": "usb" }]);
    assert_eq!(deck.send_json("PUT", "/api/activities/connections", wrong).0, 400);
}

#[test]
fn home_assistant_switches_activities() {
    let broker = Broker::start();
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("activity-select", &tv, mqtt_to(&broker));
    deck.tv_device("tv");
    let base = board_availability(&broker).trim_end_matches("/availability").to_string();
    tv_when("the Activity select lists All off", || {
        let topics = broker.retained_topics("homeassistant/select/+/activity/config");
        topics.first().and_then(|t| broker.retained(t)).is_some_and(|c| c.contains("All off") && c.contains("None"))
    });
    broker.publish(&format!("{base}/activity/set"), "All off");
    tv_when("Home Assistant turns everything off", || !tv.tv_on());
    tv_when("the select shows it", || broker.retained(&format!("{base}/activity")).as_deref() == Some("All off"));
    broker.publish(&format!("{base}/activity/set"), "None");
    deck.state_when("no Activity runs", |_| active(&deck).is_empty());
}

#[test]
fn the_page_turns_the_receiver_up() {
    let tv = FakeTv::with_receiver();
    let deck = Deck::start_with_tv("receiver-volume", &tv, Overrides::default());
    deck.tv_device("audio");
    let before = tv.receiver_volume().unwrap();
    deck.tv_command(serde_json::json!({ "device": "audio", "volume": "up" }));
    tv_when("the receiver is louder", || tv.receiver_volume() > Some(before));
}

#[test]
fn a_rule_turns_the_receiver_on_when_a_phone_connects() {
    let tv = FakeTv::with_receiver();
    let deck = Deck::start_with_tv("receiver-on", &tv, Overrides::default());
    deck.tv_device("audio");
    let rules = serde_json::json!([{ "when": "phone_connected", "then": "start", "activity": "music" }]);
    assert_eq!(deck.send_json("PUT", "/api/activities/rules", rules).0, NO_CONTENT);
    assert!(!tv.receiver_on());
    deck.pair(PIXEL, "Pixel 9");
    tv_when("the receiver turns on", || tv.receiver_on());
}

#[test]
fn the_tv_remote_pauses_the_phone() {
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("tv-remote", &tv, Overrides::default());
    deck.tv_device("tv");
    deck.link_tv();
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.state_when("the phone plays", |s| s["playback"] == "playing");
    tv.press(REMOTE_PAUSE);
    deck.state_when("the phone is paused", |s| s["source"] == "idle");
    assert!(deck.phones.asked().contains(&format!("{PIXEL} pause")), "{:?}", deck.phones.asked());
}

#[test]
fn a_paired_phones_keyboard_works_the_tv() {
    let tv = FakeTv::with_receiver();
    let deck = Deck::start_with_tv("phone-keys", &tv, Overrides::default());
    deck.tv_device("tv");
    deck.keyboards.connect(GALAXY, "Not paired");
    deck.pair(PIXEL, "Pixel 9");
    deck.keyboards.connect(PIXEL, "Pixel 9");
    tv_when("the board reads the phone's keyboard", || deck.keyboards.is_read(PIXEL));
    assert!(!deck.keyboards.is_read(GALAXY), "a keyboard of a phone that is not paired is left alone");

    deck.keyboards.press(PIXEL, evdev::KeyCode::KEY_UP);
    tv_when("the TV gets the up key", || tv.sent().iter().any(|f| f == "40:44:01"));
    deck.tv_device("audio");
    let before = tv.receiver_volume().unwrap();
    deck.keyboards.press(PIXEL, evdev::KeyCode::KEY_VOLUMEUP);
    tv_when("the volume key reaches the receiver", || tv.receiver_volume() > Some(before));
}

/// MQTT to the test broker.
fn mqtt_to(broker: &Broker) -> Overrides {
    let host = Some("127.0.0.1".to_string());
    Overrides { mqtt_enabled: Some(true), mqtt_host: host, mqtt_port: Some(broker.port()), ..Default::default() }
}

/// The board's availability topic (its last will), once the board connected.
fn board_availability(broker: &Broker) -> String {
    let started = Instant::now();
    loop {
        let board = broker.retained_topics("mediadeck/+/availability").into_iter().find(|t| !t.contains("_tv_"));
        if let Some(topic) = board.filter(|t| broker.retained(t).as_deref() == Some("online")) {
            return topic;
        }
        assert!(started.elapsed() < SETTLE_TIMEOUT, "the board never went online");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn home_assistant_sees_the_board_through_one_connection() {
    let broker = Broker::start();
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("mqtt-board", &tv, mqtt_to(&broker));
    let board = board_availability(&broker);
    tv_when("the TV's power entity is announced", || {
        !broker.retained_topics("homeassistant/+/+/tv_power/config").is_empty()
    });
    let topic = &broker.retained_topics("homeassistant/+/+/tv_power/config")[0];
    let config: serde_json::Value = serde_json::from_str(&broker.retained(topic).unwrap()).unwrap();
    assert_eq!(config["availability"][0]["topic"], board, "TV entities go offline with the board");
    assert_eq!(broker.connections(), 1, "the sound and the HDMI port share one connection");
    deck.stop();
    tv_when("the last will marks the board offline", || broker.retained(&board).as_deref() == Some("offline"));
}

#[test]
fn a_disabled_receiver_leaves_home_and_home_assistant() {
    let broker = Broker::start();
    let tv = FakeTv::with_receiver();
    let deck = Deck::start_with_tv("disable", &tv, mqtt_to(&broker));
    deck.tv_device("audio");
    let entity = "homeassistant/+/+/audio_power/config";
    tv_when("the receiver's power entity is announced", || {
        broker.retained_topics(entity).iter().any(|t| broker.retained(t).is_some_and(|c| !c.is_empty()))
    });
    assert_eq!(deck.send_json("POST", "/tv/cec0/api/devices/audio/disable", serde_json::json!({})).0, 200);
    let state = deck.json("/tv/cec0/api/state");
    let ids = |list: &serde_json::Value| list.as_array().unwrap().iter().map(|d| d["id"].clone()).collect::<Vec<_>>();
    assert!(!ids(&state["devices"]).contains(&"audio".into()), "it leaves Home");
    assert_eq!(ids(&state["disabled"]), ["audio"], "the settings still list it");
    tv_when("its entities are removed", || {
        broker.retained_topics(entity).iter().all(|t| broker.retained(t).is_none_or(|c| c.is_empty()))
    });
    assert_eq!(deck.send_json("POST", "/tv/cec0/api/devices/audio/enable", serde_json::json!({})).0, 200);
    assert!(ids(&deck.json("/tv/cec0/api/state")["devices"]).contains(&"audio".into()), "enabled again");
}

#[test]
fn home_assistant_sets_the_volume() {
    let broker = Broker::start();
    let deck = Deck::start("mqtt-volume", mqtt_to(&broker));
    let base = board_availability(&broker).trim_end_matches("/availability").to_string();
    // The state is published after the commands are subscribed.
    tv_when("the board publishes its state", || broker.retained(&format!("{base}/state")).is_some());
    broker.publish(&format!("{base}/cmd/volume"), "40");
    deck.state_when("the volume follows Home Assistant", |s| s["volume"] == 40);
    tv_when("the new volume is published", || {
        broker.retained(&format!("{base}/state")).is_some_and(|s| s.contains("\"volume\":40"))
    });
}

#[test]
fn every_module_is_listed_with_its_state() {
    let deck = Deck::start("modules", Overrides::default());
    let state = deck.module_when("bluetooth", "on");
    let ids: Vec<_> = state["modules"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["bluetooth", "sound_cards", "dlna", "hdmi_cec", "display", "mqtt"]);
    deck.module_when("sound_cards", "on");
    deck.module_when("hdmi_cec", "not_found");
    deck.module_when("mqtt", "off");
    assert_eq!(module(&state, "mqtt")["locked"], true, "the tests turn MQTT off as a deployment does");
    assert_eq!(deck.put_json("/api/modules", serde_json::json!({ "bluez": false })).0, 400);
}

#[test]
fn a_module_lists_what_it_adds_while_it_is_on() {
    let deck = Deck::start("contributions", Overrides::default());
    let state = deck.module_when("bluetooth", "on");
    let bluetooth = module(&state, "bluetooth");
    let kinds: Vec<_> = bluetooth["contributions"].as_array().unwrap().iter().map(|c| c["kind"].clone()).collect();
    assert!(kinds.contains(&serde_json::json!("source")) && kinds.contains(&serde_json::json!("trigger")));
    assert_eq!(bluetooth["parts"][0], serde_json::json!({ "place": "menu", "part": "phones" }));

    deck.switch_modules(serde_json::json!({ "bluetooth": false }));
    let state = deck.module_when("bluetooth", "off");
    let bluetooth = module(&state, "bluetooth");
    assert_eq!(bluetooth["contributions"], serde_json::json!([]), "nothing while it is off");
    assert_eq!(bluetooth["parts"][0]["part"], "phones", "the page still learns which parts to hide");
}

#[test]
fn the_dlna_module_turns_its_renderers_on_and_off() {
    let deck = Deck::start("dlna-module", Overrides::default());
    let description = || status(ureq::get(&deck.url("/dlna/default/description.xml")).call());
    assert_eq!(description(), 200);
    deck.switch_modules(serde_json::json!({ "dlna": false }));
    deck.module_when("dlna", "off");
    assert_eq!(description(), 404, "no renderer while DLNA is off");
    assert_eq!(deck.json("/api/modules")["dlna"], false);
    deck.switch_modules(serde_json::json!({ "dlna": true }));
    assert_eq!(description(), 200);
}

#[test]
fn bluetooth_turned_off_lets_go_of_the_phones_until_it_is_on_again() {
    let deck = Deck::start("bluetooth-module", Overrides::default());
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.cards_when("the phone is heard", |c| c.level(DEFAULT_CARD) > AUDIBLE);

    deck.switch_modules(serde_json::json!({ "bluetooth": false }));
    deck.module_when("bluetooth", "off");
    deck.state_when("no phone is shown", |s| phone(s, PIXEL).is_none() && s["source"] == "idle");
    deck.cards_when("the phone is not heard", |c| c.level(DEFAULT_CARD) < AUDIBLE);
    assert_eq!(status(deck.page_call("POST", "/api/pair").call()), NO_CONTENT);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(deck.json("/api/state")["pairing_secs_left"], 0, "no pairing while Bluetooth is off");

    deck.switch_modules(serde_json::json!({ "bluetooth": true }));
    deck.module_when("bluetooth", "on");
    deck.state_when("the paired phone is back", |s| phone(s, PIXEL).is_some());
    deck.phones.play(PIXEL);
    deck.cards_when("the phone is heard again", |c| c.level(DEFAULT_CARD) > AUDIBLE);
}

#[test]
fn sound_cards_turned_off_close_every_card() {
    let deck = Deck::start("cards-module", Overrides::default());
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.cards_when("the phone is heard", |c| c.level(DEFAULT_CARD) > AUDIBLE);

    deck.switch_modules(serde_json::json!({ "sound_cards": false }));
    deck.cards_when("the card is closed", |c| !c.is_open(DEFAULT_CARD));
    let state = deck.module_when("sound_cards", "off");
    let problems = state["problems"].as_array().unwrap();
    assert!(problems.iter().any(|p| p["id"] == "sound_cards_off"), "a Source with no output is reported");

    deck.switch_modules(serde_json::json!({ "sound_cards": true }));
    deck.cards_when("the phone is heard again", |c| c.level(DEFAULT_CARD) > AUDIBLE);
    deck.state_when("the problem goes", |s| {
        !s["problems"].as_array().is_some_and(|l| l.iter().any(|p| p["id"] == "sound_cards_off"))
    });
}

#[test]
fn hdmi_cec_turned_off_closes_every_port() {
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("cec-module", &tv, Overrides::default());
    deck.tv_device("tv");
    let started = |deck: &Deck| deck.json("/tv/api/ports")["ports"][0]["started"].clone();
    assert_eq!(started(&deck), true);

    deck.switch_modules(serde_json::json!({ "hdmi_cec": false }));
    deck.module_when("hdmi_cec", "off");
    assert_eq!(started(&deck), false);
    assert_eq!(deck.json("/tv/api/ports")["ports"][0]["enabled"], true, "the port keeps its own switch");

    deck.switch_modules(serde_json::json!({ "hdmi_cec": true }));
    deck.module_when("hdmi_cec", "on");
    deck.tv_device("tv");
    deck.tv_command(serde_json::json!({ "device": "tv", "power": "standby" }));
    tv_when("the TV turns off", || !tv.tv_on());
}

#[test]
fn mqtt_turned_off_leaves_home_assistant_entities_unavailable() {
    let broker = Broker::start();
    let settings = serde_json::json!({ "mqtt": { "enabled": true, "host": "127.0.0.1", "port": broker.port() } });
    let deck = Deck::start_from_settings("mqtt-module", settings, Vec::new());
    let board = board_availability(&broker);
    let base = board.trim_end_matches("/availability").to_string();
    tv_when("the board publishes its state", || broker.retained(&format!("{base}/state")).is_some());

    deck.switch_modules(serde_json::json!({ "mqtt": false }));
    deck.module_when("mqtt", "off");
    tv_when("the board says it is offline", || broker.retained(&board).as_deref() == Some("offline"));
    assert!(broker.retained(&format!("{base}/state")).is_some(), "entities stay, unavailable");

    deck.switch_modules(serde_json::json!({ "mqtt": true }));
    deck.module_when("mqtt", "on");
    tv_when("the board is online again", || broker.retained(&board).as_deref() == Some("online"));
}

/// The whole program with a fake TV, receiver and phone, for looking at the page in a browser:
/// `MEDIADECK_DEMO_PORT=8790 cargo test --test app demo -- --ignored --nocapture`, then open
/// http://localhost:8790. It runs for `MEDIADECK_DEMO_SECS` (600 by default).
#[test]
#[ignore]
fn demo() {
    let var = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let tv = FakeTv::with_receiver();
    let overrides = Overrides { web_port: Some(var("MEDIADECK_DEMO_PORT", 8790) as u16), ..Default::default() };
    let deck = Deck::start_with_tv("demo", &tv, overrides);
    deck.tv_device("audio");
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    video_output(&deck);
    show(&deck, "http://192.168.0.20/holiday.jpg");
    println!("MediaDeck runs at {}", deck.url("/"));
    std::thread::sleep(Duration::from_secs(var("MEDIADECK_DEMO_SECS", 600)));
}

/// Set the first output (the system default card) to "Video & Audio", as the Outputs page does.
fn video_output(deck: &Deck) {
    let mut page = deck.json("/api/config");
    page["outputs"][0]["use_for"] = serde_json::json!("video");
    assert_eq!(deck.put_json("/api/config", page).0, 200);
    deck.state_when("the screen is ready", |s| s["screen"]["state"] == "black");
}

fn show(deck: &Deck, uri: &str) -> u16 {
    deck.send_json("POST", "/api/screen", serde_json::json!({ "uri": uri, "title": "Holiday" })).0
}

#[test]
fn a_photo_shows_next_to_the_music_and_a_video_with_sound_pauses_the_phone() {
    let tv = FakeTv::new();
    let deck = Deck::start_with_tv("screen", &tv, Overrides::default());
    deck.tv_device("tv");
    deck.tv_command(serde_json::json!({ "device": "tv", "power": "standby" }));
    tv_when("the TV is off", || !tv.tv_on());
    video_output(&deck);
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.state_when("the phone plays", |s| s["source"] == "bluetooth");

    assert_eq!(show(&deck, "http://ha.local/media/beach.jpg?authSig=secret"), NO_CONTENT);
    let state = deck.state_when("the photo shows", |s| s["screen"]["state"] == "photo");
    assert_eq!(state["screen"]["uri"], "http://ha.local/media/beach.jpg", "no token on the page");
    assert_eq!(state["source"], "bluetooth", "a photo never takes the sound");
    tv_when("the TV turns on and shows the board", || tv.tv_on() && tv.tv_input() == tv.board_address());

    assert_eq!(show(&deck, "http://ha.local/media/film.mp4"), NO_CONTENT);
    deck.state_when("the video plays with the sound", |s| s["screen"]["state"] == "playing" && s["source"] == "video");
    assert!(deck.phones.asked().contains(&format!("{PIXEL} pause")), "{:?}", deck.phones.asked());
    let told = deck.player.told();
    assert!(told.iter().any(|c| c.contains(r#""cmd":"video""#) && c.contains(r#""sound":true"#)), "{told:?}");
    deck.cards_when("the video's sound plays", |c| c.level(DEFAULT_CARD) > AUDIBLE);

    deck.player.end_video();
    deck.state_when("the screen is black again", |s| s["screen"]["state"] == "black");
    deck.state_when("the phone plays again", |s| s["source"] == "bluetooth");
    assert!(deck.phones.asked().contains(&format!("{PIXEL} play")));
    tv_when("the TV goes back to standby", || !tv.tv_on());
}

#[test]
fn a_videos_sound_plays_on_every_output_of_its_group() {
    let deck = Deck::start("screen-group", Overrides::default());
    deck.outputs(&[DEFAULT_CARD, JACK]);
    let group = serde_json::json!({ "name": "Living room", "default_volume": 60, "outputs": [DEFAULT_CARD, JACK] });
    assert_eq!(deck.send_json("POST", "/api/groups", group).0, 200);
    video_output(&deck);
    assert_eq!(show(&deck, "http://ha.local/media/film.mp4"), NO_CONTENT);
    deck.state_when("the video plays with the sound", |s| s["screen"]["state"] == "playing" && s["source"] == "video");
    deck.cards_when("both cards play it", |c| c.level(DEFAULT_CARD) > AUDIBLE && c.level(JACK) > AUDIBLE);
    deck.player.end_video();
    deck.cards_when("the sound ends with the video", |c| c.level(JACK) < AUDIBLE);
}

#[test]
fn a_phone_that_starts_playing_pauses_the_video() {
    let deck = Deck::start("screen-phone", Overrides::default());
    video_output(&deck);
    deck.pair(PIXEL, "Pixel 9");
    assert_eq!(show(&deck, "http://ha.local/media/film.mkv"), NO_CONTENT);
    deck.state_when("the video plays", |s| s["screen"]["state"] == "playing" && s["source"] == "video");
    deck.phones.play(PIXEL);
    deck.state_when("the phone has the sound, the video waits", |s| {
        s["source"] == "bluetooth" && s["screen"]["state"] == "paused"
    });
    assert!(deck.player.told().iter().any(|c| c.contains(r#""cmd":"suspend""#)));
    deck.phones.pause(PIXEL);
    assert_eq!(status(deck.page_call("POST", "/api/screen/resume").call()), NO_CONTENT);
    deck.state_when("the video goes on", |s| s["screen"]["state"] == "playing" && s["source"] == "video");
}

#[test]
fn a_silent_video_plays_next_to_the_music() {
    let deck = Deck::start("screen-silent", Overrides::default());
    video_output(&deck);
    deck.player.silent_videos(true);
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    deck.state_when("the phone plays", |s| s["source"] == "bluetooth");
    assert_eq!(show(&deck, "http://ha.local/media/clip.webm"), NO_CONTENT);
    let state = deck.state_when("the video plays", |s| s["screen"]["state"] == "playing");
    assert_eq!(state["source"], "bluetooth");
    assert!(!deck.phones.asked().contains(&format!("{PIXEL} pause")));
}

#[test]
fn a_crashed_player_starts_again_and_the_music_goes_on() {
    let deck = Deck::start("screen-crash", Overrides::default());
    video_output(&deck);
    deck.pair(PIXEL, "Pixel 9");
    deck.phones.play(PIXEL);
    assert_eq!(show(&deck, "http://ha.local/media/beach.jpg"), NO_CONTENT);
    deck.state_when("the photo shows", |s| s["screen"]["state"] == "photo");
    let started = deck.player.started();
    deck.player.crash();
    tv_when("the player started again", || deck.player.started() > started);
    deck.state_when("the photo shows again", |s| s["screen"]["state"] == "photo" && s["source"] == "bluetooth");
    deck.cards_when("the music never stopped", |c| c.level(DEFAULT_CARD) > AUDIBLE);
}

#[test]
fn nothing_shows_without_a_video_output_and_only_pictures_show() {
    let deck = Deck::start("screen-none", Overrides::default());
    deck.module_when("display", "on");
    assert_eq!(show(&deck, "http://ha.local/media/beach.jpg"), 409, "no output is set to Video & Audio");
    video_output(&deck);
    assert_eq!(show(&deck, "http://ha.local/media/song.mp3"), 409, "sound goes to the players");
    assert_eq!(show(&deck, "file:///etc/passwd"), 409);
    deck.switch_modules(serde_json::json!({ "display": false }));
    let state = deck.module_when("display", "off");
    assert_eq!(state["screen"]["state"], "off");
}

/// A SOAP action on the renderer of `player`.
fn dlna(deck: &Deck, player: &str, action: &str, args: &str) -> (u16, String) {
    let body = format!(
        r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:{action} xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"><InstanceID>0</InstanceID>{args}</u:{action}></s:Body></s:Envelope>"#
    );
    let call = ureq::post(&deck.url(&format!("/dlna/{player}/control/AVTransport")))
        .set("SOAPACTION", &format!("\"urn:schemas-upnp-org:service:AVTransport:1#{action}\""))
        .set("Content-Type", "text/xml");
    match call.send_string(&body) {
        Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn dlna_sends_photos_to_the_screen() {
    let deck = Deck::start("screen-dlna", Overrides::default());
    let photo = "<CurrentURI>http://ha.local/media/beach.jpg</CurrentURI><CurrentURIMetaData>&lt;DIDL-Lite&gt;&lt;item&gt;&lt;dc:title&gt;Beach&lt;/dc:title&gt;&lt;upnp:class&gt;object.item.imageItem.photo&lt;/upnp:class&gt;&lt;/item&gt;&lt;/DIDL-Lite&gt;</CurrentURIMetaData>";
    assert_eq!(dlna(&deck, "default", "SetAVTransportURI", photo).0, 500, "no screen yet: refused");
    video_output(&deck);
    assert_eq!(dlna(&deck, "default", "SetAVTransportURI", photo).0, 200);
    assert_eq!(dlna(&deck, "default", "Play", "<Speed>1</Speed>").0, 200);
    let state = deck.state_when("the photo shows", |s| s["screen"]["state"] == "photo");
    assert_eq!(state["screen"]["title"], "Beach");
    let (_, info) = dlna(&deck, "default", "GetTransportInfo", "");
    assert!(info.contains("PLAYING"), "{info}");
    assert_eq!(dlna(&deck, "default", "Stop", "").0, 200);
    deck.state_when("the screen is black", |s| s["screen"]["state"] == "black");
}

#[test]
fn home_assistant_puts_a_photo_on_the_tv() {
    let broker = Broker::start();
    let deck = Deck::start("screen-mqtt", mqtt_to(&broker));
    video_output(&deck);
    let base = board_availability(&broker).trim_end_matches("/availability").to_string();
    tv_when("Home Assistant has the Screen entities", || {
        !broker.retained_topics("homeassistant/button/+/screen_off/config").is_empty()
    });
    broker.publish(&format!("{base}/cmd/screen"), r#"{"uri": "http://ha.local/media/beach.jpg", "title": "Beach"}"#);
    deck.state_when("the photo shows", |s| s["screen"]["state"] == "photo");
    broker.publish(&format!("{base}/cmd/screen"), "stop");
    deck.state_when("the screen is black", |s| s["screen"]["state"] == "black");
}

/// Serves a 30 s tone as a WAV file at the returned URL; the count says how often it was asked.
fn music_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    const RATE: u32 = 8000;
    let samples: Vec<u8> = (0..RATE * 30)
        .flat_map(|i| (((i as f64 * 440.0 * std::f64::consts::TAU / RATE as f64).sin() * 9000.0) as i16).to_le_bytes())
        .collect();
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + samples.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes()); // PCM
    wav.extend(1u16.to_le_bytes()); // mono
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((samples.len() as u32).to_le_bytes());
    wav.extend(samples);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/song.wav", listener.local_addr().unwrap());
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let wav = wav.clone();
            std::thread::spawn(move || {
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let head =
                    format!("HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n", wav.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&wav);
            });
        }
    });
    (url, asked)
}

#[test]
fn dlna_music_goes_on_after_a_video() {
    let deck = Deck::start("screen-dlna-music", Overrides::default());
    video_output(&deck);
    let (song, asked) = music_server();
    let uri = format!("<CurrentURI>{song}</CurrentURI><CurrentURIMetaData></CurrentURIMetaData>");
    assert_eq!(dlna(&deck, "default", "SetAVTransportURI", &uri).0, 200);
    assert_eq!(dlna(&deck, "default", "Play", "<Speed>1</Speed>").0, 200);
    deck.cards_when("the song plays", |c| c.level(DEFAULT_CARD) > AUDIBLE);

    assert_eq!(show(&deck, "http://ha.local/media/film.mp4"), NO_CONTENT);
    deck.state_when("the video has the sound", |s| s["source"] == "video");
    deck.player.end_video();
    deck.state_when("the song plays again", |s| s["source"] == "network");
    deck.cards_when("and is heard", |c| c.level(DEFAULT_CARD) > AUDIBLE);
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 2, "asked again, from where it stopped");
    let (_, info) = dlna(&deck, "default", "GetTransportInfo", "");
    assert!(info.contains("PLAYING"), "{info}");
}

#[test]
fn a_module_turned_off_leaves_its_home_assistant_entities_unavailable() {
    let broker = Broker::start();
    let deck = Deck::start("mqtt-modules", mqtt_to(&broker));
    let base = board_availability(&broker).trim_end_matches("/availability").to_string();
    let running = |module: &str| {
        let state = broker.retained(&format!("{base}/state")).unwrap_or_default();
        serde_json::from_str::<serde_json::Value>(&state).unwrap_or_default()["modules"][module].clone()
    };
    tv_when("Bluetooth runs", || running("bluetooth") == true);
    tv_when("the pairing switch is announced", || {
        !broker.retained_topics("homeassistant/switch/+/pairing_switch/config").is_empty()
    });
    let topic = &broker.retained_topics("homeassistant/switch/+/pairing_switch/config")[0];
    let config: serde_json::Value = serde_json::from_str(&broker.retained(topic).unwrap()).unwrap();
    assert_eq!(config["availability_mode"], "all");
    assert!(config["availability"][1]["value_template"].as_str().unwrap().contains("modules.bluetooth"), "{config}");

    deck.switch_modules(serde_json::json!({ "bluetooth": false }));
    tv_when("Home Assistant sees Bluetooth off", || running("bluetooth") == false);
    assert_eq!(running("sound_cards"), true, "the others still run");
}
