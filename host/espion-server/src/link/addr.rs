//! Board addresses with an optional interface scope (`[fe80::82f1:b2ff:feda:e467%eth0]:5009`),
//! the interfaces a link-local board without one is looked for on, the discovery address
//! (`[ff02::1]:5009`, `docs/protocol.md`, "Transport"), and the local address to bind.
//!
//! Interface names and link-local addresses come from `/proc/net/if_inet6` (Linux), which any
//! user can read.

use std::{
    fs,
    io::{self, ErrorKind},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6},
    path::{Path, PathBuf},
};

use espion_proto::cam::{CAM_PORT, DISCOVERY_GROUP};

/// The address that stands for "every board": the discovery group on the camera port, without
/// a scope, so the boards are looked for on every interface ([`super::find`]).
pub fn discovery() -> SocketAddr {
    SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::from(DISCOVERY_GROUP),
        CAM_PORT,
        0,
        0,
    ))
}

/// `a` is the discovery group (on any port and interface).
pub fn is_discovery(a: SocketAddr) -> bool {
    matches!(a, SocketAddr::V6(v6) if v6.ip().octets() == DISCOVERY_GROUP)
}

/// One line of `/proc/net/if_inet6`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Inet6 {
    addr: Ipv6Addr,
    index: u32,
    scope: u8,
    name: String,
}

/// IPv6 scope of link-local addresses in `/proc/net/if_inet6`.
const SCOPE_LINK: u8 = 0x20;

fn if_inet6() -> io::Result<Vec<Inet6>> {
    let text = fs::read_to_string("/proc/net/if_inet6")?;
    Ok(text.lines().filter_map(parse_if_inet6).collect())
}

fn parse_if_inet6(line: &str) -> Option<Inet6> {
    let mut f = line.split_whitespace();
    let hex = f.next()?;
    let addr = u128::from_str_radix(hex, 16).ok()?;
    let index = u32::from_str_radix(f.next()?, 16).ok()?;
    let _prefix = f.next()?;
    let scope = u8::from_str_radix(f.next()?, 16).ok()?;
    let _flags = f.next()?;
    let name = f.next()?.to_owned();
    Some(Inet6 {
        addr: Ipv6Addr::from(addr),
        index,
        scope,
        name,
    })
}

/// Parses `[addr%scope]:port`, `[addr]:port` or `ipv4:port`. The scope is an interface name or
/// index.
pub fn parse(s: &str) -> io::Result<SocketAddr> {
    let bad = |what: &str| io::Error::new(ErrorKind::InvalidInput, format!("{what}: {s}"));
    let Some((host, port)) = s.strip_prefix('[').and_then(|rest| rest.split_once("]:")) else {
        return s.parse().map_err(|_| bad("not an address with a port"));
    };
    let port: u16 = port.parse().map_err(|_| bad("bad port"))?;
    let (ip, scope) = match host.split_once('%') {
        Some((ip, scope)) => (ip, Some(scope)),
        None => (host, None),
    };
    let ip: Ipv6Addr = ip.parse().map_err(|_| bad("bad IPv6 address"))?;
    let scope_id = match scope {
        None => 0,
        Some(sc) => match sc.parse::<u32>() {
            Ok(i) => i,
            Err(_) => interface_index(sc)?,
        },
    };
    Ok(SocketAddr::V6(SocketAddrV6::new(ip, port, 0, scope_id)))
}

/// The index of interface `name`.
pub fn interface_index(name: &str) -> io::Result<u32> {
    if_inet6()?
        .into_iter()
        .find(|i| i.name == name)
        .map(|i| i.index)
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                format!("no IPv6 interface named {name}"),
            )
        })
}

/// The name of interface `index`, if it has an IPv6 address.
pub fn interface_name(index: u32) -> Option<String> {
    if_inet6()
        .ok()?
        .into_iter()
        .find(|i| i.index == index)
        .map(|i| i.name)
}

/// The interfaces with a link-local address, by index: where a link-local camera without a
/// scope is looked for (the board on this computer's own port, or on a switch or router this
/// computer is plugged into).
pub fn link_local_interfaces() -> Vec<u32> {
    let mut v: Vec<u32> = if_inet6()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.scope == SCOPE_LINK)
        .map(|i| i.index)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Whether `addr` is reached through Wi-Fi.
pub fn is_wireless(addr: SocketAddr) -> bool {
    sys_net(addr).is_some_and(|d| d.join("wireless").exists())
}

/// The speed of the interface `addr` is reached through, Mbit/s, if it has one (a wired
/// interface with its link up).
pub fn link_mbps(addr: SocketAddr) -> Option<u32> {
    let text = fs::read_to_string(sys_net(addr)?.join("speed")).ok()?;
    text.trim().parse().ok().filter(|&s| s > 0)
}

/// The kernel's directory of the interface a scoped address names.
fn sys_net(addr: SocketAddr) -> Option<PathBuf> {
    let SocketAddr::V6(a) = addr else {
        return None;
    };
    Some(Path::new("/sys/class/net").join(interface_name(a.scope_id())?))
}

/// This computer's own IPv6 addresses (they answer its echo requests to the discovery group
/// too).
pub fn own_addresses() -> Vec<Ipv6Addr> {
    if_inet6()
        .unwrap_or_default()
        .into_iter()
        .map(|i| i.addr)
        .collect()
}

/// `camera` is link-local without an interface scope: the interface is found by asking on
/// each ([`link_local_interfaces`]).
pub fn unscoped(camera: SocketAddr) -> bool {
    matches!(camera, SocketAddr::V6(a) if a.ip().is_unicast_link_local() && a.scope_id() == 0)
}

/// `a` as `[ip%name]:port` for a scoped address whose interface is known, as usual otherwise.
pub fn show(a: SocketAddr) -> String {
    match a {
        SocketAddr::V6(v6) if v6.scope_id() != 0 => match interface_name(v6.scope_id()) {
            Some(name) => format!("[{}%{name}]:{}", v6.ip(), v6.port()),
            None => a.to_string(),
        },
        _ => a.to_string(),
    }
}

/// The local address to bind for talking to `camera`, port 0: loopback for a loopback camera,
/// otherwise the unspecified address of its family. Datagrams to a link-local camera name
/// their interface in the destination's scope, so they leave through that interface only, with
/// its link-local address as the source.
pub fn local_for(camera: SocketAddr) -> SocketAddr {
    match camera {
        SocketAddr::V4(a) if a.ip().is_loopback() => (Ipv4Addr::LOCALHOST, 0).into(),
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(a) if a.ip().is_loopback() => (Ipv6Addr::LOCALHOST, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_lines() {
        let i = parse_if_inet6("fe80000000000000fae43bfffe922f05 06 40 20 80     eth0").unwrap();
        assert_eq!(
            i.addr,
            "fe80::fae4:3bff:fe92:2f05".parse::<Ipv6Addr>().unwrap()
        );
        assert_eq!((i.index, i.scope, i.name.as_str()), (6, 0x20, "eth0"));
    }

    #[test]
    fn parses_scoped_and_plain_addresses() {
        let a = parse("[fe80::4553:9281%7]:5009").unwrap();
        let SocketAddr::V6(v6) = a else { panic!() };
        assert_eq!(v6.scope_id(), 7);
        assert_eq!(v6.port(), 5009);
        assert_eq!(parse("[::1]:5009").unwrap(), "[::1]:5009".parse().unwrap());
        assert_eq!(
            parse("127.0.0.1:9").unwrap(),
            "127.0.0.1:9".parse().unwrap()
        );
        assert!(parse("[fe80::1%no-such-interface]:5009").is_err());
        assert!(parse("fe80::1").is_err());
    }

    #[test]
    fn loopback_binds_loopback() {
        assert_eq!(
            local_for("[::1]:5009".parse().unwrap()),
            "[::1]:0".parse().unwrap()
        );
    }

    #[test]
    fn only_unscoped_link_local_is_searched() {
        assert!(unscoped("[fe80::4553:9281]:5009".parse().unwrap()));
        assert!(!unscoped("[fe80::4553:9281%7]:5009".parse().unwrap()));
        assert!(!unscoped("[::1]:5009".parse().unwrap()));
        assert!(!unscoped("[2001:db8::1]:5009".parse().unwrap()));
    }

    #[test]
    fn discovery_is_the_all_nodes_group_on_the_camera_port() {
        assert_eq!(discovery(), "[ff02::1]:5009".parse().unwrap());
        assert!(is_discovery("[ff02::1%3]:5009".parse().unwrap()));
        assert!(!is_discovery("[fe80::1]:5009".parse().unwrap()));
        assert!(!unscoped(discovery()));
    }
}
