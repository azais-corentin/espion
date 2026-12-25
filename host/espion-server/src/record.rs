//! Recordings: every datagram of a session with its arrival time, both directions, so a
//! session can be replayed through the same pipeline, in real time or as fast as possible.
//!
//! The file (`.esrec`, little-endian):
//!
//! | Bytes | Field |
//! |---|---|
//! | 6 | magic `ESREC\0` |
//! | 2 | format version ([`FORMAT`]) |
//! | 1 | `espion_proto::VERSION` of the datagrams |
//! | 8 | start, µs since the Unix epoch (0 for a simulated session) |
//!
//! then records, each a `u32` length of what follows, then: arrival time (`u64`, ns since the
//! start on the host's monotonic clock), direction (`u8`: 0 board to host, 1 host to board),
//! the board's address (16 bytes of IPv6, `u16` port, `u32` scope id), the datagram.

use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    net::{Ipv6Addr, SocketAddr, SocketAddrV6},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

/// Magic of a recording.
pub const MAGIC: [u8; 6] = *b"ESREC\0";
/// Version of the recording format.
pub const FORMAT: u16 = 1;
/// Bytes of a record besides its datagram: arrival, direction, address.
const RECORD_HEAD: usize = 8 + 1 + 16 + 2 + 4;
/// Largest datagram a record holds (a UDP payload).
const DATAGRAM_MAX: usize = 65_535;
/// Datagrams a [`Recorder`] holds for a disk that is slow for a moment: over 3 s of a full
/// 100 Mbit/s link.
const WAITING: usize = 30_000;

/// Which way a datagram went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Board to host.
    In,
    /// Host to board.
    Out,
}

/// One recorded datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Arrival (or send) time, ns since the recording's start, host clock.
    pub at_ns: u64,
    pub direction: Direction,
    /// The board's address (the source of an incoming datagram, the destination of an
    /// outgoing one). IPv4 addresses are stored mapped into IPv6.
    pub board: SocketAddr,
    pub datagram: Vec<u8>,
}

/// A recording's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Protocol version of the datagrams.
    pub protocol: u8,
    /// Start, µs since the Unix epoch; 0 for a simulated session.
    pub start_unix_us: u64,
}

impl Header {
    /// A recording of this program's protocol that starts now.
    pub fn now() -> Self {
        Self {
            protocol: espion_proto::VERSION,
            start_unix_us: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_micros() as u64),
        }
    }
}

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

/// Writes a recording.
pub struct Writer<W: Write> {
    out: BufWriter<W>,
}

impl<W: Write> Writer<W> {
    /// Writes the header.
    pub fn new(out: W, header: Header) -> io::Result<Self> {
        let mut out = BufWriter::new(out);
        out.write_all(&MAGIC)?;
        out.write_all(&FORMAT.to_le_bytes())?;
        out.write_all(&[header.protocol])?;
        out.write_all(&header.start_unix_us.to_le_bytes())?;
        Ok(Self { out })
    }

    /// Appends one record.
    pub fn write(&mut self, r: &Record) -> io::Result<()> {
        if r.datagram.len() > DATAGRAM_MAX {
            return Err(bad("datagram longer than a UDP payload"));
        }
        let (ip, port, scope) = match r.board {
            SocketAddr::V6(a) => (*a.ip(), a.port(), a.scope_id()),
            SocketAddr::V4(a) => (a.ip().to_ipv6_mapped(), a.port(), 0),
        };
        let len = (RECORD_HEAD + r.datagram.len()) as u32;
        self.out.write_all(&len.to_le_bytes())?;
        self.out.write_all(&r.at_ns.to_le_bytes())?;
        self.out.write_all(&[match r.direction {
            Direction::In => 0,
            Direction::Out => 1,
        }])?;
        self.out.write_all(&ip.octets())?;
        self.out.write_all(&port.to_le_bytes())?;
        self.out.write_all(&scope.to_le_bytes())?;
        self.out.write_all(&r.datagram)
    }

    /// Flushes and returns the inner writer.
    pub fn finish(self) -> io::Result<W> {
        self.out.into_inner().map_err(|e| e.into_error())
    }
}

/// What a [`Recorder`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Written {
    pub datagrams: u64,
    /// Datagrams left out because the disk fell behind.
    pub left_out: u64,
}

/// Records into a file on a thread of its own, so a slow disk never keeps the network waiting.
pub struct Recorder {
    to: SyncSender<Record>,
    thread: JoinHandle<io::Result<()>>,
    bytes: Arc<AtomicU64>,
    written: Written,
}

impl Recorder {
    /// Creates the file, its header written.
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut w = Writer::new(File::create(path)?, Header::now())?;
        let (to, records) = sync_channel::<Record>(WAITING);
        let bytes = Arc::new(AtomicU64::new(0));
        let counted = bytes.clone();
        let thread = thread::Builder::new()
            .name("recorder".into())
            .spawn(move || {
                for r in records {
                    w.write(&r)?;
                    let n = 4 + RECORD_HEAD + r.datagram.len();
                    counted.fetch_add(n as u64, Ordering::Relaxed);
                }
                w.finish().map(drop)
            })?;
        Ok(Self {
            to,
            thread,
            bytes,
            written: Written::default(),
        })
    }

    /// Hands over one record; never waits.
    pub fn write(&mut self, r: Record) {
        match self.to.try_send(r) {
            Ok(()) => self.written.datagrams += 1,
            // Disconnected: writing failed, `finish` says why.
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.written.left_out += 1;
            }
        }
    }

    /// Bytes in the file so far.
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// What it was given so far.
    pub fn written(&self) -> Written {
        self.written
    }

    /// Writes what waits and closes the file.
    pub fn finish(self) -> io::Result<Written> {
        drop(self.to);
        self.thread
            .join()
            .map_err(|_| io::Error::other("the recorder's thread failed"))??;
        Ok(self.written)
    }
}

/// Reads a recording, record by record.
pub struct Reader<R: Read> {
    input: BufReader<R>,
    header: Header,
}

impl<R: Read> Reader<R> {
    /// Reads and checks the header.
    pub fn new(input: R) -> io::Result<Self> {
        let mut input = BufReader::new(input);
        let mut head = [0u8; 6 + 2 + 1 + 8];
        input.read_exact(&mut head)?;
        if head[..6] != MAGIC {
            return Err(bad("not an espion recording"));
        }
        let format = u16::from_le_bytes([head[6], head[7]]);
        if format != FORMAT {
            return Err(bad(format!("recording format {format}, expected {FORMAT}")));
        }
        let header = Header {
            protocol: head[8],
            start_unix_us: u64::from_le_bytes(head[9..17].try_into().expect("8 bytes")),
        };
        Ok(Self { input, header })
    }

    pub fn header(&self) -> Header {
        self.header
    }

    /// The next record; `None` at the end. A record cut short by the end of the file (a
    /// session that stopped while writing) ends the recording too.
    pub fn next_record(&mut self) -> io::Result<Option<Record>> {
        let mut len = [0u8; 4];
        match self.input.read_exact(&mut len) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let len = u32::from_le_bytes(len) as usize;
        if !(RECORD_HEAD..=RECORD_HEAD + DATAGRAM_MAX).contains(&len) {
            return Err(bad(format!("record of {len} bytes")));
        }
        let mut body = vec![0u8; len];
        match self.input.read_exact(&mut body) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let at_ns = u64::from_le_bytes(body[0..8].try_into().expect("8 bytes"));
        let direction = match body[8] {
            0 => Direction::In,
            1 => Direction::Out,
            d => return Err(bad(format!("direction {d}"))),
        };
        let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&body[9..25]).expect("16 bytes"));
        let port = u16::from_le_bytes([body[25], body[26]]);
        let scope = u32::from_le_bytes(body[27..31].try_into().expect("4 bytes"));
        let board = match ip.to_ipv4_mapped() {
            Some(v4) => SocketAddr::from((v4, port)),
            None => SocketAddr::V6(SocketAddrV6::new(ip, port, 0, scope)),
        };
        body.drain(..RECORD_HEAD);
        Ok(Some(Record {
            at_ns,
            direction,
            board,
            datagram: body,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records() -> Vec<Record> {
        vec![
            Record {
                at_ns: 0,
                direction: Direction::Out,
                board: "[fe80::82f1:b2ff:feda:e467%2]:5009".parse().unwrap(),
                datagram: b"ES\x0a\x20\x01\x00".to_vec(),
            },
            Record {
                at_ns: 8_333_333,
                direction: Direction::In,
                board: "[::1]:5010".parse().unwrap(),
                datagram: vec![7; 1452],
            },
            Record {
                at_ns: u64::MAX,
                direction: Direction::In,
                board: "127.0.0.1:5011".parse().unwrap(),
                datagram: Vec::new(),
            },
        ]
    }

    #[test]
    fn records_round_trip_with_their_scope_and_time() {
        let header = Header {
            protocol: espion_proto::VERSION,
            start_unix_us: 1_764_600_000_000_000,
        };
        let mut w = Writer::new(Vec::new(), header).unwrap();
        for r in records() {
            w.write(&r).unwrap();
        }
        let bytes = w.finish().unwrap();
        let mut r = Reader::new(bytes.as_slice()).unwrap();
        assert_eq!(r.header(), header);
        let mut back = Vec::new();
        while let Some(rec) = r.next_record().unwrap() {
            back.push(rec);
        }
        assert_eq!(back, records());
    }

    #[test]
    fn a_record_cut_short_ends_the_recording() {
        let header = Header {
            protocol: 10,
            start_unix_us: 0,
        };
        let mut w = Writer::new(Vec::new(), header).unwrap();
        for r in records() {
            w.write(&r).unwrap();
        }
        let mut bytes = w.finish().unwrap();
        bytes.truncate(bytes.len() - 3);
        let mut r = Reader::new(bytes.as_slice()).unwrap();
        let mut n = 0;
        while r.next_record().unwrap().is_some() {
            n += 1;
        }
        assert_eq!(n, 2);
        assert!(Reader::new(&b"ESREC\0\x02\x00"[..]).is_err());
    }
}
