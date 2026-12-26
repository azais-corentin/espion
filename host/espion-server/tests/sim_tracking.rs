//! The pipeline against the simulation's datagram stream, scored against its ground truth, with
//! the true calibration: what the tracking itself is worth, before calibration errors.

use std::collections::HashMap;

use espion_proto::cam::{FrameBlobs, FrameSync, MAX_DATAGRAM, Message};
use espion_server::{
    pipeline::{Config, Pipeline, TrackedFrame},
    record::{Direction, Header, Reader, Record, Writer},
    replay::replay,
    score::{Score, Scorer, truth_markers},
};
use espion_sim::sim::{self, Simulation, truth::TruthFrame};

/// Runs `cfg` through the pipeline with the true rig; the score and the pipeline.
fn track(cfg: sim::Config) -> (Score, Pipeline) {
    let mut events = Simulation::new(cfg).unwrap().into_events();
    let rig = events.sim().truth(Vec::new()).rig_at(0.0);
    let mut pipeline = Pipeline::new(Config::default(), rig);
    let mut out = Vec::new();
    let mut frames: Vec<TrackedFrame> = Vec::new();
    for e in events.by_ref() {
        pipeline.receive(e.arrival_ns, e.source, &e.bytes, &mut out);
        frames.append(&mut out);
    }
    while let Some(d) = pipeline.deadline() {
        pipeline.poll(d, &mut out);
        frames.append(&mut out);
    }
    let truth: HashMap<u64, TruthFrame> = events
        .into_truth()
        .frames
        .into_iter()
        .map(|f| (f.k, f))
        .collect();
    let mut scorer = Scorer::default();
    // The first second: the boards' states arrive, the tracks confirm.
    for f in frames.iter().filter(|f| f.set.k >= 120) {
        scorer.frame(&truth_markers(&truth[&f.set.k]), &f.markers);
    }
    (scorer.score().clone(), pipeline)
}

#[test]
fn markers_are_tracked_to_a_millimetre_with_the_true_calibration() {
    let cfg = sim::Config {
        duration_s: 10.0,
        ..sim::Config::default()
    };
    let (score, pipeline) = track(cfg);
    eprintln!("clean: {}", score.summary());
    assert!(score.visible > 10_000);
    assert!(score.rms() < 0.001, "{}", score.summary());
    // Every view of a point with four or more is checked against the others: a blob merging
    // two markers' images in one camera is dropped instead of dragging the point.
    assert!(score.quantile(1.0) < 0.002, "{}", score.summary());
    assert!(score.miss_rate() < 0.01, "{}", score.summary());
    assert_eq!(score.ghosts, 0, "{}", score.summary());
    assert_eq!(score.id_switches, 0, "{}", score.summary());
    let h = pipeline.health();
    assert_eq!(h.group.incomplete, 0);
    assert_eq!(pipeline.boards().len(), 5);
    assert!(pipeline.boards().iter().all(|b| b.calibrated));
}

#[test]
fn faults_cost_little() {
    let mut cfg = sim::Config {
        duration_s: 10.0,
        ..sim::Config::default()
    };
    cfg.scene.markers.count = 20;
    cfg.scene.occluders.count = 2;
    cfg.faults.ambient_static = 2;
    cfg.faults.ambient_flicker = 2;
    cfg.faults.dark_every = 30;
    cfg.faults.loss = 0.02;
    cfg.faults.late = 0.02;
    let (score, pipeline) = track(cfg);
    eprintln!("faults: {}", score.summary());
    assert!(score.rms() < 0.0015, "{}", score.summary());
    assert!(score.miss_rate() < 0.03, "{}", score.summary());
    assert_eq!(score.ghosts, 0, "{}", score.summary());
    // Identical markers cannot be told apart once lost for longer than a track coasts: a
    // marker hidden that long by a walking person comes back under a new ID. Those are the
    // only switches.
    let h = pipeline.health();
    assert!(
        score.id_switches <= h.tracks_ended,
        "{} ended {}",
        score.summary(),
        h.tracks_ended
    );
    assert!(
        (score.id_switches as f64) < 0.002 * score.visible as f64,
        "{}",
        score.summary()
    );

    assert!(h.group.late > 0 && h.group.incomplete > 0, "{h:?}");
    assert!(pipeline.boards().iter().all(|b| b.dark > 0 && b.lost > 0));
}

/// A fifth camera sends its frames, but not on the rig's time: without any, or on its own while it
/// joins. The sets of the other four close as if it were not there.
#[test]
fn a_board_not_on_the_rigs_time_costs_no_latency() {
    let cfg = sim::Config {
        duration_s: 4.0,
        ..sim::Config::default()
    };
    let rec = sim::run(cfg).unwrap();
    let stray = rec.events.last().unwrap().source;
    type Change = fn(FrameSync) -> Option<FrameSync>;
    let own_time: Change = |s| {
        Some(FrameSync {
            k: s.k + 1_000_000,
            locked: false,
            ..s
        })
    };
    for change in [|_| None, own_time] {
        let mut p = Pipeline::new(Config::default(), rec.truth.rig_at(0.0));
        let mut out = Vec::new();
        for e in &rec.events {
            let mut buf = [0; MAX_DATAGRAM];
            let bytes = match Message::decode(&e.bytes) {
                Ok(Message::Blobs(b)) if e.source == stray => FrameBlobs {
                    sync: b.sync.and_then(change),
                    ..b
                }
                .encode(&mut buf)
                .unwrap(),
                _ => &e.bytes,
            };
            p.receive(e.arrival_ns, e.source, bytes, &mut out);
        }
        let b = p.boards().iter().find(|b| b.addr == Some(stray)).unwrap();
        assert!(b.unsynced + b.astray > 400, "{b:?}");
        let sets = &out[60..];
        assert!(sets.len() > 400);
        assert!(
            sets.iter()
                .all(|f| f.set.complete && f.set.frames.len() == 4)
        );
        let longest = sets.iter().filter_map(|f| f.latency_ns).max().unwrap();
        assert!(longest < 8_000_000, "{longest}");
    }
}

#[test]
fn a_replayed_recording_gives_the_live_run_again() {
    let cfg = sim::Config {
        duration_s: 3.0,
        ..sim::Config::default()
    };
    let rec = sim::run(cfg).unwrap();
    let rig = rec.truth.rig_at(0.0);
    // Live: straight from the events.
    let mut live = Pipeline::new(Config::default(), rig.clone());
    let mut out = Vec::new();
    let mut live_frames = Vec::new();
    for e in &rec.events {
        live.receive(e.arrival_ns, e.source, &e.bytes, &mut out);
        live_frames.append(&mut out);
    }
    while let Some(d) = live.deadline() {
        live.poll(d, &mut out);
        live_frames.append(&mut out);
    }
    // Recorded, then replayed.
    let mut w = Writer::new(
        Vec::new(),
        Header {
            protocol: espion_proto::VERSION,
            start_unix_us: 0,
        },
    )
    .unwrap();
    for e in &rec.events {
        w.write(&Record {
            at_ns: e.arrival_ns,
            direction: Direction::In,
            board: e.source,
            datagram: e.bytes.clone(),
        })
        .unwrap();
    }
    let bytes = w.finish().unwrap();
    let mut replayed = Pipeline::new(Config::default(), rig);
    let mut replay_frames = Vec::new();
    replay(
        &mut Reader::new(bytes.as_slice()).unwrap(),
        &mut replayed,
        false,
        |_, f| replay_frames.push(f.clone()),
    )
    .unwrap();
    assert!(live_frames.len() > 300);
    assert_eq!(live_frames, replay_frames);
    assert_eq!(live.health(), replayed.health());
}

#[test]
fn the_simulations_recordings_read_back_with_the_servers_reader() {
    let cfg = sim::Config {
        duration_s: 1.0,
        ..sim::Config::default()
    };
    let rec = sim::run(cfg).unwrap();
    let mut w = sim::esrec::EsrecWriter::new(Vec::new(), rec.truth.host).unwrap();
    for e in &rec.events {
        w.event(e).unwrap();
    }
    let bytes = w.finish().unwrap();
    let mut r = Reader::new(bytes.as_slice()).unwrap();
    assert_eq!(r.header().protocol, espion_proto::VERSION);
    let mut n = 0;
    while let Some(got) = r.next_record().unwrap() {
        let e = &rec.events[n];
        assert_eq!(got.direction, Direction::In);
        assert_eq!(got.at_ns + rec.truth.host.epoch_ns, e.arrival_ns);
        assert_eq!(got.board, e.source);
        assert_eq!(got.datagram, e.bytes);
        n += 1;
    }
    assert_eq!(n, rec.events.len());
}

#[test]
fn the_latency_is_measured_against_the_true_host_clock() {
    let cfg = sim::Config {
        duration_s: 10.0,
        ..sim::Config::default()
    };
    let rec = sim::run(cfg).unwrap();
    let mut p = Pipeline::new(Config::default(), rec.truth.rig_at(0.0));
    let mut out = Vec::new();
    let mut frames = Vec::new();
    for e in &rec.events {
        p.receive(e.arrival_ns, e.source, &e.bytes, &mut out);
        frames.append(&mut out);
    }
    // The estimate is short by the smallest one-way transit (the boards' base latencies are
    // 80 to 250 µs) and the host clock's drift over the window (12 ppm over 2 s: 24 µs).
    let mut worst = (f64::MAX, f64::MIN);
    for f in frames.iter().filter(|f| f.set.k >= 240) {
        let truth = f.set.closed_ns as f64 - rec.truth.host.host_ns(f.t_ns as f64) as f64;
        let short = truth - f.latency_ns.unwrap() as f64;
        worst = (worst.0.min(short), worst.1.max(short));
    }
    // A set closes as its last board's datagram arrives: the frame's end (half the exposure
    // and the readout), the board's work and the network, about 4 ms.
    let mut lat: Vec<i64> = frames
        .iter()
        .filter(|f| f.set.k >= 240)
        .filter_map(|f| f.latency_ns)
        .collect();
    lat.sort_unstable();
    let (p50, max) = (lat[lat.len() / 2], lat[lat.len() - 1]);
    eprintln!(
        "capture to triangulation: p50 {:.2} ms, max {:.2} ms",
        p50 as f64 * 1e-6,
        max as f64 * 1e-6
    );
    assert!(p50 < 6_000_000 && max < 8_000_000, "{p50} {max}");
    eprintln!(
        "latency estimate short by {:.0}..{:.0} µs",
        worst.0 * 1e-3,
        worst.1 * 1e-3
    );
    assert!(worst.0 > 40_000.0 && worst.1 < 200_000.0, "{worst:?}");
}
