//! The device's physical networks, as the platform child tells them, for the core to go out by beside the VPN. The
//! VPN's rules come before the networks' own routes, so a socket leaves by one of them only once the system is told to
//! put it there.

use std::io;
use std::os::fd::{AsRawFd, RawFd};

use pinnace_core::transport::Network;

/// A line for each network: the system's handle of it, and its interface.
pub fn read(body: &[u8]) -> Option<Vec<Network>> {
    let lines = std::str::from_utf8(body).ok()?.lines();
    lines
        .map(|line| {
            let (handle, link) = line.split_once(' ')?;
            Some(Network {
                handle: handle.parse().ok()?,
                link: link.to_owned(),
                tie: |socket, network| tie(socket.as_raw_fd(), network),
            })
        })
        .collect()
}

#[cfg(target_os = "android")]
fn tie(socket: RawFd, network: u64) -> io::Result<()> {
    #[link(name = "android")]
    unsafe extern "C" {
        // <android/multinetwork.h>
        fn android_setsocknetwork(network: u64, socket: RawFd) -> std::ffi::c_int;
    }
    // SAFETY: the call takes numbers, not pointers.
    match unsafe { android_setsocknetwork(network, socket) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Only for the tests, which run on the machine that builds the host.
#[cfg(not(target_os = "android"))]
fn tie(_: RawFd, _: u64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_a_network_and_none_is_no_network() {
        let networks = read(b"660535693325 wlan0\n433386164237 rmnet1\n").unwrap();
        let read_back: Vec<_> = networks.iter().map(|network| (network.handle, network.link.as_str())).collect();
        assert_eq!(read_back, [(660535693325, "wlan0"), (433386164237, "rmnet1")]);
        assert_eq!(read(b""), Some(vec![]));
        assert_eq!(read(b"wlan0\n"), None);
    }
}
