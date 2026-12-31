//! espion-cam firmware. It boots into **bring-up mode**, the safe default mode: every pin in
//! its safe state, an automatic self-test of the board, every result logged over USB
//! Serial/JTAG and shown on D1, then a status line every [`STATUS_PERIOD`]. An image that arrived
//! over Ethernet runs on trial until the host confirms it ([`update`], [`watchdog`]).
//!
//! Two images start alike and differ in what they do after the self-test:
//! - [`product`] (`src/bin/cam-p4.rs`) serves the camera stream (`stream`), its frames started on
//!   the rig's common time (`sync`) and lit by the LEDs when the host wants them (`leds`);
//! - [`boost_test`] (`src/bin/boost-test.rs`) lets the host drive the boost, for the first-board
//!   checks of its supply. It suspends FW-6 for `BST_EN`: never an image for the field.
//!
//! Log lines: `CHECK <id> PASS|FAIL|SKIP|INFO …`, `EVENT …`, `SUMMARY …` and `STATUS …`
//! ([`report`]); `README.md` lists every check with the first-board checks it covers.

#![no_std]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use core::fmt::Display;

use embassy_executor::Spawner;
use embassy_futures::join::join4;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::Blocking;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::Io;
use esp_hal::peripherals::{CPU_CTRL, FROM_CPU_INTR2, I2C1, VDMA_CH0, VDMA_CH1};
use esp_hal::rmt::{Rmt, RmtConfig};
use esp_hal::rtc_cntl::Rtc;
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp32p4_etm::Etm;
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

mod adc;
mod board;
mod boost;
mod camera;
mod chip;
mod cpu;
mod fault;
mod imu;
mod keep;
mod leds;
mod logs;
mod net;
mod panic;
mod peek;
mod phy;
mod power;
mod pps;
mod prefetch;
mod quiet;
mod report;
mod stack;
mod status_led;
mod stream;
mod sync;
mod temp;
mod update;
mod watchdog;

/// How often the status line is logged.
const STATUS_PERIOD: Duration = Duration::from_secs(5);

/// What runs after the self-test.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Image {
    Product,
    BoostTest,
}

/// The board after its self-test, for the image's own services.
struct Board {
    camera: board::CameraOff,
    /// PSRAM the checks and the echo service leave.
    psram: Option<&'static mut [u8]>,
    emac: Option<net::EmacUp>,
    pps: Option<pps::Pps>,
    etm: Etm,
    boost: Option<boost::Boost>,
    cpu: CPU_CTRL<'static>,
    core1_irq: FROM_CPU_INTR2<'static>,
    i2c1: I2C1<'static>,
    vdma0: VDMA_CH0<'static>,
    vdma1: VDMA_CH1<'static>,
}

/// The product.
#[allow(
    clippy::large_stack_frames,
    reason = "its future lives in the executor's static task storage; the lint adds up its locals"
)]
pub async fn product(spawner: Spawner) -> ! {
    let b = boot(spawner, Image::Product).await;
    if let (Some(emac), Some(psram)) = (b.emac.as_ref(), b.psram) {
        // The stream's buffers stay aligned: they come first.
        let (psram, ptp) = psram.split_at_mut(psram.len() - sync::PSRAM_LEN);
        if let Some(pps) = b.pps {
            sync::start(spawner, emac.stack(), pps, b.etm, ptp, b.boost);
        }
        let res = stream::Resources {
            pins: b.camera,
            psram,
            cpu: b.cpu,
            core1_irq: b.core1_irq,
            i2c1: b.i2c1,
            vdma0: b.vdma0,
            vdma1: b.vdma1,
        };
        spawner.spawn(stream::start(spawner, emac.stack(), res).unwrap());
    }
    // The LEDs have the ADC while they are on: `LED_K` is then what they measure between pulses.
    let between_mv = || leds::report().map_or(0, |r| r.between_mv);
    status(between_mv, || leds::Status, sync::status).await
}

/// The boost under host control ([`boost::test`]).
#[allow(
    clippy::large_stack_frames,
    reason = "its future lives in the executor's static task storage; the lint adds up its locals"
)]
pub async fn boost_test(spawner: Spawner) -> ! {
    let b = boot(spawner, Image::BoostTest).await;
    if let (Some(emac), Some(boost)) = (b.emac.as_ref(), b.boost) {
        boost::test::start(spawner, emac.stack(), boost);
    }
    status(|| 0, boost::status, || "").await
}

/// Starts the board and tests it.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot: its future holds every check's"
)]
async fn boot(spawner: Spawner, image: Image) -> Board {
    let mut p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    stack::paint();
    let mut safe = board::hold_safe(board::SafePins {
        led_en: p.GPIO11,
        bst_en: p.GPIO53,
        phy_rst_n: p.GPIO22,
        cam_en: p.GPIO10,
        sccb_sda: p.GPIO8,
        sccb_scl: p.GPIO9,
        xvs: p.GPIO7,
    });
    let mut rwdt = Rtc::new(p.RTC_TIMER).rwdt;
    watchdog::start(&mut rwdt);
    let kept = keep::boot(esp_hal::system::reset_reason(), &update::build());
    logs::init();

    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0);
    watchdog::feed(spawner, rwdt);
    logs::start_usb(spawner);

    log::info!(
        "espion-cam bring-up, cam-p4 {} ({})",
        env!("CARGO_PKG_VERSION"),
        env!("CAM_P4_GIT"),
    );
    if kept.crashed {
        event!(
            "chip.crash",
            "the previous run ended in a crash; its report is kept for the host"
        );
    }
    let updater = update::Updater::boot(p.FLASH, &kept);
    fault::at_boot();
    chip::report();

    let mut io = Io::new(p.IO_MUX);
    power::start(spawner, &mut io, p.GPIO2, safe.led_power);
    // One RMT for D1 (channel 0), the boot check's XVS (channel 1) and `BST_EN` (channel 2);
    // blocking: the loops need it.
    static RMT: StaticCell<Rmt<'static, Blocking>> = StaticCell::new();
    let clock = RmtConfig::default().with_frequency(Rate::from_mhz(status_led::RMT_MHZ));
    let rmt = match Rmt::new(p.RMT, clock) {
        Ok(rmt) => Some(&*RMT.init(rmt)),
        Err(e) => {
            log::error!("RMT at {} MHz: {e:?}", status_led::RMT_MHZ);
            None
        }
    };
    if let Some(rmt) = rmt {
        status_led::start(spawner, rmt, p.RMT_CH0, p.GPIO13);
    }

    phy::reset(&mut safe.phy_rst_n, p.GPIO28.reborrow()).await;
    phy::check_mdio(p.GPIO31.reborrow(), p.GPIO52.reborrow());

    // The camera test's buffers, the echo service's, and the rest for the camera's user after the
    // checks.
    let (camera_psram, echo_psram, psram) = match chip::psram(p.PSRAM) {
        Some(p) => {
            let (camera, rest) = p.split_at_mut(camera::PSRAM_LEN);
            let (echo, later) = rest.split_at_mut(net::ECHO_PSRAM_LEN);
            (Some(camera), Some(echo), Some(later))
        }
        None => (None, None, None),
    };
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
        echo_psram,
    )
    .await;
    // Before the checks: an image whose checks hang can still be replaced.
    if let Some(emac) = emac.as_ref()
        && !fault::is_mute()
    {
        net::mgmt::start(spawner, emac.stack(), updater, chip::reset_text(), image);
    }
    // SAFETY: the one `Etm`, at boot: nothing else changes `HP_SYS_CLKRST` now (core 1 is not
    // started), nor during the call to `time_strobe`, whose timer and channels nothing else uses.
    let etm = unsafe { Etm::new() };
    // SAFETY: as above.
    unsafe { camera::time_strobe(etm) };
    // Side by side: each mostly waits, on its own peripherals.
    let sense = async {
        match adc::LedKSense::new(p.ADC1, p.GPIO23, p.GPIO20) {
            Ok(mut led_k) => {
                let zero = led_k.check_reference().await;
                led_k.check_idle(zero).await;
                adc::LED_K.lock().await.replace(led_k);
            }
            Err(e) => check!(
                report::Verdict::Fail,
                "adc.reference",
                "board 11 (ADC path)",
                "ADC1: {e}; LED_K is not read, so the LEDs stay off"
            ),
        }
        adc::check_bst_en(p.ADC2).await;
        // After the ADCs: it shares their analog bus.
        temp::start().await;
    };
    let camera = async {
        if let Some(rmt) = rmt {
            camera::run(
                &mut safe.camera,
                camera::Resources {
                    i2c: p.I2C1.reborrow(),
                    vdma: p.VDMA_CH0.reborrow(),
                    strobe: p.GPIO12,
                    xvs_rmt: (rmt, p.RMT_CH1),
                    psram: camera_psram,
                },
            )
            .await;
        }
    };
    let ((), (), pps, ()) = join4(
        sense,
        imu::start(spawner, p.I2C0, p.GPIO3, p.GPIO4, p.GPIO51),
        pps::start(etm, emac.as_ref(), p.GPIO32, p.GPIO33),
        camera,
    )
    .await;

    power::check_stable();
    report::finish();
    fault::start(spawner);

    Board {
        camera: safe.camera,
        psram,
        emac,
        pps,
        etm,
        boost: rmt.and_then(|rmt| boost::Boost::new(rmt, p.RMT_CH2)),
        cpu: p.CPU_CTRL,
        core1_irq: p.FROM_CPU_INTR2,
        i2c1: p.I2C1,
        vdma0: p.VDMA_CH0,
        vdma1: p.VDMA_CH1,
    }
}

/// The status line, for ever. `led_k_mv`: `LED_K` while the ADC is lent out.
async fn status<L: Display, C: Display>(
    led_k_mv: impl Fn() -> u32,
    lamp: impl Fn() -> L,
    clock: impl Fn() -> C,
) -> ! {
    loop {
        Timer::after(STATUS_PERIOD).await;
        let k = match adc::LED_K.lock().await.as_mut() {
            Some(k) => k.read().await.led_k_mv,
            None => led_k_mv(),
        };
        let [gx, gy, gz] = imu::gravity();
        log::info!(
            "STATUS t={}s pwr={} chip={}C ledk={k}mV g=({gx},{gy},{gz})mg {} {} {} failed={}",
            Instant::now().as_secs(),
            if power::on_poe() { "PoE" } else { "USB" },
            // -99: the sensor does not work.
            temp::milli_celsius().map_or(-99, |t| t / 1000),
            lamp(),
            net::status(),
            clock(),
            report::any_failed(),
        );
    }
}
