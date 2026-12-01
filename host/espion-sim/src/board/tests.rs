//! The board engine over loopback: identities, analytic blobs, trigger schedules, late
//! datagrams.

use std::{
    net::{Ipv6Addr, UdpSocket},
    sync::Arc,
    time::{Duration, Instant},
};

use espion_proto::cam::{
    Blob, CameraSettings, DetectSettings, Encoding, FrameBlobs, FrameSync, MAX_DATAGRAM, Message,
    Op, Readout, Reply, Request, SUBPIXEL, State, StreamSettings,
};

use super::{
    Board, BoardConfig, Capture, FAKE_MAC, Late, LinkConfig, Sensor, Trigger, default_camera,
    default_stream,
};

/// Frames at 120 Hz.
const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 120);

/// A test scene: a dark picture, optionally three analytic markers and a one-pixel speck,
/// optionally a 120 Hz trigger schedule from `epoch` with every tenth frame dark.
struct Scene {
    mac: [u8; 6],
    analytic: bool,
    epoch: Option<Instant>,
}

/// The analytic markers' blobs in frame `number`: three of 20 pixels drifting right by a
/// tenth of a pixel per frame, and a speck of one pixel (below the automatic area filter).
fn markers(number: u32) -> [Blob; 4] {
    let drift = number % 1000 * SUBPIXEL / 10;
    let blob = |x: u32, y: u32, area: u16| Blob {
        id: 0,
        x: x * SUBPIXEL + drift,
        y: y * SUBPIXEL,
        width: (1.5 * SUBPIXEL as f64) as u16,
        flux: 4000,
        area,
        peak: 200,
    };
    [
        blob(100, 100, 20),
        blob(300, 200, 20),
        blob(500, 300, 20),
        blob(50, 350, 1),
    ]
}

impl Sensor for Scene {
    fn render(&self, c: &CameraSettings, encoding: Encoding, _: &Capture, out: &mut Vec<u8>) {
        let len = encoding.line_bytes(c.width).unwrap_or(0) as usize * usize::from(c.height);
        out.clear();
        out.resize(len, 8);
    }

    fn blobs(&self, _: &CameraSettings, capture: &Capture, out: &mut Vec<Blob>) -> bool {
        if self.analytic {
            out.extend(markers(capture.number));
        }
        self.analytic
    }

    fn trigger(&self, after: Instant) -> Option<Trigger> {
        let epoch = self.epoch?;
        let since = after.saturating_duration_since(epoch).as_nanos();
        let k = (since / PERIOD.as_nanos()) as u64 + 1;
        let t_ns = k * PERIOD.as_nanos() as u64;
        Some(Trigger {
            at: epoch + Duration::from_nanos(t_ns),
            sync: FrameSync {
                k,
                capture_ns: t_ns + 500_000,
                locked: k > 5,
            },
            dark: k.is_multiple_of(10),
        })
    }

    fn mac(&self) -> [u8; 6] {
        self.mac
    }
}

/// 640x400 binned RAW8 at 120 Hz, the stream off: only answers and blobs on the wire.
fn quiet() -> BoardConfig {
    BoardConfig {
        camera: CameraSettings {
            width: 640,
            height: 400,
            readout: Readout::Binned,
            auto_exposure: false,
            ..default_camera()
        },
        stream: StreamSettings {
            enabled: false,
            encoding: Encoding::Raw8,
            ..default_stream()
        },
        ..BoardConfig::default()
    }
}

/// A host's socket talking to `board`.
fn host(board: &Board) -> UdpSocket {
    let sock = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).expect("bind");
    sock.connect(board.addr()).expect("connect");
    sock.set_read_timeout(Some(Duration::from_millis(500)))
        .expect("timeout");
    sock
}

fn request(sock: &UdpSocket, seq: u32, op: Op) {
    let mut buf = [0u8; MAX_DATAGRAM];
    let d = Request { seq, op }.encode(&mut buf).expect("encode");
    sock.send(d).expect("send");
}

/// The state answering request `seq`.
fn state(sock: &UdpSocket, seq: u32) -> State {
    request(sock, seq, Op::GetState);
    let mut buf = [0u8; MAX_DATAGRAM];
    loop {
        let n = sock.recv(&mut buf).expect("an answer");
        if let Ok(Message::Response(r)) = Message::decode(&buf[..n])
            && r.seq == seq
        {
            let Reply::State(s) = r.reply else {
                panic!("refused: {:?}", r.reply);
            };
            return s;
        }
    }
}

/// The FrameBlobs received in `secs` (polling every 200 ms): flags, sync and blobs of each.
fn blob_frames(sock: &UdpSocket, secs: f64) -> Vec<(u8, Option<FrameSync>, Vec<Blob>)> {
    let mut buf = [0u8; MAX_DATAGRAM];
    let mut frames = Vec::new();
    let start = Instant::now();
    let mut poll = start;
    let mut seq = 1000;
    while start.elapsed().as_secs_f64() < secs {
        if Instant::now() >= poll {
            seq += 1;
            request(sock, seq, Op::Poll);
            poll += Duration::from_millis(200);
        }
        let Ok(n) = sock.recv(&mut buf) else {
            continue;
        };
        if let Ok(Message::Blobs(b)) = Message::decode(&buf[..n]) {
            frames.push((b.flags, b.sync, b.blobs().collect()));
        }
    }
    frames
}

#[test]
fn two_boards_answer_with_their_own_macs() {
    let macs = [[0x02, 0, 0x45, 0, 0, 1], [0x02, 0, 0x45, 0, 0, 2]];
    let boards = macs.map(|mac| {
        let scene = Scene {
            mac,
            analytic: true,
            epoch: None,
        };
        Board::spawn(quiet(), Arc::new(scene)).expect("board starts")
    });
    assert_ne!(boards[0].addr().port(), boards[1].addr().port());
    for (board, mac) in boards.iter().zip(macs) {
        let s = state(&host(board), 1);
        assert_eq!(s.mac, mac);
        assert_eq!(s.imu, None);
        assert!(s.ptp.is_some());
    }
    assert_ne!(macs[0], FAKE_MAC);
}

#[test]
fn analytic_blobs_come_back_filtered_with_ids() {
    let scene = Scene {
        mac: FAKE_MAC,
        analytic: true,
        epoch: None,
    };
    let board = Board::spawn(quiet(), Arc::new(scene)).expect("board starts");
    let sock = host(&board);
    let frames = blob_frames(&sock, 0.5);
    assert!(frames.len() > 30, "{} blob frames", frames.len());
    let mut ids = None;
    for (flags, sync, blobs) in &frames {
        assert_eq!(*sync, None, "free-running");
        assert_eq!(flags & FrameBlobs::DARK, 0);
        // The speck is filtered out; the markers keep the sensor's measures.
        assert_eq!(blobs.len(), 3, "{blobs:?}");
        assert!(blobs.iter().all(|b| b.area == 20 && b.peak == 200));
        let these: Vec<u32> = blobs.iter().map(|b| b.id).collect();
        assert!(these.iter().all(|&id| id != 0));
        // The same markers keep their IDs from frame to frame.
        assert_eq!(*ids.get_or_insert_with(|| these.clone()), these);
    }
    let ids = ids.expect("frames");
    assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);
    let s = state(&sock, 1);
    assert!(s.detect.frames_detected >= frames.len() as u32);
    assert!(s.detect.blobs_filtered >= frames.len() as u32);
}

#[test]
fn a_scheduled_sensor_gives_frame_sync_and_dark_frames() {
    let epoch = Instant::now();
    let scene = Scene {
        mac: FAKE_MAC,
        analytic: true,
        epoch: Some(epoch),
    };
    let board = Board::spawn(quiet(), Arc::new(scene)).expect("board starts");
    let sock = host(&board);
    let frames = blob_frames(&sock, 0.5);
    assert!(frames.len() > 30, "{} blob frames", frames.len());
    let mut dark = 0;
    let mut last_k = 0;
    for (flags, sync, _) in &frames {
        let sync = sync.expect("a scheduled frame carries its sync");
        assert!(sync.k > last_k, "k goes up: {} after {last_k}", sync.k);
        last_k = sync.k;
        assert_eq!(sync.capture_ns, sync.k * PERIOD.as_nanos() as u64 + 500_000);
        assert_eq!(sync.locked, sync.k > 5);
        let is_dark = flags & FrameBlobs::DARK != 0;
        assert_eq!(is_dark, sync.k.is_multiple_of(10), "frame k {}", sync.k);
        dark += usize::from(is_dark);
    }
    assert!(dark >= 3, "{dark} dark frames");
}

#[test]
fn late_datagrams_are_held_for_their_delay_in_order() {
    const DELAY: Duration = Duration::from_millis(40);
    let cfg = BoardConfig {
        link: LinkConfig {
            late: Some(Late {
                share: 0.5,
                delay: DELAY,
                spread: Duration::ZERO,
            }),
            ..LinkConfig::default()
        },
        detect: DetectSettings {
            enabled: false,
            ..DetectSettings::DEFAULT
        },
        ..quiet()
    };
    let scene = Scene {
        mac: FAKE_MAC,
        analytic: false,
        epoch: None,
    };
    let board = Board::spawn(cfg, Arc::new(scene)).expect("board starts");
    let sock = host(&board);
    sock.set_read_timeout(Some(Duration::from_millis(2)))
        .expect("timeout");
    const N: u32 = 100;
    let mut sent = Vec::new();
    // seq, round trip
    let mut answers: Vec<(u32, Duration)> = Vec::new();
    let mut buf = [0u8; MAX_DATAGRAM];
    let start = Instant::now();
    while answers.len() < N as usize && start.elapsed() < Duration::from_secs(5) {
        if sent.len() < N as usize
            && start.elapsed() >= Duration::from_millis(3) * sent.len() as u32
        {
            request(&sock, sent.len() as u32, Op::GetState);
            sent.push(Instant::now());
        }
        if let Ok(n) = sock.recv(&mut buf)
            && let Ok(Message::Response(r)) = Message::decode(&buf[..n])
        {
            answers.push((r.seq, sent[r.seq as usize].elapsed()));
        }
    }
    assert_eq!(answers.len(), N as usize, "every answer arrives");
    let (late, prompt): (Vec<_>, Vec<_>) = answers.iter().partition(|(_, rtt)| *rtt >= DELAY);
    // Half of them, binomial: σ = 5.
    assert!(
        (30..=70).contains(&late.len()),
        "{} late of {N}",
        late.len()
    );
    assert!(
        prompt.iter().all(|(_, rtt)| *rtt < DELAY / 2),
        "prompt answers: {prompt:?}"
    );
    assert!(
        late.iter().all(|(_, rtt)| *rtt < DELAY + DELAY / 2),
        "late answers: {late:?}"
    );
    // Held for the same time, so they come out in the order they were sent; the prompt ones
    // overtook them.
    assert!(late.windows(2).all(|w| w[0].0 < w[1].0), "{late:?}");
    let first_late = late[0].0;
    assert!(answers.iter().position(|a| a.0 == first_late) > Some(0));
}
