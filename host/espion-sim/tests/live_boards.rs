//! The live simulation on loopback: its boards answer with the simulation's identities, send
//! the simulation's blobs on its timeline, and show a bump in their next state.

use std::{
    collections::HashMap,
    net::{Ipv6Addr, SocketAddr, UdpSocket},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use espion_proto::cam::{
    Encoding, MAX_DATAGRAM, Message, Op, Reply, Request, State, StreamSettings,
};
use espion_sim::sim::{
    Config,
    config::{MarkersConfig, RigConfig, SceneConfig, default_cameras},
    live::{LiveOptions, LiveSim},
};

/// Two boards (the first two corner cameras) seeing 12 free markers, on free ports.
fn start(truth: Option<Box<dyn std::io::Write + Send>>) -> LiveSim {
    let cfg = Config {
        rig: RigConfig {
            cameras: default_cameras()[..2].to_vec(),
            ..RigConfig::default()
        },
        scene: SceneConfig {
            markers: MarkersConfig {
                count: 12,
                ..MarkersConfig::default()
            },
            ..SceneConfig::default()
        },
        ..Config::default()
    };
    LiveSim::start(
        cfg,
        LiveOptions {
            bind: (Ipv6Addr::LOCALHOST, 0).into(),
            seconds: None,
            truth,
        },
    )
    .unwrap()
}

/// A truth file in memory, shared with the simulation's writer.
#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn host() -> UdpSocket {
    let s = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    s
}

fn send(s: &UdpSocket, to: SocketAddr, seq: u32, op: Op) {
    let mut buf = [0u8; MAX_DATAGRAM];
    s.send_to(Request { seq, op }.encode(&mut buf).unwrap(), to)
        .unwrap();
}

/// The state answering request `seq` from `board`, asking again until it comes.
fn state(s: &UdpSocket, board: SocketAddr, seq: u32) -> State {
    let mut buf = [0u8; 2048];
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        send(s, board, seq, Op::GetState);
        let wait = Instant::now() + Duration::from_millis(200);
        while Instant::now() < wait {
            let Ok((n, from)) = s.recv_from(&mut buf) else {
                break;
            };
            if from != board {
                continue;
            }
            if let Ok(Message::Response(r)) = Message::decode(&buf[..n])
                && r.seq == seq
                && let Reply::State(st) = r.reply
            {
                return st;
            }
        }
    }
    panic!("no state from {board}");
}

#[test]
fn boards_answer_with_the_simulations_identities() {
    let sim = start(None);
    let s = host();
    let addrs = sim.addrs();
    assert_eq!(addrs.len(), 2);
    for (i, a) in addrs.iter().enumerate() {
        let st = state(&s, *a, 1 + i as u32);
        assert_eq!(st.mac, sim.macs()[i]);
        assert_eq!(sim.rig().cameras[i].mac.0, st.mac);
        assert_eq!((st.camera.width, st.camera.height), (640, 400));
        let imu = st.imu.expect("an accelerometer");
        assert_eq!(imu.bumps, 0);
        let g = imu
            .gravity_ug
            .map(|v| f64::from(v).powi(2))
            .iter()
            .sum::<f64>()
            .sqrt();
        assert!((g - 1e6).abs() < 5_000.0, "{g}");
        assert!(st.ptp.is_some());
    }
    assert_ne!(sim.macs()[0], sim.macs()[1]);
}

#[test]
fn frame_blobs_carry_the_simulations_blobs_on_its_timeline() {
    let truth_file = SharedBuf::default();
    let sim = start(Some(Box::new(truth_file.clone())));
    let s = host();
    let board = sim.addrs()[0];
    // A poll makes this socket the board's host; detection is on from the start.
    send(&s, board, 1, Op::Poll);
    let mut buf = [0u8; 2048];
    let until = Instant::now() + Duration::from_millis(800);
    let (mut frames, mut matched, mut worst, mut last_k) = (0, 0, 0.0f64, None);
    while Instant::now() < until {
        let Ok((n, from)) = s.recv_from(&mut buf) else {
            continue;
        };
        assert_eq!(from, board);
        let Ok(Message::Blobs(f)) = Message::decode(&buf[..n]) else {
            continue;
        };
        let sync = f.sync.expect("frames on the simulation's timeline");
        if let Some(l) = last_k {
            assert!(sync.k > l, "k went from {l} to {}", sync.k);
        }
        last_k = Some(sync.k);
        let t = sim.truth_frame(sync.k).expect("a recent frame");
        assert_eq!(sync.capture_ns, t.capture_ns);
        assert_eq!(sync.locked, t.boards[0].locked);
        let blobs: Vec<_> = f.blobs().collect();
        assert!(blobs.iter().all(|b| b.id != 0));
        // The truth's blob index is the blob's place in the datagram the board sent.
        for seen in t.boards[0]
            .seen
            .iter()
            .filter(|x| x.blob.is_some() && !x.merged)
        {
            let i = usize::from(seen.blob.unwrap_or_default());
            let [x, y] = seen.pixel.map(|v| v.max(0.0));
            let d = (f64::from(blobs[i].x_px()) - x).hypot(f64::from(blobs[i].y_px()) - y);
            assert!(d < 0.5, "marker {:?}: blob {i} {d} px away", seen.marker);
            worst = worst.max(d);
            matched += 1;
        }
        frames += 1;
    }
    eprintln!("{frames} frames, {matched} markers matched, worst {worst:.3} px");
    // 120 Hz for 0.8 s, less the first frames before the poll took.
    assert!(frames > 60, "{frames} frames");
    assert!(matched > 100, "{matched} markers");
    drop(s);
    sim.stop().unwrap();
    let bytes = truth_file.0.lock().unwrap().clone();
    let truth = espion_sim::sim::truth::read_truth(bytes.as_slice()).unwrap();
    assert!(truth.frames.len() >= frames);
    assert_eq!(truth.rig.len(), 2);
}

#[test]
fn a_bump_shows_in_the_next_state() {
    let sim = start(None);
    let s = host();
    let addrs = sim.addrs();
    assert_eq!(state(&s, addrs[1], 1).imu.unwrap().bumps, 0);
    let before = sim.rig().cameras[1].pose;
    sim.bump(1).unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let mut seq = 2;
    loop {
        let st = state(&s, addrs[1], seq);
        seq += 1;
        if st.imu.unwrap().bumps == 1 {
            break;
        }
        assert!(Instant::now() < until, "the bump never showed");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(state(&s, addrs[0], seq).imu.unwrap().bumps, 0);
    let after = sim.rig().cameras[1].pose;
    assert!((before.rotation.angle_to(&after.rotation).to_degrees() - 1.0).abs() < 1e-9);
    assert_eq!(sim.truth().bumps.len(), 1);
    assert_eq!(sim.displaced(), vec![1]);
    assert!(sim.bump(2).is_err());
    // Put back from the next frame: its pose at the start, its counter kept.
    sim.reset_bumps();
    assert!(sim.displaced().is_empty());
    assert_eq!(sim.rig().cameras[1].pose, before);
    assert_eq!(sim.truth().bumps.len(), 2);
    assert_eq!(state(&s, addrs[1], seq + 1).imu.unwrap().bumps, 1);
}

#[test]
fn streamed_frames_show_the_scene() {
    let sim = start(None);
    let s = host();
    let board = sim.addrs()[0];
    let stream = StreamSettings {
        enabled: true,
        encoding: Encoding::Raw8,
        max_fps: 0,
        jpeg_quality: 90,
        auto_quality: false,
        max_kbps: 0,
    };
    send(&s, board, 1, Op::SetStream(stream));
    let (w, h) = (640usize, 400usize);
    let mut buf = [0u8; 2048];
    // Frame number → its k (from its blobs), and the frames being assembled.
    let mut ks = HashMap::new();
    let mut frames: HashMap<u32, (Vec<u8>, usize)> = HashMap::new();
    let until = Instant::now() + Duration::from_secs(3);
    let (mut checked, mut bright) = (0, 0);
    while Instant::now() < until && checked < 100 {
        let Ok((n, _)) = s.recv_from(&mut buf) else {
            send(&s, board, 1, Op::SetStream(stream));
            continue;
        };
        match Message::decode(&buf[..n]) {
            Ok(Message::Blobs(f)) => {
                ks.insert(f.frame, f.sync.expect("a timeline").k);
            }
            Ok(Message::Chunk(c)) => {
                assert_eq!(
                    (c.encoding, usize::from(c.width), usize::from(c.height)),
                    (Encoding::Raw8, w, h)
                );
                let (frame, got) = frames.entry(c.frame).or_insert_with(|| (vec![0; w * h], 0));
                let at = c.offset as usize;
                frame[at..at + c.data.len()].copy_from_slice(c.data);
                *got += c.data.len();
                if *got == w * h
                    && let Some(&k) = ks.get(&c.frame)
                    && let Some(t) = sim.truth_frame(k)
                {
                    let (frame, _) = frames.remove(&c.frame).unwrap();
                    for seen in t.boards[0].seen.iter().filter(|x| x.blob.is_some()) {
                        let (x, y) = (
                            seen.pixel[0].round() as usize,
                            seen.pixel[1].round() as usize,
                        );
                        checked += 1;
                        bright += usize::from(frame[y.min(h - 1) * w + x.min(w - 1)] >= 60);
                    }
                    // The background away from them is dark.
                    let dark = frame.iter().filter(|&&v| v < 30).count();
                    assert!(dark > w * h * 9 / 10, "{dark} dark pixels");
                }
            }
            _ => {}
        }
    }
    eprintln!("{bright} of {checked} markers bright in the streamed frames");
    assert!(checked >= 20, "{checked}");
    assert!(bright * 10 >= checked * 9);
}
