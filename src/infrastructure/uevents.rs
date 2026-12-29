//! The kernel's device events, from a netlink socket: no libudev and no udev daemon needed.
//! The kernel sends them only to the host's network namespace, so in a container they arrive
//! with host networking (which DLNA needs anyway); without it the parts keep their timers.

use crate::application::discovery::Discovery;
use crate::domain::discovery::{parse_uevent, Change, DeviceEvent};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use tokio::io::unix::AsyncFd;

/// The kernel's own events; udev sends its processed copies to group 2.
const KERNEL_GROUP: u32 = 1;
const MAX_MESSAGE: usize = 8192;

/// Start reporting device events to `discovery`. False when the socket can't be opened.
pub fn start(discovery: Arc<Discovery>) -> bool {
    let socket = match open() {
        Ok(s) => s,
        Err(e) => {
            log::info!("device events are not available ({e}): looking for devices on a timer");
            return false;
        }
    };
    discovery.set_watching();
    tokio::spawn(async move {
        let mut buffer = vec![0u8; MAX_MESSAGE];
        loop {
            let read = socket.readable().await.and_then(|mut ready| {
                match ready.try_io(|fd| receive(fd.get_ref(), &mut buffer)) {
                    Ok(result) => result.map(Some),
                    Err(_would_block) => Ok(None),
                }
            });
            match read {
                Ok(Some(n)) => {
                    if let Some(event) = parse_uevent(&buffer[..n]) {
                        discovery.publish(event);
                    }
                }
                Ok(None) => {}
                // A burst of events overflowed the socket: some were lost, so every part looks
                // again as if each kind of device had just appeared.
                Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => {
                    log::info!("device events: some were missed; looking again");
                    for subsystem in ["sound", "input", "cec"] {
                        discovery.publish(DeviceEvent {
                            change: Change::Found,
                            subsystem: subsystem.into(),
                            node: String::new(),
                        });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    log::warn!("device events: {e}");
                    return;
                }
            }
        }
    });
    true
}

fn open() -> std::io::Result<AsyncFd<OwnedFd>> {
    // SAFETY: plain socket calls; the descriptor is owned by `OwnedFd` from here on.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    address.nl_groups = KERNEL_GROUP;
    let size = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    // SAFETY: `address` is a valid sockaddr_nl of `size` bytes.
    if unsafe { libc::bind(fd.as_raw_fd(), &address as *const _ as *const libc::sockaddr, size) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the AsyncFd owns the descriptor, so it stays open while it is registered.
    unsafe { AsyncFd::register(fd) }.map_err(std::io::Error::from)
}

/// One message from the kernel; one from another process (sender id not 0) reads as empty,
/// as udev does, so a program can't make up device events.
fn receive(fd: &OwnedFd, buffer: &mut [u8]) -> std::io::Result<usize> {
    // SAFETY: a zeroed sockaddr_nl is valid.
    let mut sender: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    // SAFETY: the buffer is valid for its length, and `sender` for `size` bytes.
    let n = unsafe {
        libc::recvfrom(
            fd.as_raw_fd(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
            &mut sender as *mut _ as *mut libc::sockaddr,
            &mut size,
        )
    };
    if n < 0 {
        Err(std::io::Error::last_os_error())
    } else if sender.nl_pid != 0 {
        Ok(0)
    } else {
        Ok(n as usize)
    }
}
