//! The measurement from the first page to the last result: which camera sees the board, its
//! frames through a [`Session`], the solves beside them, the pages told about it.

use std::{
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use espion_server::link::find;

use crate::{
    board::Board,
    camera::{Camera, HEIGHT, WIDTH, short},
    detect::Detector,
    keep::CORNERS_MIN,
    progress::{Hint, Place},
    result::{self, File},
    session::{Outcome, Seen, Session, Solved},
    web::{Phase, Press, Status, Web},
};

/// A camera is the one held in front of the board when it shows it in this many pictures in a row.
const SHOWN: u32 = 3;
/// The network is searched again after this long without a camera that sees the board.
const SEARCH: Duration = Duration::from_secs(5);
/// The pages' live picture: this often.
const LIVE: Duration = Duration::from_millis(110);
/// After this long the frames so far are offered.
const OVERDUE: Duration = Duration::from_secs(240);
/// A camera silent this long is given up.
const SILENT: Duration = Duration::from_secs(5);
/// Nobody shows a board to a camera for this long: the program ends, so no camera is left in
/// another mode for ever.
const IDLE: Duration = Duration::from_secs(900);

pub struct Config {
    /// The cameras to look at; none: every one found on the network.
    pub cameras: Vec<SocketAddr>,
    /// Where the results go.
    pub out: PathBuf,
}

/// What is going on.
enum Stage {
    Connect,
    Search(Search),
    Measure(Box<Measure>),
    Solve(Receiver<Option<Outcome>>, [u8; 6]),
    Done(String),
}

struct Search {
    /// The cameras looked at, with how often in a row each showed the board.
    cameras: Vec<(Camera, u32)>,
    found: Option<Receiver<io::Result<Vec<SocketAddr>>>>,
    searched: Instant,
    since: Instant,
}

struct Measure {
    camera: Camera,
    mac: [u8; 6],
    session: Session,
    board: Board,
    detector: Detector,
    solving: Option<Receiver<Option<Solved>>>,
    since: Instant,
    /// When its last picture came.
    heard: Instant,
}

/// Runs until `stop` is set or a page ends it; returns the files written. Every camera has its own
/// settings back when it returns.
pub fn run(cfg: &Config, web: &Web, stop: &AtomicBool) -> io::Result<Vec<PathBuf>> {
    let mut runner = Runner {
        cfg,
        web,
        written: Vec::new(),
        live: Instant::now(),
        pictures: 0,
        small: Vec::new(),
    };
    let mut stage = Stage::Connect;
    while !stop.load(Ordering::Relaxed) {
        let press = web.presses.try_recv().ok();
        if press == Some(Press::Quit) {
            break;
        }
        stage = match runner.step(stage, press)? {
            Some(s) => s,
            None => break,
        };
    }
    web.set_status(Status {
        phase: Phase::Ended,
        hint: "The measurement has ended.".into(),
        ..Status::default()
    });
    Ok(runner.written)
}

struct Runner<'a> {
    cfg: &'a Config,
    web: &'a Web,
    written: Vec<PathBuf>,
    live: Instant,
    pictures: u64,
    small: Vec<u8>,
}

impl Runner<'_> {
    /// One turn of the loop; `None` ends it.
    fn step(&mut self, stage: Stage, press: Option<Press>) -> io::Result<Option<Stage>> {
        Ok(Some(match stage {
            Stage::Connect => {
                self.web.set_status(Status {
                    phase: Phase::Connect,
                    hint: "Open this page on your phone.".into(),
                    ..Status::default()
                });
                if self.web.phone() || press == Some(Press::Start) {
                    Stage::Search(self.search())
                } else {
                    thread::sleep(Duration::from_millis(50));
                    Stage::Connect
                }
            }
            Stage::Search(s) => return self.look(s),
            Stage::Measure(m) => self.measure(m, press)?,
            Stage::Solve(result, mac) => match result.recv_timeout(Duration::from_millis(100)) {
                Ok(outcome) => Stage::Done(self.finish(mac, outcome)?),
                Err(mpsc::RecvTimeoutError::Timeout) => Stage::Solve(result, mac),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("the last solve failed"));
                }
            },
            Stage::Done(report) => match press {
                Some(Press::Next | Press::Again) => Stage::Search(self.search()),
                _ => {
                    thread::sleep(Duration::from_millis(50));
                    Stage::Done(report)
                }
            },
        }))
    }

    fn search(&self) -> Search {
        let now = Instant::now();
        let mut s = Search {
            cameras: Vec::new(),
            found: None,
            searched: now,
            since: now,
        };
        if self.cfg.cameras.is_empty() {
            s.found = Some(discover());
        } else {
            add(&mut s.cameras, &self.cfg.cameras);
        }
        s
    }

    /// The cameras looked at one after the other for the board.
    fn look(&mut self, mut s: Search) -> io::Result<Option<Stage>> {
        if s.since.elapsed() > IDLE {
            return Ok(None);
        }
        if let Some(found) = &s.found
            && let Ok(found) = found.try_recv()
        {
            add(&mut s.cameras, &found?);
            s.found = None;
            s.searched = Instant::now();
        }
        if s.found.is_none() && self.cfg.cameras.is_empty() && s.searched.elapsed() > SEARCH {
            s.found = Some(discover());
        }
        // Nodes that are no camera never answer, and a camera may go.
        s.cameras
            .retain(|(c, _)| c.connected() || s.searched.elapsed() < Duration::from_secs(2));
        let names: Vec<String> = s
            .cameras
            .iter()
            .filter_map(|(c, _)| c.mac().map(short))
            .collect();
        let refused = s.cameras.iter().find_map(|(c, _)| {
            Some(format!(
                "{} refused its settings: {}",
                short(c.mac()?),
                c.refusal()?
            ))
        });
        self.web.set_status(Status {
            phase: Phase::Search,
            hint: if self.web.screen().is_none() {
                "Open the board on the screen.".into()
            } else if names.is_empty() {
                "Looking for cameras on the network.".into()
            } else {
                "Hold a camera 15 to 35 cm from the screen.".into()
            },
            camera: names.join(", "),
            report: refused.unwrap_or_default(),
            ..Status::default()
        });
        let Some((w, h)) = self.web.screen() else {
            thread::sleep(Duration::from_millis(50));
            return Ok(Some(Stage::Search(s)));
        };
        let board = Board::new(w, h);
        let detector = Detector::new(&board).map_err(io::Error::other)?;
        if s.cameras.is_empty() {
            thread::sleep(Duration::from_millis(50));
        }
        let mut chosen = None;
        for (i, (camera, shown)) in s.cameras.iter_mut().enumerate() {
            let Some(p) = camera.picture(Duration::from_millis(20)) else {
                continue;
            };
            let seen = detector.corners(p.pixels, WIDTH.into(), HEIGHT.into());
            *shown = if seen.len() >= CORNERS_MIN {
                *shown + 1
            } else {
                0
            };
            if *shown >= SHOWN {
                chosen = Some(i);
                break;
            }
        }
        let Some(i) = chosen else {
            return Ok(Some(Stage::Search(s)));
        };
        // The others get their settings back here.
        let (camera, _) = s.cameras.swap_remove(i);
        let mac = camera.mac().expect("it sent pictures");
        camera.measure();
        let now = Instant::now();
        Ok(Some(Stage::Measure(Box::new(Measure {
            camera,
            mac,
            session: Session::new(board, WIDTH, HEIGHT),
            board,
            detector,
            solving: None,
            since: now,
            heard: now,
        }))))
    }

    fn measure(&mut self, mut m: Box<Measure>, press: Option<Press>) -> io::Result<Stage> {
        // A screen of another size shows another board.
        if self
            .web
            .screen()
            .is_some_and(|s| s != (m.board.width, m.board.height))
        {
            return Ok(Stage::Search(self.search()));
        }
        if press == Some(Press::Again) {
            m.session = Session::new(m.board, WIDTH, HEIGHT);
            m.solving = None;
            m.since = Instant::now();
        }
        if press == Some(Press::Next) || m.since.elapsed() > IDLE || m.heard.elapsed() > SILENT {
            return Ok(Stage::Search(self.search()));
        }
        if let Some(r) = &m.solving {
            match r.try_recv() {
                Ok(solved) => {
                    if let Some(s) = solved {
                        m.session.take(s);
                    }
                    m.solving = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => m.solving = None,
            }
        }
        if m.session.progress().done() || (press == Some(Press::Finish) && m.session.frames().1 > 0)
        {
            let work = m.session.all();
            self.web.set_status(Status {
                phase: Phase::Solve,
                hint: "Hold on, the last step takes a few seconds.".into(),
                camera: short(m.mac),
                bar: 1.0,
                ..Status::default()
            });
            // The camera gets its settings back here.
            return Ok(Stage::Solve(beside(move || work.finish()), m.mac));
        }
        let seen = {
            let Some(p) = m.camera.picture(Duration::from_millis(50)) else {
                return Ok(Stage::Measure(m));
            };
            m.heard = Instant::now();
            let corners = m.detector.corners(p.pixels, WIDTH.into(), HEIGHT.into());
            let seen = m.session.frame(p.at_us, p.exposure_us, corners);
            if self.live.elapsed() >= LIVE {
                self.live = Instant::now();
                self.picture(p.pixels);
            }
            seen
        };
        if m.solving.is_none()
            && let Some(w) = m.session.work()
        {
            m.solving = Some(beside(move || w.solve()));
        }
        self.web.set_status(self.status(&m, &seen));
        Ok(Stage::Measure(m))
    }

    /// The picture for the pages, half the size.
    fn picture(&mut self, pixels: &[u8]) {
        let w = usize::from(WIDTH);
        self.small.clear();
        for rows in pixels.chunks_exact(2 * w) {
            let (a, b) = rows.split_at(w);
            let (a, b) = (a.as_chunks::<2>().0, b.as_chunks::<2>().0);
            self.small.extend(a.iter().zip(b).map(|(a, b)| {
                let sum: u16 = a.iter().chain(b).map(|&v| u16::from(v)).sum();
                (sum / 4) as u8
            }));
        }
        let mut out = Vec::new();
        let size = (WIDTH / 2, HEIGHT / 2);
        let done = jpeg_encoder::Encoder::new(&mut out, 65).encode(
            &self.small,
            size.0,
            size.1,
            jpeg_encoder::ColorType::Luma,
        );
        if done.is_ok() {
            self.pictures += 1;
            self.web.set_picture(out);
        }
    }

    fn status(&self, m: &Measure, seen: &Seen) -> Status {
        let progress = m.session.progress();
        let parts = progress.parts();
        let step = seen.corners.len().div_ceil(300).max(1);
        let solved = m.session.solved();
        Status {
            phase: Phase::Measure,
            hint: words(m.session.hint()),
            camera: short(m.mac),
            bar: progress.bar(),
            parts: [parts.picture, parts.tilt, parts.turn, parts.stable],
            cells: progress.cells().collect(),
            sides: progress.sides().to_vec(),
            corners: seen
                .corners
                .iter()
                .step_by(step)
                .map(|c| {
                    [
                        (c.pixel.x / f64::from(WIDTH)) as f32,
                        (c.pixel.y / f64::from(HEIGHT)) as f32,
                    ]
                })
                .collect(),
            picture: self.pictures,
            frames: m.session.frames().0 + m.session.frames().1,
            seconds: m.since.elapsed().as_secs(),
            overdue: m.since.elapsed() > OVERDUE,
            lens: solved.map(|s| [s.lens.fx, s.lens.fy, s.lens.cx, s.lens.cy]),
            error: solved.and_then(|s| s.error),
            report: String::new(),
        }
    }

    /// Saves and reports the lens; the report.
    fn finish(&mut self, mac: [u8; 6], outcome: Option<Outcome>) -> io::Result<String> {
        let report = match outcome {
            None => "These frames don't give a lens. Measure this camera again.".to_owned(),
            Some(o) => {
                let path = File::new(mac, &o, SystemTime::now()).save(&self.cfg.out)?;
                let report = format!("{}\n  saved in {}", result::report(mac, &o), path.display());
                self.written.push(path);
                report
            }
        };
        println!("{report}");
        self.web.set_status(Status {
            phase: Phase::Done,
            hint: "Done".into(),
            camera: short(mac),
            bar: 1.0,
            report: report.clone(),
            ..Status::default()
        });
        Ok(report)
    }
}

fn add(cameras: &mut Vec<(Camera, u32)>, at: &[SocketAddr]) {
    for &a in at {
        if cameras.iter().any(|(c, _)| c.addr() == a) {
            continue;
        }
        match Camera::connect(a) {
            Ok(c) => cameras.push((c, 0)),
            Err(e) => eprintln!("{a}: {e}"),
        }
    }
}

fn discover() -> Receiver<io::Result<Vec<SocketAddr>>> {
    beside(find::discover)
}

/// Runs `work` on a thread of its own.
fn beside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(work());
    });
    result
}

/// A hint in words.
pub fn words(h: Hint) -> String {
    let place = |p: Place| match p {
        Place::Right => "right",
        Place::BottomRight => "bottom right",
        Place::Bottom => "bottom",
        Place::BottomLeft => "bottom left",
        Place::Left => "left",
        Place::TopLeft => "top left",
        Place::Top => "top",
        Place::TopRight => "top right",
        Place::Middle => "middle",
    };
    match h {
        Hint::ShowBoard => "Point the camera at the screen.".into(),
        Hint::Slower => "Slower.".into(),
        Hint::Straight => "Look straight at the screen.".into(),
        Hint::From(Place::Top) => "Look down at the screen from above.".into(),
        Hint::From(Place::Bottom) => "Look up at the screen from below.".into(),
        Hint::From(p) => format!("Look at the screen from the {}.", place(p)),
        Hint::Turn => "Turn the camera on its side.".into(),
        Hint::Fill(p) => format!(
            "Move closer, until the board fills the {} of the picture.",
            place(p)
        ),
        Hint::KeepMoving => "Keep moving slowly: other places, angles and distances.".into(),
        Hint::Done => "Done".into(),
    }
}
