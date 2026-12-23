//! The chip and its memory: revision, reset reason, MAC, the eFuses FW-2 forbids burning, and
//! the PSRAM test.

use core::net::Ipv6Addr;

use esp_hal::efuse::{self, EfuseField};
use esp_hal::peripherals::PSRAM;
use esp_hal::psram::{Psram, PsramConfig, PsramTimingParams};
use esp_hal::time::Instant;
use static_cell::StaticCell;

use crate::check;
use crate::report::Verdict;

/// The PSRAM the module carries (ESP32-P4NRW32X: 32 MB).
const PSRAM_BYTES: usize = 32 * 1024 * 1024;

/// The eFuses that must stay 0 (`docs/hardware/firmware-rules.md` FW-2), with their names.
const FW2_FUSES: [(&str, EfuseField); 7] = [
    ("USB_PHY_SEL", efuse::USB_PHY_SEL),
    ("DIS_USB_JTAG", efuse::DIS_USB_JTAG),
    ("JTAG_SEL_ENABLE", efuse::JTAG_SEL_ENABLE),
    ("DIS_DOWNLOAD_MODE", efuse::DIS_DOWNLOAD_MODE),
    ("DIS_FORCE_DOWNLOAD", efuse::DIS_FORCE_DOWNLOAD),
    (
        "DIS_USB_SERIAL_JTAG_DOWNLOAD_MODE",
        efuse::DIS_USB_SERIAL_JTAG_DOWNLOAD_MODE,
    ),
    ("PXA0_TIEH_SEL_0", efuse::PXA0_TIEH_SEL_0),
];

/// The board's MAC (factory eFuse, unique per chip).
pub fn mac() -> [u8; 6] {
    let mut mac = [0; 6];
    mac.copy_from_slice(efuse::base_mac_address().as_bytes());
    mac
}

/// Why the chip last restarted, for people. A reset over USB leaves no reason esp-hal knows.
pub fn reset_text() -> &'static str {
    use esp_hal::rtc_cntl::SocResetReason as R;
    match esp_hal::system::reset_reason() {
        None => "unknown (USB)",
        Some(R::ChipPowerOn) => "power-on or RESET",
        Some(R::CoreSw | R::Cpu0Sw) => "software",
        Some(R::SysBrownOut) => "brown-out",
        Some(R::CoreUsbUart | R::CoreUsbJtag | R::Cpu0JtagCpu) => "USB",
        Some(R::CoreRtcWdt | R::SysRtcWdt | R::Cpu0RtcWdt) => "watchdog",
        Some(R::CoreMwdt0 | R::CoreMwdt1 | R::Cpu0Mwdt0 | R::Cpu0Mwdt1) => "timer watchdog",
        Some(_) => "other",
    }
}

/// Logs the chip checks: revision, reset reason, MAC and link-local address, FW-2 eFuses.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
pub fn report() {
    let rev = efuse::chip_revision();
    check!(
        Verdict::of(rev.major >= 3),
        "chip.rev",
        "MCU",
        "ESP32-P4 v{}.{} (v3.0 or later needed), CPU {} MHz",
        rev.major,
        rev.minor,
        esp_hal::clock::cpu_clock().as_mhz()
    );

    check!(
        Verdict::Info,
        "chip.reset",
        "MCU 4, 5",
        "reset reason {:?}",
        esp_hal::system::reset_reason()
    );

    let mac = mac();
    check!(
        Verdict::Info,
        "chip.mac",
        "-",
        "MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link-local {}",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        Ipv6Addr::from(espion_proto::cam::link_local(mac))
    );

    let mut burnt = 0;
    for (name, field) in FW2_FUSES {
        let value: u8 = efuse::read_field_le(field);
        if value != 0 {
            burnt += 1;
            log::error!("eFuse {name} = {value} (must stay 0, FW-2)");
        }
    }
    check!(
        Verdict::of(burnt == 0),
        "chip.efuse",
        "MCU",
        "{burnt} of {} FW-2 eFuses burnt",
        FW2_FUSES.len()
    );
}

/// The indices of the words the PSRAM test covers, of `len`.
fn tested(len: usize) -> impl Iterator<Item = usize> {
    let block = PSRAM_BLOCK / size_of::<u32>();
    (0..block).chain((block..len).step_by(block))
}

static PSRAM_DRIVER: StaticCell<Psram> = StaticCell::new();

/// The PSRAM test's block: all of the first one is tested (the low address and the data
/// lines), and one word in every later one (the high address lines).
const PSRAM_BLOCK: usize = 16 * 1024;

/// Brings PSRAM up (esp-hal's default 250 MHz bus, as the PoCs) and samples it before anything
/// uses it ([`PSRAM_BLOCK`]): each tested word written with its own address, then with its
/// inverse, written back and dropped from the cache before every read, so the reads come from
/// the chip. `None` when it is missing or a word is wrong.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
pub fn psram(psram: PSRAM<'static>) -> Option<&'static mut [u8]> {
    let config = PsramConfig {
        timing: PsramTimingParams::MHZ_250,
        ..PsramConfig::default()
    };
    let driver = PSRAM_DRIVER.init(Psram::new(psram, config));
    let (ptr, len) = driver.raw_parts();
    if len != PSRAM_BYTES {
        check!(
            Verdict::Fail,
            "chip.psram",
            "MCU",
            "{} MiB mapped at {:#010x}, {} MiB expected",
            len / (1024 * 1024),
            ptr as usize,
            PSRAM_BYTES / (1024 * 1024)
        );
        return None;
    }
    // SAFETY: esp-hal mapped `len` bytes at `ptr`, the mapping is 4-byte aligned, and nothing
    // else uses PSRAM yet.
    let words = unsafe { core::slice::from_raw_parts_mut(ptr.cast::<u32>(), len / 4) };
    let start = Instant::now();
    let mut bad = 0u32;
    let mut first_bad = None;
    for invert in [0, u32::MAX] {
        for i in tested(words.len()) {
            let w = &mut words[i];
            let addr = core::ptr::from_mut(w) as u32;
            // SAFETY: `w` is a valid, aligned word of the mapping.
            unsafe { core::ptr::write_volatile(w, addr ^ invert) };
        }
        // In 1 MiB steps: each call masks interrupts while it runs.
        for chunk in (0..len).step_by(1 << 20) {
            esp32p4_cache::writeback_invalidate(ptr as usize + chunk, (len - chunk).min(1 << 20));
        }
        for i in tested(words.len()) {
            let w = &words[i];
            let addr = core::ptr::from_ref(w) as u32;
            // SAFETY: as above.
            let got = unsafe { core::ptr::read_volatile(w) };
            if got != addr ^ invert {
                bad += 1;
                first_bad.get_or_insert((addr, got, addr ^ invert));
            }
        }
    }
    let ms = start.elapsed().as_millis();
    match first_bad {
        None => check!(
            Verdict::Pass,
            "chip.psram",
            "MCU",
            "{} MiB at {:#010x} sampled, 2 passes, 0 bad words, {ms} ms",
            len / (1024 * 1024),
            ptr as usize
        ),
        Some((addr, got, want)) => check!(
            Verdict::Fail,
            "chip.psram",
            "MCU",
            "{bad} bad words; first at {addr:#010x}: read {got:#010x}, wrote {want:#010x}"
        ),
    }
    // SAFETY: as above; the test is over and the caller takes the memory.
    (bad == 0).then(|| unsafe { core::slice::from_raw_parts_mut(ptr, len) })
}
