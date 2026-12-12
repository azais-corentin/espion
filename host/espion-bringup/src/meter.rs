//! FNIRSI FNB48S / FNB48P USB power meter (USB 2e3c:0049) read over Linux hidraw, so the
//! board's input current can be watched while a test runs.
//!
//! Protocol (from baryluk/fnirsi-usb-power-data-logger): 64-byte HID reports, each written
//! with a leading report ID 0. `aa 81` and `aa 82` start the stream, `aa 83` every second
//! keeps it going. A data report has type `04` in byte 1 and four samples of 15 bytes from
//! byte 2: voltage and current as little-endian u32 in 10 µV and 10 µA, then D+, D−, a
//! constant and the temperature. The meter sends 100 samples a second.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

/// `HID_ID` of the FNB48S / FNB48P in sysfs (bus USB, vendor, product).
const HID_ID: &str = "0003:00002E3C:00000049";
/// Time between two samples.
pub const SAMPLE_PERIOD: Duration = Duration::from_millis(10);

/// One sample: when it was read, VBUS in volts, current in amperes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub at: Instant,
    pub volts: f64,
    pub amps: f64,
}

/// Decodes a data report into its four (volts, amperes) pairs; `None` for any other report.
pub fn decode(report: &[u8]) -> Option<[(f64, f64); 4]> {
    if report.len() < 62 || report[1] != 0x04 {
        return None;
    }
    let word = |at: usize| {
        u32::from_le_bytes([report[at], report[at + 1], report[at + 2], report[at + 3]])
    };
    Some(std::array::from_fn(|i| {
        let o = 2 + 15 * i;
        (f64::from(word(o)) / 1e5, f64::from(word(o + 4)) / 1e5)
    }))
}

/// The hidraw device of the first FNB48S / FNB48P found.
pub fn find() -> io::Result<PathBuf> {
    for entry in fs::read_dir("/sys/class/hidraw")? {
        let entry = entry?;
        let uevent = fs::read_to_string(entry.path().join("device/uevent")).unwrap_or_default();
        if uevent.lines().any(|l| l == format!("HID_ID={HID_ID}")) {
            return Ok(Path::new("/dev").join(entry.file_name()));
        }
    }
    Err(io::Error::new(
        ErrorKind::NotFound,
        "no FNIRSI FNB48S/FNB48P (2e3c:0049) among /sys/class/hidraw",
    ))
}

/// The meter's samples, read on a thread of their own.
pub struct Meter {
    pub path: PathBuf,
    pub samples: Receiver<Sample>,
}

fn command(dev: &mut File, cmd: u8, check: u8) -> io::Result<()> {
    let mut report = [0u8; 65];
    report[1] = 0xaa;
    report[2] = cmd;
    report[64] = check;
    dev.write_all(&report)
}

impl Meter {
    /// Opens the meter at `path` and starts the stream.
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let mut dev = OpenOptions::new().read(true).write(true).open(&path)?;
        command(&mut dev, 0x81, 0x8e)?;
        command(&mut dev, 0x82, 0x96)?;
        command(&mut dev, 0x82, 0x96)?;
        let (tx, samples) = mpsc::channel();
        thread::spawn(move || {
            let mut keep = Instant::now();
            let mut report = [0u8; 64];
            loop {
                if keep.elapsed() >= Duration::from_secs(1) {
                    keep = Instant::now();
                    if command(&mut dev, 0x83, 0x9e).is_err() {
                        return;
                    }
                }
                let Ok(n) = dev.read(&mut report) else { return };
                let now = Instant::now();
                if let Some(four) = decode(&report[..n]) {
                    for (i, (volts, amps)) in four.into_iter().enumerate() {
                        let back = SAMPLE_PERIOD * (3 - i as u32);
                        let at = now.checked_sub(back).unwrap_or(now);
                        if tx.send(Sample { at, volts, amps }).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Ok(Self { path, samples })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_four_samples_of_a_data_report() {
        let mut r = [0u8; 64];
        r[0] = 0xaa;
        r[1] = 0x04;
        for i in 0..4u32 {
            let o = 2 + 15 * i as usize;
            r[o..o + 4].copy_from_slice(&(495_000 + i).to_le_bytes());
            r[o + 4..o + 8].copy_from_slice(&(7_310 + 100 * i).to_le_bytes());
        }
        let s = decode(&r).unwrap();
        assert!((s[0].0 - 4.95).abs() < 1e-9 && (s[0].1 - 0.0731).abs() < 1e-9);
        assert!((s[3].0 - 4.95003).abs() < 1e-9 && (s[3].1 - 0.0761).abs() < 1e-9);
    }

    #[test]
    fn ignores_other_reports() {
        let mut r = [0u8; 64];
        r[1] = 0x03;
        assert_eq!(decode(&r), None);
        assert_eq!(decode(&[0xaa, 0x04]), None);
    }
}
