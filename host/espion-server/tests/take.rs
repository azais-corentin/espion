//! Takes of a live session with the simulation's boards: as whole as the session was, their blobs
//! found again in their pictures, replayed as they ran, and written as plain files.

use std::{
    fs::File,
    net::{Ipv6Addr, SocketAddr},
    path::PathBuf,
    time::{Duration, Instant},
};

use espion_calib::{Rig, Wand};
use espion_server::{
    pipeline::{Config, Pipeline},
    record::Reader,
    replay::replay,
    session::Session,
    take::{self, About, Kind},
};
use espion_sim::sim::{
    self,
    config::Resolution,
    live::{LiveOptions, LiveSim},
};

/// A folder gone at the end.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A take of `seconds` in the middle of a session with two boards, and the frame sets the session
/// closed meanwhile. `detected`: uncalibrated, in another window than the simulation's own, so that
/// each board finds its blobs in the very picture it sends.
fn record(kind: Kind, seconds: f64, detected: bool) -> (Folder, PathBuf, About, usize) {
    let mut cfg = sim::Config {
        duration_s: 60.0,
        ..sim::Config::default()
    };
    cfg.rig.cameras.truncate(2);
    if detected {
        cfg.rig.resolution = Resolution::Full;
    }
    let live = LiveSim::start(
        cfg,
        LiveOptions {
            bind: SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
            ..LiveOptions::default()
        },
    )
    .unwrap();
    let rig = if detected { Rig::default() } else { live.rig() };
    let pipeline = Pipeline::new(Config::default(), rig);
    let mut session = Session::new(&live.addrs(), pipeline, None).unwrap();
    session.set_video(kind.pictures());
    let mut out = Vec::new();
    let mut run = |session: &mut Session, seconds: f64| {
        let start = Instant::now();
        let mut sets = 0;
        while start.elapsed() < Duration::from_secs_f64(seconds) {
            session.step(&mut out).unwrap();
            sets += out.drain(..).filter(|f| f.set.frames.len() == 2).count();
        }
        sets
    };
    run(&mut session, 1.5);
    let root = std::env::temp_dir().join(format!(
        "espion-take-{}-{}-{detected}",
        std::process::id(),
        kind.name()
    ));
    let (dir, recorder) = take::start(&root, kind, &Wand::ESPION).unwrap();
    assert!(About::load(&dir).unwrap().camera.is_empty());
    session.record(recorder);
    let sets = run(&mut session, seconds);
    let recorder = session.stop_recording().unwrap();
    // What comes after is not in it.
    run(&mut session, 0.3);
    let about = take::finish(&dir, recorder, session.pipeline().rig()).unwrap();
    live.stop().unwrap();
    (Folder(root), dir, about, sets)
}

#[test]
fn a_take_has_every_frame_with_its_picture_and_replays_as_it_ran() {
    let (_root, dir, about, sets) = record(Kind::Wand, 3.0, false);
    assert_eq!(about, About::load(&dir).unwrap());
    assert!((about.seconds - 3.0).abs() < 0.2, "{about:?}");
    assert_eq!((about.kind, about.left_out), (Kind::Wand, 0));
    assert_eq!(about.camera.len(), 2);
    for c in &about.camera {
        // 120 a second, but the frames a busy computer's simulation skips.
        assert!(c.frames > 250, "{c:?}");
        assert!(c.paired as f64 > 0.95 * c.frames as f64, "{c:?}");
        assert!(c.quality.is_some_and(|q| q > 80), "{c:?}");
    }
    // The files beside it load as the programs take them.
    assert_eq!(Wand::load(&dir.join(take::WAND)).unwrap(), Wand::ESPION);
    let rig = Rig::load(&dir.join(take::RIG)).unwrap();
    // The same sets again, but the few open at either end.
    let mut reader = Reader::new(File::open(dir.join(take::RECORDING)).unwrap()).unwrap();
    let mut pipeline = Pipeline::new(Config::default(), rig);
    let (mut again, mut pictures) = (0, 0);
    replay(&mut reader, &mut pipeline, false, |p, f| {
        again += usize::from(f.set.frames.len() == 2);
        pictures += usize::from(p.boards().iter().any(|b| b.picture.is_some()));
        assert!(!f.markers.is_empty() || again < 60);
    })
    .unwrap();
    // The first poll's answer, up to 250 ms in, says who the boards are.
    assert!(again <= sets && sets - again < 40, "{again} of {sets}");
    assert!(pictures > again / 2);
}

#[test]
fn a_boards_blobs_are_found_again_in_its_jpeg_pictures() {
    let (_root, dir, ..) = record(Kind::Wand, 2.0, true);
    for (mac, f) in take::check(&dir.join(take::RECORDING)).unwrap() {
        eprintln!("{mac}: {f:?}");
        assert!(f.pictures > 150 && f.board > 300, "{f:?}");
        assert!(f.again as f64 > 0.99 * f.board as f64, "{f:?}");
        assert!((f.extra as f64) < 0.01 * f.board as f64, "{f:?}");
        assert!(f.median_px < 0.02 && f.p95_px < 0.05, "{f:?}");
    }
}

#[test]
fn exact_pixels_give_the_boards_blobs_back_exactly_and_export_as_files() {
    let (root, dir, about, _) = record(Kind::ExactPixels, 2.0, true);
    let recording = dir.join(take::RECORDING);
    for (mac, f) in take::check(&recording).unwrap() {
        eprintln!("{mac}: {f:?}");
        assert!(f.pictures > 10 && f.board > 50, "{f:?}");
        assert_eq!((f.again, f.extra), (f.board, 0), "{f:?}");
        assert_eq!((f.median_px, f.p95_px), (0.0, 0.0), "{f:?}");
    }
    let to = root.0.join("files");
    take::export(&recording, &to).unwrap();
    for c in &about.camera {
        let dir = to.join(c.mac.replace(':', "-"));
        let read = |name| std::fs::read_to_string(dir.join(name)).unwrap();
        let frames = read("frames.csv");
        let rows: Vec<Vec<&str>> = frames
            .lines()
            .skip(1)
            .map(|l| l.split(',').collect())
            .collect();
        assert!(rows.iter().all(|r| r.len() == 10), "{:?}", rows[0]);
        assert!(rows.len() as u64 >= c.frames);
        let blobs: usize = rows.iter().filter_map(|r| r[8].parse::<usize>().ok()).sum();
        assert_eq!(blobs, read("blobs.csv").lines().count() - 1);
        let named: Vec<&str> = rows
            .iter()
            .map(|r| r[9])
            .filter(|n| !n.is_empty())
            .collect();
        assert_eq!(named.len() as u64, c.pictures);
        for n in named {
            let picture = std::fs::read(dir.join("pictures").join(n)).unwrap();
            assert!(picture.starts_with(b"P5\n640 400\n255\n"));
            assert_eq!(picture.len(), 15 + 640 * 400);
        }
        let state = read("states.jsonl");
        assert!(state.lines().count() > 4 && state.contains("\"gravity_ug\""));
    }
}
