//! The HDMI-CEC adapter of a port, behind one seam: the kernel's `/dev/cecN` on the board
//! (`Kernel`), a fake bus with a TV in the whole-program tests (`fake_tv`). The bus code opens,
//! claims, sends and receives only through `CecDevice`.

use crate::cec::sys::{Adapter, AdapterEvent, Caps, LogAddrs, Msg};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

/// What a call that waits returns.
pub type Waiting<'a, T> = Pin<Box<dyn Future<Output = io::Result<T>> + Send + 'a>>;

/// One open adapter, as `linux/cec.h` offers it.
pub trait CecDevice: Send + Sync {
    fn caps(&self) -> io::Result<Caps>;
    fn set_mode(&self, mode: u32) -> io::Result<()>;
    fn phys(&self) -> io::Result<u16>;
    fn set_phys(&self, phys: u16) -> io::Result<()>;
    fn log_addrs(&self) -> io::Result<LogAddrs>;
    /// Claim logical addresses: one `(log_addr_type, primary_device_type)` per address. The
    /// claim finishes later and is reported as a state change. No types: give them all up.
    fn claim(&self, osd_name: &str, types: &[(u8, u8)]) -> io::Result<()>;
    /// Queue a message. Returns its sequence number; the result arrives through `receive`.
    fn transmit(&self, from: u8, to: u8, data: &[u8]) -> io::Result<u32>;
    /// Next received message, or the result of an earlier transmit (`sequence` != 0).
    fn receive(&self) -> Waiting<'_, Msg>;
    fn event(&self) -> Waiting<'_, AdapterEvent>;
}

/// Opens the adapter of a port by its path.
pub trait CecDevices: Send + Sync {
    fn open(&self, path: &str) -> io::Result<Arc<dyn CecDevice>>;
}

/// The kernel's adapters.
pub struct Kernel;

impl CecDevices for Kernel {
    fn open(&self, path: &str) -> io::Result<Arc<dyn CecDevice>> {
        Ok(Arc::new(Adapter::open(path)?))
    }
}

impl CecDevice for Adapter {
    fn caps(&self) -> io::Result<Caps> {
        Adapter::caps(self)
    }

    fn set_mode(&self, mode: u32) -> io::Result<()> {
        Adapter::set_mode(self, mode)
    }

    fn phys(&self) -> io::Result<u16> {
        Adapter::phys(self)
    }

    fn set_phys(&self, phys: u16) -> io::Result<()> {
        Adapter::set_phys(self, phys)
    }

    fn log_addrs(&self) -> io::Result<LogAddrs> {
        Adapter::log_addrs(self)
    }

    fn claim(&self, osd_name: &str, types: &[(u8, u8)]) -> io::Result<()> {
        Adapter::claim(self, osd_name, types)
    }

    fn transmit(&self, from: u8, to: u8, data: &[u8]) -> io::Result<u32> {
        Adapter::transmit(self, from, to, data)
    }

    fn receive(&self) -> Waiting<'_, Msg> {
        Box::pin(Adapter::receive(self))
    }

    fn event(&self) -> Waiting<'_, AdapterEvent> {
        Box::pin(Adapter::event(self))
    }
}
