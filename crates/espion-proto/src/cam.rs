//! Camera stream: live frames from one board's OV9281 and remote control of its settings.
//!
//! Used by the `poc-p4-stream` firmware and the `poc-viewer` host app over IPv6 link-local
//! (`docs/protocol.md`, "Camera stream"). Four kinds:
//!
//! - [`Request`] (`0x20`, host to board): read the state, set the camera or the stream
//!   settings, or poll. Each carries a sequence number that the [`Response`] echoes. Every
//!   request is idempotent, so the host repeats it until it is answered.
//! - [`Response`] (`0x21`, board to host): the complete [`State`] or a [`CamError`].
//! - [`FrameChunk`] (`0x22`, board to host): [`CHUNK_MAX`] bytes of one frame, self-describing.
//! - [`FrameBlobs`] (`0x23`, board to host): the blobs the board's detector found in one frame,
//!   sent for every frame it detected, whether frames are sent or not.
//!
//! The board answers and streams only to the address and port the last valid request came
//! from, and stops sending frames when no valid request arrived for [`STREAM_TIMEOUT_MS`].
//!
//! Each board has its own link-local address, [`link_local`] of its Ethernet MAC (EUI-64). A
//! host finds the boards with a request to [`DISCOVERY_GROUP`] (all nodes) on [`CAM_PORT`]:
//! every board answers from its own address, and its [`State::mac`] names it.
//!
//! The types mirror the `ov9281` driver's (format, readout, test pattern, its errors) without
//! depending on it: each side converts.

use core::fmt;

use serde::{Deserialize, Serialize};

use crate::{Error, HEADER_LEN, decode_body, encode, kind, read_header};

/// UDP port of the camera stream on the board.
pub const CAM_PORT: u16 = 5009;

/// The IPv6 group a host sends a request to on [`CAM_PORT`] to find the boards: `ff02::1`,
/// all nodes on the link, which every IPv6 node receives without joining.
pub const DISCOVERY_GROUP: [u8; 16] = [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

/// The board's IPv6 link-local address for its Ethernet MAC: `fe80::` and the modified EUI-64
/// of the MAC (RFC 4291 appendix A: `ff:fe` in the middle, the universal/local bit flipped).
pub const fn link_local(mac: [u8; 6]) -> [u8; 16] {
    [
        0xfe,
        0x80,
        0,
        0,
        0,
        0,
        0,
        0,
        mac[0] ^ 0x02,
        mac[1],
        mac[2],
        0xff,
        0xfe,
        mac[3],
        mac[4],
        mac[5],
    ]
}

/// Largest UDP payload: a 1500-byte IPv6 packet minus the IPv6 (40) and UDP (8) headers, so
/// IPv6 never fragments.
pub const MAX_DATAGRAM: usize = 1500 - 40 - 8;

/// The board stops sending frames when no valid request arrived for this long (ms). The host
/// polls well within it.
pub const STREAM_TIMEOUT_MS: u32 = 3000;

/// Ethernet bytes per datagram besides its UDP payload: UDP (8) and IPv6 (40) headers,
/// Ethernet header (14) and FCS (4), preamble and start delimiter (8), inter-frame gap (12).
pub const WIRE_OVERHEAD: usize = 8 + 40 + 14 + 4 + 8 + 12;

/// Bytes of a frame chunk datagram besides its data, at the largest value of every field:
/// header, then the postcard varints of frame (5), generation (5), encoding (1), width (3),
/// height (3), timestamp (10), frame length (5), offset (5) and the data length (2).
pub const CHUNK_OVERHEAD_MAX: usize = HEADER_LEN + 5 + 5 + 1 + 3 + 3 + 10 + 5 + 5 + 2;

/// Data bytes per frame chunk: every chunk but a frame's last carries exactly this many, so a
/// chunk datagram is at most [`MAX_DATAGRAM`] bytes.
pub const CHUNK_MAX: usize = MAX_DATAGRAM - CHUNK_OVERHEAD_MAX;

/// Largest [`Encoding::Jpeg`] frame a receiver accepts, bytes (2 MiB). It holds the board
/// encoder's worst case for 1280x800: a 384-byte header plus 2 bytes per pixel.
pub const JPEG_FRAME_MAX: u32 = 2 * 1024 * 1024;

/// [`Encoding::Jpeg`] needs a width and a height that are multiples of this (the 8x8 blocks
/// of a greyscale JPEG).
pub const JPEG_ALIGN: u16 = 8;

/// Lowest JPEG quality ([`StreamSettings::jpeg_quality`]).
pub const JPEG_QUALITY_MIN: u8 = 1;

/// Highest JPEG quality ([`StreamSettings::jpeg_quality`]).
pub const JPEG_QUALITY_MAX: u8 = 100;

/// Period of the automatic JPEG quality control, ms ([`auto_quality`]).
pub const AUTO_QUALITY_PERIOD_MS: u32 = 200;

/// Lowest quality the automatic control lowers to (or the set quality, if lower).
pub const AUTO_QUALITY_MIN: u8 = 10;

/// The automatic control raises the quality only while the link, busy sending frames for this
/// share of the period (percent) scaled by the step's growth, has room ([`auto_quality`]).
pub const AUTO_QUALITY_ROOM_PCT: u8 = 80;

/// The IJG quality scaling of the base quantisation tables, percent: `5000 / q` below 50,
/// `200 - 2q` from 50 (at least 1). A frame's size grows roughly as the scaling shrinks, so
/// one quality step near 100 grows the file far more than one near 50.
pub const fn ijg_scale(q: u8) -> u32 {
    if q == 0 {
        5000
    } else if q < 50 {
        5000 / q as u32
    } else if q >= 100 {
        1
    } else {
        200 - 2 * q as u32
    }
}

/// One step of the automatic JPEG quality control, taken at the end of every
/// [`AUTO_QUALITY_PERIOD_MS`] while the stream sends [`Encoding::Jpeg`] with
/// [`StreamSettings::auto_quality`] on: the quality in use for the next period.
///
/// - `skipped`: at least one frame was skipped in the period because the link was still busy
///   with the previous one ([`Counters::frames_skipped`] grew).
/// - `busy_pct`: share of the period the link was busy sending frames (from the first to the
///   last chunk of each frame), percent.
///
/// Above `set` (the ceiling) it returns `set`. When frames were skipped the quality drops by
/// an eighth (at least 2) down to [`AUTO_QUALITY_MIN`], never below it and never up.
/// Otherwise it rises by 1 towards `set` when the link has room for the step:
/// `busy_pct * ijg_scale(q) < AUTO_QUALITY_ROOM_PCT * ijg_scale(q + 1)` (below 80 % busy,
/// less the step's expected growth: 72 % at 90, 53 % at 97, 40 % at 98 and 99), and holds
/// otherwise, so it settles below the link's limit instead of a sawtooth against it.
pub const fn auto_quality(in_use: u8, set: u8, skipped: bool, busy_pct: u8) -> u8 {
    let floor = if set < AUTO_QUALITY_MIN {
        set
    } else {
        AUTO_QUALITY_MIN
    };
    if in_use > set {
        set
    } else if skipped {
        if in_use <= floor {
            return in_use;
        }
        let step = if in_use / 8 > 2 { in_use / 8 } else { 2 };
        let q = in_use.saturating_sub(step);
        if q < floor { floor } else { q }
    } else if in_use < set
        && (busy_pct as u32) * ijg_scale(in_use)
            < AUTO_QUALITY_ROOM_PCT as u32 * ijg_scale(in_use + 1)
    {
        in_use + 1
    } else {
        in_use
    }
}

/// Paces a board's frame chunks to [`StreamSettings::max_kbps`], so its video never takes more
/// than its share of a link it shares with other boards, whatever its picture.
///
/// Every chunk is charged its line time at that rate ([`WIRE_OVERHEAD`] included); one may go
/// while the time charged runs at most [`Pacer::BURST`] full datagrams ahead of the clock. Over
/// any time the video so stays within the rate plus that burst. Answers and [`FrameBlobs`] are
/// neither charged nor held back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pacer {
    kbps: u32,
    /// The time charged so far ends here, ns on the caller's clock.
    paid_ns: u64,
}

impl Pacer {
    /// Full datagrams that may go back to back after a pause.
    pub const BURST: u64 = 4;

    pub const fn new() -> Self {
        Self {
            kbps: 0,
            paid_ns: 0,
        }
    }

    /// Line time of a datagram of `payload` bytes at `kbps`, ns.
    const fn cost_ns(kbps: u32, payload: usize) -> u64 {
        ((payload + WIRE_OVERHEAD) as u64 * 8 * 1_000_000).div_ceil(kbps as u64)
    }

    /// How long from `now_us` until the next chunk may go at `kbps`, µs; 0: now. 0 `kbps`: no
    /// limit. A changed rate starts afresh.
    pub const fn wait_us(&mut self, now_us: u64, kbps: u32) -> u64 {
        if self.kbps != kbps {
            *self = Self { kbps, paid_ns: 0 };
        }
        if kbps == 0 {
            return 0;
        }
        let ahead = Self::cost_ns(kbps, MAX_DATAGRAM) * (Self::BURST - 1);
        self.paid_ns
            .saturating_sub(ahead)
            .saturating_sub(now_us * 1000)
            .div_ceil(1000)
    }

    /// Charges a chunk's datagram of `payload` bytes sent at `now_us`.
    pub const fn sent(&mut self, now_us: u64, payload: usize) {
        if self.kbps == 0 {
            return;
        }
        let now_ns = now_us * 1000;
        let from = if self.paid_ns > now_ns {
            self.paid_ns
        } else {
            now_ns
        };
        self.paid_ns = from + Self::cost_ns(self.kbps, payload);
    }
}

/// Period of the automatic exposure ([`auto_exposure`]), ms: several sensor frames, so that a
/// step sees frames exposed with the setting of the step before (the sensor applies a new
/// exposure a frame or two after it is written).
pub const AUTO_EXPOSURE_PERIOD_MS: u32 = 100;

/// Lowest peak (8-bit) of the brightest blob the automatic exposure accepts without a step.
pub const AUTO_EXPOSURE_LOW: u8 = 200;

/// Highest peak (8-bit) of the brightest blob the automatic exposure accepts without a step.
pub const AUTO_EXPOSURE_HIGH: u8 = 240;

/// The peak a step of the automatic exposure aims for.
pub const AUTO_EXPOSURE_TARGET: u8 = 220;

/// Longest exposure the automatic exposure sets, ns: the product's LED pulse.
pub const AUTO_EXPOSURE_CAP_NS: u32 = 500_000;

/// Smallest analog gain, sixteenths (1x).
pub const GAIN_MIN: u8 = 16;

/// Largest analog gain, sixteenths (15.5x).
pub const GAIN_MAX: u8 = 248;

/// Exposure and gain as the automatic exposure sets them ([`auto_exposure`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Exposure {
    /// Exposure, lines.
    pub lines: u16,
    /// Analog gain, sixteenths.
    pub gain_sixteenths: u8,
}

const fn clamp_u32(v: u32, lo: u32, hi: u32) -> u32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// Longest exposure the automatic exposure sets in a mode, lines: [`AUTO_EXPOSURE_CAP_NS`] in
/// whole lines of `line_ns` ([`ModeInfo::line_ns`]), at least 1, at most `max_lines`
/// ([`ModeInfo::max_exposure_lines`]).
pub const fn auto_exposure_cap(line_ns: u32, max_lines: u16) -> u16 {
    let lines = match AUTO_EXPOSURE_CAP_NS.checked_div(line_ns) {
        Some(l) => l,
        None => u32::MAX,
    };
    clamp_u32(lines, 1, if max_lines == 0 { 1 } else { max_lines as u32 }) as u16
}

/// One step of the automatic exposure, taken at the end of every [`AUTO_EXPOSURE_PERIOD_MS`]
/// while [`CameraSettings::auto_exposure`] is on: the exposure and gain for the next period.
///
/// - `now`: the exposure and gain in use.
/// - `peak`: the highest [`Blob::peak`] of the blobs sent in the period (8-bit; a RAW10
///   blob's top 8 bits); 255 when a frame's detection was stopped part-way
///   ([`DetectState::frames_cut`]: more bright specks than it can take); `None` when no blob was
///   found.
/// - `cap_lines`: [`auto_exposure_cap`] of the mode.
///
/// The exposure is first brought within `1..=cap_lines` and the gain within
/// [`GAIN_MIN`]`..=`[`GAIN_MAX`]. With no blob, or a peak within
/// [`AUTO_EXPOSURE_LOW`]`..=`[`AUTO_EXPOSURE_HIGH`], it holds. Otherwise it aims the brightness
/// (lines x gain) at `now` x [`AUTO_EXPOSURE_TARGET`]` / peak`, at most twice and at least half
/// of `now`, and half of it for a saturated peak (255). The gain is kept low: the exposure is
/// the longest that 1x reaches the aim with (`aim / 16` lines, within `1..=cap_lines`), and
/// the gain makes up the rest, rounded up (`aim / lines` sixteenths). The result is within a
/// sixteenth of the aim (less than one line of gain on top of whole lines at 1x), finer than
/// the band, so a step towards a linear sensor's band lands in it rather than over it, even
/// at exposures of a few lines where one line is coarser than the band.
pub const fn auto_exposure(now: Exposure, peak: Option<u8>, cap_lines: u16) -> Exposure {
    let cap = if cap_lines == 0 { 1 } else { cap_lines as u32 };
    let lines = clamp_u32(now.lines as u32, 1, cap);
    let gain = clamp_u32(now.gain_sixteenths as u32, GAIN_MIN as u32, GAIN_MAX as u32);
    let p = match peak {
        Some(p) if p < AUTO_EXPOSURE_LOW || p > AUTO_EXPOSURE_HIGH => p,
        _ => {
            return Exposure {
                lines: lines as u16,
                gain_sixteenths: gain as u8,
            };
        }
    };
    let (num, den) = if p == u8::MAX {
        (1, 2)
    } else {
        let (n, d) = (
            AUTO_EXPOSURE_TARGET as u32,
            if p == 0 { 1 } else { p as u32 },
        );
        if n > 2 * d {
            (2, 1)
        } else if 2 * n < d {
            (1, 2)
        } else {
            (n, d)
        }
    };
    // At most 65535 x 248 x 220: fits a u32.
    let aim = lines * gain * num / den;
    let lines = clamp_u32(aim / GAIN_MIN as u32, 1, cap);
    let gain = clamp_u32(aim.div_ceil(lines), GAIN_MIN as u32, GAIN_MAX as u32);
    Exposure {
        lines: lines as u16,
        gain_sixteenths: gain as u8,
    }
}

/// Shortest pulse of the IR LEDs, ns: the board cannot regulate their current in a shorter one.
pub const LED_PULSE_MIN_NS: u32 = 150_000;

/// Lines the IR LEDs' pulse ends before the exposure.
pub const LED_SPARE_LINES: u16 = 4;

/// Shortest exposure the IR LEDs work with, lines of `line_ns` ([`ModeInfo::line_ns`]); with a
/// shorter one they wait ([`LedWait::ShortExposure`]).
pub const fn led_exposure_min(line_ns: u32) -> u16 {
    let line_ns = if line_ns == 0 { 1 } else { line_ns };
    let lines = LED_PULSE_MIN_NS.div_ceil(line_ns) + LED_SPARE_LINES as u32;
    clamp_u32(lines, 1, u16::MAX as u32) as u16
}

impl Exposure {
    /// This step of [`auto_exposure`], kept long enough for the IR LEDs (`min_lines`:
    /// [`led_exposure_min`]).
    pub const fn lit(self, min_lines: u16) -> Self {
        if self.lines >= min_lines {
            return self;
        }
        Self {
            lines: min_lines,
            gain_sixteenths: GAIN_MIN,
        }
    }
}

/// Sensor pixel format (mirrors `ov9281::Format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Format {
    /// 8 bits per pixel.
    Raw8,
    /// 10 bits per pixel.
    Raw10,
}

/// Readout of the window (mirrors `ov9281::Readout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Readout {
    /// One output pixel per sensor pixel, up to 1280x800.
    Crop,
    /// 2x2 binning, up to 640x400.
    Binned,
}

/// Sensor test pattern (mirrors `ov9281::TestPattern`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TestPattern {
    /// The image.
    Off,
    /// 8 vertical bars.
    Bars,
    /// Rolling bars.
    RollingBars,
    /// Grey squares.
    GreySquares,
    /// Black-and-white squares.
    BlackWhiteSquares,
    /// Random data, the same every frame.
    Random,
}

/// Pixel encoding of the frames on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Encoding {
    /// One byte per pixel, row after row. From a RAW10 sensor: the 8 high bits.
    Raw8,
    /// CSI-2 packed RAW10: every 4 pixels P0..P3 take 5 bytes, `P0[9:2] P1[9:2] P2[9:2]
    /// P3[9:2]`, then `P3[1:0] << 6 | P2[1:0] << 4 | P1[1:0] << 2 | P0[1:0]`. Needs a RAW10
    /// sensor format.
    Raw10,
    /// One complete baseline greyscale JPEG file per frame (JFIF header included, as the
    /// board's encoder writes it) of the 8-bit picture, `width` x `height`. Its length varies
    /// from frame to frame, at most [`JPEG_FRAME_MAX`]. Needs a RAW8 sensor format and a
    /// width and a height that are multiples of [`JPEG_ALIGN`].
    Jpeg,
}

impl Encoding {
    /// Bytes of a `width`-pixel line of a raw encoding (RAW10 widths are multiples of 4);
    /// `None` for [`Encoding::Jpeg`], which has no fixed line length.
    pub const fn line_bytes(self, width: u16) -> Option<u32> {
        match self {
            Self::Raw8 => Some(width as u32),
            Self::Raw10 => Some(width as u32 * 5 / 4),
            Self::Jpeg => None,
        }
    }

    /// Bytes of a frame of a raw encoding (`u64`: a RAW10 frame of the largest `u16` sizes
    /// overflows `u32`); `None` for [`Encoding::Jpeg`], whose length varies.
    pub const fn frame_bytes(self, width: u16, height: u16) -> Option<u64> {
        match self.line_bytes(width) {
            Some(line) => Some(line as u64 * height as u64),
            None => None,
        }
    }

    /// `true` when `frame_len` is a possible length of a frame of this encoding and size:
    /// exactly [`Encoding::frame_bytes`] for a raw encoding; for [`Encoding::Jpeg`],
    /// 1..=[`JPEG_FRAME_MAX`] with both sides non-zero multiples of [`JPEG_ALIGN`].
    pub const fn frame_len_ok(self, width: u16, height: u16, frame_len: u32) -> bool {
        match self.frame_bytes(width, height) {
            Some(bytes) => frame_len as u64 == bytes,
            None => {
                width != 0
                    && height != 0
                    && width.is_multiple_of(JPEG_ALIGN)
                    && height.is_multiple_of(JPEG_ALIGN)
                    && frame_len >= 1
                    && frame_len <= JPEG_FRAME_MAX
            }
        }
    }

    /// Whether this encoding can be made of a sensor mode of `format`, `width` x `height`:
    /// RAW10 needs a RAW10 sensor ([`CamError::Encoding`]); JPEG needs a RAW8 sensor and both
    /// sides multiples of [`JPEG_ALIGN`] ([`CamError::Jpeg`], the format checked first).
    pub const fn check(self, format: Format, width: u16, height: u16) -> Result<(), CamError> {
        match (self, format) {
            (Self::Raw8, _) | (Self::Raw10, Format::Raw10) => Ok(()),
            (Self::Raw10, Format::Raw8) => Err(CamError::Encoding {
                format,
                encoding: self,
            }),
            (Self::Jpeg, Format::Raw10) => Err(CamError::Jpeg {
                reason: JpegRefusal::Format,
                format,
                width,
                height,
            }),
            (Self::Jpeg, Format::Raw8) => {
                if width.is_multiple_of(JPEG_ALIGN) && height.is_multiple_of(JPEG_ALIGN) {
                    Ok(())
                } else {
                    Err(CamError::Jpeg {
                        reason: JpegRefusal::Size,
                        format,
                        width,
                        height,
                    })
                }
            }
        }
    }
}

/// Why [`Encoding::Jpeg`] cannot be made of a sensor mode ([`CamError::Jpeg`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JpegRefusal {
    /// The sensor format is RAW10; the encoder takes 8-bit pixels.
    Format,
    /// The width or the height is not a multiple of [`JPEG_ALIGN`].
    Size,
}

/// Top-left corner of the window, in sensor pixels of the 1280x800 active area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Origin {
    /// Column, a multiple of 8.
    pub x: u16,
    /// Row (binned: even).
    pub y: u16,
}

/// The complete camera settings: the sensor mode request and the controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CameraSettings {
    /// Sensor pixel format.
    pub format: Format,
    /// Output width in pixels (binned: binned pixels).
    pub width: u16,
    /// Output height in lines.
    pub height: u16,
    /// Crop or 2x2 binning.
    pub readout: Readout,
    /// Window origin; `None`: centred. In a [`State`] always the origin applied.
    pub origin: Option<Origin>,
    /// Requested frame rate, millihertz.
    pub rate_mhz: u32,
    /// Largest acceptable difference from the requested rate, millihertz.
    pub tolerance_mhz: u32,
    /// Exposure in lines, 1..=[`ModeInfo::max_exposure_lines`].
    pub exposure_lines: u16,
    /// Analog gain in sixteenths: 16 = 1x, up to 248 = 15.5x.
    pub gain_sixteenths: u8,
    /// Test pattern instead of the image.
    pub test_pattern: TestPattern,
    /// Automatic exposure ([`auto_exposure`]): the board sets `exposure_lines` and
    /// `gain_sixteenths`, and a [`State`] reports the values in use; those of a `SetCamera`
    /// are checked as usual and are where it starts.
    pub auto_exposure: bool,
}

impl CameraSettings {
    /// `true` when `other` asks for the same sensor mode (everything but exposure, gain and
    /// test pattern), so applying it changes only the controls.
    pub fn same_mode(&self, other: &Self) -> bool {
        (
            self.format,
            self.width,
            self.height,
            self.readout,
            self.origin,
            self.rate_mhz,
            self.tolerance_mhz,
        ) == (
            other.format,
            other.width,
            other.height,
            other.readout,
            other.origin,
            other.rate_mhz,
            other.tolerance_mhz,
        )
    }
}

/// What the board streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamSettings {
    /// Send frames (while a host keeps polling).
    pub enabled: bool,
    /// Pixel encoding on the wire.
    pub encoding: Encoding,
    /// Most frames sent per second; 0: no limit (every frame the link can take).
    pub max_fps: u16,
    /// JPEG quality, [`JPEG_QUALITY_MIN`]..=[`JPEG_QUALITY_MAX`] (IJG scale); with
    /// `auto_quality` the ceiling. Checked and kept whatever the encoding.
    pub jpeg_quality: u8,
    /// Automatic JPEG quality ([`auto_quality`]): lower the quality while frames are skipped
    /// because the link (or `max_kbps`) is busy, raise it back towards `jpeg_quality` when there
    /// is room.
    pub auto_quality: bool,
    /// Most the frames may take of the link, kbit/s with every header ([`WIRE_OVERHEAD`]); 0: no
    /// limit. The board spreads the chunks over time to stay within it ([`Pacer`]). For boards
    /// that share a link: none of them sees the others' traffic.
    pub max_kbps: u32,
}

impl StreamSettings {
    /// The checks of a `SetStream` against the running sensor mode, in the board's order: the
    /// encoding ([`Encoding::check`]), then the JPEG quality ([`CamError::Quality`]).
    pub const fn check(&self, format: Format, width: u16, height: u16) -> Result<(), CamError> {
        if let Err(e) = self.encoding.check(format, width, height) {
            return Err(e);
        }
        if self.jpeg_quality < JPEG_QUALITY_MIN || self.jpeg_quality > JPEG_QUALITY_MAX {
            return Err(CamError::Quality {
                min: JPEG_QUALITY_MIN,
                max: JPEG_QUALITY_MAX,
            });
        }
        Ok(())
    }
}

/// Smallest blob area (pixels) the automatic area filter keeps: a lone hot pixel is dropped.
pub const AUTO_MIN_AREA: u16 = 2;

/// Largest blob area (pixels) the automatic area filter keeps, about 50 pixels across: more is a
/// lit surface close by, not a marker, and measuring it takes the board longer than a frame.
pub const AUTO_MAX_AREA: u16 = 2000;

/// The board's blob detection ([`Op::SetDetect`]): the blobs of every frame the detector takes,
/// sent as [`FrameBlobs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DetectSettings {
    /// Detect, and send [`FrameBlobs`] while a host polls, whether frames are sent or not.
    pub enabled: bool,
    /// Automatic threshold: the board chooses it from the background and the brightest blob
    /// of the frames before (`espion_vision::auto`); `threshold` is kept for when it is turned
    /// off.
    pub auto_threshold: bool,
    /// Threshold with `auto_threshold` off, in the sensor format's units:
    /// 1..=[`DetectSettings::threshold_max`]. A mode change to the other format scales it
    /// ([`DetectSettings::for_format`]).
    pub threshold: u16,
    /// Automatic area filter: keep the blobs of [`AUTO_MIN_AREA`] to [`AUTO_MAX_AREA`] pixels;
    /// `min_area` and `max_area` are kept for when it is turned off.
    pub auto_area: bool,
    /// Smallest area kept with `auto_area` off, pixels, at least 1.
    pub min_area: u16,
    /// Largest area kept with `auto_area` off, pixels, at least `min_area`.
    pub max_area: u16,
}

impl DetectSettings {
    /// The start-up settings (board and fake camera): detection on, automatic threshold and
    /// area filter, the manual values at their middle and widest.
    pub const DEFAULT: Self = Self {
        enabled: true,
        auto_threshold: true,
        threshold: 128,
        auto_area: true,
        min_area: AUTO_MIN_AREA,
        max_area: u16::MAX,
    };

    /// Largest threshold of a sensor format: 255 RAW8, 1023 RAW10.
    pub const fn threshold_max(format: Format) -> u16 {
        match format {
            Format::Raw8 => 255,
            Format::Raw10 => 1023,
        }
    }

    /// The checks of a `SetDetect` against the running sensor format: the threshold
    /// ([`CamError::Threshold`]), then the area bounds ([`CamError::Area`]). Checked whether
    /// the automatic choices are on or not.
    pub const fn check(&self, format: Format) -> Result<(), CamError> {
        let max = Self::threshold_max(format);
        if self.threshold < 1 || self.threshold > max {
            return Err(CamError::Threshold { min: 1, max });
        }
        if self.min_area < 1 || self.min_area > self.max_area {
            return Err(CamError::Area);
        }
        Ok(())
    }

    /// The area bounds in use, pixels, both inclusive.
    pub const fn area_bounds(&self) -> (u16, u16) {
        if self.auto_area {
            (AUTO_MIN_AREA, AUTO_MAX_AREA)
        } else {
            (self.min_area, self.max_area)
        }
    }

    /// Whether a blob of `area` pixels is kept.
    pub const fn keeps(&self, area: u16) -> bool {
        let (min, max) = self.area_bounds();
        area >= min && area <= max
    }

    /// These settings for a mode of format `to` after one of format `from`: the threshold
    /// times 4 from RAW8 to RAW10, divided by 4 (at least 1) the other way.
    pub const fn for_format(self, from: Format, to: Format) -> Self {
        let threshold = match (from, to) {
            (Format::Raw8, Format::Raw10) => self.threshold * 4,
            (Format::Raw10, Format::Raw8) => {
                if self.threshold < 4 {
                    1
                } else {
                    self.threshold / 4
                }
            }
            _ => self.threshold,
        };
        Self { threshold, ..self }
    }
}

/// The board's IR LEDs ([`Op::SetLeds`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LedSettings {
    /// Light every triggered frame: a pulse that starts with the exposure and ends a little before
    /// it, at most [`AUTO_EXPOSURE_CAP_NS`] long. One frame in [`DARK_EVERY`] stays dark
    /// ([`FrameBlobs::DARK`]), the same one on every board. Off at boot, and off again when no
    /// host asked for [`STREAM_TIMEOUT_MS`].
    pub enabled: bool,
}

/// With the LEDs on, the frames whose [`FrameSync::k`] leaves `DARK_EVERY - 1` when divided by
/// this are dark on every board.
pub const DARK_EVERY: u64 = 120;

/// The operation of a [`Request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Op {
    /// Read the state.
    GetState,
    /// Apply the camera settings, all or nothing. A new mode restarts the stream; the same
    /// mode ([`CameraSettings::same_mode`]) only changes the controls.
    SetCamera(CameraSettings),
    /// Apply the stream settings.
    SetStream(StreamSettings),
    /// Apply the detection settings, checked against the running sensor format
    /// ([`DetectSettings::check`]).
    SetDetect(DetectSettings),
    /// Keep the stream alive and read the state (with its counters): the host's periodic
    /// request.
    Poll,
    /// Turn the IR LEDs on or off ([`CamError::NoLeds`] from a board that drives none).
    SetLeds(LedSettings),
}

/// Host to board (`0x20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Request {
    /// Sequence number, echoed by the [`Response`]. A repeat keeps its number.
    pub seq: u32,
    /// What to do.
    pub op: Op,
}

/// The sensor mode the driver chose for the applied [`CameraSettings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModeInfo {
    /// Sensor clock, MHz (80 or 96).
    pub sensor_clock_mhz: u8,
    /// The clock is above the datasheet's 80 MHz.
    pub exceeds_datasheet_clock: bool,
    /// Line length, sensor clock cycles.
    pub hts: u16,
    /// Frame length, lines.
    pub vts: u16,
    /// Power-saving mode on.
    pub psv: bool,
    /// Frame rate at the nominal clock, millihertz.
    pub frame_rate_mhz: u32,
    /// Frame rate minus the requested rate, millihertz.
    pub rate_error_mhz: i32,
    /// Longest exposure of the mode, lines.
    pub max_exposure_lines: u16,
    /// Line period, ns.
    pub line_ns: u32,
    /// Bytes of a frame from the sensor.
    pub frame_bytes: u32,
}

/// Board counters since boot. Each wraps at `u32::MAX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Counters {
    /// Whole frames received from the sensor.
    pub frames_captured: u32,
    /// Frames sent completely.
    pub frames_sent: u32,
    /// Captured frames not sent because the previous one was still being sent.
    pub frames_skipped: u32,
    /// Capture errors (short frames, receiver or DMA errors).
    pub capture_errors: u32,
    /// Datagrams sent, all kinds.
    pub datagrams_sent: u32,
}

/// The board's JPEG encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EncoderState {
    /// Quality the next JPEG frame is encoded at: [`StreamSettings::jpeg_quality`], or lower
    /// while the automatic quality holds it down.
    pub quality: u8,
    /// Bytes of the last JPEG frame encoded (the file, header included); 0 before the first.
    pub frame_len: u32,
    /// Time the encoder took for that frame, from its first rows to the end of the file, µs
    /// (fed during the readout: the rest of the readout included).
    pub encode_us: u32,
    /// Encoder errors since boot (output too small, codec or DMA error, timeout): the frame
    /// is lost. Wraps at `u32::MAX`.
    pub errors: u32,
    /// Captured frames the encoder could not take since boot because it was still busy (not
    /// counted in [`Counters::frames_skipped`], which is the link). Wraps at `u32::MAX`.
    pub frames_skipped: u32,
}

/// The board's blob detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DetectState {
    /// Settings as applied.
    pub settings: DetectSettings,
    /// Threshold the next frame is detected with (the automatic one, or
    /// `settings.threshold`), in the sensor format's units.
    pub threshold: u16,
    /// Median of the last detected frame's background sample, 8-bit units (0 before the
    /// first).
    pub background_median: u8,
    /// Spread of that sample, the 84th percentile minus the median, 8-bit units.
    pub background_sigma: u8,
    /// Mean detect time of the frames detected since the previous [`State`] was made, µs (0
    /// when none).
    pub detect_us_mean: u32,
    /// Longest detect time of those frames, µs.
    pub detect_us_max: u32,
    /// Frames detected since boot. Wraps at `u32::MAX`.
    pub frames_detected: u32,
    /// Captured frames the detector could not take since boot because it was still busy
    /// (detection on), and the frames counted in [`DetectState::frames_cut`]. Wraps at
    /// `u32::MAX`.
    pub frames_skipped: u32,
    /// Frames whose detection was stopped part-way since boot because the detector fell
    /// behind the strips (a strip would have been held past
    /// [`DetectTiming::hold_budget_us`], or was written over): the rest of the frame was copied
    /// but not detected, and no blobs were sent. Also counted in `frames_skipped`. Wraps at
    /// `u32::MAX`.
    pub frames_cut: u32,
    /// Items the detector lost since boot: runs and components beyond its capacity (a blob
    /// that lost some comes out split, shrunk or not at all), blobs beyond its capacity or
    /// beyond [`FRAME_BLOBS_MAX`]. Wraps at `u32::MAX`.
    pub blobs_dropped: u32,
    /// Blobs found but not sent since boot because the area filter dropped them. Wraps at
    /// `u32::MAX`.
    pub blobs_filtered: u32,
    /// The detector stopped after a fault (the board: its core trapped or stopped beating);
    /// nothing is detected until the board restarts.
    pub fault: bool,
    /// The running mode can be detected. `false` for the modes the board streams as whole
    /// frames only (its detector works on strips of rows; `docs/protocol.md`, "Detection"):
    /// nothing is detected, and the settings are kept for the next mode.
    pub available: bool,
}

/// A stretch of a frame's way through the board: its start and its end, µs after the frame's
/// capture time ([`FrameChunk::timestamp_us`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Span {
    /// Start, µs after the capture time.
    pub start_us: u32,
    /// End, µs after the capture time; never before the start.
    pub end_us: u32,
}

/// The JPEG encode of one frame ([`FrameTiming::encode`]), µs relative to the frame's capture
/// time ([`FrameChunk::timestamp_us`]). A board that encodes the frame while the sensor still
/// reads it out starts before the capture: `start_us` is then negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EncodeSpan {
    /// The encoder starting on the frame: its first rows handed to it.
    pub start_us: i32,
    /// The frame's last rows handed to the encoder (`start_us` for a frame handed over
    /// whole), never before the capture.
    pub input_end_us: u32,
    /// The end of the file; never before `input_end_us`.
    pub end_us: u32,
}

/// Where one frame spent its time on the board after its capture ([`State::timing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameTiming {
    /// The frame's number ([`FrameChunk::frame`]).
    pub frame: u32,
    /// The JPEG encode, from the encoder taking the frame's first rows to the end of the file;
    /// `None` for a frame sent in a raw encoding. The time from the capture to its start, when
    /// positive, is the wait for the encoder.
    pub encode: Option<EncodeSpan>,
    /// The send, from the frame's first chunk being taken up to its last chunk handed to the
    /// Ethernet MAC. The time before its start (after the encode, if any) is the wait for the
    /// link.
    pub send: Span,
}

/// State of the board's PTP port, as IEEE 1588-2019 names it (`portState`, section 8.2.15.3.1,
/// in its order there).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PtpPort {
    /// The port is starting up.
    Initializing,
    /// The port stopped after a fault.
    Faulty,
    /// The port is turned off.
    Disabled,
    /// Waiting for an Announce message, or for the announce receipt timeout to make it master.
    Listening,
    /// Chosen as master, waiting out the qualification time before sending Sync.
    PreMaster,
    /// Master: the board's clock is the grandmaster of the domain, or passes time on.
    Master,
    /// Neither master nor slave: another port of the domain serves the path.
    Passive,
    /// A master was chosen and the clock is being brought to it; not locked yet.
    Uncalibrated,
    /// Locked to the master.
    Slave,
}

/// Reference clock of the EMAC's IEEE 1588 system time (ESP-IDF `SOC_EMAC_PTP_CLK`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PtpSource {
    /// The 40 MHz crystal (25 ns).
    Xtal,
    /// The 80 MHz `PLL_F80M` (12.5 ns).
    PllF80m,
}

/// How the sub-second field of the EMAC's system time rolls over (the timestamp control's
/// `TSCTRLSSR` bit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PtpRollover {
    /// Sub-seconds count ns and roll over after 999 999 999.
    Digital,
    /// Sub-seconds count 2⁻³¹ s (about 0.466 ns) and roll over after 2³¹ − 1.
    Binary,
}

/// The EMAC's IEEE 1588 clock as configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PtpClock {
    /// Its reference clock.
    pub source: PtpSource,
    /// Its sub-second rollover.
    pub rollover: PtpRollover,
    /// Sub-second increment: what the sub-second field grows by each time the addend's
    /// accumulator overflows (fine update), ps: 13 000 for 13 ns in digital rollover, the
    /// binary step rounded to ps in binary rollover (28 · 2⁻³¹ s ≈ 13 039 ps).
    pub increment_ps: u32,
}

/// The network transport of the PTP messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PtpTransport {
    /// UDP over IPv6 link-local, multicast `ff02::181`, ports 319 and 320 (IEEE 1588-2019
    /// annex D).
    Udp6LinkLocal,
    /// UDP over IPv4, multicast `224.0.1.129`, ports 319 and 320 (annex C).
    Udp4,
}

/// The hardware timestamps of the PTP event messages, counted since boot. Each wraps at
/// `u32::MAX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct PtpStamps {
    /// Event messages sent with their transmit timestamp.
    pub tx_event: u32,
    /// Event messages received with their receive timestamp.
    pub rx_event: u32,
    /// Event messages sent whose transmit timestamp never came back.
    pub tx_missing: u32,
    /// Event messages received without a receive timestamp.
    pub rx_missing: u32,
    /// Timestamps the hardware took that no message claimed (or that a full table dropped).
    pub unclaimed: u32,
}

/// What the EMAC's PPS output emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PpsMode {
    /// The fixed PPS of the PPS control field `PPSCTRL0` (0..=15): 0 is a 1 Hz pulse at each
    /// whole second of the system time, `n` an output of 2ⁿ⁻¹ Hz in digital rollover (ESP-IDF `emac_hal`), 2ⁿ Hz in binary
    /// (measured).
    Fixed {
        /// The `PPSCTRL0` value.
        ctrl: u8,
    },
    /// The flexible PPS (ESP-IDF `emac_ptp_struct.h`: `pps0_interval`, `pps0_width`): a pulse
    /// train of a set interval and width, started at a target time.
    Flexible {
        /// Period of the train, ns.
        interval_ns: u32,
        /// High time of each pulse, ns.
        width_ns: u32,
    },
}

/// The board's PPS output and its capture through ETM (a GPIO event latching a timer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PpsState {
    /// The GPIO pad that carries the PPS.
    pub gpio: u8,
    /// What the PPS output emits.
    pub mode: PpsMode,
    /// Tick of the capture timer, ps (25 000 for `PLL_F80M` / 2).
    pub tick_ps: u32,
    /// Edges captured since boot. Wraps at `u32::MAX`.
    pub captures: u32,
    /// Shortest spacing of consecutive captures, timer ticks: over the captures made since the
    /// previous [`State`] was made, each against the capture before it (which may be older);
    /// 0 when there is no such pair (no capture since, or the first one since boot).
    pub spacing_min_ticks: u32,
    /// Longest spacing of those captures, timer ticks; 0 as `spacing_min_ticks`.
    pub spacing_max_ticks: u32,
}

/// The board's PTP (IEEE 1588) port and the EMAC clock it steers ([`State::ptp`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PtpState {
    /// The port's state.
    pub port: PtpPort,
    /// `clockIdentity` of the current grandmaster; the board's own while it is master.
    pub grandmaster: [u8; 8],
    /// The last offset of the board's clock from the master, ns (positive: the board is
    /// ahead); `None` unless the port is [`PtpPort::Slave`] or [`PtpPort::Uncalibrated`].
    pub offset_ns: Option<i64>,
    /// The last mean path delay to the master, ns; `None` as `offset_ns`.
    pub mean_delay_ns: Option<i64>,
    /// Frequency correction applied to the PTP clock against its nominal rate, ppb
    /// (positive: faster).
    pub freq_ppb: i32,
    /// Steps of the clock (time set at once instead of slewed) since boot. Wraps at
    /// `u32::MAX`.
    pub steps: u32,
    /// The clock's configuration.
    pub clock: PtpClock,
    /// The transport of the PTP messages.
    pub transport: PtpTransport,
    /// The hardware timestamps.
    pub stamps: PtpStamps,
    /// The PPS output and its capture; `None` when the board runs none.
    pub pps: Option<PpsState>,
}

/// The board's accelerometer ([`State::imu`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImuState {
    /// The static acceleration (gravity, low-passed), µg, in the camera's axes: x to the
    /// right of the picture, y down it, z along the optical axis out of the lens. With the
    /// board at rest it points down, about 1 000 000 µg long.
    pub gravity_ug: [i32; 3],
    /// Bumps the accelerometer detected since boot (its slope interrupt): the camera may have
    /// moved, so the rig calibration may be stale. Wraps at `u32::MAX`.
    pub bumps: u32,
}

/// Why the LEDs wait, though asked for ([`LedStatus::Waiting`]): they start by themselves once it
/// is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedWait {
    /// The board runs on USB, which cannot feed them.
    Usb,
    /// The PoE power dropped out since the board started, or an update ran: until it restarts.
    PowerLost,
    /// No frame is triggered: the mode is not at 120 Hz, or the camera is starting.
    NotTriggered,
    /// The exposure is too short to regulate their current ([`led_exposure_min`]).
    ShortExposure,
}

/// Why the board turned the LEDs off by itself ([`LedStatus::Stopped`]): until they are turned off
/// and on again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedFault {
    /// The board's chip is too hot, or its temperature cannot be read.
    Hot,
    /// Their supply does not come up, or their string is open.
    NoSupply,
    /// No current flows in the pulses.
    NoCurrent,
    /// Their voltage could not be read in the pulses.
    NoReading,
    /// A pulse was longer than allowed.
    LongPulse,
    /// They need more than the supply's highest voltage.
    LowSupply,
    /// They need less than the supply's lowest voltage: one is shorted.
    Shorted,
}

/// What the LEDs do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedStatus {
    /// Off, as asked.
    Off,
    /// Asked for, waiting for something.
    Waiting(LedWait),
    /// Their supply is coming up.
    Starting,
    /// Lit with the frames.
    On,
    /// Off after a fault.
    Stopped(LedFault),
}

/// The board's IR LEDs ([`State::leds`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LedState {
    /// Settings as applied.
    pub settings: LedSettings,
    /// What they do now.
    pub status: LedStatus,
    /// Length of their pulse with the exposure in use, ns.
    pub pulse_ns: u32,
    /// Their supply's set point, thousandths of its highest voltage; 0 while it is off.
    pub supply_permille: u16,
    /// The voltage left for their current regulator at the end of the last pulse, mV.
    pub headroom_mv: u16,
    /// Pulses since boot. Wraps at `u32::MAX`.
    pub pulses: u32,
}

/// The board's complete state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct State {
    /// Camera settings as applied (origin resolved).
    pub camera: CameraSettings,
    /// Stream settings as applied.
    pub stream: StreamSettings,
    /// What the sensor driver chose.
    pub mode: ModeInfo,
    /// Changes whenever the frame layout changes: format, size, readout, origin or encoding.
    pub generation: u32,
    /// Counters.
    pub counters: Counters,
    /// The JPEG encoder.
    pub encoder: EncoderState,
    /// Time since boot, µs (the clock of [`FrameChunk::timestamp_us`]).
    pub uptime_us: u64,
    /// The last frame sent whole and its time on the board; `None` before the first.
    pub timing: Option<FrameTiming>,
    /// The blob detector.
    pub detect: DetectState,
    /// The PTP port and clock; `None` when the board runs no PTP.
    pub ptp: Option<PtpState>,
    /// The board's Ethernet MAC: its identity (its address is [`link_local`] of it).
    pub mac: [u8; 6],
    /// The accelerometer; `None` when the board has none.
    pub imu: Option<ImuState>,
    /// Temperature of the board's processor chip (its die, not the board or the air), m°C;
    /// `None` when the board does not measure it.
    pub chip_temp_mc: Option<i32>,
    /// The IR LEDs; `None` when the board drives none.
    pub leds: Option<LedState>,
}

/// Why the board refused a request. The first six mirror `ov9281::Error`, rates in
/// millihertz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CamError {
    /// Width or height outside the readout's range (its largest given).
    Size {
        /// Largest width.
        max_width: u16,
        /// Largest height.
        max_height: u16,
    },
    /// Width or height not a multiple of the format's.
    Alignment {
        /// Width multiple: 8 RAW8, 64 RAW10.
        width_multiple: u8,
        /// Height multiple: 1 RAW8, 2 RAW10.
        height_multiple: u8,
    },
    /// Window outside the pixel array, or origin off the grid.
    Window,
    /// Rate above the window's fastest by more than the tolerance.
    TooFast {
        /// Fastest rate, millihertz.
        max_mhz: u32,
    },
    /// Rate below the slowest by more than the tolerance.
    TooSlow {
        /// Slowest rate, millihertz.
        min_mhz: u32,
    },
    /// No setting of the selected clock within the tolerance.
    Tolerance {
        /// Nearest rate, millihertz.
        nearest_mhz: u32,
    },
    /// The CSI-2 receiver refused the frame geometry.
    Receiver,
    /// The sensor did not answer on its I2C (SCCB) bus.
    SensorBus,
    /// Exposure outside 1..=`max_lines` for the mode.
    Exposure {
        /// Longest exposure of the mode, lines.
        max_lines: u16,
    },
    /// Gain outside `min..=max` sixteenths.
    Gain {
        /// Smallest gain, sixteenths.
        min: u8,
        /// Largest gain, sixteenths.
        max: u8,
    },
    /// The encoding cannot be produced from the sensor format.
    Encoding {
        /// Sensor format.
        format: Format,
        /// Encoding asked for.
        encoding: Encoding,
    },
    /// [`Encoding::Jpeg`] cannot be made of the sensor mode ([`Encoding::check`]).
    Jpeg {
        /// Why.
        reason: JpegRefusal,
        /// Sensor format of the mode.
        format: Format,
        /// Width of the mode.
        width: u16,
        /// Height of the mode.
        height: u16,
    },
    /// JPEG quality outside `min..=max`.
    Quality {
        /// Lowest quality.
        min: u8,
        /// Highest quality.
        max: u8,
    },
    /// Detection threshold outside `min..=max` for the sensor format.
    Threshold {
        /// Lowest threshold.
        min: u16,
        /// Highest threshold.
        max: u16,
    },
    /// Area bounds of the detection: `min_area` below 1 or above `max_area`.
    Area,
    /// The board drives no LEDs.
    NoLeds,
}

/// A rate in millihertz shown in hertz with three decimals.
struct Hz(u32);

impl fmt::Display for Hz {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:03} Hz", self.0 / 1000, self.0 % 1000)
    }
}

impl fmt::Display for CamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Size {
                max_width,
                max_height,
            } => write!(
                f,
                "size not supported: at most {max_width}x{max_height}, at least 128x2"
            ),
            Self::Alignment {
                width_multiple,
                height_multiple,
            } => write!(
                f,
                "width must be a multiple of {width_multiple} and height of {height_multiple}"
            ),
            Self::Window => f.write_str(
                "window outside the 1280x800 array, or origin off its grid (x a multiple of 8, \
                 binned y even)",
            ),
            Self::TooFast { max_mhz } => {
                write!(
                    f,
                    "frame rate above the fastest for this window, {}",
                    Hz(max_mhz)
                )
            }
            Self::TooSlow { min_mhz } => {
                write!(f, "frame rate below the slowest, {}", Hz(min_mhz))
            }
            Self::Tolerance { nearest_mhz } => write!(
                f,
                "no rate within the tolerance; the nearest is {}",
                Hz(nearest_mhz)
            ),
            Self::Receiver => f.write_str("the CSI-2 receiver refused the frame geometry"),
            Self::SensorBus => f.write_str("the sensor did not answer on its I2C bus"),
            Self::Exposure { max_lines } => {
                write!(f, "exposure outside 1..={max_lines} lines for this mode")
            }
            Self::Gain { min, max } => write!(
                f,
                "gain outside {min}..={max} sixteenths ({}x..={}x)",
                min as f32 / 16.0,
                max as f32 / 16.0
            ),
            Self::Encoding { format, encoding } => {
                write!(
                    f,
                    "encoding {encoding:?} cannot be sent from a {format:?} sensor"
                )
            }
            Self::Jpeg {
                reason: JpegRefusal::Format,
                format,
                ..
            } => write!(
                f,
                "JPEG needs a RAW8 sensor format; the mode is {format:?} (the encoder takes \
                 8-bit pixels)"
            ),
            Self::Jpeg {
                reason: JpegRefusal::Size,
                width,
                height,
                ..
            } => write!(
                f,
                "JPEG needs a width and a height that are multiples of {JPEG_ALIGN}; the mode \
                 is {width}x{height}"
            ),
            Self::Quality { min, max } => {
                write!(f, "JPEG quality outside {min}..={max}")
            }
            Self::Threshold { min, max } => write!(
                f,
                "detection threshold outside {min}..={max} for this sensor format"
            ),
            Self::Area => f.write_str(
                "blob area bounds: the smallest must be at least 1 and at most the largest",
            ),
            Self::NoLeds => f.write_str("this board drives no LEDs"),
        }
    }
}

impl core::error::Error for CamError {}

/// The answer of a [`Response`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "no_std without alloc rules out boxing the state; its few hundred bytes are fine"
)]
pub enum Reply {
    /// The request was applied (or only read); the state after it.
    State(State),
    /// The request was refused; nothing changed.
    Error(CamError),
}

/// Board to host (`0x21`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Response {
    /// The [`Request::seq`] answered.
    pub seq: u32,
    /// The answer.
    pub reply: Reply,
}

/// Board to host (`0x22`): one piece of one frame.
///
/// A frame of `frame_len` bytes is cut into chunks of [`CHUNK_MAX`] bytes, the last one
/// shorter; chunk `i` has offset `i * CHUNK_MAX`. [`Message::decode`] rejects a chunk off this
/// grid or whose frame length is not possible for the encoding, width and height
/// ([`Encoding::frame_len_ok`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameChunk<'a> {
    /// Frame number, counted by the board from boot over captured frames (sent or not).
    pub frame: u32,
    /// [`State::generation`] of the frame.
    pub generation: u32,
    /// Pixel encoding.
    pub encoding: Encoding,
    /// Width in pixels.
    pub width: u16,
    /// Height in lines.
    pub height: u16,
    /// Board time of the frame's capture (end of frame), µs since boot.
    pub timestamp_us: u64,
    /// Bytes of the whole frame: `encoding.frame_bytes(width, height)` for a raw encoding;
    /// the JPEG file's length for [`Encoding::Jpeg`] (1..=[`JPEG_FRAME_MAX`]).
    pub frame_len: u32,
    /// Offset of `data` in the frame.
    pub offset: u32,
    /// The bytes, at most [`CHUNK_MAX`].
    #[serde(serialize_with = "serialize_bytes")]
    pub data: &'a [u8],
}

/// Serialises a byte slice as postcard bytes (length, then a copy), not element by element.
fn serialize_bytes<S: serde::Serializer>(data: &&[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_bytes(data)
}

/// Chunks of a frame of `frame_len` bytes.
pub const fn chunk_count(frame_len: u32) -> u32 {
    frame_len.div_ceil(CHUNK_MAX as u32)
}

impl FrameChunk<'_> {
    /// Index of this chunk in its frame (`offset / CHUNK_MAX`).
    pub const fn index(&self) -> u32 {
        self.offset / CHUNK_MAX as u32
    }

    /// `true` when the chunk lies on the chunk grid of a frame of its encoding and size.
    fn well_formed(&self) -> bool {
        let chunk = CHUNK_MAX as u32;
        let len = self.data.len() as u32;
        self.encoding
            .frame_len_ok(self.width, self.height, self.frame_len)
            && self.offset.is_multiple_of(chunk)
            && self.offset < self.frame_len
            && len == chunk.min(self.frame_len - self.offset)
    }
}

/// Bytes of one blob in a [`FrameBlobs`] datagram, all little-endian: `id`, `x` and `y`
/// (`u32`), `width` (`u16`), `flux` (`u32`), `area` (`u16`), then `peak`.
pub const BLOB_BYTES: usize = 21;

/// Bytes of a [`FrameBlobs`] datagram besides its blobs, at the largest value of every field:
/// header, then the postcard varints of frame (5), generation (5), timestamp (10), format
/// (1), width (3), height (3), threshold (3), detect time (5), the timing ([`DetectTiming`]:
/// four `u32` of 5 and nine `u16` of 3), flags (1), the frame's sync ([`FrameSync`]: the
/// option's tag (1), `k` (10), `capture_ns` (10), `locked` (1)) and the blob bytes' length (2).
pub const FRAME_BLOBS_OVERHEAD_MAX: usize =
    HEADER_LEN + 5 + 5 + 10 + 1 + 3 + 3 + 3 + 5 + (4 * 5 + 9 * 3) + 1 + (1 + 10 + 10 + 1) + 2;

/// Most blobs one [`FrameBlobs`] datagram carries; a frame with more sends these and sets
/// [`FrameBlobs::OVERFLOW`].
pub const FRAME_BLOBS_MAX: usize = (MAX_DATAGRAM - FRAME_BLOBS_OVERHEAD_MAX) / BLOB_BYTES;

/// Units per pixel of [`Blob::x`], [`Blob::y`] and [`Blob::width`].
pub const SUBPIXEL: u32 = 256;

/// One blob. The threshold finds it (`area`, `peak`); its position, width and flux are
/// measured on the frame around it (`espion_vision::refine`: iterated Gaussian-weighted
/// centroid with the local background subtracted), so the threshold does not bias them; its
/// identity follows it from frame to frame (`espion_vision::track`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Blob {
    /// Its identity: the same in every frame for as long as the board takes it for the same
    /// marker, different for every blob of a frame, never 0. An ID is given once per boot of
    /// the board (the count wraps after 2^32): a marker the board lost and found again
    /// carries a new one, and the IDs start again at 1 when the board restarts.
    pub id: u32,
    /// Centre column in 1/[`SUBPIXEL`] pixel, pixel centres at integer coordinates.
    pub x: u32,
    /// Centre row in 1/[`SUBPIXEL`] pixel, pixel centres at integer coordinates.
    pub y: u32,
    /// The spot's standard deviation in 1/[`SUBPIXEL`] pixel, mean of both axes: that of a
    /// Gaussian spot with the same Gaussian-weighted second moments, the pixel's own size
    /// removed.
    pub width: u16,
    /// Sum of the pixel values above the local background around the spot, in the sensor
    /// format's units (RAW10: 10-bit).
    pub flux: u32,
    /// Pixels at or above the threshold, saturating at `u16::MAX`.
    pub area: u16,
    /// Brightest pixel, 8-bit (RAW10: its top 8 bits).
    pub peak: u8,
}

impl Blob {
    /// The blob's [`BLOB_BYTES`] on the wire.
    pub const fn to_bytes(self) -> [u8; BLOB_BYTES] {
        let [i0, i1, i2, i3] = self.id.to_le_bytes();
        let [x0, x1, x2, x3] = self.x.to_le_bytes();
        let [y0, y1, y2, y3] = self.y.to_le_bytes();
        let [w0, w1] = self.width.to_le_bytes();
        let [f0, f1, f2, f3] = self.flux.to_le_bytes();
        let [a0, a1] = self.area.to_le_bytes();
        [
            i0, i1, i2, i3, x0, x1, x2, x3, y0, y1, y2, y3, w0, w1, f0, f1, f2, f3, a0, a1,
            self.peak,
        ]
    }

    /// The blob of [`BLOB_BYTES`] from the wire.
    pub const fn from_bytes(b: [u8; BLOB_BYTES]) -> Self {
        Self {
            id: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            x: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            y: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            width: u16::from_le_bytes([b[12], b[13]]),
            flux: u32::from_le_bytes([b[14], b[15], b[16], b[17]]),
            area: u16::from_le_bytes([b[18], b[19]]),
            peak: b[20],
        }
    }

    /// Centre column in pixels.
    pub fn x_px(self) -> f32 {
        self.x as f32 / SUBPIXEL as f32
    }

    /// Centre row in pixels.
    pub fn y_px(self) -> f32 {
        self.y as f32 / SUBPIXEL as f32
    }

    /// Standard deviation in pixels.
    pub fn width_px(self) -> f32 {
        self.width as f32 / SUBPIXEL as f32
    }
}

/// Packs `blobs` into `out` for [`FrameBlobs::blobs`]: as many as fit `out` and
/// [`FRAME_BLOBS_MAX`]. Returns the bytes written and whether every blob fitted.
pub fn pack_blobs(blobs: impl IntoIterator<Item = Blob>, out: &mut [u8]) -> (usize, bool) {
    let room = (out.len() / BLOB_BYTES).min(FRAME_BLOBS_MAX);
    let mut n = 0;
    for b in blobs {
        if n == room {
            return (n * BLOB_BYTES, false);
        }
        out[n * BLOB_BYTES..(n + 1) * BLOB_BYTES].copy_from_slice(&b.to_bytes());
        n += 1;
    }
    (n * BLOB_BYTES, true)
}

/// Where one frame's detection spent its time on the board ([`FrameBlobs::timing`]), relative
/// to the frame's capture time ([`FrameBlobs::timestamp_us`]: on the board, the end of the
/// last strip's DMA block, as near as the board bounds it). The board detects each strip of
/// rows while the sensor reads out the next, so detection starts before the capture time; then
/// it closes the frame and measures its blobs on the assembled frame.
///
/// The `u16` fields saturate at `u16::MAX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct DetectTiming {
    /// From the detector's start on the frame's first strip to the capture time, µs.
    pub strips_lead_us: u32,
    /// The last strip released (detected and copied into the frame buffer), µs after the
    /// capture time.
    pub strips_end_us: u32,
    /// The frame's result handed to the board's network side, after the frame was closed and
    /// its blobs measured, µs after the capture time.
    pub published_us: u32,
    /// This datagram queued for sending, µs after the capture time. The board sends it after
    /// any answer and before the next frame chunk.
    pub queued_us: u32,
    /// Processor time of the frame's end between `strips_end_us` and `published_us` (the frame
    /// buffer's cache invalidate and the measure of its blobs), µs. The rest of that span is
    /// the next frame's strips, which go first.
    pub measure_us: u16,
    /// Strips of the frame, and rows of a full strip (the last strip is shorter).
    pub strips: u16,
    pub strip_lines: u16,
    /// Strips held longer than one strip period.
    pub late_strips: u16,
    /// Over the frame's strips, the longest wait from a strip's block end to the detector's
    /// start on it, µs.
    pub start_max_us: u16,
    /// The longest detector time on one strip, µs.
    pub detect_max_us: u16,
    /// The longest wait for a strip's copy after the detector ended, µs.
    pub copy_wait_max_us: u16,
    /// The longest hold of a strip, from its block end to its release, µs.
    pub hold_max_us: u16,
    /// The hold a strip is allowed before the detector stops for the rest of the frame
    /// ([`DetectState::frames_cut`]), µs.
    pub hold_budget_us: u16,
}

/// The frame's place on the rig's common timeline ([`FrameBlobs::sync`]): which triggered
/// frame it is, and when its exposure was, in network time (`docs/timing.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameSync {
    /// Frame number since the frame epoch: the frame triggered at network time
    /// `T(k) = T0 + ⌊k · 10⁹ / 120⌋` ns, the same `k` on every board for the same instant.
    pub k: u64,
    /// Network time (PTP ns on the grandmaster's timescale) of the middle of the frame's light:
    /// of the LED pulse for a frame they lit, else of the exposure. `T(k) + L + length / 2`, as
    /// the board's clock has it.
    pub capture_ns: u64,
    /// The board's PTP clock and its PPS servo were both locked when the frame was
    /// triggered. A host does not triangulate with frames that are not.
    pub locked: bool,
}

/// Board to host (`0x23`): the blobs the detector found in one frame, after the area filter.
///
/// Sent for every frame detected while a host polls, whether frames are sent or not; it
/// carries the frame's number, generation and timestamp as its [`FrameChunk`]s do, so a host
/// matches the two. Sent before the next frame chunk, after any answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameBlobs<'a> {
    /// Frame number ([`FrameChunk::frame`]).
    pub frame: u32,
    /// [`State::generation`] of the frame.
    pub generation: u32,
    /// Board time of the frame's capture ([`FrameChunk::timestamp_us`]).
    pub timestamp_us: u64,
    /// Sensor format of the frame: the units of `threshold`.
    pub format: Format,
    /// Frame width in pixels.
    pub width: u16,
    /// Frame height in lines.
    pub height: u16,
    /// Threshold the frame was detected with, in the format's units.
    pub threshold: u16,
    /// Time the detector took for the frame, µs.
    pub detect_us: u32,
    /// Where the frame's detection spent its time on the board.
    pub timing: DetectTiming,
    /// [`FrameBlobs::OVERFLOW`], [`FrameBlobs::AUTO_THRESHOLD`], [`FrameBlobs::DARK`].
    pub flags: u8,
    /// The frame on the rig's timeline; `None` when the board triggers no frame schedule
    /// (no PTP, or the sensor free-running).
    pub sync: Option<FrameSync>,
    /// The blobs, [`BLOB_BYTES`] each ([`pack_blobs`]; read with [`FrameBlobs::blobs`]), at
    /// most [`FRAME_BLOBS_MAX`], in the detector's order.
    #[serde(serialize_with = "serialize_bytes")]
    pub blobs: &'a [u8],
}

impl<'a> FrameBlobs<'a> {
    /// Flag: blobs were lost (beyond the detector's capacity or [`FRAME_BLOBS_MAX`]).
    pub const OVERFLOW: u8 = 1;
    /// Flag: the threshold was chosen automatically.
    pub const AUTO_THRESHOLD: u8 = 2;
    /// Flag: the LEDs were off for this frame (a dark frame: ambient light only, so its blobs
    /// are not markers).
    pub const DARK: u8 = 4;

    /// The blobs.
    pub fn blobs(&self) -> impl ExactSizeIterator<Item = Blob> + 'a {
        self.blobs
            .as_chunks::<BLOB_BYTES>()
            .0
            .iter()
            .map(|b| Blob::from_bytes(*b))
    }

    /// Number of blobs.
    pub const fn blob_count(&self) -> usize {
        self.blobs.len() / BLOB_BYTES
    }

    /// `true` when the blob bytes are whole blobs, at most [`FRAME_BLOBS_MAX`].
    const fn well_formed(&self) -> bool {
        self.blobs.len().is_multiple_of(BLOB_BYTES) && self.blob_count() <= FRAME_BLOBS_MAX
    }

    /// [`Message::encode`] for blobs.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        Message::Blobs(*self).encode(buf)
    }
}

/// A camera stream message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::large_enum_variant,
    reason = "no_std without alloc rules out boxing the state; its few hundred bytes are fine"
)]
pub enum Message<'a> {
    /// `0x20`.
    Request(Request),
    /// `0x21`.
    Response(Response),
    /// `0x22`.
    Chunk(FrameChunk<'a>),
    /// `0x23`.
    Blobs(FrameBlobs<'a>),
}

impl<'a> Message<'a> {
    /// Encodes the message with its header into `buf`; returns the datagram (a prefix of
    /// `buf`). A buffer of [`MAX_DATAGRAM`] bytes holds every message.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        match self {
            Self::Request(r) => encode(kind::CAM_REQUEST, r, buf),
            Self::Response(r) => encode(kind::CAM_RESPONSE, r, buf),
            Self::Chunk(c) => {
                let n = c.encode_header(buf)?;
                buf[n..n + c.data.len()].copy_from_slice(c.data);
                Ok(&buf[..n + c.data.len()])
            }
            Self::Blobs(b) => {
                if !b.well_formed() {
                    return Err(Error::BlobsLayout);
                }
                encode(kind::FRAME_BLOBS, b, buf)
            }
        }
    }

    /// Decodes one datagram. A chunk borrows its data from `datagram`.
    pub fn decode(datagram: &'a [u8]) -> Result<Self, Error> {
        let (k, body) = read_header(datagram)?;
        match k {
            kind::CAM_REQUEST => decode_body(body).map(Self::Request),
            kind::CAM_RESPONSE => decode_body(body).map(Self::Response),
            kind::FRAME_CHUNK => {
                let c: FrameChunk<'a> = decode_body(body)?;
                if c.data.len() > CHUNK_MAX {
                    Err(Error::ChunkTooLong)
                } else if !c.well_formed() {
                    Err(Error::ChunkLayout)
                } else {
                    Ok(Self::Chunk(c))
                }
            }
            kind::FRAME_BLOBS => {
                let b: FrameBlobs<'a> = decode_body(body)?;
                if b.well_formed() {
                    Ok(Self::Blobs(b))
                } else {
                    Err(Error::BlobsLayout)
                }
            }
            other => Err(Error::Kind(other)),
        }
    }
}

impl Request {
    /// [`Message::encode`] for a request.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        Message::Request(*self).encode(buf)
    }
}

impl Response {
    /// [`Message::encode`] for a response.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        Message::Response(*self).encode(buf)
    }
}

impl FrameChunk<'_> {
    /// [`Message::encode`] for a chunk.
    pub fn encode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        Message::Chunk(*self).encode(buf)
    }

    /// Writes the chunk's datagram into `buf` except its data bytes, and returns `n`, the
    /// offset of the data: the datagram is `buf[..n + self.data.len()]` once the caller has
    /// put the data at `buf[n..]`. Only the length of `self.data` is used; its bytes are not
    /// read. So a sender can copy the data itself (with a faster copy, or a transform such as
    /// RAW10 to RAW8), or send header and data from two buffers. The bytes are those of
    /// [`encode`](Self::encode).
    ///
    /// Fails like `encode`: [`Error::ChunkTooLong`] above [`CHUNK_MAX`] bytes of data,
    /// [`Error::BufferFull`] if `buf` cannot hold the header and the data.
    pub fn encode_header(&self, buf: &mut [u8]) -> Result<usize, Error> {
        if self.data.len() > CHUNK_MAX {
            return Err(Error::ChunkTooLong);
        }
        // The fields in `FrameChunk`'s order; postcard writes `data` as its length (a varint,
        // as it writes a `usize`), then the bytes.
        let head = ChunkHead {
            frame: self.frame,
            generation: self.generation,
            encoding: self.encoding,
            width: self.width,
            height: self.height,
            timestamp_us: self.timestamp_us,
            frame_len: self.frame_len,
            offset: self.offset,
            data_len: self.data.len(),
        };
        let n = encode(kind::FRAME_CHUNK, &head, buf)?.len();
        if buf.len() - n < self.data.len() {
            return Err(Error::BufferFull);
        }
        Ok(n)
    }
}

/// What postcard writes of a [`FrameChunk`] before its data bytes.
#[derive(Serialize)]
struct ChunkHead {
    frame: u32,
    generation: u32,
    encoding: Encoding,
    width: u16,
    height: u16,
    timestamp_us: u64,
    frame_len: u32,
    offset: u32,
    data_len: usize,
}
