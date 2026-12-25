//! The whole program but its command line: a simulated camera board that films the board on the
//! screen, held by a hand that does what the phone's page says.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use espion_lens::{
    board::Board,
    lens::Lens,
    progress::{Hint, Place},
    result::File,
    run::{self, Config, words},
    sim::{self, Camera, Hold, Random},
    web::Web,
};
use espion_proto::cam::{Blob, CameraSettings, Encoding, State};
use espion_server::client::Client;
use espion_sim::board::{self as sim_board, BoardConfig, Capture, Sensor};
use nalgebra::Vector2;

const BOARD: Board = Board::new(1920, 1080);
const REST: Hold = Hold {
    at: Vector2::new(0.0, 0.0),
    distance: 1.25,
    tilt: 5.0,
    side: 200.0,
    turn: 0.0,
};

/// A hand with a camera: it goes slowly to where it is told.
struct Hand {
    camera: Camera,
    /// Where it is, since when, and where it goes.
    at: Mutex<(Hold, Instant, Hold)>,
    random: Mutex<Random>,
}

fn polar(h: &Hold) -> Vector2<f64> {
    let s = h.side.to_radians();
    Vector2::new(s.cos(), s.sin()) * h.tilt
}

impl Hand {
    fn go(&self, to: impl FnOnce(Hold) -> Hold) {
        let mut at = self.at.lock().expect("no panic");
        at.2 = to(at.0);
    }
}

impl Sensor for Hand {
    fn render(&self, c: &CameraSettings, encoding: Encoding, capture: &Capture, out: &mut Vec<u8>) {
        assert_eq!(encoding, Encoding::Raw8);
        if (c.width, c.height) != (1280, 800) {
            out.clear();
            out.resize(usize::from(c.width) * usize::from(c.height), 8);
            return;
        }
        let pose = {
            let mut at = self.at.lock().expect("no panic");
            let (a, since, b) = *at;
            let dt = capture
                .at
                .saturating_duration_since(since)
                .as_secs_f64()
                .min(0.3);
            let near = |a: f64, b: f64, speed: f64| a + (b - a).clamp(-speed * dt, speed * dt);
            let (p, q) = (polar(&a), polar(&b));
            let tilt = p + (q - p) * (18.0 * dt / (q - p).norm().max(1e-9)).min(1.0);
            let now = Hold {
                at: a.at + (b.at - a.at) * (0.8 * dt),
                distance: near(a.distance, b.distance, 0.3),
                tilt: tilt.norm(),
                side: tilt.y.atan2(tilt.x).to_degrees(),
                turn: near(a.turn, b.turn, 20.0),
            };
            *at = (now, capture.at, b);
            now.pose()
        };
        let light = f64::from(c.exposure_lines) * f64::from(c.gain_sixteenths);
        let mut random = self.random.lock().expect("no panic");
        *out = self.camera.picture(&pose, 0.03 * light, 1.0, &mut random);
    }

    fn blobs(&self, _: &CameraSettings, _: &Capture, _: &mut Vec<Blob>) -> bool {
        true
    }
}

/// Where someone who reads `hint` holds the camera.
fn follow(hint: &str, now: Hold, roam: &mut Random) -> Hold {
    let sides = [
        (Place::Right, 0.0),
        (Place::BottomRight, 45.0),
        (Place::Bottom, 90.0),
        (Place::BottomLeft, 135.0),
        (Place::Left, 180.0),
        (Place::TopLeft, 225.0),
        (Place::Top, 270.0),
        (Place::TopRight, 315.0),
    ];
    if let Some((_, side)) = sides.iter().find(|(p, _)| words(Hint::From(*p)) == hint) {
        return Hold {
            tilt: 33.0,
            side: *side,
            ..now
        };
    }
    if hint == words(Hint::Straight) {
        return Hold { tilt: 0.0, ..now };
    }
    if hint == words(Hint::Turn) {
        return Hold {
            turn: now.turn + 40.0,
            tilt: 8.0,
            ..now
        };
    }
    if hint == words(Hint::KeepMoving) {
        return Hold {
            at: Vector2::new(roam.unit() - 0.5, 0.4 * (roam.unit() - 0.5)),
            distance: 0.9 + 0.7 * roam.unit(),
            tilt: 35.0 * roam.unit(),
            side: 360.0 * roam.unit(),
            ..now
        };
    }
    if hint.starts_with("Move closer") {
        return Hold {
            distance: 0.9,
            tilt: 5.0,
            ..now
        };
    }
    now
}

/// The program with one simulated camera, on free ports of the loopback.
struct Program {
    hand: Arc<Hand>,
    camera: sim_board::Board,
    pages: SocketAddr,
    stop: Arc<AtomicBool>,
    out: PathBuf,
    running: Option<JoinHandle<Vec<PathBuf>>>,
}

impl Program {
    fn start(name: &str) -> Self {
        let hand = Arc::new(Hand {
            camera: Camera::new(BOARD, &sim::lens(), sim::screen(), 0.2),
            at: Mutex::new((REST, Instant::now(), REST)),
            random: Mutex::new(Random(5)),
        });
        let cfg = BoardConfig {
            bind: "[::1]:0".parse().expect("an address"),
            ..BoardConfig::default()
        };
        let camera = sim_board::Board::spawn(cfg, hand.clone()).expect("a board");
        let out =
            std::env::temp_dir().join(format!("espion-lens-test-{}-{name}", std::process::id()));
        let web = Web::start("127.0.0.1:0".parse().expect("an address")).expect("pages");
        web.set_url("https://example.test/".into());
        let pages = web.addr();
        let stop = Arc::new(AtomicBool::new(false));
        let cfg = Config {
            cameras: vec![camera.addr()],
            out: out.clone(),
        };
        let stopped = stop.clone();
        let running = thread::spawn(move || run::run(&cfg, &web, &stopped).expect("runs"));
        Self {
            hand,
            camera,
            pages,
            stop,
            out,
            running: Some(running),
        }
    }

    fn ask(&self, what: &str) -> (u16, Vec<u8>) {
        let mut s = TcpStream::connect(self.pages).expect("the pages answer");
        write!(
            s,
            "{what} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .expect("sent");
        let mut all = Vec::new();
        s.read_to_end(&mut all).expect("an answer");
        let end = all
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("a header")
            + 4;
        let code = String::from_utf8_lossy(&all[9..12])
            .parse()
            .expect("a code");
        (code, all.split_off(end))
    }

    fn json(&self, path: &str) -> serde_json::Value {
        serde_json::from_slice(&self.ask(&format!("GET {path}")).1).expect("JSON")
    }

    /// Keeps both pages open until `until` holds for the phone's status.
    fn wait(
        &self,
        seconds: u64,
        phone: bool,
        mut until: impl FnMut(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let end = Instant::now() + Duration::from_secs(seconds);
        loop {
            let shown = self.json("/shown?w=1920&h=1080");
            let s = if phone { self.json("/status") } else { shown };
            if until(&s) {
                return s;
            }
            assert!(Instant::now() < end, "still {s}");
            thread::sleep(Duration::from_millis(60));
        }
    }

    fn end(&mut self) -> Vec<PathBuf> {
        self.running
            .take()
            .expect("running")
            .join()
            .expect("no panic")
    }

    /// The camera's settings now.
    fn settings(&self) -> State {
        let c = Client::connect(self.camera.addr(), || {}).expect("connects");
        c.wait_until(Duration::from_secs(3), |s| s.state.is_some())
            .and_then(|s| s.state)
            .expect("it answers")
    }

    fn assert_restored(&self) {
        let s = self.settings();
        let d = BoardConfig::default();
        assert_eq!(
            (s.camera.width, s.camera.readout),
            (d.camera.width, d.camera.readout)
        );
        assert_eq!(s.camera.auto_exposure, d.camera.auto_exposure);
        assert_eq!(s.stream, d.stream);
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.out);
    }
}

#[test]
fn a_phone_guides_a_hand_to_the_lens() {
    let mut p = Program::start("guided");
    assert_eq!(p.json("/shown?w=1920&h=1080")["phase"], "connect");
    assert!(p.ask("GET /qr.svg").1.starts_with(b"<?xml"));
    let png = p.ask("GET /board.png?w=1920&h=1080");
    assert!(png.0 == 200 && png.1.starts_with(b"\x89PNG"));
    assert_eq!(p.ask("GET /board.png?w=99999&h=1080").0, 400);
    // The phone's first question starts the search; the camera then sees the board.
    let mut roam = Random(9);
    let mut last = (String::new(), Instant::now());
    let mut bar = 0.0;
    let s = p.wait(180, true, |s| {
        let hint = s["hint"].as_str().expect("a hint").to_owned();
        if s["phase"] == "measure" {
            let b = s["bar"].as_f64().expect("a bar");
            assert!(b >= bar, "the bar went back");
            bar = b;
        }
        if hint != last.0 || last.1.elapsed() > Duration::from_secs(2) {
            p.hand.go(|now| follow(&hint, now, &mut roam));
            last = (hint, Instant::now());
        }
        s["phase"] == "done"
    });
    println!("{}", s["report"].as_str().expect("a report"));
    assert!(p.ask("GET /picture.jpg").1.starts_with(b"\xff\xd8"));
    p.assert_restored();
    assert_eq!(p.ask("POST /press/quit").0, 204);
    let written = p.end();
    let text = std::fs::read_to_string(&written[0]).expect("a file");
    let f: File = toml::from_str(&text).expect("TOML");
    let mut lens = Lens::pinhole(1280, 800, 1.0);
    (lens.fx, lens.fy, lens.cx, lens.cy) = (f.full.fx, f.full.fy, f.full.cx, f.full.cy);
    (lens.p1, lens.p2) = (f.distortion.p1, f.distortion.p2);
    lens.k[..f.distortion.k.len()].copy_from_slice(&f.distortion.k);
    let apart = lens.apart(&sim::lens()).expect("covers");
    println!("{apart:?}");
    assert!(apart.median < 0.1 && apart.corner < 0.5, "{apart:?}");
}

#[test]
fn a_lost_phone_moves_the_hints_to_the_screen_and_a_stop_gives_the_camera_back() {
    let mut p = Program::start("stopped");
    let s = p.wait(30, true, |s| s["phase"] == "measure");
    assert_eq!(s["camera"].as_str().map(str::len), Some(5));
    assert_eq!(p.settings().camera.width, 1280);
    assert_eq!(p.json("/shown?w=1920&h=1080")["panel"], false);
    // The phone stops asking.
    let s = p.wait(12, false, |s| s["panel"] == true);
    assert_eq!(s["phase"], "measure");
    p.stop.store(true, Ordering::Relaxed);
    assert!(p.end().is_empty());
    p.assert_restored();
}
