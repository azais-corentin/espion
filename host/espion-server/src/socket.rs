//! The live session's UDP socket: each datagram with the time it arrived at, on the session's
//! clock.
//!
//! That is the kernel's receive time (`SO_TIMESTAMPNS`), not the time the program came to read it:
//! after the program was held up for a moment, the frames that waited in the socket are still
//! grouped by when they came. The kernel stamps with the wall clock, which can be set while the
//! session runs; the session's clock can't. So the difference of the two is read again with every
//! datagram ([`Arrivals`]).

use std::{
    io,
    mem::{self, MaybeUninit},
    net::{SocketAddr, UdpSocket},
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    ptr,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use socket2::{SockAddr, SockRef};

/// The clocks' difference changes by more than this only when the wall clock is set (both run at
/// the same rate, NTP's corrections included) or the program is interrupted between reading the
/// two, ns.
const SET_NS: u64 = 100_000;

/// The session's clock and the wall clock at one instant.
#[derive(Debug, Clone, Copy)]
struct Clocks {
    /// ns since the session started.
    now_ns: u64,
    /// The wall clock (since the Unix epoch) less the session's, ns.
    wall_ahead_ns: i64,
}

/// Places the kernel's receive times on the session's clock. They never go back, nor behind the
/// time the socket was last found empty: what a set waited for until then has not come.
#[derive(Debug, Clone, Copy)]
struct Arrivals {
    /// Every datagram that arrived by then was handed out, session clock ns.
    handled_ns: u64,
    /// [`Clocks::wall_ahead_ns`] when the socket was last empty.
    wall_ahead_ns: i64,
}

impl Arrivals {
    /// The arrival of a datagram the kernel stamped `stamp_ns` (wall clock), read at `now`.
    fn place(&mut self, stamp_ns: i64, now: Clocks) -> u64 {
        let set = now.wall_ahead_ns.abs_diff(self.wall_ahead_ns) > SET_NS;
        self.handled_ns = if set {
            // Before or after the clock was set: unknown. Too late an arrival costs this frame at
            // most, too early a one would place every capture of the next seconds too early
            // (`crate::clock`).
            now.now_ns
        } else {
            u64::try_from(stamp_ns - now.wall_ahead_ns)
                .unwrap_or(0)
                .clamp(self.handled_ns, now.now_ns)
        };
        self.handled_ns
    }

    /// The socket held nothing any more at `at`.
    fn empty(&mut self, at: Clocks) {
        self.handled_ns = at.now_ns;
        self.wall_ahead_ns = at.wall_ahead_ns;
    }
}

/// A datagram received into the caller's buffer.
pub struct Received {
    /// Its bytes in the buffer.
    pub len: usize,
    pub from: SocketAddr,
    /// Its arrival, session clock ns.
    pub at_ns: u64,
}

/// The socket, and the session's clock.
pub struct Socket {
    udp: UdpSocket,
    start: Instant,
    arrivals: Arrivals,
}

impl Socket {
    /// Binds a non-blocking socket to `addr`, with a receive buffer of `buffer` bytes as far as the
    /// system allows. The session's clock starts now.
    pub fn bind(addr: SocketAddr, buffer: usize) -> io::Result<Self> {
        let udp = UdpSocket::bind(addr)?;
        // The kernel gives what `net.core.rmem_max` allows.
        SockRef::from(&udp).set_recv_buffer_size(buffer)?;
        udp.set_nonblocking(true)?;
        let on: libc::c_int = 1;
        // SAFETY: the option's value is a `c_int`, given with its size.
        let r = unsafe {
            libc::setsockopt(
                udp.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_TIMESTAMPNS,
                ptr::from_ref(&on).cast(),
                mem::size_of_val(&on) as libc::socklen_t,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        let start = Instant::now();
        let arrivals = Arrivals {
            handled_ns: 0,
            wall_ahead_ns: clocks(start).wall_ahead_ns,
        };
        Ok(Self {
            udp,
            start,
            arrivals,
        })
    }

    /// The session's clock: ns since the socket was bound.
    pub fn now_ns(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    /// Every datagram that arrived by then was received, session clock ns.
    pub fn handled_ns(&self) -> u64 {
        self.arrivals.handled_ns
    }

    pub fn send_to(&self, datagram: &[u8], to: SocketAddr) -> io::Result<usize> {
        self.udp.send_to(datagram, to)
    }

    /// The next datagram, into `buf`; `None` when none is left.
    pub fn receive(&mut self, buf: &mut [u8]) -> io::Result<Option<Received>> {
        loop {
            let before = clocks(self.start);
            match receive_stamped(&self.udp, buf) {
                Ok((len, from, stamp_ns)) => {
                    let at_ns = self.arrivals.place(stamp_ns, clocks(self.start));
                    return Ok(Some(Received { len, from, at_ns }));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.arrivals.empty(before);
                    return Ok(None);
                }
                // An ICMP unreachable from a board that is not there yet, reported once.
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.udp.as_fd()
    }
}

fn clocks(start: Instant) -> Clocks {
    let now_ns = start.elapsed().as_nanos() as u64;
    let wall_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i64);
    Clocks {
        now_ns,
        wall_ahead_ns: wall_ns - now_ns as i64,
    }
}

/// Room for the one control message asked for, aligned as its header.
#[repr(C)]
struct Control {
    header: libc::cmsghdr,
    stamp: [libc::timespec; 2],
}

/// `recvmsg` with the kernel's receive time: the datagram's length, its sender and the time
/// (ns since the Unix epoch).
fn receive_stamped(udp: &UdpSocket, buf: &mut [u8]) -> io::Result<(usize, SocketAddr, i64)> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    let mut control = MaybeUninit::<Control>::zeroed();
    // SAFETY: every pointer in `msg` is to a buffer that outlives the call, with its size. The
    // kernel sets the sender's length and writes whole control messages only, which the CMSG macros
    // walk within `msg_controllen`.
    let ((len, stamp), from) = unsafe {
        SockAddr::try_init(|name, name_len| {
            let mut msg: libc::msghdr = mem::zeroed();
            msg.msg_name = name.cast();
            msg.msg_namelen = *name_len;
            msg.msg_iov = &raw mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = size_of::<Control>() as _;
            let n = libc::recvmsg(udp.as_raw_fd(), &raw mut msg, 0);
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            *name_len = msg.msg_namelen;
            let header = libc::CMSG_FIRSTHDR(&raw const msg);
            let stamp = (!header.is_null()
                && (*header).cmsg_level == libc::SOL_SOCKET
                && (*header).cmsg_type == libc::SCM_TIMESTAMPNS)
                .then(|| {
                    libc::CMSG_DATA(header)
                        .cast::<libc::timespec>()
                        .read_unaligned()
                });
            Ok((n as usize, stamp))
        })
    }?;
    let from = from
        .as_socket()
        .ok_or_else(|| io::Error::other("a datagram without an IP sender"))?;
    let stamp = stamp.ok_or_else(|| io::Error::other("a datagram without its receive time"))?;
    Ok((len, from, stamp.tv_sec * 1_000_000_000 + stamp.tv_nsec))
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn a_datagram_that_waited_has_the_time_it_came() {
        let mut s = Socket::bind("[::1]:0".parse().unwrap(), 1 << 16).unwrap();
        let to = s.udp.local_addr().unwrap();
        let mut buf = [0; 100];
        assert!(s.receive(&mut buf).unwrap().is_none());
        // The kernel starts to stamp a moment after the option is set.
        thread::sleep(Duration::from_millis(50));
        let board = UdpSocket::bind("[::1]:0").unwrap();
        let mut sent = Vec::new();
        for i in 0..3 {
            let before = s.now_ns();
            board.send_to(&[i; 10], to).unwrap();
            sent.push((before, s.now_ns()));
            thread::sleep(Duration::from_millis(20));
        }
        for (i, (before, after)) in sent.into_iter().enumerate() {
            let r = s.receive(&mut buf).unwrap().unwrap();
            assert_eq!((r.len, buf[0]), (10, i as u8));
            assert_eq!(r.from, board.local_addr().unwrap());
            // Within what reading two clocks one after the other is off by.
            let range = before - MS / 10..=after + MS / 10;
            assert!(range.contains(&r.at_ns), "{} in {range:?}", r.at_ns);
            assert_eq!(s.handled_ns(), r.at_ns);
        }
        let now = s.now_ns();
        assert!(s.receive(&mut buf).unwrap().is_none());
        assert!(s.handled_ns() >= now);
    }

    /// The wall clock is set while datagrams wait: none is placed before it could have come or in
    /// the future, and the next ones are placed as before.
    #[test]
    fn setting_the_wall_clock_costs_no_time_order() {
        let at = |now_ms: u64, ahead_ms: i64| Clocks {
            now_ns: now_ms * MS,
            wall_ahead_ns: ahead_ms * MS as i64,
        };
        let stamp = |at_ms: i64, ahead_ms: i64| (at_ms + ahead_ms) * MS as i64;
        for ahead in [-3_600_000, 400, 1_005, 3_600_000] {
            let mut a = Arrivals {
                handled_ns: 0,
                wall_ahead_ns: 0,
            };
            a.empty(at(100, 1_000));
            assert_eq!(a.place(stamp(103, 1_000), at(110, 1_000)), 103 * MS);
            // Stamped a little before the last one, on another core.
            assert_eq!(a.place(stamp(102, 1_000), at(110, 1_000)), 103 * MS);
            // One came before the clock was set, one after.
            assert_eq!(a.place(stamp(120, 1_000), at(200, ahead)), 200 * MS);
            assert_eq!(a.place(stamp(190, ahead), at(201, ahead)), 201 * MS);
            a.empty(at(202, ahead));
            assert_eq!(a.place(stamp(205, ahead), at(210, ahead)), 205 * MS);
        }
    }
}
