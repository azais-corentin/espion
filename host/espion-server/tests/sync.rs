//! The real boards on one time: their frames start together and fall into common sets.
//!
//! `cargo test -p espion-server --release --test sync -- --ignored --nocapture`
//! (`ESPION_SECS`: how long it is measured, 20 s if not set)

use std::time::{Duration, Instant};

use espion_calib::Rig;
use espion_proto::cam::PtpPort;
use espion_server::{
    link::find,
    pipeline::{Config, Pipeline, TrackedFrame},
    session::{Pictures, Session},
};

fn run(session: &mut Session, time: Duration, mut each: impl FnMut(&Session, &[TrackedFrame])) {
    let mut out = Vec::new();
    let end = Instant::now() + time;
    while Instant::now() < end {
        session.step(&mut out).unwrap();
        each(session, &out);
        out.clear();
    }
}

#[test]
#[ignore = "needs the camera boards on the network"]
fn the_real_boards_start_their_frames_together() {
    let boards = find::discover().unwrap();
    let pipeline = Pipeline::new(Config::default(), Rig::default());
    let mut session = Session::new(&boards, pipeline, None).unwrap();
    session.set_video(Pictures::Live);
    run(&mut session, Duration::from_secs(8), |_, _| {});
    let secs = std::env::var("ESPION_SECS").map_or(20.0, |s| s.parse().expect("seconds"));
    let before = session.pipeline().boards().to_vec();
    let n = before.len();
    assert!(n >= 1, "no board answered");
    let (mut sets, mut whole) = (0u64, 0u64);
    // The offsets the boards report, one per state.
    let mut offsets: Vec<Vec<i64>> = vec![Vec::new(); n];
    let mut uptimes = vec![0; n];
    let start = Instant::now();
    run(&mut session, Duration::from_secs_f64(secs), |s, out| {
        sets += out.len() as u64;
        whole += out.iter().filter(|f| f.set.frames.len() == n).count() as u64;
        for (i, b) in s.pipeline().boards().iter().enumerate() {
            let Some(st) = b.state.filter(|st| st.uptime_us != uptimes[i]) else {
                continue;
            };
            uptimes[i] = st.uptime_us;
            offsets[i].extend(st.ptp.and_then(|p| p.offset_ns));
        }
    });
    let s = start.elapsed().as_secs_f64();
    let mut bad = Vec::new();
    for (i, (b, a)) in session.pipeline().boards().iter().zip(&before).enumerate() {
        let st = b.state.unwrap();
        let p = st.ptp.expect("PTP on the board");
        let (frames, unlocked, unsynced) = (
            b.frames - a.frames,
            b.unlocked - a.unlocked,
            b.unsynced - a.unsynced,
        );
        let mut o = offsets[i].clone();
        o.sort_by_key(|o| o.abs());
        let at = |q: f64| {
            o.get(((o.len().max(1) - 1) as f64 * q) as usize)
                .map(|o| o.abs())
        };
        eprintln!(
            "{} {:?} of {:02x}{:02x}: {:.1} frames/s, lost {}, late {}, unlocked {unlocked}, without time {unsynced}; offset |median| {:?} ns, 95 % {:?} ns, max {:?} ns ({} reports), delay {:?} ns, {} ppb, steps {}; longest exposure {} lines",
            b.mac,
            p.port,
            p.grandmaster[4],
            p.grandmaster[5],
            frames as f64 / s,
            b.lost - a.lost,
            b.late - a.late,
            at(0.5),
            at(0.95),
            at(1.0),
            o.len(),
            p.mean_delay_ns,
            p.freq_ppb,
            p.steps,
            st.mode.max_exposure_lines,
        );
        if !matches!(p.port, PtpPort::Master | PtpPort::Slave) || unlocked + unsynced > 0 {
            bad.push(b.mac);
        }
    }
    let masters: Vec<_> = session
        .pipeline()
        .boards()
        .iter()
        .filter_map(|b| b.state?.ptp)
        .map(|p| p.grandmaster)
        .collect();
    eprintln!(
        "{:.1} frame sets/s, {:.2} % with all {n} boards",
        sets as f64 / s,
        whole as f64 * 100.0 / sets.max(1) as f64
    );
    session.finish().unwrap();
    assert!(bad.is_empty(), "not in step: {bad:?}");
    assert!(masters.windows(2).all(|w| w[0] == w[1]), "{masters:02x?}");
    assert!((sets as f64 / s - 120.0).abs() < 1.0);
    assert!(whole as f64 >= 0.99 * sets as f64);
}
