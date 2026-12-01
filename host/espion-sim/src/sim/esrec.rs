//! A simulated session written as an espion-server recording (`.esrec`), so the server
//! replays it through the same pipeline as a live one. The format is the server's
//! (`espion_server::record`); espion-sim does not depend on the server, so the few lines of
//! its writer are here:
//!
//! | Bytes | Field |
//! |---|---|
//! | 6 | magic `ESREC\0` |
//! | 2 | format version ([`FORMAT`]) |
//! | 1 | `espion_proto::VERSION` of the datagrams |
//! | 8 | start, µs since the Unix epoch: 0 for a simulated session |
//!
//! then records, each a `u32` length of what follows, then: arrival time (`u64`, ns since the
//! start on the host's clock), direction (`u8`: 0 board to host), the board's address (16
//! bytes of IPv6, `u16` port, `u32` scope id), the datagram. All little-endian.
//!
//! A simulated recording holds the boards' datagrams only (the host's requests are implied:
//! each state answers a poll). Its start is true time 0, so an arrival is the event's host
//! time less the host clock's epoch ([`HostClock`]).

use std::{
    io::{self, Write},
    net::SocketAddr,
};

use super::{Event, truth::HostClock};

/// Magic of a recording.
pub const MAGIC: [u8; 6] = *b"ESREC\0";
/// Version of the recording format.
pub const FORMAT: u16 = 1;
/// Bytes of a record besides its datagram: arrival, direction, address.
const RECORD_HEAD: usize = 8 + 1 + 16 + 2 + 4;

/// Writes the boards' datagrams as a recording.
pub struct EsrecWriter<W: Write> {
    out: W,
    epoch_ns: u64,
}

impl<W: Write> EsrecWriter<W> {
    /// Writes the header of a simulated session on `host`'s clock.
    pub fn new(mut out: W, host: HostClock) -> io::Result<Self> {
        out.write_all(&MAGIC)?;
        out.write_all(&FORMAT.to_le_bytes())?;
        out.write_all(&[espion_proto::VERSION])?;
        out.write_all(&0u64.to_le_bytes())?;
        Ok(Self {
            out,
            epoch_ns: host.epoch_ns,
        })
    }

    /// Appends one received datagram.
    pub fn event(&mut self, e: &Event) -> io::Result<()> {
        let (ip, port, scope) = match e.source {
            SocketAddr::V6(a) => (*a.ip(), a.port(), a.scope_id()),
            SocketAddr::V4(a) => (a.ip().to_ipv6_mapped(), a.port(), 0),
        };
        let len = u32::try_from(RECORD_HEAD + e.bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "datagram too long"))?;
        self.out.write_all(&len.to_le_bytes())?;
        self.out
            .write_all(&e.arrival_ns.saturating_sub(self.epoch_ns).to_le_bytes())?;
        self.out.write_all(&[0])?;
        self.out.write_all(&ip.octets())?;
        self.out.write_all(&port.to_le_bytes())?;
        self.out.write_all(&scope.to_le_bytes())?;
        self.out.write_all(&e.bytes)
    }

    /// Flushes and gives the writer back.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::board_addr;

    #[test]
    fn records_have_the_servers_layout() {
        let host = HostClock {
            epoch_ns: 1_000,
            ppm: 0.0,
        };
        let mut w = EsrecWriter::new(Vec::new(), host).unwrap();
        w.event(&Event {
            arrival_ns: 1_500,
            source: board_addr(2),
            bytes: vec![7, 8, 9],
        })
        .unwrap();
        let f = w.finish().unwrap();
        assert_eq!(&f[..6], b"ESREC\0");
        assert_eq!(f[8], espion_proto::VERSION);
        let r = &f[17..];
        assert_eq!(u32::from_le_bytes(r[..4].try_into().unwrap()), 31 + 3);
        assert_eq!(u64::from_le_bytes(r[4..12].try_into().unwrap()), 500);
        assert_eq!(r[12], 0);
        assert_eq!(r[28], 1, "::1");
        assert_eq!(u16::from_le_bytes([r[29], r[30]]), 5011);
        assert_eq!(&r[35..], &[7, 8, 9]);
        assert_eq!(r.len(), 4 + 31 + 3);
    }
}
