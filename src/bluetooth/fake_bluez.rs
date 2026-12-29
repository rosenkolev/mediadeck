//! A fake BlueZ for the whole-program tests: phones that pair, connect, play and pause. It
//! takes the same commands, fills the same `Bluetooth` handle and plays through the same
//! `PhoneAudio` port as the real session (`infrastructure::bluez`). A playing phone sends a
//! real SBC stream (a tone) in RTP packets, as phones do.
//!
//! Not here: the real session's own rules (a phone may not take the sound back right after a
//! switch, a phone that drops at once is forgotten, older phones are disconnected without
//! multipoint). Tests of those belong with the real session.

use crate::application::bluetooth::{Adapter, Command};
use crate::application::phone_audio::Stop;
use crate::bluetooth::sbc::Encoder;
use crate::domain::bluetooth::{PairingWindow, Phone};
use crate::domain::playback::Source;
use crate::infrastructure::bluez::Parts;
use crate::infrastructure::clock::now;
use std::collections::HashMap;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

const ADAPTER_ADDRESS: &str = "00:1A:7D:DA:71:13";
/// Largest packet the board reads, as BlueZ reports it for a phone.
const MTU: usize = 895;
const BITPOOL: u8 = 35;
/// SBC frames in one RTP packet, as phones send them.
const FRAMES_PER_PACKET: usize = 5;
const RTP_VERSION_2: u8 = 0x80;
const RTP_PAYLOAD_TYPE: u8 = 0x60;
const RTP_SOURCE: u32 = 0x4d44_4b31;
const TONE_HZ: f32 = 440.0;
const TONE_AMPLITUDE: f32 = 8000.0;
const PAIRING_TICK: Duration = Duration::from_secs(1);

/// What a test makes a phone do.
enum Action {
    Pair { address: String, name: String },
    Connect(String),
    Disconnect(String),
    Play(String),
    Pause(String),
}

/// The test's side: phones act, and what the board asked of them is kept.
#[derive(Clone)]
pub struct FakePhones {
    actions: UnboundedSender<Action>,
    asked: Arc<Mutex<Vec<String>>>,
}

/// The board's side: give it to [`crate::Start`]. Like BlueZ, it outlives a session of the
/// board: paired phones stay when Bluetooth is turned off and on.
#[derive(Clone)]
pub struct FakeBluez(Arc<Daemon>);

struct Daemon {
    /// Taken by the session that runs.
    actions: tokio::sync::Mutex<UnboundedReceiver<Action>>,
    asked: Arc<Mutex<Vec<String>>>,
    /// The board has a Bluetooth adapter.
    adapter: bool,
    /// Paired phones, kept between sessions.
    phones: Mutex<Vec<Phone>>,
}

impl FakePhones {
    pub fn new() -> (FakePhones, FakeBluez) {
        FakePhones::with_adapter(true)
    }

    /// BlueZ runs, but the board has no Bluetooth adapter: nothing pairs or connects.
    pub fn without_adapter() -> (FakePhones, FakeBluez) {
        FakePhones::with_adapter(false)
    }

    fn with_adapter(adapter: bool) -> (FakePhones, FakeBluez) {
        let (tx, rx) = unbounded_channel();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let daemon =
            Daemon { actions: tokio::sync::Mutex::new(rx), asked: asked.clone(), adapter, phones: Mutex::default() };
        (FakePhones { actions: tx, asked: asked.clone() }, FakeBluez(Arc::new(daemon)))
    }

    /// The phone pairs and connects; only while the pairing window is open, as with BlueZ.
    pub fn pair(&self, address: &str, name: &str) {
        self.act(Action::Pair { address: address.to_uppercase(), name: name.into() });
    }

    /// A paired phone connects from its Bluetooth menu.
    pub fn connect(&self, address: &str) {
        self.act(Action::Connect(address.to_uppercase()));
    }

    pub fn disconnect(&self, address: &str) {
        self.act(Action::Disconnect(address.to_uppercase()));
    }

    /// The phone starts playing: its music streams to the board.
    pub fn play(&self, address: &str) {
        self.act(Action::Play(address.to_uppercase()));
    }

    pub fn pause(&self, address: &str) {
        self.act(Action::Pause(address.to_uppercase()));
    }

    /// What the board asked the phones, oldest first, such as "AA:BB:CC:DD:EE:FF pause".
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    fn act(&self, action: Action) {
        // The board stopped: nothing hears the phone any more.
        let _ = self.actions.send(action);
    }
}

/// A phone's stream: the sound's stop flag, and the sender's.
struct Stream {
    sound: Stop,
    sending: Arc<AtomicBool>,
}

struct Session {
    daemon: Arc<Daemon>,
    parts: Parts,
    phones: Vec<Phone>,
    streams: HashMap<String, Stream>,
    asked: Arc<Mutex<Vec<String>>>,
    pairing_was_open: bool,
}

/// Takes the place of `infrastructure::bluez::run`.
pub async fn run(parts: Parts, mut commands: UnboundedReceiver<Command>, fake: FakeBluez) {
    let daemon = fake.0;
    let mut actions = daemon.actions.lock().await;
    if !daemon.adapter {
        parts.bluetooth.set_adapter(Adapter { bluez: true, ready: false, address: String::new() });
        // Commands and phones reach nothing, as with BlueZ without an adapter.
        loop {
            tokio::select! {
                Some(_) = commands.recv() => {}
                Some(_) = actions.recv() => {}
                else => return,
            }
        }
    }
    parts.bluetooth.set_adapter(Adapter { bluez: true, ready: true, address: ADAPTER_ADDRESS.into() });
    let phones = daemon.phones.lock().unwrap().clone();
    let asked = daemon.asked.clone();
    let mut session =
        Session { daemon: daemon.clone(), parts, phones, streams: HashMap::new(), asked, pairing_was_open: false };
    session.publish();
    let mut tick = tokio::time::interval(PAIRING_TICK);
    loop {
        tokio::select! {
            Some(command) = commands.recv() => session.on_command(command),
            Some(action) = actions.recv() => session.on_action(action),
            _ = tick.tick() => session.on_tick(),
            else => return,
        }
    }
}

impl Session {
    fn on_command(&mut self, command: Command) {
        let active = self.parts.bluetooth.active();
        match command {
            Command::OpenPairing => {
                let secs = self.parts.settings.get().bluetooth.pairing_window_secs;
                self.parts.bluetooth.set_pairing(PairingWindow::open(now(), secs));
                self.pairing_was_open = true;
            }
            Command::ClosePairing => self.close_pairing(),
            Command::Connect(address) => self.set_connected(&address, true),
            Command::Disconnect(address) => self.set_connected(&address, false),
            Command::Remove(address) => {
                self.end(&address);
                self.phones.retain(|p| p.address != address);
                self.publish();
            }
            Command::Rename(name) => {
                crate::infrastructure::bluez::set_name(&self.parts.settings, &self.parts.bluetooth, name)
            }
            Command::Media(action) => {
                let Some(address) = active else { return };
                self.ask(&address, &action);
                match action.as_str() {
                    "play" => self.start(&address),
                    "pause" => self.end(&address),
                    _ => {}
                }
            }
            Command::VolumeChanged(volume) => {
                if let Some(address) = active {
                    self.ask(&address, &format!("volume {volume}"));
                }
            }
            // Network playback took the sound: the phone pauses and stays connected.
            Command::Preempted(address) => {
                self.ask(&address, "pause");
                self.end(&address);
            }
            Command::Resume(address) => {
                self.ask(&address, "play");
                self.start(&address);
            }
        }
    }

    fn on_action(&mut self, action: Action) {
        match action {
            Action::Pair { address, name } => {
                if !self.parts.bluetooth.pairing_open(now()) {
                    return log::info!("fake phone {address}: the board is not visible, no pairing");
                }
                self.phones.retain(|p| p.address != address);
                self.phones.push(Phone {
                    address,
                    name,
                    connected: true,
                    trusted: true,
                    is_phone: true,
                    keyboard: false,
                });
                self.publish();
            }
            Action::Connect(address) => self.set_connected(&address, true),
            Action::Disconnect(address) => self.set_connected(&address, false),
            Action::Play(address) => self.start(&address),
            Action::Pause(address) => self.end(&address),
        }
    }

    fn on_tick(&mut self) {
        if !self.pairing_was_open {
            return;
        }
        if self.parts.bluetooth.pairing_open(now()) {
            self.parts.bluetooth.notify(); // countdown in the UI
        } else {
            self.close_pairing();
        }
    }

    fn close_pairing(&mut self) {
        self.parts.bluetooth.set_pairing(PairingWindow::closed());
        self.pairing_was_open = false;
    }

    fn set_connected(&mut self, address: &str, connected: bool) {
        if !connected {
            self.end(address);
        }
        let Some(phone) = self.phones.iter_mut().find(|p| p.address == address) else { return };
        phone.connected = connected;
        self.publish();
    }

    /// The phone streams, if it is connected and not streaming already. The phone that had
    /// the sound before is asked to pause.
    fn start(&mut self, address: &str) {
        let connected = self.phones.iter().any(|p| p.address == address && p.connected);
        let streaming = self.streams.get(address).is_some_and(|s| !s.sound.load(Ordering::Relaxed));
        if !connected || streaming {
            return;
        }
        let (phone_end, board_end) = match UnixDatagram::pair() {
            Ok(pair) => pair,
            Err(e) => return log::warn!("fake phone {address}: {e}"),
        };
        let sending = Arc::new(AtomicBool::new(true));
        let flag = sending.clone();
        std::thread::spawn(move || send_tone(&phone_end, &flag));
        let (sound, previous) = self.parts.audio.play(address, board_end.into(), MTU);
        let delay = self.parts.audio.delay_ms();
        self.ask(address, &format!("delay {delay} ms"));
        if let Some(old) = previous.filter(|p| p.source == Source::Bluetooth).and_then(|p| p.device) {
            if old != address {
                self.ask(&old, "pause");
                self.end(&old);
            }
        }
        self.streams.insert(address.to_string(), Stream { sound, sending });
        self.parts.bluetooth.set_active(Some(address.to_string()));
    }

    /// The phone's stream ends, as when its transport goes idle.
    fn end(&mut self, address: &str) {
        if let Some(stream) = self.streams.remove(address) {
            stream.sending.store(false, Ordering::Relaxed);
            stream.sound.store(true, Ordering::Relaxed);
        }
    }

    fn ask(&self, address: &str, what: &str) {
        self.asked.lock().unwrap().push(format!("{address} {what}"));
    }

    fn publish(&self) {
        *self.daemon.phones.lock().unwrap() = self.phones.clone();
        self.parts.bluetooth.set_phones(self.phones.clone());
    }
}

/// Send a 440 Hz tone as SBC in RTP packets, in real time, until `sending` is cleared.
fn send_tone(socket: &UnixDatagram, sending: &AtomicBool) {
    let mut encoder = Encoder::new(BITPOOL);
    let (mut sequence, mut timestamp, mut phase) = (0u16, 0u32, 0f32);
    let step = TONE_HZ * std::f32::consts::TAU / Encoder::SAMPLE_RATE as f32;
    let packet_time =
        Duration::from_secs_f64((FRAMES_PER_PACKET * Encoder::FRAME_SAMPLES) as f64 / f64::from(Encoder::SAMPLE_RATE));
    while sending.load(Ordering::Relaxed) {
        let mut packet = Vec::with_capacity(MTU);
        packet.extend([RTP_VERSION_2, RTP_PAYLOAD_TYPE]);
        packet.extend(sequence.to_be_bytes());
        packet.extend(timestamp.to_be_bytes());
        packet.extend(RTP_SOURCE.to_be_bytes());
        packet.push(FRAMES_PER_PACKET as u8); // A2DP media header: frame count, not fragmented
        for _ in 0..FRAMES_PER_PACKET {
            let mut pcm = Vec::with_capacity(Encoder::FRAME_PCM_BYTES);
            for _ in 0..Encoder::FRAME_SAMPLES {
                let value = (phase.sin() * TONE_AMPLITUDE) as i16;
                pcm.extend(value.to_le_bytes()); // left
                pcm.extend(value.to_le_bytes()); // right
                                                 // Kept within one turn, so the tone stays exact however long it plays.
                phase = (phase + step) % std::f32::consts::TAU;
            }
            let Some(frame) = encoder.encode_frame(&pcm) else { return };
            packet.extend(frame);
        }
        if socket.send(&packet).is_err() {
            return; // the board stopped reading
        }
        sequence = sequence.wrapping_add(1);
        timestamp = timestamp.wrapping_add((FRAMES_PER_PACKET * Encoder::FRAME_SAMPLES) as u32);
        std::thread::sleep(packet_time);
    }
}
