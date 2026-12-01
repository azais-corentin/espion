//! The live session over UDP against the simulation's boards on loopback: the boards are set
//! up (frames off, the mode, detection on) and the markers tracked with the true calibration
//! match the truth.

use std::{
    net::{Ipv6Addr, SocketAddr},
    time::{Duration, Instant},
};

use espion_server::{
    pipeline::{Config, Pipeline},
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
