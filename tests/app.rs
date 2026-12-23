//! MediaDeck as a whole: the real program, in this process, used through its web page API.
//! Phones, their keyboards, sound cards and TVs are fake (`FakePhones`, `FakeKeyboards`,
//! `FakeCards`, `FakeTv`); MQTT goes to a small broker of the tests (`support/broker.rs`).

mod support;

use mediadeck::{
    Bluez, Cec, FakeBluez, FakeCards, FakeKeyboards, FakePhones, FakeTv, Input, Overrides, Privilege, Sound, Start,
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

    fn start_in(
        data: PathBuf,
        overrides: Overrides,
        (phones, bluez): (FakePhones, FakeBluez),
        tvs: Vec<FakeTv>,
    ) -> Deck {
        let port = free_port();
        let mqtt_enabled = overrides.mqtt_enabled.or(Some(false));
        let overrides = Overrides { web_port: Some(port), mqtt_enabled, ..overrides };
        let keyboards = FakeKeyboards::new();
        let cards = FakeCards::new(&[(DEFAULT_CARD, "System default"), (JACK, "Jack"), (USB, "USB")]);
        let start = Start {
            data_dir: data.clone(),
            overrides,
            privilege: Privilege::Started { uid: TEST_UID },
            cec: Cec::Fake(tvs),
            bluez: Bluez::Fake(bluez),
            sound: Sound::Fake(cards.clone()),
            input: Input::Fake(keyboards.clone()),
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(mediadeck::run(start, async {
                let _ = stopped.await;
            }));
        });
        let deck = Deck { stop: Some(stop), thread: Some(thread), port, data, phones, cards, keyboards };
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

    /// Turn on "Turn on and switch to this board" for HDMI 1, as the page does.
    fn link_tv(&self) {
        let node = self.json("/tv/cec0/api/state")["info"]["node"].clone();
        let links = serde_json::json!([{ "gateway": node, "auto": true }]);
        assert_eq!(self.send_json("PUT", "/api/links", links).0, NO_CONTENT);
    }

    /// Turn on these cards as outputs.
    fn outputs(&self, devices: &[&str]) {
        let mut page = self.json("/api/config");
        let output = |device: &&str| serde_json::json!({ "device": device, "name": device, "enabled": true });
        page["outputs"] = devices.iter().map(output).collect();
        assert_eq!(self.put_json("/api/config", page).0, 200);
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
fn the_receiver_turns_on_when_a_phone_connects() {
    let tv = FakeTv::with_receiver();
    let deck = Deck::start_with_tv("receiver-on", &tv, Overrides::default());
    deck.tv_device("audio");
    deck.link_tv();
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
