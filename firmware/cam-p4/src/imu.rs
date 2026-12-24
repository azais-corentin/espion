//! The MSA3S02 accelerometer (U12) on I²C controller A, GPIO3 (SDA) / GPIO4 (SCL), with INT1
//! on GPIO51 (`docs/hardware/firmware-rules.md` FW-19, FW-20; `docs/hardware/imu.md`).
//!
//! Checks: FW-20's bus recovery and soft reset, the part ID, INT1's wiring (new-data pulses
//! counted on GPIO51, no human needed), gravity. Then [`watch`] keeps the active (slope)
//! interrupt on INT1, logs and counts every event (a tap on the board) and keeps the gravity vector
//! for the status line and the host ([`state`]).

use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use embassy_futures::select::{Either, select};
use embassy_time::{Delay, Duration, Instant, Timer, with_timeout};
use esp_hal::Async;
use esp_hal::gpio::{Input, InputConfig, Pull};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::peripherals::{GPIO3, GPIO4, GPIO51, I2C0};
use esp_hal::time::Rate;
use espion_proto::cam::ImuState;
use msa3s02::{
    ActiveConfig, ActiveDuration, Axes, Config, Interrupts, LatchMode, Msa3s02, Odr, PowerMode,
    Range, WAKE_UP_MS,
};

use crate::report::Verdict;
use crate::{board, check, event};

/// Bus clock: the MSA3S02's and the I²C Fast-mode maximum.
const BUS_KHZ: u32 = 400;
/// Output data rate of the checks.
const ODR: Odr = Odr::Hz125;
const PERIOD: Duration = Duration::from_micros(1_000_000_000 / ODR.millihertz() as u64);
/// How long INT1's new-data pulses are counted.
const INT1_WINDOW: Duration = Duration::from_millis(100);
/// Gravity: samples averaged, one per ODR period.
const GRAVITY_SAMPLES: i32 = 8;
/// |g| accepted, in mg: 1 g ± 15 % (a first bound; the datasheet's zero-g offset and
/// sensitivity tolerances are tighter).
const G_MIN_MG: u64 = 850;
const G_MAX_MG: u64 = 1150;
/// Active (slope) threshold for the tap events, in mg.
const ACTIVE_MG: u32 = 250;
/// Each second's sample moves the gravity vector by this part of the difference.
const GRAVITY_FILTER: i32 = 4;

/// The gravity vector, low-passed, in µg (sensor axes, datasheet p.32: at rest it points up). All 0
/// until the sensor has answered.
static GRAVITY: [AtomicI32; 3] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];
/// Active events since boot.
static BUMPS: AtomicU32 = AtomicU32::new(0);

/// The gravity vector, in mg (sensor axes).
pub fn gravity() -> [i32; 3] {
    ug().map(|g| g / 1000)
}

fn ug() -> [i32; 3] {
    GRAVITY.each_ref().map(|g| g.load(Ordering::Relaxed))
}

/// What the host is told; `None` without an answer from the sensor.
pub fn state() -> Option<ImuState> {
    let up = ug();
    (up != [0; 3]).then(|| ImuState {
        gravity_ug: down(up),
        bumps: BUMPS.load(Ordering::Relaxed),
    })
}

/// Down in the camera's axes (x right in the picture, y down it, z out of the lens), from the sensor's
/// reading at rest, which points up. The module sits turned by 180° about the lens axis against U12
/// (`docs/hardware/imu.md`, Axes).
const fn down([x, y, z]: [i32; 3]) -> [i32; 3] {
    [x, y, -z]
}

// Lens up: down is behind the camera. On its side, the picture's right edge up: down is to the left.
const _: () = {
    assert!(matches!(down([0, 0, 1000]), [0, 0, -1000]));
    assert!(matches!(down([-1000, 0, 0]), [-1000, 0, 0]));
};

type Imu = Msa3s02<I2c<'static, Async>>;

/// Runs the IMU checks and spawns [`watch`] when the sensor answers.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
pub async fn start(
    spawner: embassy_executor::Spawner,
    i2c0: I2C0<'static>,
    mut sda: GPIO3<'static>,
    mut scl: GPIO4<'static>,
    int1: GPIO51<'static>,
) {
    let free = board::i2c_recover(sda.reborrow(), scl.reborrow());
    let i2c = match I2c::new(
        i2c0,
        I2cConfig::default().with_frequency(Rate::from_khz(BUS_KHZ)),
    ) {
        Ok(i2c) => i2c.with_sda(sda).with_scl(scl).into_async(),
        Err(e) => {
            check!(
                Verdict::Fail,
                "imu.recovery",
                "IMU 1",
                "I2C set-up failed: {e:?}"
            );
            return;
        }
    };
    // esp-hal turns the pads' internal pull-ups on for I²C; R73/R74 are the pull-ups (FW-19).
    board::no_pull(3);
    board::no_pull(4);
    let mut imu: Imu = Msa3s02::new(i2c);
    // The datasheet doesn't say whether the sensor acknowledges the write that resets it: the
    // part ID read after it is the check.
    let reset = imu.soft_reset(&mut Delay).await;
    check!(
        Verdict::of(free),
        "imu.recovery",
        "IMU 1",
        "9 SCL clocks + STOP: bus {}; soft reset write {}",
        if free { "free" } else { "held low" },
        if reset.is_ok() {
            "acknowledged"
        } else {
            "not acknowledged"
        }
    );

    match imu.part_id().await {
        Ok(id) => check!(
            Verdict::of(id == msa3s02::PART_ID),
            "imu.partid",
            "IMU 1, board 23",
            "PARTID {id:#04x} at {:#04x} ({:#04x} expected), {BUS_KHZ} kHz",
            msa3s02::ADDRESS,
            msa3s02::PART_ID
        ),
        Err(e) => {
            check!(
                Verdict::Fail,
                "imu.partid",
                "IMU 1, board 23",
                "no answer at {:#04x}: {e:?}",
                msa3s02::ADDRESS
            );
            return;
        }
    }

    let mut int1 = Input::new(int1, InputConfig::default().with_pull(Pull::None));
    if let Err(e) = int1_check(&mut imu, &mut int1).await {
        check!(
            Verdict::Fail,
            "imu.int1",
            "IMU 3",
            "sensor set-up failed: {e:?}"
        );
    }
    if let Err(e) = gravity_check(&mut imu).await {
        check!(Verdict::Fail, "imu.gravity", "IMU 4", "read failed: {e:?}");
    }
    match arm_active(&mut imu).await {
        Ok(()) => spawner.spawn(watch(imu, int1).unwrap()),
        Err(e) => check!(
            Verdict::Fail,
            "imu.tap",
            "IMU 3",
            "active interrupt set-up failed: {e:?}"
        ),
    }
}

/// New-data interrupt on INT1 as 250 µs pulses at [`ODR`], counted on GPIO51.
async fn int1_check(
    imu: &mut Imu,
    int1: &mut Input<'static>,
) -> Result<(), msa3s02::Error<esp_hal::i2c::master::Error>> {
    imu.configure(Config {
        range: Range::G2,
        odr: ODR,
        power: PowerMode::Normal,
    })
    .await?;
    Timer::after_millis(u64::from(WAKE_UP_MS) + 10).await;
    imu.set_latch(LatchMode::Temporary250us).await?;
    imu.enable_interrupts(Interrupts::NEW_DATA, Axes::NONE)
        .await?;
    imu.map_int1(Interrupts::NEW_DATA).await?;
    let start = Instant::now();
    let mut edges = 0u32;
    while start.elapsed() < INT1_WINDOW {
        let left = INT1_WINDOW - start.elapsed();
        if with_timeout(left, int1.wait_for_falling_edge())
            .await
            .is_ok()
        {
            edges += 1;
        }
    }
    imu.map_int1(Interrupts::NONE).await?;
    imu.enable_interrupts(Interrupts::NONE, Axes::NONE).await?;
    let expected = ODR.millihertz() * INT1_WINDOW.as_millis() as u32 / 1_000_000;
    check!(
        Verdict::of(edges * 5 >= expected * 4 && edges * 5 <= expected * 6),
        "imu.int1",
        "IMU 3",
        "{edges} new-data pulses on GPIO51 in {} ms ({expected} +-20 % expected at {} Hz)",
        INT1_WINDOW.as_millis(),
        ODR.millihertz() / 1000
    );
    Ok(())
}

/// The mean of [`GRAVITY_SAMPLES`] samples, in mg.
async fn mean_mg(imu: &mut Imu) -> Result<[i32; 3], msa3s02::Error<esp_hal::i2c::master::Error>> {
    let mut sum = [0i32; 3];
    for _ in 0..GRAVITY_SAMPLES {
        let s = imu.read_mg().await?;
        for (acc, v) in sum.iter_mut().zip(s) {
            *acc += v;
        }
        Timer::after(PERIOD).await;
    }
    Ok(sum.map(|s| s / GRAVITY_SAMPLES))
}

/// Gravity at rest: |g| within [`G_MIN_MG`]..[`G_MAX_MG`]. The axes are for a person to judge against
/// the picture (IMU check 4).
async fn gravity_check(imu: &mut Imu) -> Result<(), msa3s02::Error<esp_hal::i2c::master::Error>> {
    let [x, y, z] = mean_mg(imu).await?;
    let sq = |v: i32| u64::from(v.unsigned_abs()).pow(2);
    let g = (sq(x) + sq(y) + sq(z)).isqrt();
    check!(
        Verdict::of((G_MIN_MG..=G_MAX_MG).contains(&g)),
        "imu.gravity",
        "IMU 4",
        "x={x} y={y} z={z} mg, |g|={g} mg ({G_MIN_MG}..{G_MAX_MG} expected); down in the picture's axes: {:?}",
        down([x, y, z])
    );
    store([x, y, z].map(|v| v * 1000));
    Ok(())
}

fn store(g: [i32; 3]) {
    for (slot, v) in GRAVITY.iter().zip(g) {
        slot.store(v, Ordering::Relaxed);
    }
}

/// The active (slope) interrupt on INT1, all axes, held 50 ms per event.
async fn arm_active(imu: &mut Imu) -> Result<(), msa3s02::Error<esp_hal::i2c::master::Error>> {
    imu.set_active(ActiveConfig {
        threshold: Range::G2.active_threshold(ACTIVE_MG),
        duration: ActiveDuration::Ms1,
    })
    .await?;
    // The first sample after enabling is compared with 0, which gravity makes an event. INT1 is mapped,
    // and the event held, only after two more.
    imu.set_latch(LatchMode::Temporary250us).await?;
    imu.enable_interrupts(Interrupts::ACTIVE, Axes::ALL).await?;
    Timer::after(PERIOD * 3).await;
    imu.set_latch(LatchMode::Temporary50ms).await?;
    imu.map_int1(Interrupts::ACTIVE).await?;
    check!(
        Verdict::Info,
        "imu.tap",
        "IMU 3",
        "active interrupt on INT1 above {ACTIVE_MG} mg: tap the board, each tap logs EVENT imu.active"
    );
    Ok(())
}

/// Logs and counts every active event on INT1 and follows the gravity vector once a second.
#[embassy_executor::task]
async fn watch(mut imu: Imu, mut int1: Input<'static>) -> ! {
    loop {
        match select(int1.wait_for_falling_edge(), Timer::after_secs(1)).await {
            Either::First(()) => {
                BUMPS.fetch_add(1, Ordering::Relaxed);
                match imu.active_source().await {
                    Ok(src) => event!(
                        "imu.active",
                        "first axis x={} y={} z={}, {}",
                        src.axes.contains(Axes::X),
                        src.axes.contains(Axes::Y),
                        src.axes.contains(Axes::Z),
                        if src.negative { "negative" } else { "positive" }
                    ),
                    Err(e) => event!("imu.active", "source not read: {e:?}"),
                }
            }
            Either::Second(()) => {
                if let Ok(new) = imu.read_mg().await {
                    let mut g = ug();
                    for (g, new) in g.iter_mut().zip(new) {
                        *g += (new * 1000 - *g) / GRAVITY_FILTER;
                    }
                    store(g);
                }
            }
        }
    }
}
