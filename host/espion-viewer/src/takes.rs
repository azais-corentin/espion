//! The takes on the pipeline's thread: recordings kept to be used again
//! ([`espion_server::take`]). One sets the cameras up as its kind asks, starts once they are
//! steady, and is looked through on a thread of its own when it ends.

use std::{
    io,
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use espion_calib::Wand;
use espion_server::{
    session::{Pictures, Session},
    take::{self, About, Kind},
};

use crate::{fmt, worker::Tone};

/// The cameras must have been as asked for this long: a poll is 250 ms, and their exposure
/// settles meanwhile.
const STEADY: Duration = Duration::from_millis(2500);
/// A take starts after this long even so.
const PATIENCE: Duration = Duration::from_secs(20);
/// Each half of the empty room: LEDs lit, then dark.
pub const EMPTY_HALF: Duration = Duration::from_secs(20);

/// What the window asks the cameras for outside a take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Wanted {
    pub video: bool,
    pub room_light: bool,
    pub leds: bool,
}

/// The take under way as the window shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    pub kind: Kind,
    /// `None` while the cameras get ready.
    pub since: Option<Instant>,
    pub bytes: u64,
    /// Datagrams the disk could not keep up with.
    pub left_out: u64,
}

/// A finished take.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub kind: Kind,
    /// One line on how whole it is, and whether something is wrong with it.
    pub text: String,
    pub good: bool,
}

/// The takes as the window shows them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TakesView {
    /// Where they go.
    pub root: PathBuf,
    pub running: Option<Running>,
    /// Takes being looked through.
    pub finishing: usize,
    /// Oldest first.
    pub done: Vec<Done>,
}

enum Phase {
    Ready {
        asked: Instant,
        steady: Option<Instant>,
    },
    Recording {
        dir: PathBuf,
        since: Instant,
    },
}

/// What happened, for the calibration that runs beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Started(Kind),
    Ended(Kind),
}

pub struct Takes {
    root: PathBuf,
    wand: Wand,
    wanted: Wanted,
    running: Option<(Kind, Phase)>,
    finishing: Vec<(Kind, JoinHandle<io::Result<About>>)>,
    done: Vec<Done>,
    /// The last wand take, whose calibration is saved beside it.
    calibrated_from: Option<PathBuf>,
}

impl Takes {
    pub fn new(root: PathBuf, wand: Wand) -> Self {
        Self {
            root,
            wand,
            wanted: Wanted::default(),
            running: None,
            finishing: Vec::new(),
            done: Vec::new(),
            calibrated_from: None,
        }
    }

    /// The last wand take's folder.
    pub fn calibrated_from(&self) -> Option<&Path> {
        self.calibrated_from.as_deref()
    }

    /// The window's switches: they hold again when a take ends.
    pub fn want(&mut self, session: &mut Session, to: impl FnOnce(&mut Wanted)) {
        to(&mut self.wanted);
        self.set(session);
    }

    /// Whether the LEDs are lit now.
    fn leds(&self) -> bool {
        match &self.running {
            Some((Kind::EmptyRoom, Phase::Recording { since, .. })) => since.elapsed() < EMPTY_HALF,
            Some(_) => true,
            None => self.wanted.leds,
        }
    }

    /// The cameras as the take under way asks, else as the window does.
    fn set(&self, session: &mut Session) {
        session.set_leds(self.leds());
        match &self.running {
            Some((kind, _)) => {
                session.set_video(kind.pictures());
                session.set_room_light(false);
            }
            None => {
                session.set_video(if self.wanted.video {
                    Pictures::Live
                } else {
                    Pictures::None
                });
                session.set_room_light(self.wanted.room_light);
            }
        }
    }

    pub fn start(&mut self, session: &mut Session, kind: Kind) {
        if self.running.is_none() {
            let asked = Instant::now();
            self.running = Some((
                kind,
                Phase::Ready {
                    asked,
                    steady: None,
                },
            ));
            self.set(session);
        }
    }

    /// The cameras send what is asked, exposed for the markers.
    fn steady(&self, session: &Session) -> bool {
        let boards = session.pipeline().boards();
        !boards.is_empty()
            && session.links().all(|(_, l)| l.ready || !l.answered)
            && boards.iter().filter_map(|b| b.state.as_ref()).all(|s| {
                s.camera.auto_exposure && s.leds.is_none_or(|l| l.settings.enabled == self.leds())
            })
    }

    /// Time passed: a take whose cameras are ready starts, one that is over ends.
    pub fn poll(
        &mut self,
        session: &mut Session,
        events: &mut Vec<(Tone, String)>,
    ) -> Option<Change> {
        self.finished(false, events);
        let steady = self.steady(session);
        let (kind, phase) = self.running.as_mut()?;
        let kind = *kind;
        match phase {
            Phase::Ready { asked, steady: at } => {
                *at = steady.then(|| at.unwrap_or_else(Instant::now));
                let late = asked.elapsed() > PATIENCE;
                if !late && at.is_none_or(|t| t.elapsed() < STEADY) {
                    return None;
                }
                let (dir, recorder) = match take::start(&self.root, kind, &self.wand) {
                    Ok(t) => t,
                    Err(e) => {
                        events.push((
                            Tone::Error,
                            format!("Cannot record in {}: {e}", self.root.display()),
                        ));
                        self.running = None;
                        self.set(session);
                        return None;
                    }
                };
                if late {
                    events.push((
                        Tone::Warning,
                        "Recording although a camera is not set up as asked (see its health)"
                            .to_owned(),
                    ));
                }
                session.record(recorder);
                if kind == Kind::Wand {
                    self.calibrated_from = Some(dir.clone());
                }
                let since = Instant::now();
                self.running = Some((kind, Phase::Recording { dir, since }));
                events.push((Tone::Info, "Recording started".to_owned()));
                Some(Change::Started(kind))
            }
            Phase::Recording { since, .. } => {
                if kind != Kind::EmptyRoom {
                    return None;
                }
                if since.elapsed() >= 2 * EMPTY_HALF {
                    return self.stop(session);
                }
                self.set(session);
                None
            }
        }
    }

    /// Ends the take under way.
    pub fn stop(&mut self, session: &mut Session) -> Option<Change> {
        let (kind, phase) = self.running.take()?;
        self.set(session);
        let Phase::Recording { dir, .. } = phase else {
            return None;
        };
        let recorder = session.stop_recording()?;
        let rig = session.pipeline().rig().clone();
        let thread = thread::spawn(move || take::finish(&dir, recorder, &rig));
        self.finishing.push((kind, thread));
        Some(Change::Ended(kind))
    }

    /// The takes that were looked through (with `wait`, all of them).
    pub fn finished(&mut self, wait: bool, events: &mut Vec<(Tone, String)>) {
        let mut i = 0;
        while i < self.finishing.len() {
            if !wait && !self.finishing[i].1.is_finished() {
                i += 1;
                continue;
            }
            let (kind, thread) = self.finishing.remove(i);
            let result = thread
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("its thread failed")));
            let done = match result {
                Ok(about) => summary(kind, &about),
                Err(e) => Done {
                    kind,
                    text: format!("Not saved whole: {e}"),
                    good: false,
                },
            };
            let tone = if done.good {
                Tone::Success
            } else {
                Tone::Warning
            };
            events.push((tone, format!("{}: {}", title(kind), done.text)));
            self.done.push(done);
        }
    }

    pub fn view(&self, session: &Session) -> TakesView {
        TakesView {
            root: self.root.clone(),
            running: self.running.as_ref().map(|(kind, phase)| Running {
                kind: *kind,
                since: match phase {
                    Phase::Ready { .. } => None,
                    Phase::Recording { since, .. } => Some(*since),
                },
                bytes: session.recorder().map_or(0, |r| r.bytes()),
                left_out: session.recorder().map_or(0, |r| r.written().left_out),
            }),
            finishing: self.finishing.len(),
            done: self.done.clone(),
        }
    }
}

/// The least share of a take's pictures, and of its frames on the common clock, for it to be good.
const WHOLE: f64 = 0.98;
/// The least share of its frames with the board's blobs: a board's detector gives up on some when
/// much of the picture is bright, and their pictures are there all the same.
const BLOBS: f64 = 0.8;

/// A take's figures in a line: the worst camera's.
fn summary(kind: Kind, about: &About) -> Done {
    let worst = |f: &dyn Fn(&take::CameraAbout) -> f64| {
        about.camera.iter().map(f).fold(f64::INFINITY, f64::min)
    };
    let share = |n: u64, of: u64| if of == 0 { 0.0 } else { n as f64 / of as f64 };
    // A camera that went silent has no gap to show it: the others sent more.
    let span = |c: &take::CameraAbout| c.frames + c.missing;
    let most = about.camera.iter().map(span).max().unwrap_or(0);
    let stopped = about.camera.iter().find(|c| share(span(c), most) < WHOLE);
    let blobs = worst(&|c| share(c.frames, most));
    let locked = worst(&|c| 1.0 - share(c.unlocked, c.frames.max(1)));
    let pictures = worst(&|c| share(c.pictures, most).min(1.0));
    // Exact pixels are a sample of the frames.
    let every = kind.pictures() == Pictures::Every;
    let good = !about.camera.is_empty()
        && stopped.is_none()
        && about.left_out == 0
        && blobs >= BLOBS
        && locked >= WHOLE
        && if every {
            pictures >= WHOLE
        } else {
            pictures > 0.0
        };
    let mut text = format!("{:.0} s, ", about.seconds);
    text += &if every {
        format!("{} of the pictures", fmt::percent(pictures))
    } else {
        let n = about.camera.iter().map(|c| c.pictures).min().unwrap_or(0);
        format!("{} exact pictures from each camera", fmt::count(n))
    };
    text += &format!(", blobs in {} of the frames", fmt::percent(blobs));
    if let Some(c) = stopped {
        let end = c.mac.len().saturating_sub(5);
        text += &format!(
            ", camera {} was there only {:.0} s of it",
            &c.mac[end..],
            about.seconds * share(span(c), most)
        );
    }
    if locked < WHOLE {
        text += &format!(", clock locked in {}", fmt::percent(locked));
    }
    if about.left_out > 0 {
        text += &format!(
            ", {} datagrams lost to a slow disk",
            fmt::count(about.left_out)
        );
    }
    Done { kind, text, good }
}

pub const fn title(kind: Kind) -> &'static str {
    match kind {
        Kind::Wand => "Wand calibration",
        Kind::WandCheck => "Second wand session",
        Kind::ExactPixels => "Exact pixels",
        Kind::EmptyRoom => "Empty room",
    }
}

#[cfg(test)]
mod tests {
    use espion_server::take::CameraAbout;

    use super::*;

    /// `78:74` froze halfway: its own frames show no gap.
    #[test]
    fn a_camera_that_goes_silent_is_named() {
        let camera = |mac: &str, frames, missing, pictures| CameraAbout {
            mac: mac.to_owned(),
            frames,
            missing,
            pictures,
            ..CameraAbout::default()
        };
        let mut about = About {
            kind: Kind::Wand,
            date: String::new(),
            protocol: espion_proto::VERSION,
            left_out: 0,
            seconds: 158.4,
            lens_f_px: espion_calib::camera::LENS_F_PX,
            lens: espion_calib::camera::LENS,
            camera: vec![
                camera("e8:f6:0a:eb:78:65", 18348, 588, 18739),
                camera("e8:f6:0a:eb:78:74", 8643, 532, 9145),
            ],
        };
        let d = summary(Kind::Wand, &about);
        assert!(!d.good);
        assert!(
            d.text.contains("camera 78:74 was there only 77 s"),
            "{}",
            d.text
        );
        // Both to the end: good, although each detector gave up on some frames.
        about.camera[1] = camera("e8:f6:0a:eb:78:74", 18100, 800, 18890);
        assert!(summary(Kind::Wand, &about).good);
    }
}
