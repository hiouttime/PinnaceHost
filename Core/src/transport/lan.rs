//! Answering the devices on an Android device's own network while a VPN is on. Android's rules for a VPN come before
//! the routes of the links, their own subnets' included, so an answer sent the usual way leaves through the tunnel, or
//! is refused while the VPN is down and the system blocks connections without it. TCP needs none of this: Android has
//! an accepted connection answer on the link it came by.
//!
//! Only a datagram from a link's own subnet is answered over that link. The rest follow the system's routes: what
//! goes to the internet past the VPN has sockets of its own (see `exits`).

use std::fmt::{self, Debug, Formatter};
use std::io::{self, IoSlice};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::fd::AsRawFd;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll, ready};

use nix::libc::{in_addr, in_pktinfo};
use nix::sys::socket::{ControlMessage, MsgFlags, SockaddrStorage, sendmsg};
use quinn::UdpPoller;
use tokio::io::Interest;
use tokio::net::UdpSocket;

use super::link::{SCREEN_SHARING, is_physical, same_subnet};
use super::port::Reply;
use crate::interfaces::{self, Interface};

/// The links a host's UDP port can be reached by.
pub(super) struct Lan {
    /// The port's own socket, to send from.
    socket: Arc<UdpSocket>,
    /// Every IPv4 address of this device, read again when a datagram came to one that isn't here.
    addresses: RwLock<Vec<Address>>,
}

struct Address {
    ip: Ipv4Addr,
    netmask: Ipv4Addr,
    /// None on a tunnel, or any other interface that is no physical link.
    link: Option<Arc<dyn Reply>>,
}

impl Lan {
    pub(super) fn new(port: &std::net::UdpSocket) -> io::Result<Self> {
        // Only what the links send has it: quinn writes a mark of its own on every datagram it sends itself.
        let _ = socket2::SockRef::from(port).set_tos_v4(SCREEN_SHARING);
        Ok(Lan { socket: Arc::new(UdpSocket::from_std(port.try_clone()?)?), addresses: RwLock::new(Vec::new()) })
    }

    /// The link a datagram from `from` came by to `to`, this device's address: None unless `from` is on that link's own
    /// subnet. IPv6 has none: Android refuses an IPv6 datagram that names its link while it blocks connections without
    /// the VPN.
    pub(super) fn way(&self, from: IpAddr, to: IpAddr) -> Option<Arc<dyn Reply>> {
        let (IpAddr::V4(from), IpAddr::V4(to)) = (from.to_canonical(), to.to_canonical()) else { return None };
        let way = |addresses: &[Address]| {
            let address = addresses.iter().find(|address| address.ip == to)?;
            Some(address.link.clone().filter(|_| from != to && same_subnet(from, to, address.netmask)))
        };
        if let Some(way) = way(&self.addresses.read().unwrap_or_else(PoisonError::into_inner)) {
            return way;
        }
        let read = interfaces::all().into_iter().filter_map(|interface| self.address(interface)).collect::<Vec<_>>();
        let found = way(&read);
        *self.addresses.write().unwrap_or_else(PoisonError::into_inner) = read;
        found.flatten()
    }

    /// Waits for the port's socket, which `port` polls, and for the links' handle to it.
    pub(super) fn poller(&self, port: Pin<Box<dyn UdpPoller>>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Poller { port, links: Arc::clone(&self.socket), waiting: None })
    }

    fn address(&self, interface: Interface) -> Option<Address> {
        let (IpAddr::V4(ip), Some(netmask)) = (interface.ip, interface.netmask) else { return None };
        let link = interface.index.filter(|_| is_physical(&interface.name, interface.ip)).map(|index| {
            Arc::new(Link { socket: Arc::clone(&self.socket), name: interface.name, index: AtomicU32::new(index), ip })
                as Arc<dyn Reply>
        });
        Some(Address { ip, netmask, link })
    }
}

/// The way back over one link, from this device's address on it.
struct Link {
    socket: Arc<UdpSocket>,
    name: String,
    index: AtomicU32,
    ip: Ipv4Addr,
}

impl Link {
    fn source(&self, index: u32) -> in_pktinfo {
        in_pktinfo {
            ipi_ifindex: index.cast_signed(),
            ipi_spec_dst: in_addr { s_addr: u32::from_ne_bytes(self.ip.octets()) },
            ipi_addr: in_addr { s_addr: 0 },
        }
    }
}

impl Reply for Link {
    fn reply(&self, to: SocketAddr, datagram: &[u8]) -> io::Result<()> {
        let index = self.index.load(Ordering::Relaxed);
        let sent = self.socket.try_io(Interest::WRITABLE, || send(&self.socket, &self.source(index), to, datagram));
        let Err(error) = sent else { return Ok(()) };
        if error.kind() == io::ErrorKind::WouldBlock {
            return Err(error);
        }
        // Any other error loses this datagram, as the network may, and ends no connection.
        log::debug!("no answer over {}: {error}", self.name);
        // Wi-Fi turned off and on again may come back with the same address under another index.
        if let Some(index) = interfaces::index_of(&self.name) {
            self.index.store(index, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Waits until the port's socket takes a datagram again. The port and its links send by two handles to that socket,
/// and only the one a send found full knows it is, so both are asked.
struct Poller {
    port: Pin<Box<dyn UdpPoller>>,
    links: Arc<UdpSocket>,
    waiting: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>>,
}

impl UdpPoller for Poller {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        ready!(self.port.as_mut().poll_writable(cx))?;
        let links = Arc::clone(&self.links);
        let waiting = self.waiting.get_or_insert_with(|| Box::pin(async move { links.writable().await }));
        let writable = ready!(waiting.as_mut().poll(cx));
        self.waiting = None;
        Poll::Ready(writable)
    }
}

impl Debug for Poller {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Poller").finish_non_exhaustive()
    }
}

/// Sends one datagram from the address and out of the link `source` names, whatever the routes say.
fn send(socket: &UdpSocket, source: &in_pktinfo, to: SocketAddr, datagram: &[u8]) -> io::Result<()> {
    let control = [ControlMessage::Ipv4PacketInfo(source)];
    let to = SockaddrStorage::from(to);
    sendmsg(socket.as_raw_fd(), &[IoSlice::new(datagram)], &control, MsgFlags::empty(), Some(&to))?;
    Ok(())
}
