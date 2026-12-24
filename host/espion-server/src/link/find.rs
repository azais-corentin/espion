//! Finding the boards on the link (`docs/protocol.md`, "Transport"): an ICMPv6 echo request to
//! the discovery group (`ff02::1`, all nodes) on every interface with a link-local address,
//! from an unprivileged ICMP socket. Every node that answers is a candidate, to be asked for
//! its state on the camera port; the boards answer that, the other nodes do not.
//!
//! A host firewall lets echo replies in and the answers to unicast requests, but drops UDP
//! answers to a request sent to a multicast group, which is why discovery is not a UDP
//! request to the group.

use std::{
    io::{self, ErrorKind},
    mem::MaybeUninit,
    net::{Ipv6Addr, SocketAddr, SocketAddrV6},
    thread,
    time::{Duration, Instant},
};

use espion_proto::cam::{CAM_PORT, DISCOVERY_GROUP};
use socket2::{Domain, Protocol, Socket, Type};

use super::addr;

/// ICMPv6 echo request and reply types (RFC 4443).
const ECHO_REQUEST: u8 = 128;
const ECHO_REPLY: u8 = 129;

/// Looks for the boards with echo requests to the discovery group.
pub struct Finder {
    sock: Socket,
    own: Vec<Ipv6Addr>,
    seq: u16,
}

impl Finder {
    /// Opens the ICMPv6 socket (non-blocking). Fails where unprivileged ICMP sockets are not
    /// allowed (Linux: the user's group outside `net.ipv4.ping_group_range`).
    pub fn new() -> io::Result<Self> {
        let sock = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::ICMPV6))?;
        sock.set_nonblocking(true)?;
        Ok(Self {
            sock,
            own: addr::own_addresses(),
            seq: 0,
        })
    }

    /// Sends one echo request to the discovery group on every interface with a link-local
    /// address. Errors on one interface (down, no route) are skipped.
    pub fn ping(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        let [s0, s1] = self.seq.to_be_bytes();
        // Type, code, checksum (the kernel's), identifier (the kernel's for an ICMP socket),
        // sequence number.
        let request = [ECHO_REQUEST, 0, 0, 0, 0, 0, s0, s1];
        self.own = addr::own_addresses();
        for scope in addr::link_local_interfaces() {
            let to = SocketAddrV6::new(Ipv6Addr::from(DISCOVERY_GROUP), 0, 0, scope);
            let _ = self.sock.send_to(&request, &SocketAddr::V6(to).into());
        }
    }

    /// The nodes that answered since the last call, as camera endpoints (their address with
    /// the interface's scope, the camera port), this computer's own addresses left out. A
    /// node answers each [`ping`](Self::ping) once.
    pub fn answers(&mut self) -> Vec<SocketAddr> {
        let mut out = Vec::new();
        let mut buf = [MaybeUninit::<u8>::uninit(); 64];
        loop {
            match self.sock.recv_from(&mut buf) {
                Ok((n, from)) => {
                    // SAFETY: `recv_from` initialised the first `n` bytes.
                    let first = (n > 0).then(|| unsafe { buf[0].assume_init() });
                    if first != Some(ECHO_REPLY) {
                        continue;
                    }
                    if let Some(SocketAddr::V6(a)) = from.as_socket()
                        && !self.own.contains(a.ip())
                    {
                        out.push(SocketAddr::V6(SocketAddrV6::new(
                            *a.ip(),
                            CAM_PORT,
                            0,
                            a.scope_id(),
                        )));
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // Errors queued from earlier sends (unreachable): nothing to read.
                Err(_) => break,
            }
        }
        out
    }
}

/// How long [`discover`] listens.
const DISCOVER: Duration = Duration::from_millis(900);
/// Time between two of its echo requests.
const PING_EVERY: Duration = Duration::from_millis(300);

/// The boards' candidate endpoints on the link-local networks: a few echo requests to the
/// discovery group (one is often not enough: a board's first reply can be lost while it looks up
/// this computer's address), then every node that answered, sorted, each once (each a candidate;
/// nodes that are not boards never answer on the camera port). A node reached through several
/// interfaces is given on one, a wired one if there is one: a board streams to one address only.
pub fn discover() -> io::Result<Vec<SocketAddr>> {
    let mut finder = Finder::new()?;
    let mut found = Vec::new();
    let end = Instant::now() + DISCOVER;
    while Instant::now() < end {
        finder.ping();
        thread::sleep(PING_EVERY);
        found.extend(finder.answers());
    }
    Ok(one_path_each(found, addr::is_wireless))
}

/// `found` sorted, one address per node: a wired path before a wireless one, then the lowest
/// interface.
fn one_path_each(
    mut found: Vec<SocketAddr>,
    is_wireless: impl Fn(SocketAddr) -> bool,
) -> Vec<SocketAddr> {
    found.sort_by_cached_key(|&a| (a.ip(), is_wireless(a), a));
    found.dedup_by_key(|a| a.ip());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_on_two_networks_is_given_once_by_its_wired_path() {
        let a = |s: &str| s.parse::<SocketAddr>().unwrap();
        let (wifi, wired) = (2, 3);
        let found = vec![
            a("[fe80::2%2]:5009"),
            a("[fe80::1%2]:5009"),
            a("[fe80::1%3]:5009"),
            a("[fe80::1%2]:5009"),
        ];
        let got = one_path_each(
            found,
            |a| matches!(a, SocketAddr::V6(v) if v.scope_id() == wifi),
        );
        assert_eq!(got.len(), 2);
        let SocketAddr::V6(first) = got[0] else {
            panic!()
        };
        assert_eq!(
            (first.ip().to_string(), first.scope_id()),
            ("fe80::1".into(), wired)
        );
        // Only on Wi-Fi: still there.
        assert_eq!(got[1], a("[fe80::2%2]:5009"));
    }
}
