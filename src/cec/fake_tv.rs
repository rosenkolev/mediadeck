//! A fake HDMI-CEC port for the whole-program tests: a TV, and a receiver if asked, on one bus
//! with the board. It answers through the same `CecDevice` seam as the kernel's adapter: every
//! frame gets a sent or not-acknowledged result, and the devices answer what real ones answer
//! (address, name, vendor, power, audio status) and act on power, input, volume and system
//! audio. The test plays the user with the TV remote.

use crate::cec::device::{CecDevice, CecDevices, Waiting};
use crate::cec::sys::{
    AdapterEvent, Caps, LogAddrs, Msg, LOG_ADDR_INVALID, LOG_ADDR_TYPE_AUDIOSYSTEM, LOG_ADDR_TYPE_PLAYBACK,
    LOG_ADDR_TYPE_RECORD, LOG_ADDR_TYPE_TUNER, MAX_MSG, TX_NACK, TX_OK,
};
use crate::domain::cec::msg::*;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const TV_ADDRESS: u16 = 0x0000;
/// HDMI 1 of the TV: the board, or the receiver with the board behind it.
const TV_HDMI_1: u16 = 0x1000;
/// Input 1 of the receiver.
const RECEIVER_INPUT_1: u16 = 0x1100;
const DEVICE_TYPE_TV: u8 = 0;
const DEVICE_TYPE_AUDIO_SYSTEM: u8 = 5;
/// Sony: no vendor quirks, so power and keys act at once (a Samsung counts power only after two
/// equal reports).
const TV_VENDOR: [u8; 3] = [0x08, 0x00, 0x46];
const RECEIVER_VENDOR: [u8; 3] = [0x00, 0x05, 0xcd];
const UC_VOLUME_UP: u8 = 0x41;
const UC_VOLUME_DOWN: u8 = 0x42;
const UC_MUTE: u8 = 0x43;
const MUTE_BIT: u8 = 0x80;
const MAX_VOLUME: u8 = 100;
const RECEIVER_START_VOLUME: u8 = 30;
const SYSTEM_AUDIO_ON: u8 = 1;
const ADAPTER_LOG_ADDRS: u32 = 4;

/// A TV or receiver on the bus.
struct Device {
    la: u8,
    address: u16,
    name: &'static str,
    vendor: [u8; 3],
    device_type: u8,
    on: bool,
}

struct Receiver {
    device: Device,
    volume: u8,
    muted: bool,
    system_audio: bool,
}

struct Bus {
    tv: Device,
    receiver: Option<Receiver>,
    /// The board's own address and claimed logical addresses.
    board_address: u16,
    board_las: Vec<u8>,
    /// The name set with the board's addresses: ours, or another program's.
    board_name: String,
    /// Another program on the board holds the adapter as exclusive follower.
    follower_taken: bool,
    /// What the TV shows: the physical address of the active source.
    tv_input: u16,
    to_board: VecDeque<Msg>,
    events: VecDeque<AdapterEvent>,
    sequence: u32,
    /// Frames the board sent, as "4f:82:10:00".
    sent: Vec<String>,
}

struct Shared {
    bus: Mutex<Bus>,
    messages: Notify,
    events: Notify,
}

/// The test's side of one HDMI port.
#[derive(Clone)]
pub struct FakeTv {
    shared: Arc<Shared>,
}

impl FakeTv {
    /// A TV that is on, with the board on its HDMI 1.
    pub fn new() -> FakeTv {
        FakeTv::with(None, TV_HDMI_1)
    }

    /// A TV, a receiver on its HDMI 1 that is off, and the board on the receiver's input 1.
    pub fn with_receiver() -> FakeTv {
        let device = Device {
            la: LA_AUDIO_SYSTEM,
            address: TV_HDMI_1,
            name: "Receiver",
            vendor: RECEIVER_VENDOR,
            device_type: DEVICE_TYPE_AUDIO_SYSTEM,
            on: false,
        };
        let receiver = Receiver { device, volume: RECEIVER_START_VOLUME, muted: false, system_audio: false };
        FakeTv::with(Some(receiver), RECEIVER_INPUT_1)
    }

    fn with(receiver: Option<Receiver>, board_address: u16) -> FakeTv {
        let tv = Device {
            la: LA_TV,
            address: TV_ADDRESS,
            name: "Living room TV",
            vendor: TV_VENDOR,
            device_type: DEVICE_TYPE_TV,
            on: true,
        };
        let bus = Bus {
            tv,
            receiver,
            board_address,
            board_las: Vec::new(),
            board_name: String::new(),
            follower_taken: false,
            tv_input: TV_ADDRESS,
            to_board: VecDeque::new(),
            events: VecDeque::new(),
            sequence: 0,
            sent: Vec::new(),
        };
        FakeTv { shared: Arc::new(Shared { bus: Mutex::new(bus), messages: Notify::new(), events: Notify::new() }) }
    }

    pub fn tv_on(&self) -> bool {
        self.bus().tv.on
    }

    /// The physical address the TV shows.
    pub fn tv_input(&self) -> u16 {
        self.bus().tv_input
    }

    pub fn board_address(&self) -> u16 {
        self.bus().board_address
    }

    pub fn receiver_on(&self) -> bool {
        self.bus().receiver.as_ref().is_some_and(|r| r.device.on)
    }

    pub fn receiver_volume(&self) -> Option<u8> {
        self.bus().receiver.as_ref().map(|r| r.volume)
    }

    /// The user presses a key on the TV remote: the TV passes it to the board.
    pub fn press(&self, key: u8) {
        let mut bus = self.bus();
        let Some(&board) = bus.board_las.first() else { return };
        bus.deliver(LA_TV, board, &[USER_CONTROL_PRESSED, key]);
        bus.deliver(LA_TV, board, &[USER_CONTROL_RELEASED]);
        drop(bus);
        self.shared.messages.notify_one();
    }

    /// Another program on the board (Home Assistant's HDMI-CEC, `cec-ctl`) has set the
    /// adapter's logical addresses under its own name.
    pub fn held_by(&self, name: &str) {
        let mut bus = self.bus();
        bus.board_las = vec![4];
        bus.board_name = name.into();
    }

    /// Another program holds the adapter as exclusive follower: MediaDeck's mode change fails.
    pub fn follower_taken(&self) {
        self.bus().follower_taken = true;
    }

    /// The name set with the board's addresses, "" when none are set.
    pub fn board_name(&self) -> String {
        let bus = self.bus();
        if bus.board_las.is_empty() {
            String::new()
        } else {
            bus.board_name.clone()
        }
    }

    /// Frames the board sent, oldest first, as "40:04" (from 4 to 0, Image View On).
    pub fn sent(&self) -> Vec<String> {
        self.bus().sent.clone()
    }

    fn bus(&self) -> std::sync::MutexGuard<'_, Bus> {
        self.shared.bus.lock().unwrap()
    }
}

impl Default for FakeTv {
    fn default() -> Self {
        FakeTv::new()
    }
}

/// The ports of the fake board: `/dev/cec{N}` is the N-th TV.
pub struct FakeTvs(pub Vec<FakeTv>);

impl CecDevices for FakeTvs {
    fn open(&self, path: &str) -> io::Result<Arc<dyn CecDevice>> {
        let number: Option<usize> = path.strip_prefix("/dev/cec").and_then(|n| n.parse().ok());
        let tv = number.and_then(|n| self.0.get(n)).ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))?;
        Ok(Arc::new(tv.clone()))
    }
}

impl CecDevice for FakeTv {
    fn caps(&self) -> io::Result<Caps> {
        let mut caps: Caps = unsafe { std::mem::zeroed() };
        let driver = b"fake-cec";
        caps.driver[..driver.len()].copy_from_slice(driver);
        caps.available_log_addrs = ADAPTER_LOG_ADDRS;
        Ok(caps)
    }

    fn set_mode(&self, mode: u32) -> io::Result<()> {
        if mode & crate::cec::sys::MODE_EXCL_FOLLOWER != 0 && self.bus().follower_taken {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
        Ok(())
    }

    fn phys(&self) -> io::Result<u16> {
        Ok(self.bus().board_address)
    }

    fn set_phys(&self, phys: u16) -> io::Result<()> {
        self.bus().board_address = phys;
        Ok(())
    }

    fn log_addrs(&self) -> io::Result<LogAddrs> {
        let bus = self.bus();
        let mut la: LogAddrs = unsafe { std::mem::zeroed() };
        la.log_addr = [LOG_ADDR_INVALID; 4];
        la.num_log_addrs = bus.board_las.len() as u8;
        for (i, &a) in bus.board_las.iter().enumerate() {
            la.log_addr[i] = a;
        }
        let name = bus.board_name.as_bytes();
        let n = name.len().min(14);
        la.osd_name[..n].copy_from_slice(&name[..n]);
        Ok(la)
    }

    fn claim(&self, osd_name: &str, types: &[(u8, u8)]) -> io::Result<()> {
        let mut bus = self.bus();
        bus.board_name = osd_name.into();
        let has_receiver = bus.receiver.is_some();
        bus.board_las = types
            .iter()
            .map(|(t, _)| match *t {
                LOG_ADDR_TYPE_RECORD => 1,
                LOG_ADDR_TYPE_TUNER => 3,
                LOG_ADDR_TYPE_PLAYBACK => 4,
                // Taken by the receiver: unregistered, as with the kernel's fallback.
                LOG_ADDR_TYPE_AUDIOSYSTEM if has_receiver => LA_BROADCAST,
                LOG_ADDR_TYPE_AUDIOSYSTEM => LA_AUDIO_SYSTEM,
                _ => LA_BROADCAST,
            })
            .collect();
        bus.events.push_back(AdapterEvent::StateChange);
        drop(bus);
        self.shared.events.notify_one();
        Ok(())
    }

    fn transmit(&self, from: u8, to: u8, data: &[u8]) -> io::Result<u32> {
        let mut bus = self.bus();
        bus.sequence += 1;
        let sequence = bus.sequence;
        let frame: Vec<String> = [(from << 4) | to].iter().chain(data).map(|b| format!("{b:02x}")).collect();
        bus.sent.push(frame.join(":"));
        let heard = to == LA_BROADCAST || bus.device(to).is_some();
        let mut result = frame_msg(from, to, data);
        result.sequence = sequence;
        result.tx_status = if heard { TX_OK } else { TX_NACK };
        bus.to_board.push_back(result);
        if heard && !data.is_empty() {
            bus.handle(from, to, data);
        }
        drop(bus);
        self.shared.messages.notify_one();
        Ok(sequence)
    }

    fn receive(&self) -> Waiting<'_, Msg> {
        Box::pin(async move {
            loop {
                if let Some(m) = self.bus().to_board.pop_front() {
                    return Ok(m);
                }
                self.shared.messages.notified().await;
            }
        })
    }

    fn event(&self) -> Waiting<'_, AdapterEvent> {
        Box::pin(async move {
            loop {
                if let Some(e) = self.bus().events.pop_front() {
                    return Ok(e);
                }
                self.shared.events.notified().await;
            }
        })
    }
}

fn frame_msg(from: u8, to: u8, data: &[u8]) -> Msg {
    let mut m = Msg::default();
    m.msg[0] = (from << 4) | (to & 0xf);
    let n = data.len().min(MAX_MSG - 1);
    m.msg[1..=n].copy_from_slice(&data[..n]);
    m.len = n as u32 + 1;
    m
}

impl Bus {
    fn device(&self, la: u8) -> Option<&Device> {
        if la == LA_TV {
            return Some(&self.tv);
        }
        self.receiver.as_ref().map(|r| &r.device).filter(|d| d.la == la)
    }

    /// A frame to the board, if it is for one of its addresses or for everyone.
    fn deliver(&mut self, from: u8, to: u8, data: &[u8]) {
        if to == LA_BROADCAST || self.board_las.contains(&to) {
            self.to_board.push_back(frame_msg(from, to, data));
        }
    }

    /// The devices act on a frame from the board and answer it.
    fn handle(&mut self, from: u8, to: u8, data: &[u8]) {
        let (op, params) = (data[0], &data[1..]);
        let broadcast = to == LA_BROADCAST;
        let mut handled = false;
        if broadcast || to == LA_TV {
            handled |= self.common(LA_TV, from, op, broadcast) || self.tv(op, params, broadcast);
        }
        if self.receiver.is_some() && (broadcast || to == LA_AUDIO_SYSTEM) {
            handled |= self.common(LA_AUDIO_SYSTEM, from, op, broadcast) || self.receiver(from, op, params, broadcast);
        }
        if !handled && !broadcast {
            self.deliver(to, from, &[FEATURE_ABORT, op, ABORT_UNRECOGNIZED]);
        }
    }

    /// What every device answers: its address, name, vendor and power. Only to frames sent to it.
    fn common(&mut self, la: u8, from: u8, op: u8, broadcast: bool) -> bool {
        if broadcast {
            return false;
        }
        let Some(d) = self.device(la) else { return false };
        let reply: Vec<u8> = match op {
            GIVE_PHYSICAL_ADDR => vec![REPORT_PHYSICAL_ADDR, (d.address >> 8) as u8, d.address as u8, d.device_type],
            GIVE_OSD_NAME => [SET_OSD_NAME].iter().chain(d.name.as_bytes()).copied().collect(),
            GIVE_DEVICE_VENDOR_ID => [DEVICE_VENDOR_ID].iter().chain(&d.vendor).copied().collect(),
            GIVE_DEVICE_POWER_STATUS => vec![REPORT_POWER_STATUS, if d.on { POWER_ON } else { POWER_STANDBY }],
            _ => return false,
        };
        let to = if matches!(op, GIVE_PHYSICAL_ADDR | GIVE_DEVICE_VENDOR_ID) { LA_BROADCAST } else { from };
        self.deliver(la, to, &reply);
        true
    }

    fn tv(&mut self, op: u8, params: &[u8], broadcast: bool) -> bool {
        match op {
            IMAGE_VIEW_ON | TEXT_VIEW_ON if !broadcast => self.tv.on = true,
            STANDBY => self.tv.on = false,
            ACTIVE_SOURCE | SET_STREAM_PATH if params.len() >= 2 => {
                self.tv_input = u16::from_be_bytes([params[0], params[1]]);
            }
            USER_CONTROL_PRESSED if !broadcast => match params.first() {
                Some(&UC_POWER_ON_FUNCTION) => self.tv.on = true,
                Some(&UC_POWER_OFF_FUNCTION) => self.tv.on = false,
                _ => {}
            },
            USER_CONTROL_RELEASED if !broadcast => {}
            _ => return false,
        }
        true
    }

    fn receiver(&mut self, from: u8, op: u8, params: &[u8], broadcast: bool) -> bool {
        let Some(r) = self.receiver.as_mut() else { return false };
        let status = |r: &Receiver| r.volume | if r.muted { MUTE_BIT } else { 0 };
        match op {
            STANDBY => r.device.on = false,
            ACTIVE_SOURCE if broadcast => {}
            GIVE_AUDIO_STATUS if !broadcast => {
                let s = status(r);
                self.deliver(LA_AUDIO_SYSTEM, from, &[REPORT_AUDIO_STATUS, s]);
            }
            SET_AUDIO_VOLUME_LEVEL if !broadcast => {
                r.volume = params.first().copied().unwrap_or(r.volume).min(MAX_VOLUME);
                let s = status(r);
                self.deliver(LA_AUDIO_SYSTEM, from, &[REPORT_AUDIO_STATUS, s]);
            }
            USER_CONTROL_PRESSED if !broadcast => {
                match params.first() {
                    Some(&UC_VOLUME_UP) => r.volume = (r.volume + 1).min(MAX_VOLUME),
                    Some(&UC_VOLUME_DOWN) => r.volume = r.volume.saturating_sub(1),
                    Some(&UC_MUTE) => r.muted = !r.muted,
                    Some(&UC_POWER_ON_FUNCTION) => r.device.on = true,
                    Some(&UC_POWER_OFF_FUNCTION) => r.device.on = false,
                    _ => {}
                }
                let s = status(r);
                self.deliver(LA_AUDIO_SYSTEM, from, &[REPORT_AUDIO_STATUS, s]);
            }
            USER_CONTROL_RELEASED if !broadcast => {}
            SYSTEM_AUDIO_MODE_REQUEST if !broadcast => {
                r.system_audio = !params.is_empty();
                if r.system_audio {
                    r.device.on = true;
                }
                let mode = u8::from(r.system_audio) * SYSTEM_AUDIO_ON;
                self.deliver(LA_AUDIO_SYSTEM, LA_BROADCAST, &[SET_SYSTEM_AUDIO_MODE, mode]);
            }
            GIVE_SYSTEM_AUDIO_MODE_STATUS if !broadcast => {
                let mode = u8::from(r.system_audio) * SYSTEM_AUDIO_ON;
                self.deliver(LA_AUDIO_SYSTEM, from, &[SYSTEM_AUDIO_MODE_STATUS, mode]);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOARD: u8 = 4;

    fn claimed() -> FakeTv {
        let tv = FakeTv::with_receiver();
        tv.claim("MediaDeck", &[(LOG_ADDR_TYPE_PLAYBACK, 4)]).unwrap();
        tv
    }

    async fn next(tv: &FakeTv) -> Msg {
        tv.receive().await.unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_frame_to_a_device_is_acknowledged_and_answered() {
        let tv = claimed();
        tv.transmit(BOARD, LA_TV, &[GIVE_DEVICE_POWER_STATUS]).unwrap();
        let result = next(&tv).await;
        assert!(result.is_tx_result() && result.tx_status == TX_OK);
        let answer = next(&tv).await;
        assert_eq!(
            (answer.initiator(), answer.opcode(), answer.params()),
            (LA_TV, Some(REPORT_POWER_STATUS), &[POWER_ON][..])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nobody_answers_for_a_missing_device() {
        let tv = claimed();
        tv.transmit(BOARD, 8, &[]).unwrap();
        assert_eq!(next(&tv).await.tx_status, TX_NACK);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_receiver_turns_on_for_system_audio_and_steps_its_volume() {
        let tv = claimed();
        tv.transmit(BOARD, LA_AUDIO_SYSTEM, &[SYSTEM_AUDIO_MODE_REQUEST, 0x11, 0x00]).unwrap();
        tv.transmit(BOARD, LA_AUDIO_SYSTEM, &[USER_CONTROL_PRESSED, UC_VOLUME_UP]).unwrap();
        assert!(tv.receiver_on());
        assert_eq!(tv.receiver_volume(), Some(RECEIVER_START_VOLUME + 1));
        tv.transmit(BOARD, LA_TV, &[0xff]).unwrap();
        let mut abort = None;
        while let Ok(Ok(m)) = tokio::time::timeout(std::time::Duration::from_millis(10), tv.receive()).await {
            if m.opcode() == Some(FEATURE_ABORT) {
                abort = Some(m);
            }
        }
        assert_eq!(abort.map(|m| m.params().to_vec()), Some(vec![0xff, ABORT_UNRECOGNIZED]));
    }
}
