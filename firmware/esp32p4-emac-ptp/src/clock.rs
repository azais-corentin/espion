//! The clock's registers (RISC-V only).

use core::sync::atomic::{AtomicU32, Ordering};

use crate::{Config, Error, Rollover, Snapshot, Timestamp, addend_at, ppt_of};

/// The PTP registers: offsets from the EMAC MAC base + 0x700 and their bits, from ESP-IDF's
/// `emac_ptp_struct.h` (hw_ver3); raw reads and writes for the checks of the fields the TRM
/// does not document.
pub mod regs {
    /// Offset of the PTP block from the EMAC MAC base.
    pub const BLOCK: usize = 0x700;
    /// Timestamp control.
    pub const TSCR: usize = 0x00;
    /// Sub-second increment (8 bits).
    pub const SSIR: usize = 0x04;
    /// System time, seconds (low 32 bits).
    pub const STSR: usize = 0x08;
    /// System time, sub-seconds (31 bits).
    pub const STNR: usize = 0x0C;
    /// System time update, seconds.
    pub const STSUR: usize = 0x10;
    /// System time update, sub-seconds, and [`STNUR_ADDSUB`].
    pub const STNUR: usize = 0x14;
    /// Timestamp addend.
    pub const TSAR: usize = 0x18;
    /// Target time, seconds (PPS0 and the target-time interrupt).
    pub const TTSR: usize = 0x1C;
    /// Target time, sub-seconds, and [`TTNR_BUSY`].
    pub const TTNR: usize = 0x20;
    /// System time, seconds, high 16 bits.
    pub const STHWSR: usize = 0x24;
    /// Timestamp status (its flags clear on read [INFERENCE: DWC GMAC]).
    pub const TSSR: usize = 0x28;
    /// PPS control: `PPSCTRL0`/`PPSCMD0` (bits 3:0), `PPSEN0` (4), `TRGTMODSEL0` (6:5), and
    /// the same for PPS1..3. Not in the TRM. On the board (rev 3.1) only `PPSCTRL0` holds a
    /// write: `PPSEN0` and `TRGTMODSEL0` read back 0, so PPS0 has its fixed mode only.
    pub const PPSCR: usize = 0x2C;
    /// Auxiliary snapshot, sub-seconds. Not in the TRM.
    pub const ATNR: usize = 0x30;
    /// Auxiliary snapshot, seconds. Not in the TRM.
    pub const ATSR: usize = 0x34;
    /// The DWC GMAC's flexible-PPS0 interval. Not in the TRM; on the board it reads 0 after
    /// any write (no flexible PPS).
    pub const PPS0INTR: usize = 0x60;
    /// The DWC GMAC's flexible-PPS0 width. Not in the TRM; reads 0 after any write.
    pub const PPS0WIDTH: usize = 0x64;

    /// `TSCR`: timestamping on.
    pub const TSENA: u32 = 1 << 0;
    /// `TSCR`: fine update (through the addend) instead of coarse.
    pub const TSCFUPDT: u32 = 1 << 1;
    /// `TSCR`: load the time from `STSUR`/`STNUR` (self-clearing).
    pub const TSINIT: u32 = 1 << 2;
    /// `TSCR`: add or subtract `STSUR`/`STNUR` (self-clearing).
    pub const TSUPDT: u32 = 1 << 3;
    /// `TSCR`: target-time interrupt on.
    pub const TSTRIG: u32 = 1 << 4;
    /// `TSCR`: load `TSAR` into the accumulator's addend (self-clearing).
    pub const TSADDREG: u32 = 1 << 5;
    /// `TSCR`: timestamp every received frame.
    pub const TSENALL: u32 = 1 << 8;
    /// `TSCR`: digital rollover (nanoseconds).
    pub const TSCTRLSSR: u32 = 1 << 9;
    /// `TSCR`: PTP version 2 frame format.
    pub const TSVER2ENA: u32 = 1 << 10;
    /// `TSCR`: PTP directly over Ethernet.
    pub const TSIPENA: u32 = 1 << 11;
    /// `TSCR`: PTP over UDP/IPv6.
    pub const TSIPV6ENA: u32 = 1 << 12;
    /// `TSCR`: PTP over UDP/IPv4.
    pub const TSIPV4ENA: u32 = 1 << 13;
    /// `TSCR`: event messages only.
    pub const TSEVNTENA: u32 = 1 << 14;
    /// `TSCR`: the messages relevant to a master.
    pub const TSMSTRENA: u32 = 1 << 15;
    /// `TSCR`: `SNAPTYPSEL`, bits 17:16.
    pub const SNAPTYPSEL_SHIFT: u32 = 16;
    /// `STNUR`: subtract instead of add.
    pub const STNUR_ADDSUB: u32 = 1 << 31;
    /// `TTNR`: the target time registers are busy (a write waits until it clears).
    pub const TTNR_BUSY: u32 = 1 << 31;
    /// `PPSCR`: the DWC GMAC's `PPSEN0` (flexible PPS0); does not hold a write on the board.
    pub const PPSEN0: u32 = 1 << 4;
    /// `PPSCR`: the DWC GMAC's `TRGTMODSEL0`, bits 6:5; does not hold a write on the board.
    pub const TRGTMODSEL0_SHIFT: u32 = 5;

    fn addr(offset: usize) -> usize {
        esp32p4::EMAC_MAC::PTR as usize + BLOCK + offset
    }

    /// Reads the PTP register at `offset` (one of the constants above).
    pub fn read(offset: usize) -> u32 {
        // SAFETY: a word in the EMAC MAC block at one of the offsets above; a read has no
        // side effect except on `TSSR`, whose flags nothing else in this crate uses.
        unsafe { (addr(offset) as *const u32).read_volatile() }
    }

    /// Writes the PTP register at `offset`.
    ///
    /// # Safety
    ///
    /// The caller owns the PTP block (see [`crate::Clock::start`]) and the value is valid for
    /// the register.
    pub unsafe fn write(offset: usize, value: u32) {
        // SAFETY: as in `read`; the caller owns the block.
        unsafe { (addr(offset) as *mut u32).write_volatile(value) }
    }
}

use regs::*;

/// Busy-wait bound for a self-clearing bit: well above the few reference-clock cycles it
/// takes [INFERENCE: not measured; ESP-IDF waits up to 1 ms].
const SPIN: u32 = 100_000;

/// Clock steps since boot (all [`Clock`]s).
static STEPS: AtomicU32 = AtomicU32::new(0);

fn wait_clear(offset: usize, bits: u32) -> Result<(), Error> {
    for _ in 0..SPIN {
        if read(offset) & bits == 0 {
            return Ok(());
        }
    }
    Err(Error::Timeout)
}

/// Reads the time: `STHWSR`, `STSR`, `STNR`, `STSR`, `STHWSR`, again until the seconds read
/// before and after the sub-seconds agree.
fn read_time(rollover: Rollover) -> Timestamp {
    loop {
        let h1 = read(STHWSR) & 0xffff;
        let s1 = read(STSR);
        let sub = read(STNR) & 0x7fff_ffff;
        let s2 = read(STSR);
        let h2 = read(STHWSR) & 0xffff;
        if s1 == s2 && h1 == h2 {
            return Timestamp {
                secs: (h1 as u64) << 32 | s1 as u64,
                nanos: rollover.sub_to_nanos(sub),
            };
        }
    }
}

/// A read-only view of the clock, `Copy`, for whoever needs its time or its descriptor
/// timestamps besides its owner (the network driver, a status report).
#[derive(Clone, Copy, Debug)]
pub struct Reader {
    config: Config,
    nominal: u32,
}

impl Reader {
    /// The clock's configuration.
    pub fn config(&self) -> Config {
        self.config
    }

    /// The nominal addend.
    pub fn nominal_addend(&self) -> u32 {
        self.nominal
    }

    /// The current time.
    pub fn now(&self) -> Timestamp {
        read_time(self.config.rollover)
    }

    /// A descriptor's timestamp words (`DES6` sub-seconds, `DES7` seconds).
    pub fn decode(&self, low: u32, high: u32) -> Timestamp {
        Timestamp::from_descriptor(self.config.rollover, low, high)
    }

    /// The rate the addend sets now, against the nominal one, in parts per trillion.
    pub fn frequency_ppt(&self) -> i64 {
        ppt_of(self.nominal, read(TSAR))
    }

    /// Clock steps since boot.
    pub fn steps(&self) -> u32 {
        STEPS.load(Ordering::Relaxed)
    }
}

/// The EMAC's PTP clock, its one owner: it starts, steps and steers the clock and drives
/// PPS0.
#[derive(Debug)]
pub struct Clock {
    reader: Reader,
}

impl Clock {
    /// Selects and enables the reference clock, sets the format, increment and nominal addend
    /// in fine-update mode and the snapshot filter, and starts the time at `at` (seconds below
    /// 2³²). PPS0 is left as it was (after reset: fixed, 1 Hz).
    ///
    /// # Safety
    ///
    /// The EMAC is brought up (its bus clock on, out of reset: esp-hal's `Ethernet::new`),
    /// and nothing else writes its PTP registers or the PTP reference clock's fields in
    /// `HP_SYS_CLKRST` while this `Clock` lives.
    pub unsafe fn start(config: Config, at: Timestamp) -> Result<Self, Error> {
        let nominal = config.addend().ok_or(Error::Increment)?;
        if at.secs > u32::MAX as u64 || at.nanos >= crate::NANOS_PER_SEC {
            return Err(Error::Range);
        }
        // SAFETY: the caller owns the PTP block. Timestamping off while the clock and the
        // format change.
        unsafe { write(TSCR, 0) };
        // SAFETY: `HP_SYS_CLKRST`, the PTP reference clock's select and enable only; the
        // caller owns them.
        let clkrst = unsafe { &*esp32p4::HP_SYS_CLKRST::PTR };
        clkrst.peri_clk_ctrl01().modify(|_, w| {
            w.emac_ptp_ref_clk_src_sel()
                .bit(config.source == crate::Source::PllF80m);
            w.emac_ptp_ref_clk_en().set_bit()
        });
        let mut tscr = TSENA | TSCFUPDT | TSVER2ENA | TSIPENA | TSIPV4ENA | TSIPV6ENA;
        if config.rollover == Rollover::Digital {
            tscr |= TSCTRLSSR;
        }
        match config.snapshot {
            Snapshot::All => tscr |= TSENALL,
            Snapshot::Filter {
                snap_type,
                events_only,
                master,
            } => {
                if snap_type > 3 {
                    return Err(Error::Range);
                }
                tscr |= (snap_type as u32) << SNAPTYPSEL_SHIFT;
                if events_only {
                    tscr |= TSEVNTENA;
                }
                if master {
                    tscr |= TSMSTRENA;
                }
            }
        }
        // SAFETY: the caller owns the block; the values follow ESP-IDF's
        // `emac_hal_ptp_start` order: mode bits with TSENA, increment, addend, time.
        unsafe {
            write(TSCR, tscr);
            write(SSIR, config.increment as u32);
            write(TSAR, nominal);
            write(TSCR, tscr | TSADDREG);
        }
        wait_clear(TSCR, TSADDREG)?;
        // SAFETY: as above.
        unsafe {
            write(STHWSR, 0);
            write(STSUR, at.secs as u32);
            write(STNUR, config.rollover.nanos_to_sub(at.nanos));
            write(TSCR, tscr | TSINIT);
        }
        wait_clear(TSCR, TSINIT)?;
        Ok(Self {
            reader: Reader { config, nominal },
        })
    }

    /// A read-only view.
    pub fn reader(&self) -> Reader {
        self.reader
    }

    /// The current time.
    pub fn now(&self) -> Timestamp {
        self.reader.now()
    }

    /// Sets the time to `at` (seconds below 2³²; the high word goes to 0).
    pub fn set_time(&mut self, at: Timestamp) -> Result<(), Error> {
        if at.secs > u32::MAX as u64 || at.nanos >= crate::NANOS_PER_SEC {
            return Err(Error::Range);
        }
        wait_clear(TSCR, TSINIT | TSUPDT)?;
        let tscr = read(TSCR);
        // SAFETY: `self` owns the block.
        unsafe {
            write(STHWSR, 0);
            write(STSUR, at.secs as u32);
            write(STNUR, self.reader.config.rollover.nanos_to_sub(at.nanos));
            write(TSCR, tscr | TSINIT);
        }
        wait_clear(TSCR, TSINIT)
    }

    /// Adds `offset_ns` (negative: subtracts) to the time with one update (`TSUPDT`, `ADDSUB`
    /// for a negative offset, the magnitude as given), and returns the time after it.
    pub fn step(&mut self, offset_ns: i64) -> Result<Timestamp, Error> {
        let mag = offset_ns.unsigned_abs();
        let secs = mag / crate::NANOS_PER_SEC as u64;
        let nanos = (mag % crate::NANOS_PER_SEC as u64) as u32;
        if secs > u32::MAX as u64 {
            return Err(Error::Range);
        }
        wait_clear(TSCR, TSINIT | TSUPDT)?;
        let sub = self.reader.config.rollover.nanos_to_sub(nanos);
        let sign = if offset_ns < 0 { STNUR_ADDSUB } else { 0 };
        let tscr = read(TSCR);
        // SAFETY: `self` owns the block.
        unsafe {
            write(STSUR, secs as u32);
            write(STNUR, sign | sub);
            write(TSCR, tscr | TSUPDT);
        }
        wait_clear(TSCR, TSUPDT)?;
        STEPS.fetch_add(1, Ordering::Relaxed);
        Ok(self.now())
    }

    /// Runs the clock `ppt` parts per trillion faster (negative: slower) than its nominal
    /// rate: the addend becomes `nominal × (1 + ppt × 10⁻¹²)`.
    pub fn set_frequency_ppt(&mut self, ppt: i64) -> Result<(), Error> {
        let addend = addend_at(self.reader.nominal, ppt).ok_or(Error::Rate)?;
        self.set_addend(addend)
    }

    /// Loads `addend` (`TSAR`, then `TSADDREG`).
    pub fn set_addend(&mut self, addend: u32) -> Result<(), Error> {
        wait_clear(TSCR, TSADDREG)?;
        let tscr = read(TSCR);
        // SAFETY: `self` owns the block.
        unsafe {
            write(TSAR, addend);
            write(TSCR, tscr | TSADDREG);
        }
        wait_clear(TSCR, TSADDREG)
    }

    /// PPS0, the only mode this EMAC has (`regs::PPSCR`): `PPSCTRL0` = `ctrl`, 0..=15.
    /// Measured on the board (poc-p4-stream README, "Measured: ETM and PPS"): 0 gives one
    /// short pulse a second, its rising edge on the second, in both rollovers. In binary
    /// rollover `n` gives a square wave of exactly 2ⁿ Hz, 50 % duty, its falling edge on each
    /// period boundary. In digital rollover `n` gives bit 31 − `n` of the nanoseconds, cut at every second: periods
    /// of 2³¹⁻ⁿ ns with a short one each second, so no regular rate but 1 Hz.
    pub fn pps_fixed(&mut self, ctrl: u8) -> Result<(), Error> {
        if ctrl > 15 {
            return Err(Error::Range);
        }
        // SAFETY: `self` owns the block; PPS1..3 fields stay 0.
        unsafe { write(PPSCR, ctrl as u32) };
        Ok(())
    }
}
