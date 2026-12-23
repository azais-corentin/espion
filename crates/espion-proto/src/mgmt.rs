//! Board management: firmware updates, live logs, status and small remote commands over
//! IPv6 link-local (`docs/protocol.md`, "Board management").
//!
//! It has its own magic ([`MAGIC`]) and version ([`VERSION`]), apart from the camera stream's:
//! that one must match exactly and changes often, and a host has to reach a board whose
//! firmware is older or newer than itself to update it. So the format only grows:
//!
//! - an operation, reply or error keeps its place in its enum for good, and new ones go last
//!   (a receiver that does not know one answers [`Refusal::Unsupported`], or ignores it);
//! - no field of one that exists ever changes: what needs other fields is a new operation or
//!   reply;
//! - the header's version ([`VERSION`]) is for people who look at the traffic. A receiver does not
//!   check it, or a new number would cut off every board in the field.
//!
//! The host talks first. Each request carries a sequence number the response echoes, and the
//! host repeats a request until it is answered: every operation can be received twice. Those
//! that restart the board name the boot they are meant for ([`Hello::boot`]), so a repeat that
//! arrives after the restart does not restart it again.

use core::fmt;

use serde::{Deserialize, Serialize};

use crate::{Error, HEADER_LEN};

/// UDP port of the management service on the board.
pub const PORT: u16 = 5011;

/// First two bytes of every management datagram: `"EM"`.
pub const MAGIC: [u8; 2] = *b"EM";

/// Version of the management protocol; not checked (see above).
pub const VERSION: u8 = 1;

/// Largest UDP payload, as the camera stream's.
pub const MAX_DATAGRAM: usize = crate::cam::MAX_DATAGRAM;

/// The unit an update is written and acknowledged in: a flash sector.
pub const SECTOR: usize = 4096;

/// Image bytes per [`Op::Data`]: every chunk but the image's last carries exactly this many, at
/// a multiple of it.
pub const CHUNK: usize = 1024;

/// The board drops an update that got no data for this long, ms.
pub const TRANSFER_TIMEOUT_MS: u32 = 10_000;

/// A log subscription ends when it was not renewed ([`Op::Logs`]) for this long, ms.
pub const LOG_TIMEOUT_MS: u32 = 3000;

/// Most words an [`Op::Peek`] reads.
pub const PEEK_WORDS_MAX: u16 = 256;

/// Datagram kinds (the fourth byte).
mod kind {
    pub const REQUEST: u8 = 0x01;
    pub const RESPONSE: u8 = 0x02;
    pub const LOG: u8 = 0x03;
}

/// Host to board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request<'a> {
    /// Echoed by the response.
    pub seq: u32,
    #[serde(borrow)]
    pub op: Op<'a>,
}

/// What the host asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op<'a> {
    /// Who the board is and what it runs: [`Reply::Hello`].
    Hello,
    /// Starts an update of the slot that is not running: [`Reply::Progress`]. The same image
    /// again resumes it.
    Begin {
        /// Bytes of the image file.
        size: u32,
        /// SHA-256 of the image file.
        sha256: [u8; 32],
    },
    /// [`CHUNK`] bytes of the image at `offset`: [`Reply::Progress`] once its sector is written.
    Data {
        offset: u32,
        #[serde(borrow)]
        bytes: &'a [u8],
    },
    /// Checks the written image, selects it for the next boot and restarts: [`Reply::Accepted`],
    /// sent before the restart.
    Finish {
        /// [`Hello::boot`] of the board's present boot.
        boot: u32,
    },
    /// Confirms the running image, so the board keeps it: [`Reply::Accepted`].
    Confirm {
        /// [`Hello::build`] of the image meant.
        build: [u8; 32],
    },
    /// Gives up the running, unconfirmed image and restarts into the previous one:
    /// [`Reply::Accepted`].
    Reject { build: [u8; 32] },
    /// Restarts: [`Reply::Accepted`].
    Reboot {
        /// [`Hello::boot`] of the board's present boot.
        boot: u32,
        /// Into the other slot, if it holds a confirmed image.
        previous: bool,
    },
    /// [`Reply::Status`].
    Status,
    /// The self-test's verdicts from check `first` on: [`Reply::Checks`].
    Checks { first: u8 },
    /// Subscribes to the log, or renews: [`Reply::Accepted`], then [`Log`] datagrams from record
    /// `from` on (from the oldest one kept when it is gone).
    Logs { from: u32 },
    /// Logs `target` (a module path or its beginning; empty: everything) up to `level` until the
    /// next restart: [`Reply::Accepted`].
    Level { target: &'a str, level: u8 },
    /// Flashes the status LED for 10 s: [`Reply::Accepted`].
    Identify,
    /// Reads `words` aligned 32-bit words at `address`: [`Reply::Peek`].
    Peek { address: u32, words: u16 },
    /// The saved crash report from byte `offset` on: [`Reply::Crash`].
    Crash { offset: u16 },
    /// Forgets the saved crash report: [`Reply::Accepted`].
    ClearCrash,
}

/// Board to host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response<'a> {
    /// The request's.
    pub seq: u32,
    #[serde(borrow)]
    pub reply: Reply<'a>,
}

/// The board's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply<'a> {
    /// Refused: nothing changed.
    Refused(Refusal),
    /// Done, or about to be (a restart).
    Accepted,
    #[serde(borrow)]
    Hello(Hello<'a>),
    /// Every byte of the image before `next` is written.
    Progress {
        next: u32,
    },
    Status(Status<'a>),
    /// `entries`: [`Check`]s back to back ([`checks`]), of `total` in all.
    Checks {
        total: u8,
        entries: &'a [u8],
    },
    /// The words, little-endian.
    Peek(&'a [u8]),
    /// Part of the crash report of `total` bytes (0: none); see `espion_ota::crash`.
    Crash {
        total: u16,
        bytes: &'a [u8],
    },
}

/// Who the board is and what it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello<'a> {
    pub mac: [u8; 6],
    /// SHA-256 of the running image's ELF file: names the build.
    pub build: [u8; 32],
    /// Its version, for people (`git describe`).
    pub version: &'a str,
    /// The slot it runs from.
    pub slot: u8,
    pub state: ImageState,
    /// A number drawn at every boot.
    pub boot: u32,
    pub uptime_ms: u32,
    /// The boot sequence has finished and the link is up: the image may be confirmed.
    pub ready: bool,
    /// Whether the board can be updated: bootloader and flash layout are the expected ones.
    pub updatable: bool,
    /// Bytes of a slot.
    pub slot_size: u32,
    /// A crash report is saved.
    pub crash: bool,
}

/// How far the running image is trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageState {
    /// Kept across restarts.
    Confirmed,
    /// Dropped for the previous image at the next restart, and in `left_ms` at the latest.
    Unconfirmed { left_ms: u32 },
}

/// The board's condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status<'a> {
    /// Why the chip last restarted.
    pub reset: &'a str,
    /// Powered by PoE, not USB.
    pub poe: bool,
    /// The boot sequence has finished.
    pub done: bool,
    /// What the other slot holds.
    pub other: OtherSlot,
    /// Crash restarts in a row, each soon after its boot.
    pub crashes: u8,
    /// The build compiled in the LED or boost test.
    pub test_build: bool,
}

/// What the slot that is not running holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OtherSlot {
    /// Nothing, or something never selected.
    Empty,
    /// An image that was confirmed.
    Confirmed,
    /// An image that was given up.
    Dropped,
}

/// One verdict of the self-test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check<'a> {
    pub id: &'a str,
    pub verdict: Verdict,
}

/// A check's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Pass,
    Fail,
    Skip,
    Info,
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
    /// The board does not know this operation.
    Unsupported,
    /// The running image is not confirmed yet: the other slot is the only good one.
    Unconfirmed,
    /// Another bootloader or flash layout than the update needs.
    Layout,
    /// The image is empty or larger than a slot.
    Size,
    /// Not an image of this firmware for this chip.
    Image,
    /// The image read back from flash is not the one announced.
    Hash,
    /// No update is running, or this data does not follow what was written.
    Order,
    /// The flash reported an error.
    Flash,
    /// Meant for another boot or another build.
    Stale,
    /// The boot sequence is not finished or the link is not up.
    NotReady,
    /// The other slot holds no confirmed image.
    NoPrevious,
    /// An address that may not be read.
    Address,
    /// Another host's update is running, or too many log subscribers.
    Busy,
    /// A bad argument.
    Argument,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsupported => "the board's firmware does not know this command",
            Self::Unconfirmed => "the running firmware is not confirmed yet",
            Self::Layout => "bootloader or partition table without rollback: flash it over USB",
            Self::Size => "the image is empty or larger than a slot",
            Self::Image => "not a cam-p4 image for this chip",
            Self::Hash => "the image read back from flash differs from the one sent",
            Self::Order => "no update is running, or its data came out of order",
            Self::Flash => "the flash reported an error",
            Self::Stale => "meant for another boot or build of the board",
            Self::NotReady => "the board has not finished booting",
            Self::NoPrevious => "the other slot holds no confirmed firmware",
            Self::Address => "this address may not be read",
            Self::Busy => "busy with another host",
            Self::Argument => "bad argument",
        })
    }
}

/// Log records, board to host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log<'a> {
    /// The board's boot ([`Hello::boot`]); record numbers start again at 0 with each.
    pub boot: u32,
    /// Number of the first record. A jump from the previous datagram's last one means records
    /// were lost.
    pub first: u32,
    /// [`Record`]s back to back ([`records`]).
    pub records: &'a [u8],
}

/// One log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record<'a> {
    /// Since boot, ms.
    pub t_ms: u32,
    /// 1 error, 2 warning, 3 info, 4 debug, 5 trace.
    pub level: u8,
    /// The module that logged it.
    pub target: &'a str,
    pub text: &'a str,
}

/// A datagram for the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToHost<'a> {
    Response(Response<'a>),
    Log(Log<'a>),
}

impl Request<'_> {
    /// Encodes into `buf`; returns the datagram.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        encode(kind::REQUEST, self, buf)
    }
}

impl<'a> Request<'a> {
    /// Decodes a datagram. A request whose operation is unknown is [`Error::Body`];
    /// [`sequence`] still gives its number.
    pub fn decode(datagram: &'a [u8]) -> Result<Self, Error> {
        match read_header(datagram)? {
            (kind::REQUEST, body) => crate::decode_body(body),
            (k, _) => Err(Error::Kind(k)),
        }
    }
}

/// The sequence number of a request whose operation this version does not know.
pub fn sequence(datagram: &[u8]) -> Option<u32> {
    match read_header(datagram) {
        Ok((kind::REQUEST, body)) => postcard::take_from_bytes(body).ok().map(|(seq, _)| seq),
        _ => None,
    }
}

impl Response<'_> {
    /// Encodes into `buf`; returns the datagram.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        encode(kind::RESPONSE, self, buf)
    }
}

impl Log<'_> {
    /// Encodes into `buf`; returns the datagram.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        encode(kind::LOG, self, buf)
    }
}

/// Bytes a [`Log`] datagram takes besides its records, at most: header, two `u32` varints and
/// the length.
pub const LOG_OVERHEAD_MAX: usize = HEADER_LEN + 5 + 5 + 2;

impl<'a> ToHost<'a> {
    /// Decodes a datagram from the board.
    pub fn decode(datagram: &'a [u8]) -> Result<Self, Error> {
        match read_header(datagram)? {
            (kind::RESPONSE, body) => crate::decode_body(body).map(Self::Response),
            (kind::LOG, body) => crate::decode_body(body).map(Self::Log),
            (k, _) => Err(Error::Kind(k)),
        }
    }
}

/// Appends `item` (a [`Record`] or a [`Check`]) to `buf` at `len`; its new length, or `None`
/// when it does not fit.
pub fn append<T: Serialize>(item: &T, buf: &mut [u8], len: usize) -> Option<usize> {
    let used = postcard::to_slice(item, buf.get_mut(len..)?).ok()?.len();
    Some(len + used)
}

/// The records of a [`Log`]; ends early at one that does not decode.
pub fn records(bytes: &[u8]) -> impl Iterator<Item = Record<'_>> {
    items(bytes)
}

/// The verdicts of a [`Reply::Checks`]; ends early at one that does not decode.
pub fn checks(bytes: &[u8]) -> impl Iterator<Item = Check<'_>> {
    items(bytes)
}

fn items<'a, T: Deserialize<'a> + 'a>(mut bytes: &'a [u8]) -> impl Iterator<Item = T> + 'a {
    core::iter::from_fn(move || {
        let (item, rest) = postcard::take_from_bytes(bytes).ok()?;
        bytes = rest;
        Some(item)
    })
}

fn encode<'b, T: Serialize>(kind: u8, body: &T, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
    let header = buf.get_mut(..HEADER_LEN).ok_or(Error::BufferFull)?;
    header.copy_from_slice(&[MAGIC[0], MAGIC[1], VERSION, kind]);
    let end = append(body, buf, HEADER_LEN).ok_or(Error::BufferFull)?;
    Ok(&buf[..end])
}

fn read_header(datagram: &[u8]) -> Result<(u8, &[u8]), Error> {
    let (header, body) = datagram.split_at_checked(HEADER_LEN).ok_or(Error::Short)?;
    if header[..2] != MAGIC {
        return Err(Error::Magic);
    }
    Ok((header[3], body))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: Hello<'static> = Hello {
        mac: [0xe8, 0xf6, 0x0a, 0xeb, 0x78, 0x74],
        build: [0xAB; 32],
        version: "d5b987d0ab-dirty",
        slot: 1,
        state: ImageState::Unconfirmed { left_ms: 41_000 },
        boot: 0xDEAD_BEEF,
        uptime_ms: 19_000,
        ready: true,
        updatable: true,
        slot_size: 4 << 20,
        crash: false,
    };

    #[test]
    fn full_data_chunk_fits_a_datagram() {
        let request = Request {
            seq: u32::MAX,
            op: Op::Data {
                offset: u32::MAX,
                bytes: &[0xFF; CHUNK],
            },
        };
        let mut buf = [0; MAX_DATAGRAM];
        let datagram = request.encode(&mut buf).unwrap();
        assert_eq!(Request::decode(datagram), Ok(request));
    }

    #[test]
    fn peek_reply_of_the_most_words_fits_a_datagram() {
        let response = Response {
            seq: u32::MAX,
            reply: Reply::Peek(&[0xFF; PEEK_WORDS_MAX as usize * 4]),
        };
        assert!(response.encode(&mut [0; MAX_DATAGRAM]).is_ok());
    }

    /// The bytes a released board sends and expects: they may never change ([`Op`]).
    #[test]
    fn frozen_update_messages_keep_their_bytes() {
        fn op_bytes(op: Op<'_>) -> [u8; 8] {
            let mut buf = [0; 64];
            Request { seq: 5, op }.encode(&mut buf).unwrap();
            buf[..8].try_into().unwrap()
        }
        let header = [b'E', b'M', 1, 1, 5];
        let with = |a, b, c| {
            let mut v = [0; 8];
            v[..5].copy_from_slice(&header);
            v[5..].copy_from_slice(&[a, b, c]);
            v
        };
        assert_eq!(op_bytes(Op::Hello), with(0, 0, 0));
        assert_eq!(
            op_bytes(Op::Begin {
                size: 3,
                sha256: [9; 32]
            }),
            with(1, 3, 9)
        );
        assert_eq!(
            op_bytes(Op::Data {
                offset: 7,
                bytes: &[8]
            }),
            with(2, 7, 1)
        );
        assert_eq!(op_bytes(Op::Finish { boot: 6 }), with(3, 6, 0));
        assert_eq!(op_bytes(Op::Confirm { build: [9; 32] }), with(4, 9, 9));
        assert_eq!(op_bytes(Op::Reject { build: [9; 32] }), with(5, 9, 9));
        assert_eq!(
            op_bytes(Op::Reboot {
                boot: 6,
                previous: true
            }),
            with(6, 6, 1)
        );
    }

    #[test]
    fn hello_reply_keeps_its_bytes() {
        let mut buf = [0; 128];
        let n = Response {
            seq: 1,
            reply: Reply::Hello(HELLO),
        }
        .encode(&mut buf)
        .unwrap()
        .len();
        assert_eq!(&buf[..6], &[b'E', b'M', 1, 2, 1, 2]);
        assert_eq!(&buf[6..12], &HELLO.mac);
        assert_eq!(&buf[12..44], &HELLO.build);
        assert_eq!(buf[44], 16, "version length");
        // slot, state (variant, left_ms), boot, uptime_ms, ready, updatable, slot_size, crash.
        assert_eq!(
            &buf[61..n],
            &[
                1, 1, 0xA8, 0xC0, 2, 0xEF, 0xFD, 0xB6, 0xF5, 0x0D, 0xB8, 0x94, 1, 1, 1, 0x80, 0x80,
                0x80, 2, 0
            ]
        );
    }

    #[test]
    fn unknown_operation_still_gives_its_sequence_number() {
        // Sequence 300, operation 99.
        let datagram = [b'E', b'M', VERSION, 1, 0xAC, 0x02, 99];
        assert_eq!(Request::decode(&datagram), Err(Error::Body));
        assert_eq!(sequence(&datagram), Some(300));
    }

    #[test]
    fn another_version_is_understood() {
        let mut buf = [0; 16];
        let hello = Request {
            seq: 5,
            op: Op::Hello,
        };
        let n = hello.encode(&mut buf).unwrap().len();
        for version in [0, 2, 255] {
            buf[2] = version;
            assert_eq!(Request::decode(&buf[..n]), Ok(hello));
            assert_eq!(sequence(&buf[..n]), Some(5));
        }
    }

    #[test]
    fn camera_stream_datagram_is_not_a_management_one() {
        let datagram = [b'E', b'S', crate::VERSION, 0x20, 1, 0];
        assert_eq!(Request::decode(&datagram), Err(Error::Magic));
        assert_eq!(sequence(&datagram), None);
    }

    #[test]
    fn records_come_back_in_order_and_a_cut_one_ends_them() {
        let line = |t_ms, text| Record {
            t_ms,
            level: 3,
            target: "cam_p4::report",
            text,
        };
        let (a, b) = (line(1, "CHECK a PASS"), line(70_000, "héllo"));
        let mut buf = [0; 128];
        let one = append(&a, &mut buf, 0).unwrap();
        let two = append(&b, &mut buf, one).unwrap();
        assert!(records(&buf[..two]).eq([a, b]));
        assert!(records(&buf[..two - 1]).eq([a]));
    }

    #[test]
    fn append_refuses_what_does_not_fit() {
        let check = Check {
            id: "eth.link",
            verdict: Verdict::Pass,
        };
        let mut buf = [0; 12];
        let one = append(&check, &mut buf, 0).unwrap();
        assert_eq!(one, 10);
        assert_eq!(append(&check, &mut buf, one), None);
    }
}
