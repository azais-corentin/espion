//! The live session over UDP against the simulation's boards on loopback: the boards are set
//! up (frames off, the mode, detection on) and the markers tracked with the true calibration
//! match the truth.

use std::{
    fs::{self, File},
    net::{Ipv6Addr, SocketAddr},
    thread,
    time::{Duration, Instant},
};

use espion_server::{
    pipeline::{Config, Pipeline, TrackedFrame},
    record::{Reader, Recorder},
    replay::replay,
    score::{Scorer, truth_markers},
    session::Session,
};
use espion_sim::sim::{
    self,
    live::{LiveOptions, LiveSim},
};

#[test]
fn a_live_session_tracks_the_simulated_boards() {
    let cfg = sim::Config {
        duration_s: 30.0,
        ..sim::Config::default()
    };
    let live = LiveSim::start(
        cfg,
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
    let mut out = Vec::new();
    let mut scorer = Scorer::default();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        session.step(&mut out).unwrap();
        for f in out.drain(..) {
            // The first second: set-up and track confirmation.
            if start.elapsed() < Duration::from_secs(1) {
                continue;
            }
            let Some(t) = live.truth_frame(f.set.k) else {
                continue;
            };
            scorer.frame(&truth_markers(&t), &f.markers);
        }
    }
    let links: Vec<_> = session.links().collect();
    assert!(
        links.iter().all(|(_, s)| s.ready && s.refused.is_none()),
        "{links:?}"
    );
    let score = scorer.score().clone();
    eprintln!("live: {}", score.summary());
    // About 3 s at 120 Hz; a loaded machine may lose some.
    assert!(score.frames > 250, "{}", score.summary());
    assert!(score.rms() < 0.001, "{}", score.summary());
    assert!(score.miss_rate() < 0.02, "{}", score.summary());
    assert_eq!(score.ghosts, 0, "{}", score.summary());
    assert_eq!(session.pipeline().boards().len(), 5);
    live.stop().unwrap();
}

/// The session's thread is held up for 100 ms, again and again: the frames that came meanwhile are
/// grouped as they came, live and from the recording.
#[test]
fn a_session_held_up_loses_no_frames() {
    let cfg = sim::Config {
        duration_s: 30.0,
        ..sim::Config::default()
    };
    let live = LiveSim::start(
        cfg,
        LiveOptions {
            bind: SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
            ..LiveOptions::default()
        },
    )
    .unwrap();
    let rig = live.rig();
    let file = std::env::temp_dir().join(format!("espion-held-up-{}.esrec", std::process::id()));
    let mut session = Session::new(
        &live.addrs(),
        Pipeline::new(Config::default(), rig.clone()),
        Some(Recorder::create(&file).unwrap()),
    )
    .unwrap();
    let mut frames: Vec<TrackedFrame> = Vec::new();
    let mut run = |session: &mut Session, time: Duration| {
        let start = Instant::now();
        while start.elapsed() < time {
            session.step(&mut frames).unwrap();
        }
        frames.len()
    };
    let steady = run(&mut session, Duration::from_millis(1_000));
    for _ in 0..10 {
        thread::sleep(Duration::from_millis(100));
        run(&mut session, Duration::from_millis(100));
    }
    session.finish().unwrap();
    live.stop().unwrap();
    let held_up = &frames[steady..];
    let short = held_up.iter().filter(|f| !f.set.complete).count();
    eprintln!("{short} of {} sets incomplete", held_up.len());
    // A loaded machine's simulation may be late with some.
    assert!(held_up.len() > 180, "{}", held_up.len());
    assert!(short * 20 < held_up.len(), "{short} of {}", held_up.len());
    // What a set waited for the program is in its latency.
    let waited = |f: &&TrackedFrame| f.latency_ns.is_some_and(|l| l > 80_000_000);
    assert!(held_up.iter().filter(waited).count() >= 10);

    let mut again = Vec::new();
    replay(
        &mut Reader::new(File::open(&file).unwrap()).unwrap(),
        &mut Pipeline::new(Config::default(), rig),
        false,
        |_, f| again.push(f.clone()),
    )
    .unwrap();
    fs::remove_file(&file).unwrap();
    assert!(again.len() >= frames.len());
    for (a, b) in frames.iter().zip(&again) {
        assert_eq!((a.set.k, &a.set.frames), (b.set.k, &b.set.frames));
        assert_eq!(a.markers, b.markers, "{}", a.set.k);
    }
}
