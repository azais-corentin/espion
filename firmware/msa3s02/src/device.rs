//! The sensor on an I2C bus, over `embedded-hal-async`.

use core::fmt;

use embedded_hal_async::{delay::DelayNs, i2c::I2c};

use crate::{
    ADDRESS, ActiveConfig, ActiveSource, Axes, Config, Int1Level, Int1Output, Interrupts,
    LatchMode, PART_ID, PowerMode, Range, SOFT_RESET_WAIT_MS, regs,
};

/// Error of an [`Msa3s02`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Error<E> {
    /// The I2C bus failed (no acknowledge included).
    Bus(E),
    /// Register 0x01 read `found` instead of [`PART_ID`].
    PartId {
        /// What register 0x01 read.
        found: u8,
    },
}

impl<E: fmt::Debug> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bus(e) => write!(f, "I2C bus error: {e:?}"),
            Self::PartId { found } => write!(f, "part ID {found:#04x}, expected {PART_ID:#04x}"),
        }
    }
}

impl<E: fmt::Debug> core::error::Error for Error<E> {}

/// An MSA3S02 on an I2C bus, at [`ADDRESS`].
///
/// Remembers the range last written by [`Msa3s02::configure`] (±2 g after
/// [`Msa3s02::soft_reset`], and when created) to scale [`Msa3s02::read_mg`].
#[derive(Debug)]
pub struct Msa3s02<I2C> {
    i2c: I2C,
    range: Range,
}

impl<I2C: I2c> Msa3s02<I2C> {
    /// The sensor on `i2c`. Talks to nothing yet; assumes the reset range (±2 g) until
    /// [`Msa3s02::configure`].
    pub const fn new(i2c: I2C) -> Self {
        Self {
            i2c,
            range: Range::G2,
        }
    }

    /// Gives the bus back.
    pub fn release(self) -> I2C {
        self.i2c
    }

    /// The range [`Msa3s02::read_mg`] scales with.
    pub const fn range(&self) -> Range {
        self.range
    }

    /// Soft reset: writes 0x24 (bits 5 and 2) to register 0x00 (p.19, p.20), then waits
    /// [`SOFT_RESET_WAIT_MS`]. Every register returns to its reset value: ±2 g, 1000 Hz,
    /// **suspend** mode, interrupts off and unmapped, INT1 push-pull active low, non-latched
    /// (p.19). [`Msa3s02::configure`] starts the measurement.
    ///
    /// The datasheet does not say whether the sensor acknowledges the write that resets it;
    /// a bus error from this call may only mean it did not, so check with
    /// [`Msa3s02::verify_part_id`] afterwards.
    pub async fn soft_reset(&mut self, delay: &mut impl DelayNs) -> Result<(), Error<I2C::Error>> {
        self.range = Range::G2;
        let written = self.write(regs::SOFT_RESET, regs::SOFT_RESET_VALUE).await;
        delay.delay_ms(SOFT_RESET_WAIT_MS).await;
        written
    }

    /// Reads register 0x01 (PARTID, p.20).
    pub async fn part_id(&mut self) -> Result<u8, Error<I2C::Error>> {
        self.read_register(regs::PART_ID).await
    }

    /// Reads register 0x01 and checks it is [`PART_ID`].
    pub async fn verify_part_id(&mut self) -> Result<(), Error<I2C::Error>> {
        match self.part_id().await? {
            PART_ID => Ok(()),
            found => Err(Error::PartId { found }),
        }
    }

    /// Writes the range (0x0F), the rate with all axes enabled (0x10) and the power mode
    /// (0x11, low-power bandwidth left at its reset value). Into normal mode, 0x11 goes first:
    /// `[INFERENCE]` §4.2 p.9 says the only supported operation in suspend mode is reading
    /// registers, so the other writes wait until the sensor is out of it. Into suspend mode,
    /// 0x11 goes last. The first sample follows after the wake-up time ([`crate::WAKE_UP_MS`])
    /// and one sample period.
    pub async fn configure(&mut self, config: Config) -> Result<(), Error<I2C::Error>> {
        let power = (config.power.bits() << 6) | regs::LOW_POWER_BW_RESET;
        if config.power == PowerMode::Normal {
            self.write(regs::POWER_MODE, power).await?;
        }
        self.write(regs::RANGE, config.range.bits()).await?;
        self.range = config.range;
        self.write(regs::ODR, config.odr.bits()).await?;
        if config.power == PowerMode::Suspend {
            self.write(regs::POWER_MODE, power).await?;
        }
        Ok(())
    }

    /// Reads the six sample registers (0x02..=0x07) in one read and returns X, Y, Z as 12-bit
    /// two's complement, sign-extended and right-aligned (-2048..=2047). Each axis is an LSB
    /// register (bits 3:0 of the sample in bits 7:4) then an MSB register (bits 11:4) (p.10
    /// §4.3, p.20). Axes: §8.2 p.32. The read clears the new-data status (p.10).
    pub async fn read_raw(&mut self) -> Result<[i16; 3], Error<I2C::Error>> {
        let mut b = [0u8; 6];
        self.i2c
            .write_read(ADDRESS, &[regs::ACC_X_LSB], &mut b)
            .await
            .map_err(Error::Bus)?;
        Ok([sample(b[0], b[1]), sample(b[2], b[3]), sample(b[4], b[5])])
    }

    /// [`Msa3s02::read_raw`] in mg at the configured range ([`Range::mg`]).
    pub async fn read_mg(&mut self) -> Result<[i32; 3], Error<I2C::Error>> {
        let range = self.range;
        Ok(self.read_raw().await?.map(|raw| range.mg(raw)))
    }

    /// Configures the active (slope) detector: duration (0x27) and threshold (0x28)
    /// (§4.5.5 p.13, p.25). Enable it with [`Msa3s02::enable_interrupts`].
    pub async fn set_active(&mut self, config: ActiveConfig) -> Result<(), Error<I2C::Error>> {
        self.write(regs::ACTIVE_DUR, config.duration.bits()).await?;
        self.write(regs::ACTIVE_TH, config.threshold).await
    }

    /// Enables exactly `sources` (registers 0x16 and 0x17, p.23); the others are disabled. The
    /// active interrupt is enabled on `active_axes` (ignored without [`Interrupts::ACTIVE`];
    /// no axis disables it).
    pub async fn enable_interrupts(
        &mut self,
        sources: Interrupts,
        active_axes: Axes,
    ) -> Result<(), Error<I2C::Error>> {
        let active = if sources.contains(Interrupts::ACTIVE) {
            active_axes.active_enable()
        } else {
            0
        };
        self.write(regs::INT_SET_0, sources.int_set_0() | active)
            .await?;
        self.write(regs::INT_SET_1, sources.int_set_1()).await
    }

    /// Maps exactly `sources` to INT1 (registers 0x19 and 0x1A, §4.5.2 p.12, pp.23–24); the
    /// pin is the OR of the mapped sources.
    pub async fn map_int1(&mut self, sources: Interrupts) -> Result<(), Error<I2C::Error>> {
        self.write(regs::INT_MAP_0, sources.int_map_0()).await?;
        self.write(regs::INT_MAP_1, sources.int_map_1()).await
    }

    /// Sets INT1's active level and output stage (register 0x20, §4.5.3 pp.12–13, p.24).
    pub async fn set_int1_pin(
        &mut self,
        level: Int1Level,
        output: Int1Output,
    ) -> Result<(), Error<I2C::Error>> {
        let lvl = match level {
            Int1Level::ActiveLow => 0,
            Int1Level::ActiveHigh => 1,
        };
        let od = match output {
            Int1Output::PushPull => 0,
            Int1Output::OpenDrain => 1 << 1,
        };
        self.write(regs::INT_CONFIG, od | lvl).await
    }

    /// Sets when interrupts clear (register 0x21 LATCH_INT, p.24), without clearing latched
    /// ones.
    pub async fn set_latch(&mut self, mode: LatchMode) -> Result<(), Error<I2C::Error>> {
        self.write(regs::INT_LATCH, mode.bits()).await
    }

    /// Clears every latched interrupt: reads register 0x21 and writes it back with RESET_INT
    /// (bit 7) set, keeping the latch mode (p.24). A condition that still holds raises its
    /// interrupt again at the next sample (p.12).
    pub async fn reset_latched(&mut self) -> Result<(), Error<I2C::Error>> {
        let latch = self.read_register(regs::INT_LATCH).await? & regs::LATCH_INT_MASK;
        self.write(regs::INT_LATCH, regs::RESET_INT | latch).await
    }

    /// The interrupt status: registers 0x09 and 0x0A in one read (pp.20–21). Reading 0x0A
    /// clears the new-data status (p.10).
    pub async fn int_status(&mut self) -> Result<Interrupts, Error<I2C::Error>> {
        let mut b = [0u8; 2];
        self.i2c
            .write_read(ADDRESS, &[regs::MOTION_INT], &mut b)
            .await
            .map_err(Error::Bus)?;
        Ok(Interrupts::from_status(b[0], b[1]))
    }

    /// Which axis raised the active interrupt first, and the slope's sign (register 0x0B,
    /// p.21).
    pub async fn active_source(&mut self) -> Result<ActiveSource, Error<I2C::Error>> {
        Ok(ActiveSource::from_register(
            self.read_register(regs::TAP_ACTIVE_STATUS).await?,
        ))
    }

    /// Reads one register: for diagnostics, e.g. to log what the sensor holds.
    pub async fn read_register(&mut self, reg: u8) -> Result<u8, Error<I2C::Error>> {
        let mut value = [0u8];
        self.i2c
            .write_read(ADDRESS, &[reg], &mut value)
            .await
            .map_err(Error::Bus)?;
        Ok(value[0])
    }

    /// Writes one register, unchecked: for settings the driver does not model (tap, freefall
    /// and orientation thresholds, offsets, axis swap). A write to 0x0F makes
    /// [`Msa3s02::read_mg`]'s scale wrong until the next [`Msa3s02::configure`].
    pub async fn write_register(&mut self, reg: u8, value: u8) -> Result<(), Error<I2C::Error>> {
        self.write(reg, value).await
    }

    async fn write(&mut self, reg: u8, value: u8) -> Result<(), Error<I2C::Error>> {
        self.i2c
            .write(ADDRESS, &[reg, value])
            .await
            .map_err(Error::Bus)
    }
}

/// One axis from its LSB register (sample bits 3:0 in bits 7:4) and MSB register (bits 11:4):
/// the 16-bit word holds the sample left-aligned, the arithmetic shift sign-extends it.
const fn sample(lsb: u8, msb: u8) -> i16 {
    i16::from_le_bytes([lsb, msb]) >> 4
}
