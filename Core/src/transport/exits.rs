//! The ways out to the internet a socket can be put on: the system's route, and past it each physical link in use. A
//! system chooses its route by other rules than speed, and a tunnel that holds it (a VPN, a Clash or Surge `utun`)
//! makes every way longer, so whatever connects looks for the fastest itself. One set of rules serves the servers, the
//! relays' round trips, the paths to peers and hole punching:
//!
//! 1. Between Wi-Fi and cellular data the system decides (`link::in_use`).
//! 2. The ways out come in the order of what their links run at, which is known before anything is sent.
//! 3. The one that gets through first is taken, and stays for as long as the network does (`Known`).
//!
//! On Android a socket a VPN covers can't be put on a link by its interface: the VPN's rules come before the routes of
//! the links, and a socket leaves by another network only when that network is named for it, which takes a call of the
//! platform's. So an Android host tells the networks it has here.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tokio::sync::watch;

use super::link::{
    AsSocket, bind_interface, changes, links, mark_screen_sharing, network_changed, reach_neighbour, routed_addresses,
    routed_link,
};
use crate::interfaces::{self, Interface, index_of};

/// At most this many ways out are used, as each takes sockets of its own and is asked everything the others are.
const MAX_EXITS: usize = 3;
/// What was read of the network serves this long, unless the platform says it changed. Reading it holds the thread for
/// milliseconds, and every socket and dial asks at once when the network changes or the app wakes.
const READ_LASTS: Duration = Duration::from_secs(1);

static NETWORKS: RwLock<Vec<Network>> = RwLock::new(Vec::new());
static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(|| Mutex::new(Known::new(changes())));

/// Puts a socket on the network a handle names, before it is connected.
pub type Tie = fn(&socket2::Socket, u64) -> io::Result<()>;

/// A network of the platform's that a socket can be put on by name.
#[derive(Debug, Clone)]
pub struct Network {
    /// The platform's name for it: a network that goes and comes back gets another.
    pub handle: u64,
    /// The interface it runs over, such as `wlan0`.
    pub link: String,
    pub tie: Tie,
}

impl PartialEq for Network {
    fn eq(&self, other: &Self) -> bool {
        self.handle == other.handle
    }
}

impl Network {
    pub(crate) fn hold(&self, socket: &impl AsSocket) -> io::Result<()> {
        (self.tie)(&socket2::SockRef::from(socket), self.handle)
    }
}

/// Takes the physical networks this device has now that the system would use without a VPN, the preferred first, in
/// place of the ones before. A VPN is not one of them: the system's own route leads there.
pub fn set_networks(networks: Vec<Network>) {
    *NETWORKS.write().unwrap_or_else(PoisonError::into_inner) = networks;
    network_changed();
}

/// What is known of the network this device is on, for as long as that stays the same.
struct Known {
    /// Tells that the network changed since `read`, when it was last looked at.
    changes: watch::Receiver<()>,
    read: Option<Instant>,
    /// The addresses the system sends from, which change as a tunnel comes or goes.
    routed: [Option<IpAddr>; 2],
    /// The physical links the system's route leaves by, for IPv4 and IPv6.
    routed_links: [Option<String>; 2],
    /// The ways out past the system's route, for IPv4 and IPv6. Their order stays too: the rate of a Wi-Fi follows its
    /// signal up and down, and the sockets peers know us by move with the first way out.
    physical: [Vec<Exit>; 2],
    /// The way out that got through to a server first, by host and port.
    fastest: HashMap<(String, u16), Exit>,
}

impl Known {
    fn new(changes: watch::Receiver<()>) -> Self {
        Self {
            changes,
            read: None,
            routed: Default::default(),
            routed_links: Default::default(),
            physical: Default::default(),
            fastest: HashMap::new(),
        }
    }

    /// What makes it another network for the connections there are: the links in use and the IPv4 addresses. IPv6
    /// addresses are replaced every day on a network that stays, and their order follows the signal.
    fn network(&self) -> impl PartialEq + fmt::Debug + use<> {
        let links = self.physical.iter().flatten().map(|exit| {
            let ip = if let Exit::Link { ip, .. } = exit { Some(*ip).filter(IpAddr::is_ipv4) } else { None };
            (exit.link().map(str::to_owned), ip)
        });
        (self.routed[0], self.routed_links.clone(), links.collect::<HashSet<_>>())
    }

    fn is_current(&self) -> bool {
        self.read.is_some_and(|at| at.elapsed() < READ_LASTS) && matches!(self.changes.has_changed(), Ok(false))
    }
}

fn known() -> MutexGuard<'static, Known> {
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if known.is_current() {
        return known;
    }
    let told = !matches!(known.changes.has_changed(), Ok(false));
    // Before the reading, so that a change in the middle of it has the next caller read again.
    known.changes.mark_unchanged();
    let before = known.read.map(|_| known.network());
    let (all, routed) = (interfaces::all(), routed_addresses());
    let physical = [false, true].map(|v6| physical(&all, routed, v6));
    let same = |(a, b): (&Vec<Exit>, &Vec<Exit>)| a.len() == b.len() && a.iter().all(|exit| b.contains(exit));
    if known.routed != routed || !known.physical.iter().zip(&physical).all(same) {
        known.physical = physical;
        known.fastest.clear();
    }
    known.routed = routed;
    known.routed_links = routed.map(|ip| routed_link(&all, ip?));
    known.read = Some(Instant::now());
    // Not every platform tells: a Mac or Windows host learns here that it moved, or that a tunnel came or went.
    if !told && before.is_some_and(|before| before != known.network()) {
        log::info!("The network changed, though the platform didn't tell");
        network_changed();
    }
    known
}

fn physical(all: &[Interface], routed: [Option<IpAddr>; 2], v6: bool) -> Vec<Exit> {
    let networks = NETWORKS.read().unwrap_or_else(PoisonError::into_inner);
    if !networks.is_empty() {
        return networks.iter().cloned().map(Exit::Network).collect();
    }
    links(all, routed, v6)
        .into_iter()
        .filter_map(|link| Some(Exit::Link { index: link.index?, name: link.name, ip: link.ip }))
        .collect()
}

/// Every way out there is for a family now, the one to try first in front and the system's route always among them.
pub(crate) fn exits(v6: bool) -> Vec<Exit> {
    let (known, family) = (known(), usize::from(v6));
    in_order(known.physical[family].clone(), known.routed_links[family].as_deref())
}

/// The way out that got through to `server` first, once one did on this network.
pub(crate) fn fastest(server: &(String, u16)) -> Option<Exit> {
    known().fastest.get(server).cloned()
}

pub(crate) fn note_fastest(server: (String, u16), exit: Exit) {
    known().fastest.insert(server, exit);
}

/// The system's route among the `physical` ways out: in the place of the link `routed` it leaves by, and behind the
/// first while a tunnel holds it, whose userspace NAT may send each flow from a port of its own, so that a STUN mapping
/// learned or a hole punched there leads nowhere.
fn in_order(mut physical: Vec<Exit>, routed: Option<&str>) -> Vec<Exit> {
    let same = physical.iter().position(|exit| exit.link() == routed);
    let at = match (same, routed) {
        (Some(at), _) => {
            physical.remove(at);
            at.min(MAX_EXITS - 1)
        }
        (None, Some(_)) => 0,
        (None, None) => physical.len().min(1),
    };
    physical.insert(at, Exit::System);
    physical.truncate(MAX_EXITS);
    physical
}

/// Keeps `socket` to the link called `name`, whatever holds the system's route.
pub(super) fn hold_to_link(socket: &impl AsSocket, name: &str, v6: bool) -> io::Result<()> {
    if let Some(index) = index_of(name) {
        bind_interface(socket, index, v6)?;
    }
    let networks = NETWORKS.read().unwrap_or_else(PoisonError::into_inner);
    networks.iter().find(|network| network.link == name).map_or(Ok(()), |network| network.hold(socket))
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Exit {
    System,
    /// A physical link, whatever holds the system's route, and the address it has there.
    Link { name: String, index: u32, ip: IpAddr },
    Network(Network),
}

impl Exit {
    pub(crate) fn link(&self) -> Option<&str> {
        match self {
            Exit::System => None,
            Exit::Link { name, .. } => Some(name),
            Exit::Network(network) => Some(&network.link),
        }
    }

    /// A socket that leaves this way. One that can't be put on it is an error, never a socket that leaves another way.
    pub(crate) async fn udp(&self, v6: bool) -> io::Result<UdpSocket> {
        let socket = UdpSocket::bind(self.local(v6)).await?;
        mark_screen_sharing(&socket);
        self.hold(&socket, v6)?;
        Ok(socket)
    }

    /// Connects to `remote` this way, or fails.
    pub(crate) async fn tcp(&self, remote: SocketAddr) -> io::Result<TcpStream> {
        let v6 = remote.is_ipv6();
        let socket = if v6 { TcpSocket::new_v6()? } else { TcpSocket::new_v4()? };
        socket.bind(self.local(v6))?;
        mark_screen_sharing(&socket);
        self.hold(&socket, v6)?;
        if *self == Exit::System {
            reach_neighbour(&socket, remote.ip());
        }
        socket.connect(remote).await
    }

    fn local(&self, v6: bool) -> SocketAddr {
        let ip = match self {
            // Elsewhere the system picks the address, among the several a link has for IPv6.
            Exit::Link { ip, .. } if cfg!(windows) => *ip,
            _ if v6 => Ipv6Addr::UNSPECIFIED.into(),
            _ => Ipv4Addr::UNSPECIFIED.into(),
        };
        SocketAddr::new(ip, 0)
    }

    fn hold(&self, socket: &impl AsSocket, v6: bool) -> io::Result<()> {
        match self {
            Exit::System => Ok(()),
            Exit::Link { index, .. } => bind_interface(socket, *index, v6),
            Exit::Network(network) => network.hold(socket),
        }
    }
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.link().unwrap_or("the system's route"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(tie: Tie) -> Exit {
        Exit::Network(Network { handle: 7, link: "wlan0".to_owned(), tie })
    }

    #[tokio::test]
    async fn a_socket_leaves_by_the_network_named_or_not_at_all() {
        // The tie marks the socket, for the test to see that it was the one tied, and with which handle.
        let tied = network(|socket, handle| socket.set_ttl_v4(handle as u32));
        assert_eq!(tied.udp(false).await.unwrap().ttl().unwrap(), 7);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        assert_eq!(tied.tcp(address).await.unwrap().ttl().unwrap(), 7);
        Exit::System.tcp(address).await.unwrap();

        let gone = network(|_, _| Err(io::ErrorKind::NetworkUnreachable.into()));
        assert!(gone.udp(false).await.is_err());
        assert!(gone.tcp(address).await.is_err());
    }

    #[test]
    fn the_network_is_read_again_once_it_changes_or_the_reading_is_old() {
        let changed = watch::Sender::new(());
        let mut known = Known::new(changed.subscribe());
        assert!(!known.is_current(), "never read");
        known.read = Some(Instant::now());
        assert!(known.is_current());
        changed.send_replace(());
        assert!(!known.is_current());
        known.changes.mark_unchanged();
        assert!(known.is_current());
        known.read = Some(Instant::now() - READ_LASTS);
        assert!(!known.is_current());
    }

    #[test]
    fn another_link_or_ipv4_address_makes_another_network_and_an_ipv6_address_does_not() {
        let on = |links: &[(&str, &str)]| {
            let mut known = Known::new(watch::Sender::new(()).subscribe());
            for (name, ip) in links {
                let ip: IpAddr = ip.parse().unwrap();
                known.physical[usize::from(ip.is_ipv6())].push(Exit::Link { name: (*name).to_owned(), index: 1, ip });
            }
            known
        };
        let home = on(&[("en0", "192.168.1.5"), ("en1", "192.168.1.6"), ("en0", "2408::1")]).network();
        assert_eq!(on(&[("en1", "192.168.1.6"), ("en0", "192.168.1.5"), ("en0", "2408::2")]).network(), home);
        assert_ne!(on(&[("en0", "10.0.0.5"), ("en1", "192.168.1.6"), ("en0", "2408::1")]).network(), home);
        assert_ne!(on(&[("en0", "192.168.1.5"), ("en0", "2408::1")]).network(), home);

        let mut tunnelled = on(&[("en0", "192.168.1.5")]);
        let direct = tunnelled.network();
        tunnelled.routed[0] = "198.18.0.1".parse().ok();
        assert_ne!(tunnelled.network(), direct);
    }

    #[test]
    fn the_systems_route_takes_its_links_place_and_no_link_comes_twice() {
        let link = |name: &&str| Exit::Link { name: (*name).to_owned(), index: 1, ip: Ipv4Addr::LOCALHOST.into() };
        let order = |links: &[&str], routed| {
            in_order(links.iter().map(link).collect(), routed).iter().map(ToString::to_string).collect::<Vec<_>>()
        };
        let system = "the system's route";
        assert_eq!(order(&["en0", "en1"], Some("en0")), [system, "en1"]);
        assert_eq!(order(&["en0", "en1"], Some("en1")), ["en0", system]);
        assert_eq!(order(&["en0", "en1", "en5", "en6"], Some("en6")), ["en0", "en1", system], "never left out");
        assert_eq!(order(&["en0", "en1", "en5"], None), ["en0", system, "en1"]);
        assert_eq!(order(&[], Some("eth0")), [system]);
        assert_eq!(order(&[], None), [system]);
    }
}
