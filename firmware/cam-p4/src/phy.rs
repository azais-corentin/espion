//! The IP101G PHY (U1): FW-11's reset pulse and a bit-banged MDIO read before the EMAC starts
//! (`docs/hardware/firmware-rules.md` FW-11 to FW-13, `docs/hardware/ethernet.md`).
//!
//! The bit-banged read needs no RMII clock: the EMAC's own MDIO runs only once the PHY's
//! 50 MHz REF_CLK drives the MAC. So a PHY that answers here but an EMAC that does not come up
//! points at REF_CLK, and a PHY that does not answer here points at the PHY, its supply or
//! its address straps.

use embassy_time::{Duration, Instant, Timer};
use esp_hal::delay::Delay;
use esp_hal::gpio::{DriveMode, Flex, Input, InputConfig, Level, Output, OutputConfig, Pull};
use esp_hal::peripherals::{GPIO28, GPIO31, GPIO52};

use crate::check;
use crate::report::Verdict;

/// The PHY's MDIO address (straps: LED0/PHYAD0 high through R1, LED3 low).
pub const ADDRESS: u8 = 1;
/// PHYIDR1 and PHYIDR2 of the IP101G (IP101G datasheet, registers 2 and 3; the Linux
/// `icplus` driver's `IP101G_PHY_ID` 0x02430c54).
pub const ID: (u16, u16) = (0x0243, 0x0c54);
/// `PHY_RST_N` low time: ≥ 10 ms with the 25 MHz crystal running (IP101G Table 15 p.59).
const RESET_LOW: Duration = Duration::from_millis(20);
/// Wait after the release before any MDIO or EMAC access: the 50 MHz clock output is ready at
/// most 10 ms after it (Tclk_MII_rdy, Table 15 p.59). It also covers the CRS_DV/FX_HEN strap's
/// 2.63 ms hold, during which GPIO28 has no pull.
const RESET_WAIT: Duration = Duration::from_millis(20);
/// Half an MDC period of the bit-banged bus: about 100 kHz, far below the 2.5 MHz of IEEE
/// 802.3 clause 22 and the IP101G's 3.33 MHz (Table 20 p.62).
const HALF_PERIOD_US: u32 = 5;

/// Clause 22 registers read here.
const BMCR: u8 = 0;
const BMSR: u8 = 1;
const PHYIDR1: u8 = 2;
const PHYIDR2: u8 = 3;

/// FW-11's reset: `PHY_RST_N` (already low since [`crate::board::hold_safe`]) held low for
/// [`RESET_LOW`], driven high (and kept driven), then [`RESET_WAIT`]. GPIO28 (CRS_DV, the
/// FX_HEN strap) is an input with no pull across the release.
pub async fn reset(phy_rst_n: &mut Output<'static>, gpio28: GPIO28<'_>) {
    let _crs_dv = Input::new(gpio28, InputConfig::default().with_pull(Pull::None));
    phy_rst_n.set_low();
    Timer::after(RESET_LOW).await;
    phy_rst_n.set_high();
    let released = Instant::now();
    Timer::after(RESET_WAIT).await;
    check!(
        Verdict::Pass,
        "eth.phy_reset",
        "eth 5",
        "PHY_RST_N low {} ms, released, {} ms before MDIO; GPIO28 unpulled",
        RESET_LOW.as_millis(),
        released.elapsed().as_millis()
    );
}

/// Bit-banged clause 22 MDIO master on the board's MDC (GPIO31) and MDIO (GPIO52, R14 pull-up)
/// pins, for use before the EMAC takes them.
struct BitBang<'d> {
    mdc: Output<'d>,
    mdio: Flex<'d>,
    delay: Delay,
}

impl<'d> BitBang<'d> {
    fn new(mdc: GPIO31<'d>, mdio: GPIO52<'d>) -> Self {
        let mdc = Output::new(mdc, Level::Low, OutputConfig::default());
        let mut mdio = Flex::new(mdio);
        mdio.apply_output_config(
            &OutputConfig::default()
                .with_drive_mode(DriveMode::OpenDrain)
                .with_pull(Pull::None),
        );
        mdio.set_level(Level::High);
        mdio.set_input_enable(true);
        mdio.set_output_enable(true);
        Self {
            mdc,
            mdio,
            delay: Delay::new(),
        }
    }

    fn send_bit(&mut self, bit: bool) {
        self.mdio.set_level(Level::from(bit));
        self.delay.delay_micros(HALF_PERIOD_US);
        self.mdc.set_high();
        self.delay.delay_micros(HALF_PERIOD_US);
        self.mdc.set_low();
    }

    /// One clock; the PHY drives MDIO after the rising edge and the bit is read after the
    /// falling one (as Linux `mdio-bitbang`).
    fn get_bit(&mut self) -> bool {
        self.delay.delay_micros(HALF_PERIOD_US);
        self.mdc.set_high();
        self.delay.delay_micros(HALF_PERIOD_US);
        self.mdc.set_low();
        self.mdio.is_high()
    }

    /// Reads register `reg` of the PHY at `addr`; `None` when no PHY drives the turnaround
    /// bit low.
    fn read(&mut self, addr: u8, reg: u8) -> Option<u16> {
        for _ in 0..32 {
            self.send_bit(true);
        }
        // Start 01, read 10, then the address and the register, MSB first.
        for bit in [false, true, true, false] {
            self.send_bit(bit);
        }
        for i in (0..5).rev() {
            self.send_bit(addr & (1 << i) != 0);
        }
        for i in (0..5).rev() {
            self.send_bit(reg & (1 << i) != 0);
        }
        self.mdio.set_level(Level::High);
        if self.get_bit() {
            for _ in 0..32 {
                self.get_bit();
            }
            return None;
        }
        let mut value = 0u16;
        for _ in 0..16 {
            value = (value << 1) | u16::from(self.get_bit());
        }
        self.get_bit();
        Some(value)
    }
}

/// Reads the PHY's ID at [`ADDRESS`] over bit-banged MDIO; if it does not answer there,
/// scans every address and logs who does.
pub fn check_mdio(mdc: GPIO31<'_>, mdio: GPIO52<'_>) {
    let mut bus = BitBang::new(mdc, mdio);
    let id = (bus.read(ADDRESS, PHYIDR1), bus.read(ADDRESS, PHYIDR2));
    match id {
        (Some(id1), Some(id2)) if (id1, id2) == ID => {
            let bmcr = bus.read(ADDRESS, BMCR).unwrap_or(0xffff);
            let bmsr = bus.read(ADDRESS, BMSR).unwrap_or(0xffff);
            check!(
                Verdict::Pass,
                "eth.mdio_id",
                "eth 4, board 21",
                "IP101G at address {ADDRESS}: ID {id1:04x}:{id2:04x}, BMCR {bmcr:04x}, BMSR {bmsr:04x} (bit-banged MDIO, no REF_CLK needed)"
            );
        }
        _ => {
            check!(
                Verdict::Fail,
                "eth.mdio_id",
                "eth 4, board 21",
                "address {ADDRESS}: ID {:04x?}:{:04x?}, {:04x}:{:04x} expected",
                id.0,
                id.1,
                ID.0,
                ID.1
            );
            let mut found = 0;
            for addr in 0..32 {
                if let Some(id1) = bus.read(addr, PHYIDR1) {
                    let id2 = bus.read(addr, PHYIDR2).unwrap_or(0xffff);
                    log::error!("mdio scan: address {addr} answers, ID {id1:04x}:{id2:04x}");
                    found += 1;
                }
            }
            log::error!("mdio scan: {found} of 32 addresses answer");
        }
    }
}
