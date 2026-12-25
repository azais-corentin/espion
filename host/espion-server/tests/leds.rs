//! The real boards' IR LEDs with their frames. It stops at once when a chip reaches 52 °C
//! (`ESPION_STOP`: another limit), or a board stops telling its temperature.
//!
//! `cargo test -p espion-server --release --test leds -- --ignored --nocapture`
//! (`ESPION_SECS`: how long they are lit, 10 s if not set; `ESPION_BOARD`: only the board whose
//! address ends so, e.g. `7874`; `ESPION_LINES`: a fixed exposure instead of the automatic one;
//! `ESPION_PICTURES`: a directory for each board's last picture)

use std::time::{Duration, Instant};

use espion_calib::Rig;
use espion_proto::cam::{CameraSettings, DARK_EVERY, LedStatus, Op};
use espion_server::{
    link::find,
    pipeline::{Config, Pipeline, TrackedFrame},
    session::{Pictures, Session},
};

/// Steps for `time`. `false`, with the LEDs off, if a board got too hot or fell silent.
fn run(session: &mut Session, time: Duration, mut each: impl FnMut(&Session)) -> bool {
    let stop = std::env::var("ESPION_STOP").map_or(52.0, |s| s.parse().expect("°C"));
    let mut out: Vec<TrackedFrame> = Vec::new();
    let start = Instant::now();
    let mut stopped = Vec::new();
    let mut heard = vec![(0, start); session.pipeline().boards().len()];
    while start.elapsed() < time {
        session.step(&mut out).unwrap();
        out.clear();
        heard.resize(session.pipeline().boards().len(), (0, Instant::now()));
        for (b, h) in session.pipeline().boards().iter().zip(&mut heard) {
            let Some(s) = b.state else { continue };
            if s.uptime_us != h.0 {
                *h = (s.uptime_us, Instant::now());
            }
            let t = s.chip_temp_mc.expect("a temperature");
            if let Some(LedStatus::Stopped(why)) = s.leds.map(|l| l.status)
                && !stopped.contains(&b.mac)
            {
                eprintln!("{}: its LEDs stopped: {why:?}", b.mac);
                stopped.push(b.mac);
            }
            if f64::from(t) >= stop * 1000.0 || h.1.elapsed() > Duration::from_secs(2) {
                eprintln!(
                    "{}: {t} m°C, heard {:?} ago: stopping",
                    b.mac,
                    h.1.elapsed()
                );
                session.set_leds(false);
                return false;
            }
        }
        each(session);
    }
    true
}

#[test]
#[ignore = "lights the LEDs of the camera boards on the network"]
fn the_real_boards_light_their_frames() {
    let var = |k: &str| std::env::var(k).ok();
    let mut boards = find::discover().unwrap();
    if let Some(b) = var("ESPION_BOARD") {
        boards.retain(|a| a.ip().to_string().ends_with(&b));
    }
    assert!(!boards.is_empty(), "no board answered");
    let secs = var("ESPION_SECS").map_or(10.0, |s| s.parse().expect("seconds"));
    let pipeline = Pipeline::new(Config::default(), Rig::default());
    let mut session = Session::new(&boards, pipeline, None).unwrap();
    // The exposure of a session before, if it left one, is given back first.
    assert!(run(&mut session, Duration::from_secs(4), |_| {}));
    if let Some(lines) = var("ESPION_LINES") {
        let set: Vec<_> = session
            .pipeline()
            .boards()
            .iter()
            .map(|b| (b.addr.unwrap(), b.state.unwrap().camera))
            .collect();
        for (addr, camera) in set {
            session.request(
                addr,
                Op::SetCamera(CameraSettings {
                    exposure_lines: lines.parse().expect("lines"),
                    gain_sixteenths: 16,
                    auto_exposure: false,
                    ..camera
                }),
            );
        }
        assert!(run(&mut session, Duration::from_secs(1), |_| {}));
    }
    session.set_video(if var("ESPION_PICTURES").is_some() {
        Pictures::Live
    } else {
        Pictures::None
    });
    session.set_leds(true);
    let mut shown = Instant::now();
    let cool = run(&mut session, Duration::from_secs(3), |_| {});
    let before = session.pipeline().boards().to_vec();
    let start = Instant::now();
    let cool = cool
        && run(&mut session, Duration::from_secs_f64(secs), |s| {
            if shown.elapsed() < Duration::from_secs(if secs > 60.0 { 10 } else { 1 }) {
                return;
            }
            shown = Instant::now();
            for b in s.pipeline().boards() {
                let st = b.state.unwrap();
                let l = st.leds.unwrap();
                eprint!(
                    "[{} {:?} {:.1} °C, {} us, {} mV at {} ‰, exp {} gain {}] ",
                    &b.mac.to_string()[12..],
                    l.status,
                    f64::from(st.chip_temp_mc.unwrap()) / 1000.0,
                    l.pulse_ns / 1000,
                    l.headroom_mv,
                    l.supply_permille,
                    st.camera.exposure_lines,
                    st.camera.gain_sixteenths,
                );
                eprint!(
                    "(taken {}, errors {}, cut {}, dropped {}, threshold {}, detect {} us) ",
                    st.counters.frames_captured,
                    st.counters.capture_errors,
                    st.detect.frames_cut,
                    st.detect.blobs_dropped,
                    st.detect.threshold,
                    st.detect.detect_us_max,
                );
            }
            eprintln!();
        });
    let s = start.elapsed().as_secs_f64();
    let after = session.pipeline().boards().to_vec();
    if let Some(dir) = var("ESPION_PICTURES") {
        for b in &after {
            if let Some(p) = &b.picture {
                std::fs::write(format!("{dir}/{}.jpg", b.mac), &p.data).unwrap();
            }
        }
    }
    session.finish().unwrap();
    assert!(cool, "stopped: too hot, or no temperature");
    for (b, a) in after.iter().zip(&before) {
        let (l, l0) = (
            b.state.unwrap().leds.unwrap(),
            a.state.unwrap().leds.unwrap(),
        );
        let (frames, dark) = (b.frames - a.frames, b.dark - a.dark);
        eprintln!(
            "{}: {:?}, {} pulses in {frames} frames ({:.1}/s), {dark} dark, lost {}, unlocked {}",
            b.mac,
            l.status,
            l.pulses.wrapping_sub(l0.pulses),
            frames as f64 / s,
            b.lost - a.lost,
            b.unlocked - a.unlocked,
        );
        assert_eq!(l.status, LedStatus::On, "{}", b.mac);
        // Every frame but the dark ones, by the board's own clock: things close to the lens cost the
        // detector frames, but no pulses.
        let (st, st0) = (b.state.unwrap(), a.state.unwrap());
        let triggered = (st.uptime_us - st0.uptime_us) as f64 * 120e-6;
        let lit = f64::from(l.pulses.wrapping_sub(l0.pulses));
        let want = triggered * (1.0 - 1.0 / DARK_EVERY as f64);
        assert!(
            (lit - want).abs() < 3.0,
            "{lit} pulses in {triggered:.1} frames"
        );
        let want = s * 120.0 / DARK_EVERY as f64;
        assert!(dark as f64 <= want + 2.0, "{dark} dark");
        let all = frames + b.lost - a.lost;
        if frames * 20 >= all * 19 {
            assert!(dark as f64 >= 0.8 * want - 1.0, "{dark} dark");
        }
    }
}
