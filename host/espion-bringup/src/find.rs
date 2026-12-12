//! Finding the bring-up boards: a datagram with a random nonce to the echo port of the
//! all-nodes group (`[ff02::1%IF]:7`) on each interface, and every address that echoes it.
//!
//! A host firewall that tracks connections drops answers to a datagram sent to a multicast
//! group (the answer comes from a unicast address). So the nodes that answer an ICMPv6 echo
//! request to the same group (`espion_server::link::find`, where unprivileged ICMP sockets
//! are allowed) are each sent the nonce on their own address too; those answers pass.

use std::{
    io::{self, ErrorKind},
    net::{Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket},
    time::{Duration, Instant},
};

use espion_proto::cam::DISCOVERY_GROUP;
use espion_server::link::{addr as link_addr, find::Finder};

use crate::addr::{ECHO_PORT, mac_of};

/// How long a receive waits before the ICMPv6 answers are looked at again.
const POLL: Duration = Duration::from_millis(20);

/// One board that echoed the nonce.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Found {
    /// Its address, scoped to the interface it answered on, on the echo port.
    pub addr: SocketAddrV6,
    /// The MAC behind its address, when the interface id is a modified EUI-64.
    pub mac: Option<[u8; 6]>,
}

/// What a search found.
#[derive(Debug, Clone)]
pub struct Search {
    /// The boards, sorted, each once.
    pub boards: Vec<Found>,
    /// Nodes that answered the ICMPv6 echo request, or `None` when this computer allows no
    /// unprivileged ICMP socket (then only the multicast nonce was sent).
    pub icmp_nodes: Option<usize>,
}

/// Looks for echo services on the interfaces `scopes` (indices) for `wait`.
pub fn find(scopes: &[u32], wait: Duration) -> io::Result<Search> {
    let mut nonce = [0u8; 24];
    nonce[..8].copy_from_slice(b"EBFIND01");
    nonce[8..16].copy_from_slice(&crate::soak::random_u64().to_le_bytes());
    nonce[16..].copy_from_slice(&crate::soak::random_u64().to_le_bytes());

    let sock = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))?;
    sock.set_read_timeout(Some(POLL))?;
    sock.set_multicast_loop_v6(false)?;
    let own = link_addr::own_addresses();
    // An interface that is down or has no route is skipped.
    for &scope in scopes {
        let group = SocketAddrV6::new(Ipv6Addr::from(DISCOVERY_GROUP), ECHO_PORT, 0, scope);
        let _ = sock.send_to(&nonce, group);
    }
    let mut finder = Finder::new().ok();
    if let Some(f) = &mut finder {
        f.ping();
    }

    let mut asked: Vec<SocketAddrV6> = Vec::new();
    let mut boards: Vec<Found> = Vec::new();
    let mut buf = [0u8; 64];
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if let Some(f) = &mut finder {
            for node in f.answers() {
                let SocketAddr::V6(node) = node else { continue };
                let to = SocketAddrV6::new(*node.ip(), ECHO_PORT, 0, node.scope_id());
                if scopes.contains(&to.scope_id()) && !asked.contains(&to) {
                    let _ = sock.send_to(&nonce, to);
                    asked.push(to);
                }
            }
        }
        match sock.recv_from(&mut buf) {
            Ok((n, SocketAddr::V6(from))) if buf[..n] == nonce && !own.contains(from.ip()) => {
                let addr = SocketAddrV6::new(*from.ip(), from.port(), 0, from.scope_id());
                if !boards.iter().any(|b| b.addr == addr) {
                    boards.push(Found {
                        addr,
                        mac: mac_of(from.ip()),
                    });
                }
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            // A "port unreachable" from a node without echo, queued on the socket.
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => {}
            Err(e) => return Err(e),
        }
    }
    boards.sort();
    Ok(Search {
        boards,
        icmp_nodes: finder.map(|_| asked.len()),
    })
}

/// The interfaces to look on: `iface`, or every interface with a link-local address.
pub fn scopes(iface: Option<&str>) -> io::Result<Vec<u32>> {
    match iface {
        Some(name) => Ok(vec![crate::addr::scope_id(name)?]),
        None => Ok(link_addr::link_local_interfaces()),
    }
}
