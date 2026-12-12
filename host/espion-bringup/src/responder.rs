//! A UDP echo responder (RFC 862) on loopback, the board's echo service as the tests see it,
//! with faults to inject: a flipped byte or a dropped datagram every Nth.

use std::{
    io::{self, ErrorKind},
    net::{Ipv6Addr, SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// What the responder does wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Echoes every datagram unchanged.
    None,
    /// Flips the low bit of byte `offset` of every `every`th datagram (the `every`th, the
    /// 2·`every`th …), when it is that long.
    Flip { every: u64, offset: usize },
    /// Drops every `every`th datagram.
    Drop { every: u64 },
}

/// The responder's thread; stopped when dropped.
pub struct Responder {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Responder {
    /// Starts a responder on `[::1]`, on a port of the system's choice ([`addr`](Self::addr)).
    pub fn spawn(fault: Fault) -> io::Result<Self> {
        let sock = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0))?;
        sock.set_read_timeout(Some(Duration::from_millis(20)))?;
        let addr = sock.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let stop = Arc::clone(&stop);
            move || serve(&sock, fault, &stop)
        });
        Ok(Self {
            addr,
            stop,
            thread: Some(thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn serve(sock: &UdpSocket, fault: Fault, stop: &AtomicBool) {
    let mut buf = [0u8; 2048];
    let mut count = 0u64;
    while !stop.load(Ordering::Acquire) {
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => continue,
        };
        count += 1;
        match fault {
            Fault::None => {}
            Fault::Flip { every, offset } => {
                if count.is_multiple_of(every) && offset < n {
                    buf[offset] ^= 0x01;
                }
            }
            Fault::Drop { every } => {
                if count.is_multiple_of(every) {
                    continue;
                }
            }
        }
        let _ = sock.send_to(&buf[..n], from);
    }
}
