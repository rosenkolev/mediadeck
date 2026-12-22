//! Linux kernel CEC API (`/dev/cecN`, linux/cec.h) through non-blocking ioctls.
//!
//! The adapter is opened with O_NONBLOCK: a transmit returns at once with a sequence
//! number, and its result arrives later through `receive` with that sequence number.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

pub const MAX_MSG: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Msg {
    pub tx_ts: u64,
    pub rx_ts: u64,
    pub len: u32,
    pub timeout: u32,
    pub sequence: u32,
    pub flags: u32,
    pub msg: [u8; MAX_MSG],
    pub reply: u8,
    pub rx_status: u8,
    pub tx_status: u8,
    pub tx_arb_lost_cnt: u8,
    pub tx_nack_cnt: u8,
    pub tx_low_drive_cnt: u8,
    pub tx_error_cnt: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Caps {
    pub driver: [u8; 32],
    pub name: [u8; 32],
    pub available_log_addrs: u32,
    pub capabilities: u32,
    pub version: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LogAddrs {
    pub log_addr: [u8; 4],
    pub log_addr_mask: u16,
    pub cec_version: u8,
    pub num_log_addrs: u8,
    pub vendor_id: u32,
    pub flags: u32,
    pub osd_name: [u8; 15],
    pub primary_device_type: [u8; 4],
    pub log_addr_type: [u8; 4],
    pub all_device_types: [u8; 4],
    pub features: [[u8; 12]; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawEvent {
    ts: u64,
    event: u32,
    flags: u32,
    payload: [u32; 16],
}

// Capabilities (CEC_CAP_*).
pub const CAP_PHYS_ADDR: u32 = 1 << 0;
pub const CAP_MONITOR_ALL: u32 = 1 << 5;
pub const CAP_NEEDS_HPD: u32 = 1 << 6;

// Modes (CEC_MODE_*).
pub const MODE_INITIATOR: u32 = 0x1;
pub const MODE_EXCL_FOLLOWER: u32 = 0x20;
pub const MODE_MONITOR_ALL: u32 = 0xf0;

// Transmit status bits (CEC_TX_STATUS_*).
pub const TX_OK: u8 = 0x01;
pub const TX_NACK: u8 = 0x04;

// Logical address types and primary device types for S_LOG_ADDRS.
pub const LOG_ADDR_TYPE_RECORD: u8 = 1;
pub const LOG_ADDR_TYPE_TUNER: u8 = 2;
pub const LOG_ADDR_TYPE_PLAYBACK: u8 = 3;
pub const LOG_ADDR_TYPE_AUDIOSYSTEM: u8 = 4;
pub const PRIM_DEV_RECORD: u8 = 1;
pub const PRIM_DEV_TUNER: u8 = 3;
pub const PRIM_DEV_PLAYBACK: u8 = 4;
pub const PRIM_DEV_AUDIOSYSTEM: u8 = 5;
pub const CEC_VERSION_1_4: u8 = 5;
pub const VENDOR_ID_NONE: u32 = 0xffff_ffff;
pub const LOG_ADDR_INVALID: u8 = 0xff;
pub const LOG_ADDRS_FL_ALLOW_UNREG_FALLBACK: u32 = 1 << 0;
pub const PHYS_ADDR_INVALID: u16 = 0xffff;

const EVENT_STATE_CHANGE: u32 = 1;
const EVENT_LOST_MSGS: u32 = 2;

const fn ioc(dir: u64, nr: u64, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((b'a' as u64) << 8) | nr
}
const W: u64 = 1;
const R: u64 = 2;
const ADAP_G_CAPS: u64 = ioc(R | W, 0, size_of::<Caps>());
const ADAP_G_PHYS_ADDR: u64 = ioc(R, 1, 2);
const ADAP_S_PHYS_ADDR: u64 = ioc(W, 2, 2);
const ADAP_G_LOG_ADDRS: u64 = ioc(R, 3, size_of::<LogAddrs>());
const ADAP_S_LOG_ADDRS: u64 = ioc(R | W, 4, size_of::<LogAddrs>());
const TRANSMIT: u64 = ioc(R | W, 5, size_of::<Msg>());
const RECEIVE: u64 = ioc(R | W, 6, size_of::<Msg>());
const DQEVENT: u64 = ioc(R | W, 7, size_of::<RawEvent>());
const S_MODE: u64 = ioc(W, 9, 4);

#[derive(Debug)]
pub enum AdapterEvent {
    /// Physical address or claimed logical addresses changed.
    StateChange,
    /// The kernel dropped received messages because they were not read in time.
    LostMsgs(u32),
}

pub struct Adapter(AsyncFd<std::fs::File>);

/// Where adapters are looked for: the container's own devices, then the host's `/dev`
/// mounted read-only at `/host/dev` (Docker cannot pass a device that may not exist).
const DEV_DIRS: [&str; 2] = ["/dev", "/host/dev"];

/// A CEC adapter found at start.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Found {
    /// `/dev/cec{number}`: HDMI `number + 1`.
    pub number: u32,
    pub path: String,
    /// Stable name of the hardware port, e.g. "fef00700.hdmi" or "1-1.2:1.0": the kernel may
    /// number adapters differently after a reboot, this name stays. Used as the data folder.
    pub key: String,
}

/// Every CEC adapter, `cec0` first. Each number once.
pub fn adapters() -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    for dir in DEV_DIRS {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(n) = name.to_str().and_then(|s| s.strip_prefix("cec")?.parse().ok()) else { continue };
            if !found.iter().any(|f| f.number == n) {
                found.push(Found { number: n, path: format!("{dir}/cec{n}"), key: port_key(n) });
            }
        }
    }
    found.sort_unstable();
    found
}

/// The hardware device behind `/dev/cec{n}` from sysfs, as a safe folder name: the adapter
/// sits under it, e.g. `/sys/devices/platform/fde80000.hdmi/cec0`.
fn port_key(n: u32) -> String {
    let adapter = std::fs::canonicalize(format!("/sys/bus/cec/devices/cec{n}")).ok();
    let parent = adapter.as_ref().and_then(|p| p.parent());
    let name = parent.and_then(|p| p.file_name()).and_then(|s| s.to_str()).unwrap_or_default();
    let key: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    if key.is_empty() || key.starts_with('.') {
        format!("cec{n}")
    } else {
        key
    }
}

fn ioctl<T>(fd: i32, request: u64, arg: *mut T) -> io::Result<()> {
    // The request type differs between libc targets (c_ulong on glibc, c_int on musl).
    if unsafe { libc::ioctl(fd, request as _, arg) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Adapter {
    pub fn open(path: &str) -> io::Result<Adapter> {
        let file = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path)?;
        // Safe: the AsyncFd owns the file, so the descriptor stays open while it is registered.
        let fd = unsafe { AsyncFd::register_with_interest(file, Interest::READABLE | Interest::PRIORITY)? };
        Ok(Adapter(fd))
    }

    fn fd(&self) -> i32 {
        self.0.get_ref().as_raw_fd()
    }

    pub fn caps(&self) -> io::Result<Caps> {
        let mut caps: Caps = unsafe { std::mem::zeroed() };
        ioctl(self.fd(), ADAP_G_CAPS, &mut caps)?;
        Ok(caps)
    }

    pub fn set_mode(&self, mode: u32) -> io::Result<()> {
        let mut mode = mode;
        ioctl(self.fd(), S_MODE, &mut mode)
    }

    pub fn phys(&self) -> io::Result<u16> {
        let mut phys = 0u16;
        ioctl(self.fd(), ADAP_G_PHYS_ADDR, &mut phys)?;
        Ok(phys)
    }

    pub fn set_phys(&self, phys: u16) -> io::Result<()> {
        let mut phys = phys;
        ioctl(self.fd(), ADAP_S_PHYS_ADDR, &mut phys)
    }

    pub fn log_addrs(&self) -> io::Result<LogAddrs> {
        let mut la: LogAddrs = unsafe { std::mem::zeroed() };
        ioctl(self.fd(), ADAP_G_LOG_ADDRS, &mut la)?;
        Ok(la)
    }

    /// Claim logical addresses: one `(log_addr_type, primary_device_type)` per address.
    /// Non-blocking: the claim finishes later and is reported as a state change.
    pub fn claim(&self, osd_name: &str, types: &[(u8, u8)]) -> io::Result<()> {
        let mut clear: LogAddrs = unsafe { std::mem::zeroed() };
        // Changing the types needs a clear first, else the kernel answers EBUSY.
        let _ = ioctl(self.fd(), ADAP_S_LOG_ADDRS, &mut clear);
        let mut la: LogAddrs = unsafe { std::mem::zeroed() };
        la.cec_version = CEC_VERSION_1_4;
        la.vendor_id = VENDOR_ID_NONE;
        // Every address of the type taken (a busy bus): use 15 instead of none at all.
        la.flags = LOG_ADDRS_FL_ALLOW_UNREG_FALLBACK;
        la.num_log_addrs = types.len() as u8;
        for (i, (addr_type, prim)) in types.iter().enumerate() {
            la.log_addr_type[i] = *addr_type;
            la.primary_device_type[i] = *prim;
        }
        let name = osd_name.as_bytes();
        let n = name.len().min(14);
        la.osd_name[..n].copy_from_slice(&name[..n]);
        ioctl(self.fd(), ADAP_S_LOG_ADDRS, &mut la)
    }

    /// Queue a message. Returns its sequence number; the result arrives through `receive`.
    pub fn transmit(&self, from: u8, to: u8, data: &[u8]) -> io::Result<u32> {
        let mut msg = Msg::default();
        msg.msg[0] = (from << 4) | (to & 0xf);
        let n = data.len().min(MAX_MSG - 1);
        msg.msg[1..=n].copy_from_slice(&data[..n]);
        msg.len = n as u32 + 1;
        ioctl(self.fd(), TRANSMIT, &mut msg)?;
        Ok(msg.sequence)
    }

    /// Next received message, or the result of an earlier transmit (`sequence` != 0).
    pub async fn receive(&self) -> io::Result<Msg> {
        self.0
            .async_io(Interest::READABLE, |file| {
                let mut msg = Msg::default();
                ioctl(file.as_raw_fd(), RECEIVE, &mut msg).map(|_| msg)
            })
            .await
    }

    pub async fn event(&self) -> io::Result<AdapterEvent> {
        loop {
            let raw = self
                .0
                .async_io(Interest::PRIORITY, |file| {
                    let mut ev: RawEvent = unsafe { std::mem::zeroed() };
                    ioctl(file.as_raw_fd(), DQEVENT, &mut ev).map(|_| ev)
                })
                .await?;
            match raw.event {
                EVENT_STATE_CHANGE => return Ok(AdapterEvent::StateChange),
                EVENT_LOST_MSGS => return Ok(AdapterEvent::LostMsgs(raw.payload[0])),
                _ => {} // pin and hot-plug events: only in pin monitor mode
            }
        }
    }
}

impl LogAddrs {
    /// Claimed logical addresses.
    /// The address of the first (main) type, when claimed.
    pub fn primary(&self) -> Option<u8> {
        Some(self.log_addr[0]).filter(|&a| self.num_log_addrs > 0 && a != LOG_ADDR_INVALID)
    }

    pub fn claimed(&self) -> Vec<u8> {
        self.log_addr[..(self.num_log_addrs as usize).min(4)]
            .iter()
            .copied()
            .filter(|&a| a != LOG_ADDR_INVALID)
            .collect()
    }
}

impl Caps {
    pub fn driver(&self) -> String {
        String::from_utf8_lossy(&self.driver).trim_end_matches('\0').to_string()
    }
}

impl Msg {
    pub fn initiator(&self) -> u8 {
        self.msg[0] >> 4
    }

    pub fn destination(&self) -> u8 {
        self.msg[0] & 0xf
    }

    pub fn opcode(&self) -> Option<u8> {
        (self.len > 1).then(|| self.msg[1])
    }

    pub fn params(&self) -> &[u8] {
        let len = (self.len as usize).min(MAX_MSG);
        if len > 2 {
            &self.msg[2..len]
        } else {
            &[]
        }
    }

    /// The result of our own transmit, not a message from another device.
    pub fn is_tx_result(&self) -> bool {
        self.sequence != 0 && self.tx_status != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sizes and request numbers from linux/cec.h on 64-bit targets.
    #[test]
    fn struct_sizes_match_the_kernel() {
        assert_eq!(size_of::<Msg>(), 56);
        assert_eq!(size_of::<Caps>(), 76);
        assert_eq!(size_of::<LogAddrs>(), 92);
        assert_eq!(size_of::<RawEvent>(), 80);
        assert_eq!(TRANSMIT, 0xc038_6105);
        assert_eq!(RECEIVE, 0xc038_6106);
        assert_eq!(ADAP_G_CAPS, 0xc04c_6100);
    }
}
