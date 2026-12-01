//! The board's own test patterns, and the pixel writes the scenes share: lines of 10-bit
//! values encoded as RAW8 or packed RAW10 ([`encode_line`]), boxes and the frame number in
//! digits ([`Canvas`]).

use espion_proto::cam::{CameraSettings, Encoding, TestPattern};

/// Frame `number` of the board's test pattern in these settings, in the raw `encoding`, into
/// `out` (resized to the frame length): the pattern (bars, rolling bars, grey or black and
/// white squares, noise), a white bar that moves 8 pixels per frame (tearing shows as a broken
/// bar) and the frame number in white digits on black, top left. Deterministic: the tests
/// compare received frames with it bit for bit.
///
/// # Panics
///
/// For [`Encoding::Jpeg`] or [`TestPattern::Off`] (the sensor's picture).
pub fn render_pattern(c: &CameraSettings, encoding: Encoding, number: u32, out: &mut Vec<u8>) {
    let (w, h) = (c.width as usize, c.height as usize);
    let lb = encoding
        .line_bytes(c.width)
        .expect("render makes raw encodings") as usize;
    out.resize(lb * h, 0);
    let mut line = vec![0u16; w];
    let mut packed = vec![0u8; lb];
    match c.test_pattern {
        TestPattern::Off => panic!("the test pattern is off: the sensor's picture"),
        TestPattern::Bars | TestPattern::RollingBars => {
            let roll = if c.test_pattern == TestPattern::RollingBars {
                number as usize * 4
            } else {
                0
            };
            for (x, v) in line[..w].iter_mut().enumerate() {
                let bar = ((x + roll) % w) * 8 / w;
                *v = (1023 - bar * 1023 / 7) as u16;
            }
            encode_line(encoding, &line[..w], &mut packed);
            for row in out.chunks_exact_mut(lb) {
                row.copy_from_slice(&packed[..lb]);
            }
        }
        TestPattern::GreySquares | TestPattern::BlackWhiteSquares => {
            for (band, rows) in out.chunks_mut(lb * 32).enumerate() {
                for (x, v) in line[..w].iter_mut().enumerate() {
                    let cell = x / 32 + band;
                    *v = if c.test_pattern == TestPattern::GreySquares {
                        ((cell * 64) % 1024) as u16
                    } else {
                        (cell % 2 * 1023) as u16
                    };
                }
                encode_line(encoding, &line[..w], &mut packed);
                for row in rows.chunks_exact_mut(lb) {
                    row.copy_from_slice(&packed[..lb]);
                }
            }
        }
        TestPattern::Random => {
            for (y, row) in out.chunks_exact_mut(lb).enumerate() {
                let mut s = (y as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                for v in line[..w].iter_mut() {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    *v = (s >> 54) as u16;
                }
                encode_line(encoding, &line[..w], row);
            }
        }
    }

    let mut canvas = Canvas::new(encoding, c.width, c.height, out);
    // The moving bar, 8 pixels per frame.
    let bar_x = (number as usize * 8) % w.saturating_sub(8).max(1);
    canvas.fill(bar_x, 0, 8, h, 1023);
    // The frame number in white on a black box, top left.
    canvas.number(number, true);
}

/// Digits 0..=9 in a 3x5 font, row by row from the top, most significant bit first.
const FONT: [u16; 10] = [
    0b111_101_101_101_111,
    0b010_110_010_010_111,
    0b111_001_111_100_111,
    0b111_001_111_001_111,
    0b101_101_111_001_001,
    0b111_100_111_001_111,
    0b111_100_111_101_111,
    0b111_001_001_001_001,
    0b111_101_111_101_111,
    0b111_101_111_001_111,
];

/// Encodes 10-bit pixels: RAW8 the 8 high bits, RAW10 CSI-2 packed (`line.len()` a multiple
/// of 4).
///
/// # Panics
///
/// For [`Encoding::Jpeg`].
pub fn encode_line(encoding: Encoding, line: &[u16], out: &mut [u8]) {
    match encoding {
        Encoding::Raw8 => {
            for (o, v) in out.iter_mut().zip(line) {
                *o = (v >> 2) as u8;
            }
        }
        Encoding::Raw10 => {
            let (groups, _) = out.as_chunks_mut::<5>();
            for (o, p) in groups.iter_mut().zip(line.as_chunks::<4>().0) {
                o[0] = (p[0] >> 2) as u8;
                o[1] = (p[1] >> 2) as u8;
                o[2] = (p[2] >> 2) as u8;
                o[3] = (p[3] >> 2) as u8;
                o[4] = ((p[3] & 3) << 6 | (p[2] & 3) << 4 | (p[1] & 3) << 2 | (p[0] & 3)) as u8;
            }
        }
        Encoding::Jpeg => panic!("render makes raw encodings"),
    }
}

/// Pixel writes into an encoded frame, clipped to it.
#[derive(Debug)]
pub struct Canvas<'a> {
    encoding: Encoding,
    w: usize,
    h: usize,
    lb: usize,
    buf: &'a mut [u8],
}

impl<'a> Canvas<'a> {
    /// The frame `buf` of `width` x `height` in raw `encoding` (`buf` the frame's length).
    ///
    /// # Panics
    ///
    /// For [`Encoding::Jpeg`].
    pub fn new(encoding: Encoding, width: u16, height: u16, buf: &'a mut [u8]) -> Self {
        let lb = encoding.line_bytes(width).expect("a canvas is a raw frame") as usize;
        Self {
            encoding,
            w: usize::from(width),
            h: usize::from(height),
            lb,
            buf,
        }
    }

    /// Sets the box at `(x, y)` of `w` x `h` pixels to the 10-bit value `v`.
    pub fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, v: u16) {
        let (x1, y1) = ((x + w).min(self.w), (y + h).min(self.h));
        for yy in y.min(self.h)..y1 {
            let row = &mut self.buf[yy * self.lb..][..self.lb];
            match self.encoding {
                Encoding::Raw8 => row[x.min(x1)..x1].fill((v >> 2) as u8),
                Encoding::Raw10 => {
                    for xx in x..x1 {
                        let (g, i) = (xx / 4 * 5, xx % 4);
                        row[g + i] = (v >> 2) as u8;
                        let shift = 2 * i;
                        row[g + 4] = row[g + 4] & !(3 << shift) | ((v & 3) as u8) << shift;
                    }
                }
                Encoding::Jpeg => unreachable!("checked in new"),
            }
        }
    }

    /// The frame number in large digits, top left: white on a black box (`white`), or black
    /// on the picture.
    pub fn number(&mut self, number: u32, white: bool) {
        let scale = (self.h / 100).max(1);
        let mut text = [0u8; 10];
        let mut start = text.len();
        let mut n = number;
        loop {
            start -= 1;
            text[start] = (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        let digits = &text[start..];
        let (x0, y0) = (2 * scale, 2 * scale);
        if white {
            self.fill(
                x0 - scale,
                y0 - scale,
                digits.len() * 4 * scale + scale,
                7 * scale,
                0,
            );
        }
        let ink = if white { 1023 } else { 0 };
        for (i, &d) in digits.iter().enumerate() {
            let glyph = FONT[usize::from(d)];
            for gy in 0..5 {
                for gx in 0..3 {
                    if glyph >> (14 - (gy * 3 + gx)) & 1 == 1 {
                        self.fill(
                            x0 + (i * 4 + gx) * scale,
                            y0 + gy * scale,
                            scale,
                            scale,
                            ink,
                        );
                    }
                }
            }
        }
    }
}
