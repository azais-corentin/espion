//! The board's echo address on the command line, and its MAC read back from a link-local
//! address.
//!
//! A board's only address is link-local (`fe80::` and the modified EUI-64 of its MAC,
//! [`espion_proto::cam::link_local`]), which names a link, not a host: every address needs
//! the interface it is reached through, as a scope (`fe80::…%eth0`) or `--iface`.

use std::{
    io::{self, ErrorKind},
    net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6},
};

use espion_proto::cam::link_local;
use espion_server::link::addr;

/// UDP echo (RFC 862) port, where the bring-up firmware answers.
pub const ECHO_PORT: u16 = 7;

/// Parses the echo address of a board: `fe80::…%IF`, `fe80::…` with `iface`, or with a port
/// (`[fe80::…%IF]:7`, `[::1]:5000`); without one the port is [`ECHO_PORT`]. The scope is an
/// interface name or index. A link-local address without a scope is refused.
pub fn target(s: &str, iface: Option<&str>) -> io::Result<SocketAddr> {
    let bad = |what: String| io::Error::new(ErrorKind::InvalidInput, what);
    let mut a = if s.starts_with('[') || s.parse::<SocketAddr>().is_ok() {
        addr::parse(s)?
    } else {
        let (ip, scope) = match s.split_once('%') {
            Some((ip, scope)) => (ip, Some(scope)),
            None => (s, None),
        };
        let ip: IpAddr = ip
            .parse()
            .map_err(|_| bad(format!("not an IP address: {s}")))?;
        let mut a = SocketAddr::new(ip, ECHO_PORT);
        if let (Some(scope), SocketAddr::V6(v6)) = (scope, &mut a) {
            v6.set_scope_id(scope_id(scope)?);
        }
        a
    };
    if let (Some(name), SocketAddr::V6(v6)) = (iface, &mut a) {
        let index = scope_id(name)?;
        match v6.scope_id() {
            0 => v6.set_scope_id(index),
            s if s == index => {}
            _ => {
                return Err(bad(format!(
                    "{s} names another interface than --iface {name}"
                )));
            }
        }
    }
    if addr::unscoped(a) {
        return Err(bad(format!(
            "{s} is link-local: name its interface, as `{s}%eth0` or with --iface eth0"
        )));
    }
    Ok(a)
}

/// An interface's index from its name or its index.
pub fn scope_id(scope: &str) -> io::Result<u32> {
    match scope.parse::<u32>() {
        Ok(index) => Ok(index),
        Err(_) => addr::interface_index(scope),
    }
}

/// The MAC behind a link-local address made from it (`fe80::/64` and a modified EUI-64,
/// [`link_local`]); `None` for any other address (a random or stable-privacy interface id).
pub fn mac_of(ip: &Ipv6Addr) -> Option<[u8; 6]> {
    let o = ip.octets();
    let mac = [o[8] ^ 0x02, o[9], o[10], o[13], o[14], o[15]];
    (link_local(mac) == o).then_some(mac)
}

/// `aa:bb:cc:dd:ee:ff`.
pub fn show_mac(mac: [u8; 6]) -> String {
    let [a, b, c, d, e, f] = mac;
    format!("{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}")
}

/// `a` as the user gives it back: `fe80::…%eth0` (no port) on the echo port, the full address
/// otherwise.
pub fn show(a: SocketAddr) -> String {
    match a {
        SocketAddr::V6(v6) if v6.port() == ECHO_PORT => show_v6(&v6),
        _ => addr::show(a),
    }
}

fn show_v6(a: &SocketAddrV6) -> String {
    match a.scope_id() {
        0 => a.ip().to_string(),
        s => match addr::interface_name(s) {
            Some(name) => format!("{}%{name}", a.ip()),
            None => format!("{}%{s}", a.ip()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_round_trips_through_link_local() {
        let mac = [0x30, 0xed, 0xa0, 0x12, 0x34, 0x56];
        let ip = Ipv6Addr::from(link_local(mac));
        assert_eq!(ip, "fe80::32ed:a0ff:fe12:3456".parse::<Ipv6Addr>().unwrap());
        assert_eq!(mac_of(&ip), Some(mac));
        assert_eq!(show_mac(mac), "30:ed:a0:12:34:56");
    }

    #[test]
    fn only_eui64_link_local_gives_a_mac() {
        for s in [
            "fe80::1",                     // not EUI-64 shaped
            "fe80::5a3c:12aa:9b01:77e2",   // stable-privacy interface id
            "fe80:1::32ed:a0ff:fe12:3456", // not fe80::/64
            "2001:db8::32ed:a0ff:fe12:3456",
        ] {
            assert_eq!(mac_of(&s.parse().unwrap()), None, "{s}");
        }
    }

    #[test]
    fn targets_take_a_scope_or_a_port() {
        let a = target("fe80::1%7", None).unwrap();
        assert_eq!(
            a,
            SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 7, 0, 7))
        );
        assert_eq!(target("fe80::1", Some("7")).unwrap(), a);
        assert_eq!(target("fe80::1%7", Some("7")).unwrap(), a);
        assert_eq!(target("[fe80::1%7]:7", None).unwrap(), a);
        assert_eq!(
            target("[::1]:5000", None).unwrap(),
            "[::1]:5000".parse().unwrap()
        );
        assert_eq!(target("::1", None).unwrap(), "[::1]:7".parse().unwrap());
    }

    #[test]
    fn link_local_without_interface_is_refused() {
        assert!(target("fe80::1", None).is_err());
        assert!(target("fe80::1%7", Some("8")).is_err());
        assert!(target("fe80::1%no-such-interface", None).is_err());
        assert!(target("fe80::zz%7", None).is_err());
    }
}
