//! espion-cam firmware. It boots into **bring-up mode**, the safe default mode: every pin in
//! its safe state, an automatic self-test of the board, every result logged over USB
//! Serial/JTAG and shown on D1, then a status line every [`STATUS_PERIOD`]. Tracking mode
//! will be entered from here later.
//!
//! Log lines: `CHECK <id> PASS|FAIL|SKIP|INFO …`, `EVENT …`, `SUMMARY …` and `STATUS …`
//! ([`report`]); `README.md` lists every check with the first-board checks it covers.

#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::Io;
use esp_hal::rmt::Rmt;
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;

esp_bootloader_esp_idf::esp_app_desc!();

mod adc;
mod board;
mod camera;
mod chip;
mod cpu;
mod imu;
mod net;
mod phy;
mod power;
mod pps;
mod report;
mod status_led;

/// How often the status line is logged.
const STATUS_PERIOD: Duration = Duration::from_secs(5);
/// Wait at boot before the first log line, for a host that has just reset the board to open
/// the USB port again.
const HOST_ATTACH_WAIT: Duration = Duration::from_secs(2);

#[allow(
    clippy::large_stack_frames,
    reason = "once at boot: its future holds every check's"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    let mut p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    let mut safe = board::hold_safe(board::SafePins {
        led_en: p.GPIO11,
        bst_en: p.GPIO53,
        phy_rst_n: p.GPIO22,
        cam_en: p.GPIO10,
        sccb_sda: p.GPIO8,
        sccb_scl: p.GPIO9,
        xvs: p.GPIO7,
    });

    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0, p.FROM_CPU_INTR0);

    // A host monitor resets the chip and USB enumerates again; what is logged before it
    // reads is lost. The pins are safe meanwhile, and the PHY stays in reset.
    Timer::after(HOST_ATTACH_WAIT).await;

    log::info!(
        "espion-cam bring-up, cam-p4 {} ({})",
        env!("CARGO_PKG_VERSION"),
        env!("CAM_P4_GIT"),
    );
    chip::report();

    let mut io = Io::new(p.IO_MUX);
    power::start(spawner, &mut io, p.GPIO2, safe.led_power);
    // One RMT for D1 (channel 0) and XVS (channel 1), blocking: XVS's loop needs it.
    let (rmt_d1, rmt_xvs) = match Rmt::new(p.RMT, Rate::from_mhz(status_led::RMT_MHZ)) {
        Ok(rmt) => (Some(rmt.channel0), Some(rmt.channel1)),
        Err(e) => {
            log::error!("RMT at {} MHz: {e:?}", status_led::RMT_MHZ);
            (None, None)
        }
    };
    if let Some(ch) = rmt_d1 {
        status_led::start(spawner, ch, p.GPIO13);
    }

    phy::reset(&mut safe.phy_rst_n, p.GPIO28.reborrow()).await;
    phy::check_mdio(p.GPIO31.reborrow(), p.GPIO52.reborrow());

    let psram = chip::psram(p.PSRAM);
    let mut led_k = adc::LedKSense::new(p.ADC1, p.GPIO23, p.GPIO20);
    let adc_zero = led_k.check_reference().await;
    led_k.check_idle(adc_zero).await;

    imu::start(spawner, p.I2C0, p.GPIO3, p.GPIO4, p.GPIO51).await;

    let emac = net::start(
        spawner,
        net::Pins {
            eth: p.ETH,
            ref_clk: p.GPIO50,
            rxd0: p.GPIO29,
            rxd1: p.GPIO30,
            crs_dv: p.GPIO28,
            txd0: p.GPIO34,
            txd1: p.GPIO35,
            tx_en: p.GPIO49,
            mdc: p.GPIO31,
            mdio: p.GPIO52,
        },
    )
    .await;
    pps::start(spawner, emac.as_ref(), p.GPIO32, p.GPIO33).await;

    if let Some(xvs_rmt) = rmt_xvs {
        camera::run(
            &mut safe.camera,
            camera::Resources {
                i2c: p.I2C1,
                vdma: p.VDMA_CH0,
                strobe: p.GPIO12,
                xvs_rmt,
                psram,
            },
        )
        .await;
    }

    report::summary();

    loop {
        Timer::after(STATUS_PERIOD).await;
        let k = led_k.read().await;
        let [gx, gy, gz] = imu::gravity();
        log::info!(
            "STATUS t={}s pwr={} ledk={}mV g=({gx},{gy},{gz})mg {} {} failed={}",
            Instant::now().as_secs(),
            if power::on_poe() { "PoE" } else { "USB" },
            k.led_k_mv,
            net::status(),
            pps::status(),
            report::any_failed(),
        );
    }
}
