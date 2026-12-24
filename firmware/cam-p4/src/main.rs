//! espion-cam firmware. It boots into **bring-up mode**, the safe default mode: every pin in
//! its safe state, an automatic self-test of the board, every result logged over USB
//! Serial/JTAG and shown on D1, then a status line every [`STATUS_PERIOD`]. After the self-test
//! it serves the camera stream (`stream`), its frames started on the rig's common time (`sync`)
//! and lit by the LEDs when the host wants them (`leds`). Tracking mode will be entered from here later. An image that arrived over Ethernet runs on trial until the host confirms it
//! ([`update`], [`watchdog`]).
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
use embassy_futures::join::join4;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::clock::CpuClock;
use esp_hal::gpio::Io;
use esp_hal::rmt::Rmt;
use esp_hal::rtc_cntl::Rtc;
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp32p4_etm::Etm;

esp_bootloader_esp_idf::esp_app_desc!();

mod adc;
mod board;
mod boost;
mod camera;
mod chip;
mod cpu;
mod fault;
#[cfg(any(feature = "led-test", not(feature = "boost-test")))]
mod headroom;
mod imu;
mod keep;
#[cfg(feature = "led-test")]
mod led;
#[cfg(not(feature = "boost-test"))]
mod leds;
mod logs;
mod net;
mod panic;
mod peek;
mod phy;
mod power;
mod pps;
#[cfg(not(feature = "boost-test"))]
mod prefetch;
mod report;
mod ring;
#[cfg(not(feature = "boost-test"))]
mod stack;
mod status_led;
#[cfg(not(feature = "boost-test"))]
mod stream;
#[cfg(not(feature = "boost-test"))]
mod sync;
mod temp;
mod update;
mod watchdog;

/// How often the status line is logged.
const STATUS_PERIOD: Duration = Duration::from_secs(5);
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot: its future holds every check's"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let mut p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    #[cfg(not(feature = "boost-test"))]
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
    esp_rtos::start(timg0.timer0, p.FROM_CPU_INTR0);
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
    let rmt = match Rmt::new(p.RMT, Rate::from_mhz(status_led::RMT_MHZ)) {
        Ok(rmt) => Some(rmt),
        Err(e) => {
            log::error!("RMT at {} MHz: {e:?}", status_led::RMT_MHZ);
            None
        }
    };
    let (rmt_d1, rmt_xvs, rmt_bst) = match rmt {
        Some(rmt) => (Some(rmt.channel0), Some(rmt.channel1), Some(rmt.channel2)),
        None => (None, None, None),
    };
    if let Some(ch) = rmt_d1 {
        status_led::start(spawner, ch, p.GPIO13);
    }

    phy::reset(&mut safe.phy_rst_n, p.GPIO28.reborrow()).await;
    phy::check_mdio(p.GPIO31.reborrow(), p.GPIO52.reborrow());

    // The camera test's buffers, the echo service's, and the rest for the camera's user after the
    // checks.
    #[cfg_attr(
        all(feature = "boost-test", not(feature = "led-test")),
        allow(unused_variables)
    )]
    let (camera_psram, echo_psram, later_psram) = match chip::psram(p.PSRAM) {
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
        net::mgmt::start(spawner, emac.stack(), updater, chip::reset_text());
    }
    // SAFETY: the one `Etm`, at boot: nothing else changes `HP_SYS_CLKRST` now (core 1 is not
    // started), nor during the call to `time_strobe`, whose timer and channels nothing else uses.
    let etm = unsafe { Etm::new() };
    // SAFETY: as above.
    unsafe { camera::time_strobe(etm) };
    // Side by side: each mostly waits, on its own peripherals.
    let sense = async {
        let mut led_k = adc::LedKSense::new(p.ADC1, p.GPIO23, p.GPIO20);
        let zero = led_k.check_reference().await;
        led_k.check_idle(zero).await;
        adc::check_bst_en(p.ADC2).await;
        adc::LED_K.lock().await.replace(led_k);
        // After the ADCs: it shares their analog bus.
        temp::start().await;
    };
    let camera = async {
        if let Some(xvs_rmt) = rmt_xvs {
            camera::run(
                &mut safe.camera,
                camera::Resources {
                    i2c: p.I2C1,
                    vdma: p.VDMA_CH0,
                    strobe: p.GPIO12,
                    xvs_rmt,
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

    #[cfg(feature = "led-test")]
    if let Some(psram) = later_psram {
        led::install(safe.camera, psram, timg0.wdt).await;
    }
    #[cfg(feature = "boost-test")]
    if let (Some(emac), Some(ch)) = (emac.as_ref(), rmt_bst) {
        boost::start(spawner, emac.stack(), ch);
    }
    #[cfg(feature = "boost-test")]
    if let Some(pps) = pps {
        pps::count(spawner, pps);
    }
    #[cfg(not(feature = "boost-test"))]
    if let (Some(emac), Some(psram)) = (emac.as_ref(), later_psram) {
        // The stream's buffers stay aligned: they come first.
        let (psram, ptp) = psram.split_at_mut(psram.len() - sync::PSRAM_LEN);
        if let Some(pps) = pps {
            let boost = rmt_bst.and_then(boost::Boost::new);
            sync::start(spawner, emac.stack(), pps, etm, ptp, boost);
        }
        let res = stream::Resources {
            pins: safe.camera,
            psram,
            cpu: p.CPU_CTRL,
            vdma1: p.VDMA_CH1,
        };
        spawner.spawn(stream::start(spawner, emac.stack(), res).unwrap());
    }

    loop {
        Timer::after(STATUS_PERIOD).await;
        let k = match adc::LED_K.lock().await.as_mut() {
            Some(k) => k.read().await.led_k_mv,
            // The LEDs have it, or there is no ADC.
            None => leds_between_mv(),
        };
        let [gx, gy, gz] = imu::gravity();
        log::info!(
            "STATUS t={}s pwr={} chip={}C ledk={k}mV g=({gx},{gy},{gz})mg {} {} {} failed={}",
            Instant::now().as_secs(),
            if power::on_poe() { "PoE" } else { "USB" },
            // -99: the sensor does not work.
            temp::milli_celsius().map_or(-99, |t| t / 1000),
            BoostStatus,
            net::status(),
            clock_status(),
            report::any_failed(),
        );
    }
}

/// `LED_K` between the LEDs' pulses, mV.
fn leds_between_mv() -> u32 {
    #[cfg(feature = "boost-test")]
    return 0;
    #[cfg(not(feature = "boost-test"))]
    return leds::report().map_or(0, |r| r.between_mv);
}

/// The clock's fields of the status line.
fn clock_status() -> impl core::fmt::Display {
    #[cfg(feature = "boost-test")]
    return pps::status();
    #[cfg(not(feature = "boost-test"))]
    return sync::status();
}

/// The LEDs' fields of the status line, or the boost's in the `boost-test` build.
struct BoostStatus;

impl core::fmt::Display for BoostStatus {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        #[cfg(feature = "boost-test")]
        return write!(f, "{}", boost::status());
        #[cfg(not(feature = "boost-test"))]
        return write!(f, "{}", leds::Status);
    }
}
