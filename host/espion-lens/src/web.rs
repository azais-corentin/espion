//! The two pages: the screen's (a QR code, then the board) and the phone's (the progress). Both
//! ask for what they show several times a second, so either may go and come back at any time.

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use qrcode::{QrCode, render::svg};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::board::Board;

/// A page that has not asked for this long is gone.
const GONE: Duration = Duration::from_secs(5);
/// Largest screen a board is drawn for, pixels each way.
const SCREEN_MAX: u32 = 8192;

/// What a page's button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Press {
    /// Start without a phone.
    Start,
    /// Measure this camera again from the beginning.
    Again,
    /// Take the lens from the frames so far.
    Finish,
    /// On to another camera.
    Next,
    /// End the program.
    Quit,
}

/// Where the measurement is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The screen shows the QR code.
    #[default]
    Connect,
    /// No camera sees the board yet.
    Search,
    Measure,
    /// The last solve.
    Solve,
    Done,
    /// The program has ended.
    Ended,
}

/// What the pages show.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub phase: Phase,
    pub hint: String,
    /// The camera measured, or those looked at.
    pub camera: String,
    pub bar: f64,
    /// Picture, tilts, turn, stability.
    pub parts: [f64; 4],
    /// Per cell of the picture, row by row.
    pub cells: Vec<f64>,
    /// Per side of the picture, from the right on downwards; then the straight view.
    pub sides: Vec<f64>,
    /// The corners found in the picture, shares of its width and height.
    pub corners: Vec<[f32; 2]>,
    /// Counts the pictures.
    pub picture: u64,
    pub frames: usize,
    pub seconds: u64,
    /// It has taken long: what is there may do.
    pub overdue: bool,
    /// Focal lengths and centre, and the error on the frames left out.
    pub lens: Option<[f64; 4]>,
    pub error: Option<f64>,
    /// The result, or what went wrong.
    pub report: String,
}

#[derive(Debug, Default)]
struct Seen {
    screen: Option<((u32, u32), Instant)>,
    phone: Option<Instant>,
}

struct Shared {
    status: Mutex<Status>,
    picture: Mutex<Vec<u8>>,
    url: Mutex<Option<String>>,
    seen: Mutex<Seen>,
    presses: Mutex<Sender<Press>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The pages' server; stops when dropped.
pub struct Web {
    shared: Arc<Shared>,
    pub presses: Receiver<Press>,
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Web {
    pub fn start(listen: SocketAddr) -> io::Result<Self> {
        let (press, presses) = mpsc::channel();
        let shared = Arc::new(Shared {
            status: Mutex::default(),
            picture: Mutex::default(),
            url: Mutex::default(),
            seen: Mutex::default(),
            presses: Mutex::new(press),
        });
        let app = Router::new()
            .route("/", get(|| page(include_str!("../assets/phone.html"))))
            .route(
                "/screen",
                get(|| page(include_str!("../assets/screen.html"))),
            )
            .route("/board.png", get(board))
            .route("/qr.svg", get(qr))
            .route("/status", get(status))
            .route("/shown", get(shown))
            .route("/picture.jpg", get(picture))
            .route("/press/{what}", post(press_button))
            .with_state(shared.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = runtime.block_on(tokio::net::TcpListener::bind(listen))?;
        let addr = listener.local_addr()?;
        let (stop, stopped) = oneshot::channel();
        let thread = thread::Builder::new().name("web".into()).spawn(move || {
            runtime.block_on(async move {
                tokio::select! {
                    r = axum::serve(listener, app) => if let Err(e) = r {
                        eprintln!("pages: {e}");
                    },
                    _ = stopped => {}
                }
            });
        })?;
        Ok(Self {
            shared,
            presses,
            addr,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The phone page's address, for the QR code.
    pub fn set_url(&self, url: String) {
        *lock(&self.shared.url) = Some(url);
    }

    pub fn set_status(&self, s: Status) {
        *lock(&self.shared.status) = s;
    }

    pub fn set_picture(&self, jpeg: Vec<u8>) {
        *lock(&self.shared.picture) = jpeg;
    }

    /// The screen page's size, device pixels, while it is open.
    pub fn screen(&self) -> Option<(u32, u32)> {
        let (size, at) = lock(&self.shared.seen).screen?;
        (at.elapsed() < GONE).then_some(size)
    }

    /// Whether a phone (or another browser) shows the progress.
    pub fn phone(&self) -> bool {
        lock(&self.shared.seen)
            .phone
            .is_some_and(|at| at.elapsed() < GONE)
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

const NO_STORE: (header::HeaderName, &str) = (header::CACHE_CONTROL, "no-store");

async fn page(html: &'static str) -> impl IntoResponse {
    let kind = (header::CONTENT_TYPE, "text/html; charset=utf-8");
    ([kind, NO_STORE], html)
}

#[derive(Deserialize)]
struct Size {
    w: u32,
    h: u32,
}

impl Size {
    fn valid(&self) -> bool {
        (400..=SCREEN_MAX).contains(&self.w) && (400..=SCREEN_MAX).contains(&self.h)
    }
}

async fn board(Query(size): Query<Size>) -> Response {
    if !size.valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut out = Vec::new();
    let written = {
        let mut e = png::Encoder::new(&mut out, size.w, size.h);
        e.set_color(png::ColorType::Grayscale);
        e.set_depth(png::BitDepth::Eight);
        e.write_header()
            .and_then(|mut w| w.write_image_data(&Board::new(size.w, size.h).picture()))
    };
    match written {
        Ok(()) => ([(header::CONTENT_TYPE, "image/png"), NO_STORE], out).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn qr(State(s): State<Arc<Shared>>) -> Response {
    let Some(code) = lock(&s.url).as_ref().and_then(|u| QrCode::new(u).ok()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let svg = code.render::<svg::Color>().min_dimensions(400, 400).build();
    ([(header::CONTENT_TYPE, "image/svg+xml"), NO_STORE], svg).into_response()
}

/// The phone's status.
async fn status(State(s): State<Arc<Shared>>) -> Json<Status> {
    lock(&s.seen).phone = Some(Instant::now());
    Json(lock(&s.status).clone())
}

/// The screen's part of the status.
#[derive(Serialize)]
struct Shown {
    phase: Phase,
    url: Option<String>,
    /// The progress is shown here too: no phone does.
    panel: bool,
    hint: String,
    camera: String,
    bar: f64,
    report: String,
}

async fn shown(State(s): State<Arc<Shared>>, Query(size): Query<Size>) -> Json<Shown> {
    let phone = {
        let mut seen = lock(&s.seen);
        if size.valid() {
            seen.screen = Some(((size.w, size.h), Instant::now()));
        }
        seen.phone.is_some_and(|at| at.elapsed() < GONE)
    };
    let url = lock(&s.url).clone();
    let status = lock(&s.status);
    Json(Shown {
        phase: status.phase,
        url,
        panel: !phone,
        hint: status.hint.clone(),
        camera: status.camera.clone(),
        bar: status.bar,
        report: status.report.clone(),
    })
}

async fn picture(State(s): State<Arc<Shared>>) -> Response {
    let jpeg = lock(&s.picture).clone();
    if jpeg.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    ([(header::CONTENT_TYPE, "image/jpeg"), NO_STORE], jpeg).into_response()
}

async fn press_button(State(s): State<Arc<Shared>>, Path(what): Path<Press>) -> StatusCode {
    let _ = lock(&s.presses).send(what);
    StatusCode::NO_CONTENT
}
