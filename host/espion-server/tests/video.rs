//! The boards' pictures through a live session: they come whole with their own blobs, and the
//! boards share the link equally, whatever each one films. Against the simulation's boards, and
//! (ignored) against the real ones:
//!
//! `cargo test -p espion-server --release --test video -- --ignored --nocapture`
//! (`ESPION_SECS`: how long each part is measured, 15 s if not set)

use std::{
    net::{Ipv6Addr, SocketAddr},
    time::{Duration, Instant},
};

use espion_calib::Rig;
use espion_proto::cam::{CameraSettings, Op, TestPattern};
use espion_server::{
    jpeg,
    link::find,
    pipeline::{Config, Pipeline},
    session::{Session, share_kbps},
};
use espion_sim::sim::{
    self,
    live::{LiveOptions, LiveSim},
};

fn run(session: &mut Session, time: Duration) {
    let mut out = Vec::new();
    let end = Instant::now() + time;
    while Instant::now() < end {
        session.step(&mut out).unwrap();
        out.clear();
    }
}

/// One board's video over a measurement.
struct Measured {
    addr: SocketAddr,
    name: String,
    /// Mbit/s on the wire.
    mbps: f64,
    fps: f64,
    /// Pictures begun and not finished.
    cut: u64,
    /// Pictures the board says it sent that did not arrive whole (a poll's delay may shift one).
    missing: i64,
    /// Blob frames received; those the board says it did not detect (a scene whose noise is at
    /// the threshold, most likely with the room's exposure); and those lost on the way.
    blobs_fps: f64,
    undetected: u64,
    blobs_lost: u64,
    limit_mbps: f64,
    quality: u8,
    exposure_us: u32,
    gain: f64,
}

/// Every board's video over `time`.
fn measure(session: &mut Session, time: Duration) -> Vec<Measured> {
    let before = session.pipeline().boards().to_vec();
    let start = Instant::now();
    run(session, time);
    let s = start.elapsed().as_secs_f64();
    let all: Vec<_> = session
        .pipeline()
        .boards()
        .iter()
        .zip(&before)
        .map(|(b, a)| {
            let (now, then) = (b.state.unwrap(), a.state.unwrap());
            let sent = now
                .counters
                .frames_sent
                .wrapping_sub(then.counters.frames_sent);
            let whole = b.video.whole - a.video.whole;
            let undetected = u64::from(
                now.detect
                    .frames_skipped
                    .wrapping_sub(then.detect.frames_skipped),
            );
            Measured {
                addr: b.addr.unwrap(),
                name: b.mac.to_string(),
                mbps: (b.video.bytes - a.video.bytes) as f64 * 8.0 / 1e6 / s,
                fps: whole as f64 / s,
                cut: b.video.cut - a.video.cut,
                missing: i64::from(sent) - whole as i64,
                blobs_fps: (b.frames - a.frames) as f64 / s,
                undetected,
                blobs_lost: (b.lost - a.lost).saturating_sub(undetected),
                limit_mbps: f64::from(now.stream.max_kbps) / 1000.0,
                quality: now.encoder.quality,
                exposure_us: u32::from(now.camera.exposure_lines) * now.mode.line_ns / 1000,
                gain: f64::from(now.camera.gain_sixteenths) / 16.0,
            }
        })
        .collect();
    eprintln!(
        "{:<18} {:>7} {:>7} {:>6} {:>5} {:>8} {:>7} {:>6} {:>5} {:>4} {:>7} {:>6}",
        "board",
        "Mbit/s",
        "limit",
        "fps",
        "cut",
        "missing",
        "blob/s",
        "undet",
        "lost",
        "q",
        "exp us",
        "gain"
    );
    for m in &all {
        eprintln!(
            "{:<18} {:>7.2} {:>7.2} {:>6.1} {:>5} {:>8} {:>7.1} {:>6} {:>5} {:>4} {:>7} {:>6.2}",
            m.name,
            m.mbps,
            m.limit_mbps,
            m.fps,
            m.cut,
            m.missing,
            m.blobs_fps,
            m.undetected,
            m.blobs_lost,
            m.quality,
            m.exposure_us,
            m.gain
        );
    }
    eprintln!(
        "{:<18} {:>7.2}",
        "all",
        all.iter().map(|m| m.mbps).sum::<f64>()
    );
    all
}

/// Has the board at `addr` send `pattern`.
fn film(session: &mut Session, addr: SocketAddr, pattern: TestPattern) {
    let state = session
        .pipeline()
        .boards()
        .iter()
        .find(|b| b.addr == Some(addr))
        .and_then(|b| b.state)
        .unwrap();
    session.request(
        addr,
        Op::SetCamera(CameraSettings {
            test_pattern: pattern,
            ..state.camera
        }),
    );
}

#[test]
fn a_noisy_board_keeps_to_its_share_and_the_pictures_come_with_their_blobs() {
    let live = LiveSim::start(
        sim::Config {
            duration_s: 60.0,
            ..sim::Config::default()
        },
        LiveOptions {
            bind: SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
            ..LiveOptions::default()
        },
    )
    .unwrap();
    let mut session = Session::new(
        &live.addrs(),
        Pipeline::new(Config::default(), live.rig()),
        None,
    )
    .unwrap();
    session.set_video(true);
    run(&mut session, Duration::from_secs(2));
    let links: Vec<_> = session.links().collect();
    assert!(
        links.iter().all(|(_, s)| s.ready && s.refused.is_none()),
        "{links:?}"
    );
    let noisy = live.addrs()[0];
    film(&mut session, noisy, TestPattern::Random);
    run(&mut session, Duration::from_secs(1));
    let share = f64::from(share_kbps(100_000, live.addrs().len())) / 1000.0;
    for m in measure(&mut session, Duration::from_secs(3)) {
        assert!((m.limit_mbps - share).abs() < 0.001, "{}", m.name);
        assert!(m.mbps <= share * 1.03, "{}: {:.2} Mbit/s", m.name, m.mbps);
        assert!(m.fps > 5.0, "{}: {:.1} fps", m.name, m.fps);
        if m.addr == noisy {
            assert!(m.mbps > share * 0.5, "the noise does not fill its share");
        }
    }
    let mut pixels = Vec::new();
    for b in session.pipeline().boards() {
        let p = b.picture.as_ref().expect("a picture");
        jpeg::decode(&p.jpeg, p.width, p.height, &mut pixels).unwrap();
        assert_eq!(p.spots.as_ref().expect("its blobs").frame, p.frame);
    }
    // Off again: the pictures stop, and nothing stale stays.
    session.set_video(false);
    run(&mut session, Duration::from_secs(2));
    assert!(
        session
            .pipeline()
            .boards()
            .iter()
            .all(|b| b.picture.is_none() && b.spots.is_some())
    );
    live.stop().unwrap();
}

#[test]
#[ignore = "needs the camera boards on the network"]
fn the_real_boards_share_the_link() {
    let boards = find::discover().unwrap();
    let pipeline = Pipeline::new(Config::default(), Rig::default());
    let mut session = Session::new(&boards, pipeline, None).unwrap();
    session.set_video(true);
    session.set_room_light(true);
    // The set-up, then the exposure and the quality settling (from the lowest, after a run of
    // this test that was stopped).
    run(&mut session, Duration::from_secs(12));
    let secs = std::env::var("ESPION_SECS").map_or(15.0, |s| s.parse().expect("seconds"));
    let time = Duration::from_secs_f64(secs);
    let check = |all: &[Measured], what: &str| {
        for m in all {
            assert!(m.mbps <= m.limit_mbps * 1.03, "{what}: {}", m.name);
            // A light switched on or off can cost a few frames while the exposure follows.
            assert!(m.fps > 55.0, "{what}: {} at {:.1} fps", m.name, m.fps);
            let pictures = m.fps * secs;
            assert!(m.cut as f64 <= 0.01 * pictures, "{what}: {}", m.name);
            let blobs = m.blobs_fps * secs;
            assert!(m.blobs_lost as f64 <= 0.02 * blobs, "{what}: {}", m.name);
        }
    };
    eprintln!("\nas they are:");
    let quiet = measure(&mut session, time);
    assert!(!quiet.is_empty(), "no board answered");
    let mut results = vec![("as they are".to_owned(), quiet)];
    // Noise on one board: its limit holds and the others keep what they had.
    let first = results[0].1[0].addr;
    let name = results[0].1[0].name.clone();
    film(&mut session, first, TestPattern::Random);
    run(&mut session, Duration::from_secs(4));
    eprintln!("\n{name} sends noise:");
    results.push((format!("{name} noisy"), measure(&mut session, time)));
    // Noise on all: every board at its share.
    for m in &results[0].1 {
        film(&mut session, m.addr, TestPattern::Random);
    }
    run(&mut session, Duration::from_secs(4));
    eprintln!("\nall send noise:");
    results.push(("all noisy".to_owned(), measure(&mut session, time)));
    for m in &results[0].1 {
        film(&mut session, m.addr, TestPattern::Off);
    }
    run(&mut session, Duration::from_secs(1));
    session.finish().unwrap();
    for (what, all) in &results {
        check(all, what);
    }
}
