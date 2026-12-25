//! The window: the status bar on top, the settings rail on the left, the picture, and the
//! pipeline timing under it; the counters in a drawer on the right.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use eframe::egui::{self, Margin, Sense, Stroke, Ui, vec2};
use espion_proto::cam::{
    AUTO_MAX_AREA, AUTO_MIN_AREA, CameraSettings, DetectSettings, Encoding, Format,
    JPEG_QUALITY_MAX, JPEG_QUALITY_MIN, Op, Origin, PpsMode, PtpPort, PtpRollover, PtpSource,
    PtpTransport, Readout, TestPattern,
};
use espion_server::client::ptp::PTP_STATES;
use espion_server::client::{BlobFrame, Client, Command, RETRY_INTERVAL, Stats};
use espion_server::link::addr;
use espion_sim::board::{self, camera};
use poc_viewer::{
    blobs::{Markers, TrailPoint, px},
    decode::{DecodeStats, Decoder, Picture},
    echo::Echoes,
    fake::FakeCamera,
    screen_target::{
        Target,
        check::Report,
        link::{SWEEP_SPEEDS, Scene, SceneKind, WALK_COUNT, WALK_SIZE},
        sim::SimScreen,
    },
    stream::{AUTO_QUALITY_CEILING, StreamEdit},
    timing::{HostFrame, Lanes, OverlayFrame, Sensor, Stage, Timing},
};

use crate::{
    display::{self, Mask, Shown, UploadTiming},
    selftest::{Probe, SelfTest, SelfTestConfig},
    ui::{
        diagram::{self, Diagram},
        hz, on_off,
        picture::{self, Content, Overlay, TargetOverlay, View},
        theme::{self, BODY, FAULT, GAP, MARKER, MUTED, NEUTRAL, PAD, TEXT, hue},
        widgets::{
            self, Choice, History, Scale, Tone, button, caption, chip, disclosure, figure, notice,
            number, row, section, segmented, slider, stat, stat_toned, switch,
        },
        window_picker,
    },
};

/// What `main` hands the app.
pub struct Setup {
    pub camera: SocketAddr,
    pub fake: Option<FakeCamera>,
    /// The fake camera's simulated screen, which watches the screen target's page.
    pub screen: Option<Arc<SimScreen>>,
    /// Serve the screen target's page from the start, and where.
    pub target: bool,
    pub target_listen: SocketAddr,
    pub init_camera: Option<CameraSettings>,
    pub init_stream: Option<StreamEdit>,
    pub selftest: Option<SelfTestConfig>,
    /// Start at 1:1 instead of fit-to-window.
    pub one_to_one: bool,
    /// Display gain at start.
    pub display_gain: f32,
}

/// Width of the settings rail, points.
const RAIL_WIDTH: f32 = 340.0;
/// Width of the counters drawer, points.
const DRAWER_WIDTH: f32 = 330.0;

/// Rates over the last second, and their last minute.
struct Meter {
    at: Instant,
    whole: u64,
    bytes: u64,
    jpeg_whole: u64,
    jpeg_bytes: u64,
    presented: u64,
    decoded: u64,
    decode_total: Duration,
    rx_fps: f64,
    mbps: f64,
    shown_fps: f64,
    decoded_fps: f64,
    /// Mean length of the JPEG frames received whole, bytes.
    mean_len: f64,
    /// Mean decode time, ms.
    decode_ms: f64,
    cpu_sum: f64,
    cpu_n: u32,
    cpu_ms: f64,
    rx_history: History,
    shown_history: History,
    mbps_history: History,
    blob_frames: u64,
    /// Blob frames received per second: frames the board detected.
    detected_fps: f64,
    detected_history: History,
}

impl Meter {
    fn new() -> Self {
        Self {
            at: Instant::now(),
            whole: 0,
            bytes: 0,
            jpeg_whole: 0,
            jpeg_bytes: 0,
            presented: 0,
            decoded: 0,
            decode_total: Duration::ZERO,
            rx_fps: 0.0,
            mbps: 0.0,
            shown_fps: 0.0,
            decoded_fps: 0.0,
            mean_len: 0.0,
            decode_ms: 0.0,
            cpu_sum: 0.0,
            cpu_n: 0,
            cpu_ms: 0.0,
            rx_history: History::default(),
            shown_history: History::default(),
            mbps_history: History::default(),
            blob_frames: 0,
            detected_fps: 0.0,
            detected_history: History::default(),
        }
    }

    fn update(&mut self, now: Instant, s: &Stats, d: &DecodeStats, presented: u64) {
        let dt = (now - self.at).as_secs_f64();
        if dt < 1.0 {
            return;
        }
        let whole = s.frames_whole - self.whole;
        self.rx_fps = whole as f64 / dt;
        self.mbps = (s.bytes - self.bytes) as f64 * 8.0 / dt / 1e6;
        let jpeg = s.jpeg_whole - self.jpeg_whole;
        self.mean_len = if jpeg > 0 {
            (s.jpeg_bytes - self.jpeg_bytes) as f64 / jpeg as f64
        } else {
            0.0
        };
        self.shown_fps = (presented - self.presented) as f64 / dt;
        let decoded = d.decoded + d.failures - self.decoded;
        self.decoded_fps = decoded as f64 / dt;
        self.decode_ms = if decoded > 0 {
            (d.decode_total - self.decode_total).as_secs_f64() * 1e3 / decoded as f64
        } else {
            0.0
        };
        self.cpu_ms = if self.cpu_n > 0 {
            self.cpu_sum / self.cpu_n as f64 * 1e3
        } else {
            0.0
        };
        self.rx_history.push(self.rx_fps as f32);
        self.shown_history.push(self.shown_fps as f32);
        self.mbps_history.push(self.mbps as f32);
        self.detected_fps = (s.blob_frames - self.blob_frames) as f64 / dt;
        self.detected_history.push(self.detected_fps as f32);
        self.blob_frames = s.blob_frames;
        (self.at, self.whole, self.bytes, self.presented) =
            (now, s.frames_whole, s.bytes, presented);
        (self.jpeg_whole, self.jpeg_bytes) = (s.jpeg_whole, s.jpeg_bytes);
        (self.decoded, self.decode_total) = (d.decoded + d.failures, d.decode_total);
        (self.cpu_sum, self.cpu_n) = (0.0, 0);
    }
}

/// The view choices of the display section.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewChoice {
    Fit,
    Pixels,
    Zoomed,
}

pub struct App {
    client: Arc<Client>,
    /// The camera's address as the window shows it, and where it last answered from (the
    /// interface's name is read at each change only).
    camera: (Option<SocketAddr>, String),
    decoder: Decoder,
    _fake: Option<FakeCamera>,
    /// The mode and control settings being edited.
    edit: CameraSettings,
    /// The editor's origin is "centred" (sent as `None`).
    centred: bool,
    origin: Origin,
    stream: StreamEdit,
    /// Take the board's settings into the editors at its next state: its first, and the first
    /// after the link was lost or the board restarted.
    adopt: bool,
    /// The link was lost since the board's last state.
    lost: bool,
    /// The board's uptime in its last state, µs (it goes back when the board restarts).
    uptime_us: u64,
    view: View,
    display_gain: f32,
    shown: Option<Arc<Shown>>,
    serial: u64,
    timing: Arc<Mutex<UploadTiming>>,
    presented: u64,
    passes: u64,
    cpu: Vec<f32>,
    meter: Meter,
    selftest: Option<SelfTest>,
    /// Where a frame's time goes.
    pipeline: Timing,
    /// The frame shown last, until its upload is known: its serial and its times so far
    /// (`drawn` not yet).
    drawing: Option<(u64, HostFrame)>,
    /// The blob frame drawn first in the last pass, until the renderer's hand-off is known:
    /// its `seq` and its times so far (`drawn` not yet).
    overlay_drawing: Option<(u64, OverlayFrame)>,
    /// The newest blob frame whose first draw went to the pipeline timing (its `seq`).
    overlay_timed: u64,
    diagram: Diagram,
    latency_history: History,
    /// The counters drawer is open.
    drawer: bool,
    /// The markers panel shows its details (statistics and blob table), not only its heading.
    markers_open: bool,
    /// The detection settings being edited.
    detect: DetectSettings,
    /// The detection settings sent and not yet shown by the board: their echoes are not
    /// changes to take, while a change of the board's own (a mode change to the other format
    /// scales the threshold) is.
    detect_echoes: Echoes<DetectSettings>,
    /// The board's blobs of the last seconds.
    markers: Markers,
    blob_buf: Vec<BlobFrame>,
    trail: Vec<TrailPoint>,
    show_centroids: bool,
    show_trail: bool,
    show_mask: bool,
    /// Trail length and statistics window, seconds.
    trail_s: f64,
    stats_s: f64,
    /// The screen target, the scene being edited, its overlay on the picture, and why the last
    /// action on it could not be done.
    target: Target,
    target_listen: SocketAddr,
    scene: Scene,
    show_target: bool,
    /// Dim the markers against the vignetting the calibration measured.
    compensate: bool,
    target_refusal: Option<String>,
}

/// Display choices at start.
const TRAIL_S: f64 = 2.0;
const STATS_S: f64 = 5.0;

/// Said in the rail and the Markers panel when the board's mode has no detection.
const UNAVAILABLE: &str = "Not available in this mode: the board detects on strips of rows.";

/// The board detects in its mode (`DetectState::available`); true until it says.
fn detection_available(s: &Stats) -> bool {
    s.state.is_none_or(|st| st.detect.available)
}

/// The board detects: detection on, available in the running mode, no fault.
fn detecting(s: &Stats) -> bool {
    s.state.is_some_and(|st| {
        let d = st.detect;
        d.settings.enabled && d.available && !d.fault
    })
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, setup: Setup) -> Result<Self> {
        let rs = cc
            .wgpu_render_state
            .as_ref()
            .ok_or_else(|| anyhow!("the wgpu renderer is not available"))?;
        display::init(rs);
        theme::install(&cc.egui_ctx);
        let info = rs.adapter.get_info();
        println!(
            "wgpu adapter {} ({:?}, {:?}), surface {:?}",
            info.name, info.device_type, info.backend, rs.target_format
        );
        let ctx = cc.egui_ctx.clone();
        let client = Arc::new(
            Client::connect(setup.camera, move || ctx.request_repaint())
                .with_context(|| format!("opening a socket for {}", setup.camera))?,
        );
        let ctx = cc.egui_ctx.clone();
        let decoder = Decoder::spawn(client.clone(), move || ctx.request_repaint())
            .context("starting the decoding thread")?;
        println!(
            "camera {}, bound {}, receive buffer granted {} bytes (requested {})",
            client.camera(),
            client.local_addr(),
            client.rcvbuf(),
            espion_server::client::RCVBUF_REQUEST
        );
        let adopt = setup.init_camera.is_none();
        if let Some(c) = setup.init_camera {
            client.send(Command::SetCamera(c));
        }
        if let Some(s) = setup.init_stream {
            client.send(Command::SetStream(s.settings()));
        }
        client.send(Command::GetState);
        let edit = setup.init_camera.unwrap_or_else(board::default_camera);
        let now = Instant::now();
        let ctx = cc.egui_ctx.clone();
        let mut target = Target::new(move || ctx.request_repaint());
        if let Some(s) = setup.screen {
            target.hub().set_tap(s);
        }
        if setup.target {
            match target.serve(setup.target_listen) {
                Ok(a) => println!("screen target served on http://{a}/"),
                Err(e) => eprintln!("screen target: {e}"),
            }
        }
        Ok(Self {
            camera: (None, addr::show(client.camera())),
            client,
            decoder,
            _fake: setup.fake,
            centred: edit.origin.is_none(),
            origin: edit.origin.unwrap_or(Origin { x: 0, y: 0 }),
            edit,
            stream: setup
                .init_stream
                .unwrap_or(StreamEdit::new(board::default_stream())),
            adopt,
            lost: false,
            uptime_us: 0,
            view: if setup.one_to_one {
                View::Pixels
            } else {
                View::Fit
            },
            display_gain: setup.display_gain,
            shown: None,
            serial: 0,
            timing: Arc::default(),
            presented: 0,
            passes: 0,
            cpu: Vec::new(),
            meter: Meter::new(),
            selftest: setup.selftest.map(|cfg| SelfTest::new(cfg, now)),
            pipeline: Timing::new(now),
            drawing: None,
            overlay_drawing: None,
            overlay_timed: 0,
            diagram: Diagram::default(),
            latency_history: History::default(),
            drawer: false,
            markers_open: false,
            detect: DetectSettings::DEFAULT,
            detect_echoes: Echoes::default(),
            markers: Markers::default(),
            blob_buf: Vec::new(),
            trail: Vec::new(),
            show_centroids: true,
            show_trail: true,
            show_mask: false,
            trail_s: TRAIL_S,
            stats_s: STATS_S,
            target,
            target_listen: setup.target_listen,
            scene: Scene {
                kind: SceneKind::Lissajous,
                count: 3,
                size: 5.0,
                speed: 300.0,
                seed: 1,
            },
            show_target: true,
            compensate: true,
            target_refusal: None,
        })
    }

    /// The editor's request (origin per the "centred" switch).
    fn request(&self) -> CameraSettings {
        CameraSettings {
            origin: (!self.centred).then_some(self.origin),
            ..self.edit
        }
    }

    /// The stream controls to use with the mode `req`: the stream's, or RAW8 when its
    /// encoding cannot be made of that mode (RAW8 can be sent from every mode).
    fn stream_for(&self, req: &CameraSettings) -> StreamEdit {
        match self
            .stream
            .encoding
            .check(req.format, req.width, req.height)
        {
            Ok(()) => self.stream,
            Err(_) => StreamEdit {
                encoding: Encoding::Raw8,
                ..self.stream
            },
        }
    }

    /// Takes the blob frames that arrived since the last pass (to the pipeline timing too,
    /// which keeps those of its configuration), drops those older than the trail and the
    /// statistics window need, and makes the trail.
    fn take_blobs(&mut self, now: Instant) {
        let mut buf = std::mem::take(&mut self.blob_buf);
        self.client.blob_frames_since(self.markers.seq(), &mut buf);
        for f in buf.drain(..) {
            self.pipeline.blobs(now, &f);
            self.target.blobs(&f);
            self.markers.push(f);
        }
        self.blob_buf = buf;
        self.markers
            .prune((self.trail_s.max(self.stats_s) * 1e6) as u64);
        self.trail.clear();
        if self.show_trail {
            self.trail
                .extend(self.markers.trail((self.trail_s * 1e6) as u64));
        }
    }

    fn show(&mut self, p: Picture, now: Instant) {
        self.serial += 1;
        self.target.frame(&p.frame);
        self.presented += 1;
        self.drawing = Some((
            self.serial,
            HostFrame {
                completed: p.frame.completed,
                decode: p.decode,
                taken: now,
                drawn: now,
            },
        ));
        let new = Arc::new(Shown {
            serial: self.serial,
            frame: p.frame,
            jpeg_len: p.jpeg_len,
        });
        if let Some(old) = self.shown.replace(new)
            && let Ok(old) = Arc::try_unwrap(old)
        {
            self.decoder.recycle(Picture {
                frame: old.frame,
                jpeg_len: old.jpeg_len,
                decode: None,
            });
        }
    }

    /// Hands the frame and the blob frame drawn first in an earlier pass to the pipeline
    /// timing, now that their upload and hand-off ended. Before the next ones are taken, which
    /// start new records.
    fn drawn(&mut self, now: Instant) {
        let (uploaded, overlay) = {
            let t = self.timing.lock().unwrap_or_else(|e| e.into_inner());
            (t.last, t.overlay)
        };
        if let Some((serial, f)) = self.drawing
            && let Some((done, drawn)) = uploaded
            && done == serial
        {
            self.pipeline.host(now, HostFrame { drawn, ..f });
            self.drawing = None;
        }
        if let Some((seq, f)) = self.overlay_drawing
            && let Some((done, drawn)) = overlay
            && done == seq
        {
            self.pipeline.overlay(now, OverlayFrame { drawn, ..f });
            self.overlay_timed = seq;
            self.overlay_drawing = None;
        }
    }

    /// Notes the blob frame this pass draws, started at `now`, when it is drawn for the first
    /// time.
    fn drawing_overlay(&mut self, blobs: Option<(u64, Instant)>, now: Instant) {
        if let Some((seq, arrived)) = blobs
            && seq > self.overlay_timed
            && self.overlay_drawing.is_none_or(|(s, _)| s != seq)
        {
            self.overlay_drawing = Some((
                seq,
                OverlayFrame {
                    arrived,
                    taken: now,
                    drawn: now,
                },
            ));
        }
    }

    /// Feeds the pipeline timing the newest frame the board timed and makes a new snapshot
    /// when one is due; moves the diagram towards it.
    fn time_pipeline(&mut self, ctx: &egui::Context, now: Instant, s: &Stats) {
        if let Some(st) = s.state {
            self.pipeline.configure(now, st.generation, Lanes::of(&st));
            self.pipeline.frames_cut(now, st.detect.frames_cut);
        }
        if let Some(b) = s.board_frame {
            self.pipeline.board(now, b);
        }
        if self.pipeline.update(now, s.state.as_ref().map(Sensor::of))
            && let Some(ms) = self.pipeline.snapshot().and_then(|snap| snap.markers_us)
        {
            self.latency_history.push(ms / 1e3);
        }
        if self.diagram.update(self.pipeline.snapshot(), now) {
            ctx.request_repaint();
        }
    }

    // ── Status bar ──────────────────────────────────────────────────────────────────────────

    fn status_bar(&mut self, ui: &mut Ui, s: &Stats, now: Instant) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 22.0;
            link_pill(ui, s, now, &self.camera.1);
            let m = &self.meter;
            let stage = |st| hue(st);
            figure(
                ui,
                "Received",
                &format!("{:.1}", m.rx_fps),
                "fps",
                &m.rx_history,
                stage(Stage::Send),
            );
            figure(
                ui,
                "Presented",
                &format!("{:.1}", m.shown_fps),
                "fps",
                &m.shown_history,
                stage(Stage::Draw),
            );
            figure(
                ui,
                "Link",
                &format!("{:.1}", m.mbps),
                "Mbit/s",
                &m.mbps_history,
                stage(Stage::Send),
            );
            figure(
                ui,
                "Detected",
                &if detection_available(s) {
                    format!("{:.1}", m.detected_fps)
                } else {
                    "–".to_owned()
                },
                "fps",
                &m.detected_history,
                MARKER,
            );
            // The markers' latency: to the blobs arriving here.
            let latency = self
                .diagram
                .snapshot()
                .and_then(|snap| snap.markers_us)
                .filter(|_| detecting(s))
                .map_or("–".to_owned(), diagram::ms);
            figure(ui, "Latency", &latency, "ms", &self.latency_history, MARKER);
            widgets::from_right(ui, |ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                if chip(ui, "Counters", self.drawer).clicked() {
                    self.drawer = !self.drawer;
                }
                let faults = faults(s, &self.decoder.stats());
                if faults > 0 {
                    ui.label(
                        egui::RichText::new(format!("{faults} faults"))
                            .font(theme::mono(BODY))
                            .color(FAULT),
                    )
                    .on_hover_text(
                        "Frames dropped for a missing chunk and decode failures since the viewer \
                         started; the board's capture and encoder errors since it booted, and a \
                         detector stopped by a fault. The counters drawer has each.",
                    );
                }
                if s.pending {
                    ui.label(
                        egui::RichText::new("Waiting for an answer")
                            .font(theme::sans(BODY))
                            .color(MUTED),
                    );
                }
            });
        });
    }

    // ── Rail ────────────────────────────────────────────────────────────────────────────────

    fn rail(&mut self, ui: &mut Ui, s: &Stats, d: &DecodeStats) {
        if let Some(r) = &s.refusal {
            let what = match r.op {
                Op::SetCamera(_) => "camera settings",
                Op::SetStream(_) => "stream settings",
                Op::SetDetect(_) => "detection settings",
                Op::SetLeds(_) => "LEDs",
                Op::GetState | Op::Poll => "request",
            };
            notice(
                ui,
                Tone::Fault,
                &format!("The board refused the {what}: {}", r.error),
            );
            ui.add_space(GAP);
        }
        if let Some(e) = &d.last_failure {
            notice(ui, Tone::Fault, &format!("Last decode failure: {e}"));
            ui.add_space(GAP);
        }
        self.mode_section(ui, s);
        self.controls_section(ui, s);
        self.stream_section(ui, s);
        self.markers_section(ui, s);
        self.target_section(ui, s);
        self.display_section(ui);
        ptp_section(ui, s);
    }

    fn markers_section(&mut self, ui: &mut Ui, s: &Stats) {
        let h = MARKER;
        let format = s.state.map_or(self.edit.format, |st| st.camera.format);
        let in_use = s.state.map(|st| st.detect);
        let available = detection_available(s);
        section(ui, "Markers", h, |ui| {
            caption(
                ui,
                "Found on the board in every frame it can take, sent with frames on or off. \
                 Applied at once.",
            );
            if !available {
                // The settings stay editable: the board keeps them for the next mode.
                caption(ui, UNAVAILABLE);
            }
            let d = &mut self.detect;
            let mut changed = switch(ui, "Detect markers", h, &mut d.enabled).changed();
            changed |= switch(ui, "Automatic threshold", h, &mut d.auto_threshold)
                .on_hover_text(
                    "The board takes each frame's threshold from the one before: half the \
                     brightest marker's peak, never below the background's noise floor \
                     (median + 6 sigma, at least 8 levels). The threshold set on the slider \
                     applies with this off.",
                )
                .changed();
            let max = DetectSettings::threshold_max(format);
            let scale = Scale {
                range: 1.0..=f64::from(max),
                step: 1.0,
                logarithmic: false,
            };
            if d.auto_threshold {
                let t = in_use.map_or(d.threshold, |st| st.threshold);
                let mut v = f64::from(t);
                ui.add_enabled_ui(false, |ui| {
                    slider(
                        ui,
                        "Threshold",
                        h,
                        &mut v,
                        &scale,
                        &format!("{t} (board, automatic)"),
                    );
                });
            } else {
                let mut v = f64::from(d.threshold.clamp(1, max));
                let shown = format!("{} of {max}", d.threshold);
                if slider(ui, "Threshold", h, &mut v, &scale, &shown) {
                    d.threshold = v as u16;
                    changed = true;
                }
            }
            changed |= switch(ui, "Automatic area filter", h, &mut d.auto_area)
                .on_hover_text(format!(
                    "Keeps the blobs of {AUTO_MIN_AREA} to {AUTO_MAX_AREA} pixels: a lone hot pixel is \
                     dropped. The bounds set below apply with this off."
                ))
                .changed();
            let (mut lo, mut hi) = if d.auto_area {
                (AUTO_MIN_AREA, AUTO_MAX_AREA)
            } else {
                (d.min_area, d.max_area)
            };
            ui.add_enabled_ui(!d.auto_area, |ui| {
                row(ui, "Min area", |ui| {
                    let w = ui.available_width();
                    changed |= number(ui, "Min area", &mut lo, 1..=u16::MAX, 1.0, 0, w);
                });
                row(ui, "Max area", |ui| {
                    let w = ui.available_width();
                    changed |= number(ui, "Max area", &mut hi, 1..=u16::MAX, 1.0, 0, w);
                });
            });
            if !d.auto_area {
                (d.min_area, d.max_area) = (lo, hi);
            }
            caption(
                ui,
                "Area in pixels at or above the threshold, both bounds kept.",
            );
            let verdict = d.check(format);
            if let Err(e) = verdict {
                notice(ui, Tone::Fault, &format!("Refused here: {e}"));
            }
            if changed && verdict.is_ok() {
                self.detect_echoes.sent(*d);
                self.client.send(Command::SetDetect(*d));
            }
        });
    }

    /// The screen target: serving the page, the page's link, the calibration, the scene and
    /// the check's figures.
    fn target_section(&mut self, ui: &mut Ui, s: &Stats) {
        let h = NEUTRAL;
        section(ui, "Screen target", h, |ui| {
            caption(
                ui,
                "A page drawing simulated markers on a screen held in front of the camera: \
                 calibrated on the sensor, then the board's blobs are checked against what it \
                 drew. Double tap the page for full screen.",
            );
            let mut on = self.target.serving().is_some();
            if switch(ui, "Serve screen target", h, &mut on).changed() {
                if on {
                    // A failure is shown below.
                    let _ = self.target.serve(self.target_listen);
                } else {
                    self.target.stop_serving();
                }
            }
            if let Some(a) = self.target.serving() {
                stat(ui, "Served on", &format!("http://{a}/"));
            }
            if let Some(e) = &self.target.server_error {
                notice(ui, Tone::Fault, &format!("Cannot serve the page: {e}"));
            }
            match self.target.page() {
                None => caption(ui, "No page connected."),
                Some(p) => {
                    let vp = p.viewport.map_or("–".into(), |(w, h, d)| {
                        format!("{w:.0}x{h:.0} CSS px @{d}x")
                    });
                    stat(ui, "Page viewport", &vp);
                    stat(
                        ui,
                        "Page frame rate",
                        &p.hz.map_or("–".into(), |hz| format!("{hz:.0} Hz")),
                    );
                    stat(
                        ui,
                        "Page clock round trip",
                        &p.rtt_us
                            .map_or("–".into(), |r| format!("{:.1} ms", r / 1e3)),
                    );
                    if p.stale {
                        notice(
                            ui,
                            Tone::Fault,
                            "The page is from an older viewer: told to reload. If it does not, \
                             reload it on the screen (then double tap for full screen).",
                        );
                    }
                }
            }
            ui.add_space(GAP);
            if let Some((done, total, what)) = self.target.calibrating() {
                stat(ui, "Calibrating", &format!("step {done} of {total}"));
                caption(ui, &what);
                if button(ui, "Cancel calibration", None).clicked() {
                    self.target.cancel_calibration();
                }
            } else {
                let ready =
                    self.target.page().is_some_and(|p| p.viewport.is_some()) && s.state.is_some();
                let r = ui
                    .add_enabled_ui(ready, |ui| button(ui, "Calibrate", Some(h)))
                    .inner;
                if r.clicked() {
                    self.target_refusal = self.target.calibrate().err();
                }
                caption(
                    ui,
                    "Pauses the automatic exposure while the page shows Gray code stripes, then \
                     measures a grid of dots with the board's detector. Needs frames and \
                     detection on; redo it after the page or the sensor window changes.",
                );
            }
            if let Some(e) = &self.target.calib_error {
                notice(ui, Tone::Fault, &format!("Calibration failed: {e}"));
            }
            if let Some(f) = self.target.fit() {
                stat(
                    ui,
                    "Dots fitted",
                    &format!(
                        "{} of {} ({} dropped)",
                        f.dots, f.dots_shown, f.dots_dropped
                    ),
                );
                stat(
                    ui,
                    "Model holds within",
                    &format!(
                        "{:.0} px of the centre{}",
                        f.reach,
                        if f.model.k1 == 0.0 && f.model.k2 == 0.0 {
                            ", no distortion fitted"
                        } else {
                            ""
                        }
                    ),
                );
                stat(
                    ui,
                    "Fit residual RMS / max",
                    &format!("{:.3} / {:.3} px", f.rms, f.max),
                );
                stat(
                    ui,
                    "Sensor seeing the screen",
                    &format!("{:.1} %", f.visible * 100.0),
                );
                stat(
                    ui,
                    "Gray code decoded",
                    &format!(
                        "{:.1} %, bands of {} x {} CSS px",
                        f.decoded * 100.0,
                        1u32 << f.bits[0],
                        1u32 << f.bits[1]
                    ),
                );
                stat(
                    ui,
                    "Screen part seen",
                    &format!(
                        "{:.0},{:.0} to {:.0},{:.0}",
                        f.seen[0], f.seen[1], f.seen[2], f.seen[3]
                    ),
                );
                stat(ui, "Scale", &format!("{:.3} px per CSS px", f.scale));
                stat(ui, "Rotation", &format!("{:.2}°", f.rotation));
                stat(
                    ui,
                    "Distortion k1, k2",
                    &format!("{:.4}, {:.4}", f.model.k1, f.model.k2),
                );
                match &f.vignette {
                    Some(_) => stat(
                        ui,
                        "Vignetting, dots brightest / dimmest",
                        &format!("{:.2}", f.vignette_ratio),
                    ),
                    None => caption(ui, "Too few dots to measure the vignetting."),
                }
                if let Some(why) = self.target.fit_stale() {
                    notice(ui, Tone::Caution, &format!("Calibrate again: {why}."));
                }
            }
            ui.add_space(GAP);
            let sc = &mut self.scene;
            let kinds: Vec<Choice<'_, SceneKind>> = SceneKind::ALL
                .iter()
                .map(|k| Choice::new(*k, k.label()))
                .collect();
            segmented(ui, "Scene", h, &mut sc.kind, &kinds, 2);
            match sc.kind {
                SceneKind::Static | SceneKind::Lissajous => row(ui, "Markers", |ui| {
                    let w = ui.available_width();
                    number(ui, "Markers", &mut sc.count, 1..=16, 0.1, 0, w);
                }),
                SceneKind::Sweep => caption(
                    ui,
                    &format!(
                        "One marker back and forth, {:.0} to {:.0} px/s over 30 s (log scale), \
                         again and again.",
                        SWEEP_SPEEDS.0, SWEEP_SPEEDS.1
                    ),
                ),
                SceneKind::RandomWalk => caption(
                    ui,
                    &format!(
                        "{} to {} markers on random walks, {:.0} to {:.0} px FWHM, leaving the \
                         view and new ones entering it.",
                        WALK_COUNT.0, WALK_COUNT.1, WALK_SIZE.0, WALK_SIZE.1
                    ),
                ),
            }
            if sc.kind != SceneKind::RandomWalk {
                let scale = Scale {
                    range: 2.0..=20.0,
                    step: 0.5,
                    logarithmic: false,
                };
                let shown = format!("{:.1} px FWHM", sc.size);
                slider(ui, "Marker size", h, &mut sc.size, &scale, &shown);
            }
            if sc.kind == SceneKind::Lissajous {
                let scale = Scale {
                    range: 20.0..=3000.0,
                    step: 1.0,
                    logarithmic: true,
                };
                let shown = format!("{:.0} px/s at most", sc.speed);
                slider(ui, "Marker speed", h, &mut sc.speed, &scale, &shown);
            }
            let running = self.target.running();
            let can = self.target.fit().is_some()
                && self.target.calibrating().is_none()
                && self.target.page().is_some();
            let text = if running.is_some() {
                "Restart scene"
            } else {
                "Start scene"
            };
            if ui
                .add_enabled_ui(can, |ui| button(ui, text, Some(h)))
                .inner
                .clicked()
            {
                self.scene.seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.subsec_nanos());
                self.target_refusal = self.target.start_scene(self.scene, self.compensate).err();
            }
            if let Some(r) = running {
                caption(ui, &format!("Running: {}.", r.kind.label()));
                if button(ui, "Stop scene", None).clicked() {
                    self.target.stop_scene();
                }
            }
            let measured = self.target.fit().is_some_and(|f| f.vignette.is_some());
            ui.add_enabled_ui(measured, |ui| {
                switch(ui, "Compensate vignetting", h, &mut self.compensate).on_hover_text(
                    "The page dims each marker so that every marker comes out on the sensor as \
                     bright as one where the lens and the screen's angle let the least light \
                     through (within the calibrated area). Applies at the next start.",
                );
            });
            switch(ui, "Show screen target", h, &mut self.show_target);
            if let Some(e) = &self.target_refusal {
                notice(ui, Tone::Fault, e);
            }
            if let Some(c) = self.target.check() {
                ui.add_space(GAP);
                target_figures(ui, c.report());
            }
        });
    }

    /// The page's viewport on the sensor (polylines, sensor pixels), where the fit holds.
    fn target_outline(&self) -> Vec<Vec<(f64, f64)>> {
        let Some(f) = self.target.fit().filter(|_| self.show_target) else {
            return Vec::new();
        };
        let reach = f.reach * 1.05;
        let (pw, ph) = f.page;
        let corners = [(0.0, 0.0), (pw, 0.0), (pw, ph), (0.0, ph), (0.0, 0.0)];
        let mut lines = Vec::new();
        let mut line = Vec::new();
        for k in 0..4 {
            let (a, b) = (corners[k], corners[k + 1]);
            let steps = ((b.0 - a.0).abs() + (b.1 - a.1).abs()).ceil() as usize / 2;
            for i in 0..=steps.max(1) {
                let t = i as f64 / steps.max(1) as f64;
                let (x, y) = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                // Only where the dots constrained the model (the distortion is extrapolated
                // beyond).
                let (pu, pv) = f.model.project(x, y);
                let near = (pu - f.model.cx).hypot(pv - f.model.cy) <= reach;
                if near {
                    line.push(f.model.to_sensor(x, y));
                } else if line.len() > 1 {
                    lines.push(std::mem::take(&mut line));
                } else {
                    line.clear();
                }
            }
        }
        if line.len() > 1 {
            lines.push(line);
        }
        lines
    }

    fn mode_section(&mut self, ui: &mut Ui, s: &Stats) {
        let h = hue(Stage::Readout);
        section(ui, "Sensor mode", h, |ui| {
            let e = &mut self.edit;
            segmented(
                ui,
                "Sensor format",
                h,
                &mut e.format,
                &[
                    Choice::new(Format::Raw8, "RAW8"),
                    Choice::new(Format::Raw10, "RAW10"),
                ],
                2,
            );
            if segmented(
                ui,
                "Readout",
                h,
                &mut e.readout,
                &[
                    Choice::new(Readout::Crop, "Crop"),
                    Choice::new(Readout::Binned, "2x2 binned"),
                ],
                2,
            ) {
                // The window keeps its place on the sensor: binning halves the output size,
                // cropping doubles it (on the format's grid, within the readout's largest).
                let f = camera::format(e.format);
                let (wm, hm) = (
                    u16::from(ov9281::limits::width_multiple(f)),
                    u16::from(ov9281::limits::height_multiple(f)),
                );
                let (max_w, max_h) = ov9281::limits::max_size(camera::readout(e.readout));
                let fit = |v: u32, m: u16, max: u16| (v.min(u32::from(max)) as u16 / m * m).max(m);
                let (w, h2) = match e.readout {
                    Readout::Binned => (u32::from(e.width) / 2, u32::from(e.height) / 2),
                    Readout::Crop => (u32::from(e.width) * 2, u32::from(e.height) * 2),
                };
                (e.width, e.height) = (fit(w, wm, max_w), fit(h2, hm, max_h));
            }
            window_picker::show(ui, h, &mut self.edit, &mut self.centred, &mut self.origin);
            let e = &mut self.edit;
            row(ui, "Size", |ui| {
                let w = (ui.available_width() - 2.0 * GAP - 10.0) / 2.0;
                number(ui, "Width", &mut e.width, 0..=2048, 1.0, 0, w);
                ui.label(egui::RichText::new("x").color(MUTED));
                number(ui, "Height", &mut e.height, 0..=2048, 1.0, 0, w);
            });
            switch(ui, "Centred origin", h, &mut self.centred);
            if !self.centred {
                let o = &mut self.origin;
                row(ui, "Origin", |ui| {
                    let w = (ui.available_width() - 2.0 * GAP - 10.0) / 2.0;
                    number(ui, "Origin x", &mut o.x, 0..=1280, 1.0, 0, w);
                    ui.label(egui::RichText::new(",").color(MUTED));
                    number(ui, "Origin y", &mut o.y, 0..=800, 1.0, 0, w);
                });
            }
            let e = &mut self.edit;
            let mut rate = f64::from(e.rate_mhz) / 1000.0;
            let mut tol = f64::from(e.tolerance_mhz) / 1000.0;
            row(ui, "Rate, Hz", |ui| {
                let w = ui.available_width();
                number(ui, "Rate, Hz", &mut rate, 0.0..=2000.0, 0.1, 3, w);
            });
            row(ui, "Tolerance, Hz", |ui| {
                let w = ui.available_width();
                number(ui, "Tolerance, Hz", &mut tol, 0.0..=1000.0, 0.01, 3, w);
            });
            e.rate_mhz = (rate * 1000.0).round() as u32;
            e.tolerance_mhz = (tol * 1000.0).round() as u32;
            self.mode_verdict(ui, s);
        });
    }

    /// The driver's verdict on the edited mode, before anything is sent, with the encoding the
    /// stream will have in it; and the button that sends it.
    fn mode_verdict(&mut self, ui: &mut Ui, s: &Stats) {
        let h = hue(Stage::Readout);
        let req = self.request();
        let stream = self.stream_for(&req);
        let triggers = triggers(s);
        let local = camera::build_mode(&req, triggers).and_then(|m| {
            stream
                .encoding
                .check(req.format, req.width, req.height)
                .map(|()| m)
        });
        if let Err(e) = self
            .stream
            .encoding
            .check(req.format, req.width, req.height)
        {
            notice(
                ui,
                Tone::Caution,
                &format!(
                    "Applying moves the stream from {:?} to RAW8: {e}",
                    self.stream.encoding
                ),
            );
        }
        match &local {
            Ok(m) => {
                let info = camera::mode_info(m);
                if info.exceeds_datasheet_clock {
                    notice(
                        ui,
                        Tone::Caution,
                        &format!(
                            "Sensor clock {} MHz: above the datasheet's 80 MHz",
                            info.sensor_clock_mhz
                        ),
                    );
                }
                caption(
                    ui,
                    &format!(
                        "{} ({:+} mHz) at {} MHz: HTS {}, VTS {}, PSV {}. Longest exposure {} \
                         lines ({:.2} ms).",
                        hz(info.frame_rate_mhz),
                        info.rate_error_mhz,
                        info.sensor_clock_mhz,
                        info.hts,
                        info.vts,
                        on_off(info.psv),
                        info.max_exposure_lines,
                        f64::from(info.max_exposure_lines) * f64::from(info.line_ns) / 1e6
                    ),
                );
            }
            Err(err) => notice(ui, Tone::Fault, &format!("Refused here: {err}")),
        }
        let (max_w, max_h) = ov9281::limits::max_size(camera::readout(req.readout));
        let mut limits = format!(
            "Sizes 128..={max_w} x 2..={max_h}, width a multiple of {}, height of {}.",
            ov9281::limits::width_multiple(camera::format(req.format)),
            ov9281::limits::height_multiple(camera::format(req.format))
        );
        if (128..=max_w).contains(&req.width) && (2..=max_h).contains(&req.height) {
            let (f80, f96) = camera::fastest_rates(req.format, req.width, req.height, req.readout);
            limits.push_str(&format!(
                " Fastest {} at 80 MHz, {} at 96 MHz; slowest {}.",
                hz(f80),
                hz(f96),
                hz(camera::slowest_rate())
            ));
        }
        caption(ui, &limits);
        let applied = s.state.map(|st| st.camera);
        let differs = applied.is_some_and(|a| camera::build_mode(&a, triggers).ok() != local.ok());
        if differs {
            caption(ui, "Edited: differs from the board's mode.");
        }
        let clicked = ui
            .add_enabled_ui(local.is_ok(), |ui| {
                button(ui, "Apply mode", differs.then_some(h)).clicked()
            })
            .inner;
        if clicked && let Ok(m) = local {
            self.edit.exposure_lines = self.edit.exposure_lines.clamp(1, m.max_exposure_lines());
            if stream != self.stream {
                self.stream = stream;
                self.client.send(Command::SetStream(self.stream.settings()));
            }
            self.client.send(Command::SetCamera(self.request()));
        }
    }

    fn controls_section(&mut self, ui: &mut Ui, s: &Stats) {
        let h = hue(Stage::Exposure);
        let max = s
            .state
            .map(|st| st.mode.max_exposure_lines)
            .or_else(|| {
                camera::build_mode(&self.request(), triggers(s))
                    .ok()
                    .map(|m| m.max_exposure_lines())
            })
            .unwrap_or(1)
            .max(1);
        let line_ns = s.state.map(|st| st.mode.line_ns);
        section(ui, "Exposure and gain", h, |ui| {
            caption(ui, "Applied at once, without restarting the stream.");
            let e = &mut self.edit;
            let mut changed = switch(ui, "Automatic exposure", h, &mut e.auto_exposure)
                .on_hover_text(
                    "The board sets exposure and gain to keep the brightest marker's peak \
                     between 200 and 240: the exposure first, up to 0.5 ms, then the gain. The \
                     sliders show the values in use and set them with this off.",
                )
                .changed();
            let auto = e.auto_exposure;
            let suffix = if auto { " (board)" } else { "" };
            ui.add_enabled_ui(!auto, |ui| {
                let mut lines = f64::from(e.exposure_lines);
                let shown = match line_ns {
                    Some(ns) => format!(
                        "{:.3} ms  {} lines{suffix}",
                        lines * f64::from(ns) / 1e6,
                        e.exposure_lines
                    ),
                    None => format!("{} lines{suffix}", e.exposure_lines),
                };
                if slider(
                    ui,
                    "Exposure",
                    h,
                    &mut lines,
                    &Scale {
                        range: 1.0..=f64::from(max),
                        step: 1.0,
                        logarithmic: max > 400,
                    },
                    &shown,
                ) {
                    e.exposure_lines = lines as u16;
                    changed = true;
                }
                let mut gain = f64::from(e.gain_sixteenths);
                let shown = format!("{:.2}x{suffix}", gain / 16.0);
                if slider(
                    ui,
                    "Gain",
                    h,
                    &mut gain,
                    &Scale {
                        range: f64::from(ov9281::limits::GAIN_MIN)
                            ..=f64::from(ov9281::limits::GAIN_MAX),
                        step: 1.0,
                        logarithmic: false,
                    },
                    &shown,
                ) {
                    e.gain_sixteenths = gain as u8;
                    changed = true;
                }
            });
            ui.label(egui::RichText::new("Test pattern").color(MUTED));
            changed |= segmented(
                ui,
                "Test pattern",
                h,
                &mut e.test_pattern,
                &[
                    Choice::new(TestPattern::Off, "Off"),
                    Choice::new(TestPattern::Bars, "Bars"),
                    Choice::new(TestPattern::RollingBars, "Rolling"),
                    Choice::new(TestPattern::GreySquares, "Grey sq."),
                    Choice::new(TestPattern::BlackWhiteSquares, "B/W sq."),
                    Choice::new(TestPattern::Random, "Random"),
                ],
                3,
            );
            if changed {
                // The board's mode with the new controls: it changes only the controls.
                let base = s.state.map_or(self.request(), |st| st.camera);
                self.client.send(Command::SetCamera(CameraSettings {
                    exposure_lines: self.edit.exposure_lines,
                    gain_sixteenths: self.edit.gain_sixteenths,
                    test_pattern: self.edit.test_pattern,
                    auto_exposure: self.edit.auto_exposure,
                    ..base
                }));
            }
        });
    }

    fn stream_section(&mut self, ui: &mut Ui, s: &Stats) {
        let h = hue(Stage::Send);
        let enc = hue(Stage::Encode);
        // The running mode decides which encodings can be sent.
        let mode = s.state.map_or_else(|| self.request(), |st| st.camera);
        let in_use = s.state.map_or(AUTO_QUALITY_CEILING, |b| b.encoder.quality);
        section(ui, "Stream", h, |ui| {
            caption(ui, "Applied at once.");
            let st = &mut self.stream;
            let mut changed = switch(ui, "Send frames", h, &mut st.enabled).changed();
            let refusal = |e: Encoding| e.check(mode.format, mode.width, mode.height).err();
            changed |= segmented(
                ui,
                "Encoding",
                h,
                &mut st.encoding,
                &[
                    Choice {
                        refused: refusal(Encoding::Jpeg).map(|e| e.to_string()),
                        ..Choice::new(Encoding::Jpeg, "JPEG")
                    },
                    Choice {
                        refused: refusal(Encoding::Raw8).map(|e| e.to_string()),
                        ..Choice::new(Encoding::Raw8, "RAW8")
                    },
                    Choice {
                        refused: refusal(Encoding::Raw10).map(|e| e.to_string()),
                        ..Choice::new(Encoding::Raw10, "RAW10 packed")
                    },
                ],
                3,
            );
            if let Some(e) = refusal(Encoding::Jpeg) {
                caption(ui, &format!("JPEG not available: {e}"));
            }
            changed |= switch(ui, "Automatic JPEG quality", enc, &mut st.auto_quality)
                .on_hover_text(format!(
                    "The board chooses the quality, up to {AUTO_QUALITY_CEILING}: it lowers it \
                     while frames are skipped because the link is busy and raises it back when \
                     there is room. The quality set on the slider applies with this off."
                ))
                .changed();
            let scale = Scale {
                range: f64::from(JPEG_QUALITY_MIN)..=f64::from(JPEG_QUALITY_MAX),
                step: 1.0,
                logarithmic: false,
            };
            if st.auto_quality {
                // The board chooses: the slider shows the quality it has in use.
                let mut q = f64::from(in_use);
                ui.add_enabled_ui(false, |ui| {
                    slider(
                        ui,
                        "JPEG quality",
                        enc,
                        &mut q,
                        &scale,
                        &format!("{in_use} (board, up to {AUTO_QUALITY_CEILING})"),
                    );
                });
            } else {
                let mut q = f64::from(st.manual_quality);
                let shown = st.manual_quality.to_string();
                if slider(ui, "JPEG quality", enc, &mut q, &scale, &shown) {
                    st.manual_quality = q as u8;
                    changed = true;
                }
            }
            row(ui, "Frames/s at most", |ui| {
                let w = ui.available_width();
                changed |= number(
                    ui,
                    "Frames per second at most (0: no limit)",
                    &mut st.max_fps,
                    0..=2000,
                    1.0,
                    0,
                    w,
                );
            });
            caption(ui, "0: no limit.");
            if changed {
                self.client.send(Command::SetStream(st.settings()));
            }
        });
    }

    fn display_section(&mut self, ui: &mut Ui) {
        let h = hue(Stage::Draw);
        section(ui, "Display", h, |ui| {
            let ppp = ui.ctx().pixels_per_point();
            let mut choice = match self.view {
                View::Fit => ViewChoice::Fit,
                View::Pixels => ViewChoice::Pixels,
                View::Free { scale, .. } if (scale * ppp - 1.0).abs() < 1e-3 => ViewChoice::Pixels,
                View::Free { .. } => ViewChoice::Zoomed,
            };
            let zoom = match self.view {
                View::Free { scale, .. } => format!("{:.2}x", scale * ppp),
                _ => "Zoomed".to_owned(),
            };
            let before = choice;
            segmented(
                ui,
                "View",
                h,
                &mut choice,
                &[
                    Choice::new(ViewChoice::Fit, "Fit"),
                    Choice::new(ViewChoice::Pixels, "1:1"),
                    Choice {
                        refused: Some("Zoom with the wheel over the picture".to_owned()),
                        ..Choice::new(ViewChoice::Zoomed, &zoom)
                    },
                ],
                3,
            );
            if choice != before {
                self.view = match choice {
                    ViewChoice::Fit => View::Fit,
                    ViewChoice::Pixels | ViewChoice::Zoomed => View::Pixels,
                };
            }
            let mut gain = f64::from(self.display_gain);
            let shown = format!("{gain:.2}x");
            if slider(
                ui,
                "Display gain",
                h,
                &mut gain,
                &Scale {
                    range: 0.25..=32.0,
                    step: 0.0,
                    logarithmic: true,
                },
                &shown,
            ) {
                self.display_gain = gain as f32;
            }
            caption(
                ui,
                "Brightness on screen only. Over the picture: the wheel zooms, dragging moves, \
                 a double click fits.",
            );
            let m = MARKER;
            switch(ui, "Show centroids", m, &mut self.show_centroids)
                .on_hover_text("A cross at each blob's centre, a circle of twice its width.");
            switch(ui, "Show trail", m, &mut self.show_trail)
                .on_hover_text("The centres of the last seconds, fading with age.");
            switch(ui, "Threshold mask", m, &mut self.show_mask).on_hover_text(
                "Tints the pixels at or above the threshold the frame shown was detected with. \
                 On a JPEG frame the decoded values, so about them.",
            );
            let seconds = |range| Scale {
                range,
                step: 0.0,
                logarithmic: true,
            };
            let shown = format!("{:.1} s", self.trail_s);
            slider(
                ui,
                "Trail length (s)",
                m,
                &mut self.trail_s,
                &seconds(0.2..=30.0),
                &shown,
            );
            let shown = format!("{:.1} s", self.stats_s);
            slider(
                ui,
                "Statistics window (s)",
                m,
                &mut self.stats_s,
                &seconds(0.5..=60.0),
                &shown,
            );
        });
    }

    // ── Markers ─────────────────────────────────────────────────────────────────────────────

    /// The panel under the picture: a heading with the newest detected frame in one line and,
    /// when opened, the single-marker statistics of the window and the blobs of that frame.
    fn markers_panel(&mut self, ui: &mut Ui, s: &Stats) {
        let window_us = (self.stats_s * 1e6) as u64;
        let st = self.markers.stats(window_us);
        let newest = self.markers.newest();
        let mut open = self.markers_open;
        ui.horizontal(|ui| {
            widgets::from_right(ui, |ui| {
                // Nothing to open without detection in this mode.
                if detection_available(s) {
                    let text = if open {
                        "Hide marker details"
                    } else {
                        "Show marker details"
                    };
                    // Its own id, whatever the label says.
                    let toggle = ui.push_id("markers toggle", |ui| disclosure(ui, text, open));
                    if toggle.inner.clicked() {
                        open = !open;
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new("Markers")
                            .font(theme::strong(BODY))
                            .color(TEXT),
                    );
                    let what = match (s.state.map(|st| st.detect.settings.enabled), newest) {
                        _ if !detection_available(s) => UNAVAILABLE.to_owned(),
                        (Some(false), _) => "Detection is off.".to_owned(),
                        (_, None) => "No blobs from the board yet.".to_owned(),
                        (_, Some(b)) => format!(
                            "Frame #{}: {} blobs, threshold {}{}, detected in {} µs.",
                            b.frame,
                            b.blobs.len(),
                            b.threshold,
                            if b.flags & espion_proto::cam::FrameBlobs::AUTO_THRESHOLD != 0 {
                                " (automatic)"
                            } else {
                                ""
                            },
                            b.detect_us
                        ),
                    };
                    caption(ui, &what);
                });
            });
        });
        self.markers_open = open;
        if !detection_available(s) || !open {
            return;
        }
        ui.columns(2, |cols| {
            let ui = &mut cols[0];
            stat(
                ui,
                "One marker",
                &if st.single > 0 {
                    format!("x {:.3}  y {:.3} px", st.mean_x, st.mean_y)
                } else {
                    "-".to_owned()
                },
            );
            stat(
                ui,
                "Spread (sigma x, y)",
                &if st.single > 1 {
                    format!("{:.4}  {:.4} px", st.sigma_x, st.sigma_y)
                } else {
                    "-".to_owned()
                },
            );
            stat(
                ui,
                "Peak, area, width, flux",
                &if st.single > 0 {
                    format!(
                        "{:.0}, {:.1} px, {:.2} px, {:.0}",
                        st.mean_peak, st.mean_area, st.mean_width, st.mean_flux
                    )
                } else {
                    "-".to_owned()
                },
            );
            stat(
                ui,
                "Detection rate",
                &format!(
                    "{:.1} % of {} frames ({} with one blob) in {:.1} s",
                    st.detection_rate() * 100.0,
                    st.frames,
                    st.single,
                    self.stats_s
                ),
            );
            let ui = &mut cols[1];
            let Some(b) = newest else {
                caption(ui, "Blob table: none yet.");
                return;
            };
            caption(
                ui,
                "Newest frame, by ID: x, y (px), width (px), flux, area (px), peak",
            );
            const ROWS: usize = 6;
            // By ID, so a marker keeps its row while the others come and go.
            let mut rows: Vec<_> = b.blobs.iter().collect();
            rows.sort_unstable_by_key(|o| o.id);
            for o in rows.into_iter().take(ROWS) {
                stat(
                    ui,
                    &format!("Marker {}", o.id),
                    &format!(
                        "{:9.3} {:8.3}  {:5.2}  {:7}  {:5}  {:3}",
                        px(o.x),
                        px(o.y),
                        px(u32::from(o.width)),
                        o.flux,
                        o.area,
                        o.peak
                    ),
                );
            }
            if b.blobs.len() > ROWS {
                caption(ui, &format!("and {} more", b.blobs.len() - ROWS));
            }
            if b.overflow() {
                stat_toned(ui, "Blobs lost", "more than the board holds or sends", true);
            }
        });
    }

    // ── Timing strip ────────────────────────────────────────────────────────────────────────

    /// The pipeline timing: its heading, the ribbon, and the key under it.
    fn timing_strip(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            // The status first, from the right, so the caption gets what is left and is
            // shortened in a narrow window instead of pushing the strip wider.
            widgets::from_right(ui, |ui| {
                if let Some(status) = self.diagram.status() {
                    ui.label(
                        egui::RichText::new(status)
                            .font(theme::sans(theme::SMALL))
                            .color(TEXT),
                    );
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new("Pipeline timing")
                            .font(theme::strong(BODY))
                            .color(TEXT),
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Median frame of the last 2 s, from the start of exposure. \
                                 Hover a bar for details.",
                            )
                            .font(theme::sans(theme::SMALL))
                            .color(MUTED),
                        )
                        .truncate(),
                    );
                });
            });
        });
        ui.add_space(4.0);
        self.diagram.ribbon(ui);
        self.diagram.key(ui);
    }

    // ── Picture ─────────────────────────────────────────────────────────────────────────────

    fn picture(&mut self, ui: &mut Ui, s: &Stats, now: Instant) {
        let frames_off = s.state.filter(|st| !st.stream.enabled);
        let trail: &[TrailPoint] = if self.show_trail { &self.trail } else { &[] };
        let outline = self.target_outline();
        // Without detection in this mode nothing new is drawn; the trail fades out.
        let available = detection_available(s);
        let centroids = self.show_centroids && available;
        if let Some(st) = frames_off {
            // No frames: the blobs on a canvas of the sensor's output size.
            let overlay = Overlay {
                blobs: self.markers.newest().filter(|_| centroids),
                trail,
                colour: MARKER.line,
                target: target_overlay(&self.target, self.show_target, &outline, None),
            };
            let content = Content::Canvas {
                width: st.camera.width,
                height: st.camera.height,
            };
            let drawn = overlay.blobs.map(|b| (b.seq, b.arrived));
            picture::show(
                ui,
                &mut self.view,
                &content,
                self.display_gain,
                &overlay,
                &self.timing,
            );
            self.drawing_overlay(drawn, now);
        } else if let Some(shown) = self.shown.clone() {
            let f = &shown.frame;
            let blobs = self.markers.of_frame(f.generation, f.number);
            let mask = (self.show_mask && available)
                .then(|| blobs.or(self.markers.newest()))
                .flatten()
                .map(|b| Mask {
                    // The texture is RAW10 only for a RAW10 frame; RAW8 from a RAW10 sensor
                    // compares its 8 high bits.
                    threshold: if b.format == Format::Raw10 && f.encoding != Encoding::Raw10 {
                        b.threshold.div_ceil(4)
                    } else {
                        b.threshold
                    },
                    tint: MARKER.line,
                });
            let overlay = Overlay {
                blobs: blobs.filter(|_| centroids),
                trail,
                colour: MARKER.line,
                target: target_overlay(
                    &self.target,
                    self.show_target,
                    &outline,
                    Some((f.generation, f.number)),
                ),
            };
            let drawn = overlay.blobs.map(|b| (b.seq, b.arrived));
            picture::show(
                ui,
                &mut self.view,
                &Content::Frame(&shown, mask),
                self.display_gain,
                &overlay,
                &self.timing,
            );
            self.drawing_overlay(drawn, now);
        } else {
            picture::empty(ui, "Waiting for frames", &format!("From {}", self.camera.1));
        }
        if !s.connected(now) {
            let area = ui.max_rect();
            let since = s
                .last_answer
                .map_or("The camera never answered".to_owned(), |t| {
                    format!("No answer for {:.1} s", (now - t).as_secs_f64())
                });
            let text = format!(
                "Disconnected. {since}; asking again every {} ms.",
                RETRY_INTERVAL.as_millis()
            );
            let painter = ui.painter();
            let g = painter.layout_no_wrap(text, theme::strong(BODY), FAULT);
            let r = egui::Rect::from_center_size(
                area.center_top() + vec2(0.0, 28.0),
                g.size() + vec2(28.0, 14.0),
            );
            painter.rect(
                r,
                theme::RADIUS,
                theme::FAULT_FILL,
                Stroke::new(1.0, FAULT),
                egui::StrokeKind::Inside,
            );
            painter.galley(r.min + vec2(14.0, 7.0), g, FAULT);
        }
    }

    // ── Counters drawer ─────────────────────────────────────────────────────────────────────

    fn drawer(&self, ui: &mut Ui, s: &Stats, d: &DecodeStats) {
        let m = &self.meter;
        let st = s.state;
        let dash = || "-".to_owned();
        let ms = |t: Duration| t.as_secs_f64() * 1e3;
        section(ui, "Sensor", hue(Stage::Readout), |ui| {
            let Some(st) = st else {
                caption(ui, "No state from the board yet.");
                return;
            };
            let (c, md, n) = (st.camera, st.mode, st.counters);
            caption(
                ui,
                &format!(
                    "{:?} {}x{} {:?} at ({}, {}), {} ± {}",
                    c.format,
                    c.width,
                    c.height,
                    c.readout,
                    c.origin.map_or(0, |o| o.x),
                    c.origin.map_or(0, |o| o.y),
                    hz(c.rate_mhz),
                    hz(c.tolerance_mhz)
                ),
            );
            stat(ui, "Sensor clock", &format!("{} MHz", md.sensor_clock_mhz));
            stat(
                ui,
                "HTS / VTS / PSV",
                &format!("{} / {} / {}", md.hts, md.vts, on_off(md.psv)),
            );
            stat(ui, "Frame rate", &hz(md.frame_rate_mhz));
            stat(ui, "Rate error", &format!("{:+} mHz", md.rate_error_mhz));
            stat(ui, "Line time", &format!("{} ns", md.line_ns));
            stat(
                ui,
                "Longest exposure",
                &format!("{} lines", md.max_exposure_lines),
            );
            stat(ui, "Bytes per frame", &md.frame_bytes.to_string());
            stat(
                ui,
                "Exposure, gain",
                &format!(
                    "{} lines, {:.2}x, {:?}",
                    c.exposure_lines,
                    f32::from(c.gain_sixteenths) / 16.0,
                    c.test_pattern
                ),
            );
            stat(ui, "Captured", &n.frames_captured.to_string());
            stat_toned(
                ui,
                "Capture errors",
                &n.capture_errors.to_string(),
                n.capture_errors > 0,
            );
        });
        section(ui, "Encoder", hue(Stage::Encode), |ui| {
            stat(
                ui,
                "Board JPEG quality in use",
                &st.map_or_else(dash, |st| {
                    format!(
                        "{} (set {}, automatic {})",
                        st.encoder.quality,
                        st.stream.jpeg_quality,
                        on_off(st.stream.auto_quality)
                    )
                }),
            );
            stat(
                ui,
                "Board encode time",
                &st.map_or_else(dash, |st| {
                    format!("{:.2} ms", f64::from(st.encoder.encode_us) / 1e3)
                }),
            );
            stat(
                ui,
                "Last JPEG",
                &st.map_or_else(dash, |st| format!("{} B", st.encoder.frame_len)),
            );
            let errors = st.map_or(0, |st| st.encoder.errors);
            stat_toned(
                ui,
                "Board encoder errors",
                &st.map_or_else(dash, |_| errors.to_string()),
                errors > 0,
            );
            stat(
                ui,
                "Skipped by board encoder (busy)",
                &st.map_or_else(dash, |st| st.encoder.frames_skipped.to_string()),
            );
        });
        section(ui, "Link", hue(Stage::Send), |ui| {
            let jpeg = st.filter(|st| st.stream.encoding == Encoding::Jpeg);
            stat(ui, "Received whole", &format!("{:.1} fps", m.rx_fps));
            stat(ui, "Throughput", &format!("{:.1} Mbit/s", m.mbps));
            stat(
                ui,
                "Compressed frame, last / mean",
                &jpeg.filter(|_| m.mean_len > 0.0).map_or_else(dash, |_| {
                    format!("{} B / {:.0} B", s.last_frame_len, m.mean_len)
                }),
            );
            stat(
                ui,
                "Compression ratio",
                &jpeg.filter(|_| m.mean_len > 0.0).map_or_else(dash, |st| {
                    let raw = f64::from(st.camera.width) * f64::from(st.camera.height);
                    format!("{:.1} : 1", raw / m.mean_len)
                }),
            );
            stat(
                ui,
                "Sent by the board",
                &st.map_or_else(dash, |st| st.counters.frames_sent.to_string()),
            );
            stat(
                ui,
                "Skipped by board (link busy)",
                &st.map_or_else(dash, |st| st.counters.frames_skipped.to_string()),
            );
            stat(
                ui,
                "Datagrams sent",
                &st.map_or_else(dash, |st| st.counters.datagrams_sent.to_string()),
            );
            stat_toned(
                ui,
                "Dropped, chunk missing",
                &s.frames_incomplete.to_string(),
                s.frames_incomplete > 0,
            );
            stat(ui, "Cut by the board", &s.frames_cut.to_string());
            stat(
                ui,
                "Request round trip",
                &s.rtt.map_or_else(dash, |d| format!("{:.2} ms", ms(d))),
            );
            caption(
                ui,
                &format!(
                    "Camera {}, local {}, receive buffer {} KiB",
                    self.camera.1,
                    self.client.local_addr(),
                    self.client.rcvbuf() / 1024
                ),
            );
        });
        section(ui, "Decode", hue(Stage::Decode), |ui| {
            stat(ui, "Decoded", &format!("{:.1} fps", m.decoded_fps));
            stat(
                ui,
                "Decode time, last / mean",
                &format!("{:.2} ms / {:.2} ms", ms(d.decode_last), m.decode_ms),
            );
            stat_toned(
                ui,
                "Decode failures",
                &d.failures.to_string(),
                d.failures > 0,
            );
        });
        section(ui, "Display", hue(Stage::Draw), |ui| {
            stat(ui, "Presented", &format!("{:.1} fps", m.shown_fps));
            stat(ui, "Replaced before shown", &s.frames_replaced.to_string());
            stat(
                ui,
                "Frame",
                &self.shown.as_ref().map_or_else(dash, |sh| {
                    let f = &sh.frame;
                    match sh.jpeg_len {
                        Some(n) => format!("{}x{} JPEG, {n} B", f.width, f.height),
                        None => format!(
                            "{}x{} {:?}, {} B",
                            f.width,
                            f.height,
                            f.encoding,
                            f.data.len()
                        ),
                    }
                }),
            );
            stat(
                ui,
                "Number, generation",
                &self.shown.as_ref().map_or_else(dash, |sh| {
                    format!("#{}, {}", sh.frame.number, sh.frame.generation)
                }),
            );
            stat(ui, "UI frame time", &format!("{:.2} ms", m.cpu_ms));
        });
        section(ui, "Detector", MARKER, |ui| {
            let Some(dt) = st.map(|st| st.detect) else {
                caption(ui, "No state from the board yet.");
                return;
            };
            let units = st.map_or("", |st| match st.camera.format {
                Format::Raw8 => "8-bit",
                Format::Raw10 => "10-bit",
            });
            stat(
                ui,
                "Detection",
                &format!(
                    "{}, threshold {}, area {}",
                    on_off(dt.settings.enabled),
                    if dt.settings.auto_threshold {
                        "automatic"
                    } else {
                        "manual"
                    },
                    if dt.settings.auto_area {
                        "automatic"
                    } else {
                        "manual"
                    }
                ),
            );
            stat(ui, "Frames detected", &dt.frames_detected.to_string());
            stat(
                ui,
                "Skipped by detector (busy)",
                &dt.frames_skipped.to_string(),
            );
            stat(
                ui,
                "Detect time mean / max",
                &format!(
                    "{:.2} ms / {:.2} ms",
                    f64::from(dt.detect_us_mean) / 1e3,
                    f64::from(dt.detect_us_max) / 1e3
                ),
            );
            stat(
                ui,
                "Threshold in use",
                &format!("{} ({units})", dt.threshold),
            );
            stat(
                ui,
                "Background median / sigma",
                &format!("{} / {} (8-bit)", dt.background_median, dt.background_sigma),
            );
            stat(
                ui,
                "Blobs dropped (overflow)",
                &dt.blobs_dropped.to_string(),
            );
            stat(ui, "Blobs filtered (area)", &dt.blobs_filtered.to_string());
            stat_toned(
                ui,
                "Detector fault",
                if dt.fault { "stopped" } else { "none" },
                dt.fault,
            );
            stat(
                ui,
                "Blob frames received",
                &format!("{:.1} fps, {} in all", m.detected_fps, s.blob_frames),
            );
        });
        if let Some(p) = self.target.page() {
            section(ui, "Screen target", NEUTRAL, |ui| {
                stat(ui, "Page messages", &p.messages.to_string());
                stat_toned(
                    ui,
                    "Page messages not understood",
                    &p.garbled.to_string(),
                    p.garbled > 0,
                );
                if let Some(g) = &p.last_garbled {
                    caption(ui, g);
                }
                caption(ui, &p.agent);
            });
        }
        section(ui, "Board", NEUTRAL, |ui| {
            stat(
                ui,
                "Generation",
                &st.map_or_else(dash, |st| st.generation.to_string()),
            );
            stat(
                ui,
                "Uptime",
                &st.map_or_else(dash, |st| format!("{:.1} s", st.uptime_us as f64 / 1e6)),
            );
            stat(
                ui,
                "Stream",
                &st.map_or_else(dash, |st| {
                    format!(
                        "{}, {:?}, {}",
                        on_off(st.stream.enabled),
                        st.stream.encoding,
                        match st.stream.max_fps {
                            0 => "no limit".to_owned(),
                            n => format!("at most {n} fps"),
                        }
                    )
                }),
            );
        });
    }
}

/// The board's PTP port, its clock and its PPS, read-only, at the foot of the rail.
fn ptp_section(ui: &mut Ui, s: &Stats) {
    section(ui, "PTP", NEUTRAL, |ui| {
        let Some(st) = s.state else {
            caption(ui, "No PTP state from the board yet.");
            return;
        };
        let Some(p) = st.ptp else {
            caption(ui, "The board runs no PTP.");
            return;
        };
        let ns = |v: Option<i64>| v.map_or_else(|| "–".to_owned(), |v| format!("{v:+} ns"));
        stat_toned(
            ui,
            "PTP port",
            &format!("{:?}", p.port),
            p.port == PtpPort::Faulty,
        );
        stat(ui, "Grandmaster", &clock_identity(p.grandmaster));
        stat(ui, "Offset from master", &ns(p.offset_ns));
        stat(
            ui,
            "Mean path delay",
            &p.mean_delay_ns
                .map_or_else(|| "–".to_owned(), |d| format!("{d} ns")),
        );
        match s.ptp.offset {
            Some(o) => {
                stat(
                    ui,
                    "Offset min / max",
                    &format!("{:+} / {:+} ns", o.min_ns, o.max_ns),
                );
                stat(ui, "Offset mean", &format!("{:+.1} ns", o.mean_ns));
                caption(
                    ui,
                    &format!(
                        "Offset over {} of the last {} states (at most {PTP_STATES}).",
                        o.count, s.ptp.states
                    ),
                );
            }
            None => caption(ui, "No offset in the last states: the port is not slave."),
        }
        stat(ui, "Frequency correction", &format!("{:+} ppb", p.freq_ppb));
        stat(ui, "Clock steps", &p.steps.to_string());
        stat(
            ui,
            "PTP clock",
            &format!(
                "{}, {}, {}.{:03} ns",
                match p.clock.source {
                    PtpSource::Xtal => "XTAL",
                    PtpSource::PllF80m => "PLL_F80M",
                },
                match p.clock.rollover {
                    PtpRollover::Digital => "digital",
                    PtpRollover::Binary => "binary",
                },
                p.clock.increment_ps / 1000,
                p.clock.increment_ps % 1000
            ),
        );
        stat(
            ui,
            "PTP transport",
            match p.transport {
                PtpTransport::Udp6LinkLocal => "UDP/IPv6 link-local",
                PtpTransport::Udp4 => "UDP/IPv4",
            },
        );
        let t = p.stamps;
        stat(
            ui,
            "Event stamps TX / RX",
            &format!("{} / {}", t.tx_event, t.rx_event),
        );
        stat_toned(
            ui,
            "Stamps missing TX / RX",
            &format!("{} / {}", t.tx_missing, t.rx_missing),
            t.tx_missing > 0 || t.rx_missing > 0,
        );
        stat(ui, "Stamps unclaimed", &t.unclaimed.to_string());
        let Some(pps) = p.pps else {
            caption(ui, "The board runs no PPS.");
            return;
        };
        stat(ui, "PPS pad", &format!("GPIO{}", pps.gpio));
        stat(
            ui,
            "PPS mode",
            &match pps.mode {
                PpsMode::Fixed { ctrl: 0 } => "fixed 0: 1 Hz pulse".to_owned(),
                PpsMode::Fixed { ctrl } => {
                    format!(
                        "fixed {ctrl}: {} Hz",
                        1u32 << ctrl.saturating_sub(1).min(31)
                    )
                }
                PpsMode::Flexible {
                    interval_ns,
                    width_ns,
                } => format!("flexible: {interval_ns} ns, high {width_ns} ns"),
            },
        );
        stat(ui, "PPS captures", &pps.captures.to_string());
        stat(
            ui,
            "PPS capture tick",
            &format!("{}.{:03} ns", pps.tick_ps / 1000, pps.tick_ps % 1000),
        );
        let ticks = |sp: Option<(u32, u32)>| {
            sp.map_or_else(|| "–".to_owned(), |(lo, hi)| format!("{lo} / {hi} ticks"))
        };
        let in_ns = |sp: Option<(u32, u32)>| {
            let ns = |t: u32| u64::from(t) * u64::from(pps.tick_ps) / 1000;
            sp.map_or_else(
                || "–".to_owned(),
                |(lo, hi)| format!("{} / {} ns", ns(lo), ns(hi)),
            )
        };
        let last =
            (pps.spacing_max_ticks != 0).then_some((pps.spacing_min_ticks, pps.spacing_max_ticks));
        caption(
            ui,
            "PPS capture spacing, min / max: since the board's last state (none when no edge \
             came since), and over the last states.",
        );
        stat(ui, "PPS spacing, last state", &ticks(last));
        stat(ui, "PPS spacing, last state, ns", &in_ns(last));
        stat(ui, "PPS spacing, last states", &ticks(s.ptp.spacing_ticks));
        stat(
            ui,
            "PPS spacing, last states, ns",
            &in_ns(s.ptp.spacing_ticks),
        );
    });
}

/// A `clockIdentity` as `ptp4l` and `pmc` print it: `6c1ff7.fffe.0a513c`.
fn clock_identity(id: [u8; 8]) -> String {
    let h = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    format!("{}.{}.{}", h(&id[..3]), h(&id[3..5]), h(&id[5..]))
}

/// The screen target over the picture: the outline, and the check's match of the frame shown
/// (`frame`: generation and number; `None`, frames off: the newest) while a scene runs.
fn target_overlay<'a>(
    target: &'a Target,
    show: bool,
    outline: &'a [Vec<(f64, f64)>],
    frame: Option<(u32, u32)>,
) -> Option<TargetOverlay<'a>> {
    if !show || target.fit().is_none() {
        return None;
    }
    let matched = target
        .check()
        .filter(|_| target.running().is_some())
        .and_then(|c| match frame {
            Some((g, n)) => c.match_of(g, n),
            None => c.newest(),
        });
    Some(TargetOverlay { outline, matched })
}

/// The check's figures in the rail.
fn target_figures(ui: &mut Ui, r: &Report) {
    let pct = |a: u64, b: u64| {
        if b == 0 {
            "–".to_owned()
        } else {
            format!("{:.1} %", a as f64 * 100.0 / b as f64)
        }
    };
    let w = &r.window;
    caption(ui, "Over the last 10 s:");
    stat(ui, "Frames compared", &w.frames.to_string());
    stat_toned(
        ui,
        "Frames exact",
        &format!("{} ({})", w.exact, pct(w.exact, w.frames)),
        w.exact < w.frames,
    );
    stat(
        ui,
        "Markers found",
        &format!("{} of {} ({})", w.found, w.inside, pct(w.found, w.inside)),
    );
    stat_toned(ui, "Markers missed", &w.missed.to_string(), w.missed > 0);
    stat_toned(ui, "Extra blobs", &w.extra.to_string(), w.extra > 0);
    stat(
        ui,
        "At the edge, found",
        &format!("{} of {}", w.edge_found, w.edge),
    );
    if let Some(e) = r.errors {
        stat(ui, "Position error RMS", &format!("{:.3} px", e.rms));
        stat(
            ui,
            "Position error p95 / max",
            &format!("{:.3} / {:.3} px", e.p95, e.max),
        );
        stat(
            ui,
            "Mean offset x, y",
            &format!("{:+.3}, {:+.3} px", e.dx, e.dy),
        );
    }
    if let Some(k) = r.width_ratio {
        stat(ui, "Blob width over drawn", &format!("{k:.2}"));
    }
    if let Some(cv) = r.flux_cv {
        stat(
            ui,
            "Blob brightness spread",
            &format!("{:.1} % (CV of flux / sigma²)", cv * 100.0),
        );
    }
    stat(
        ui,
        "Delay, page to exposure",
        &r.delay_us.map_or("– (markers still)".to_owned(), |d| {
            format!("{:.1} ms", d / 1e3)
        }),
    );
    if r.speeds.len() > 1 {
        let mut lo = 0.0;
        for b in &r.speeds {
            let name = if b.upto.is_finite() {
                format!("Speed {lo}–{} px/frame", b.upto)
            } else {
                format!("Speed over {lo} px/frame")
            };
            stat(
                ui,
                &name,
                &format!("{} of {} found, {:.3} px", b.found, b.markers, b.rms),
            );
            lo = b.upto;
        }
    }
    let t = &r.total;
    caption(ui, "Since the scene started:");
    stat(
        ui,
        "Frames exact in all",
        &format!("{} of {} ({})", t.exact, t.frames, pct(t.exact, t.frames)),
    );
    stat(
        ui,
        "Missed / extra in all",
        &format!("{} / {}", t.missed, t.extra),
    );
    // How stable the blobs' IDs are: one ID per marker and no ID on two markers is perfect.
    let i = &r.ids;
    stat(
        ui,
        "IDs, markers seen",
        &format!("{} for {}", i.ids, i.markers),
    );
    stat_toned(
        ui,
        "ID switches",
        &format!("{} ({} after a gap)", i.switches, i.switches_after_gap),
        i.switches > 0,
    );
    stat_toned(
        ui,
        "IDs moved to another marker",
        &i.transfers.to_string(),
        i.transfers > 0,
    );
    stat(
        ui,
        "Gaps bridged with the ID kept",
        &format!("{} of {}", i.gaps_kept, i.gaps),
    );
}

/// Faults since start: frames dropped for a missing chunk, capture and encoder errors, decode
/// failures, a detector stopped by a fault.
fn faults(s: &Stats, d: &DecodeStats) -> u64 {
    let board = s.state.map_or(0, |st| {
        u64::from(st.counters.capture_errors)
            + u64::from(st.encoder.errors)
            + u64::from(st.detect.fault)
    });
    s.frames_incomplete + board + d.failures
}

/// The link's state: a dot and a word, the camera's address under it.
fn link_pill(ui: &mut Ui, s: &Stats, now: Instant, camera: &str) {
    let up = s.connected(now);
    let (word, color) = if up {
        ("Connected", hue(Stage::Readout).line)
    } else {
        ("Disconnected", FAULT)
    };
    let painter = ui.painter().clone();
    let word_g = painter.layout_no_wrap(word.to_owned(), theme::strong(BODY), TEXT);
    let addr = camera.to_owned();
    let addr_g = painter.layout_no_wrap(addr, theme::mono(theme::SMALL), MUTED);
    let w = 16.0 + word_g.size().x.max(addr_g.size().x);
    let (rect, response) = ui.allocate_exact_size(vec2(w, 34.0), Sense::hover());
    response.widget_info(|| egui::WidgetInfo {
        label: Some("Link".to_owned()),
        current_text_value: Some(word.to_owned()),
        ..egui::WidgetInfo::new(egui::Role::Status)
    });
    painter.circle_filled(rect.left_top() + vec2(4.0, 9.0), 4.0, color);
    painter.galley(rect.left_top() + vec2(16.0, 0.0), word_g, TEXT);
    painter.galley(
        egui::pos2(rect.left() + 16.0, rect.bottom() - addr_g.size().y),
        addr_g,
        MUTED,
    );
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let now = Instant::now();
        self.passes += 1;
        widgets::note_focus_source(ui.ctx());
        if let Some(cpu) = frame.info().cpu_usage {
            self.meter.cpu_sum += f64::from(cpu);
            self.meter.cpu_n += 1;
            if self.cpu.len() < 1 << 20 {
                self.cpu.push(cpu);
            }
        }
        self.drawn(now);
        if let Some(p) = self.decoder.take() {
            self.show(p, now);
        }
        let stats = self.client.stats();
        if self.camera.0 != stats.camera {
            let at = stats.camera.unwrap_or_else(|| self.client.camera());
            self.camera = (stats.camera, addr::show(at));
        }
        let dstats = self.decoder.stats();
        if let Some(st) = stats.state
            && st.uptime_us != self.uptime_us
        {
            // A new state. After the link was lost or the board restarted, the board's
            // settings may not be the editors' any more.
            self.adopt |= self.lost || st.uptime_us < self.uptime_us;
            (self.lost, self.uptime_us) = (false, st.uptime_us);
        }
        self.lost |= stats.state.is_some() && !stats.connected(now);
        if self.adopt
            && let Some(st) = stats.state
        {
            self.edit = st.camera;
            self.centred = st.camera.origin.is_none();
            self.origin = st.camera.origin.unwrap_or(Origin { x: 0, y: 0 });
            self.stream.adopt(st.stream);
            self.detect = st.detect.settings;
            self.detect_echoes.adopted(st.detect.settings);
            self.adopt = false;
        }
        if let Some(st) = stats.state {
            // The board changed its detection settings itself: the editor follows.
            if let Some(d) = self.detect_echoes.board(st.detect.settings) {
                self.detect = d;
            }
            // With automatic exposure the sliders show the values in use, and set them
            // from there when it is turned off.
            if st.camera.auto_exposure && self.edit.auto_exposure {
                self.edit.exposure_lines = st.camera.exposure_lines;
                self.edit.gain_sixteenths = st.camera.gain_sixteenths;
            }
        }
        self.take_blobs(now);
        for c in self.target.update(now, stats.state.as_ref()) {
            // The calibration sets the exposure and the detection, and puts them back: the
            // editors follow.
            match c {
                Command::SetCamera(cam) => {
                    self.edit.auto_exposure = cam.auto_exposure;
                    self.edit.exposure_lines = cam.exposure_lines;
                    self.edit.gain_sixteenths = cam.gain_sixteenths;
                }
                Command::SetDetect(d) => {
                    self.detect = d;
                    self.detect_echoes.sent(d);
                }
                Command::GetState | Command::SetStream(_) => {}
            }
            self.client.send(c);
        }
        self.meter.update(now, &stats, &dstats, self.presented);
        self.time_pipeline(ui.ctx(), now, &stats);

        let bar = |fill| {
            egui::Frame::new()
                .fill(fill)
                .inner_margin(Margin::symmetric(PAD as i8, 8))
        };
        egui::Panel::top("status")
            .resizable(false)
            .exact_size(widgets::bar_height() + 8.0)
            .frame(bar(theme::PANEL).stroke(Stroke::new(1.0, theme::LINE)))
            .show(ui, |ui| self.status_bar(ui, &stats, now));
        egui::Panel::left("rail")
            .resizable(false)
            .exact_size(RAIL_WIDTH)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(Margin::symmetric(PAD as i8, PAD as i8)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(Margin {
                                right: 10,
                                ..Margin::ZERO
                            })
                            .show(ui, |ui| self.rail(ui, &stats, &dstats));
                    });
            });
        if self.drawer {
            egui::Panel::right("counters")
                .resizable(false)
                .exact_size(DRAWER_WIDTH)
                .frame(
                    egui::Frame::new()
                        .fill(theme::PANEL)
                        .inner_margin(Margin::symmetric(PAD as i8, PAD as i8)),
                )
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| self.drawer(ui, &stats, &dstats));
                });
        }
        let timing_frame = egui::Frame::new().fill(theme::BG).inner_margin(Margin {
            left: PAD as i8 + 4,
            right: PAD as i8 + 4,
            top: 10,
            bottom: 12,
        });
        egui::Panel::bottom("timing")
            .resizable(false)
            .frame(timing_frame)
            .show(ui, |ui| self.timing_strip(ui));
        egui::Panel::bottom("markers")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .stroke(Stroke::new(1.0, theme::LINE))
                    .inner_margin(Margin {
                        left: PAD as i8 + 4,
                        right: PAD as i8 + 4,
                        top: 10,
                        bottom: 8,
                    }),
            )
            .show(ui, |ui| self.markers_panel(ui, &stats));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::WELL))
            .show(ui, |ui| self.picture(ui, &stats, now));
        if let Some(t) = &mut self.selftest {
            let upload = *self.timing.lock().unwrap_or_else(|e| e.into_inner());
            t.step(
                ui.ctx(),
                now,
                Probe {
                    stats: &stats,
                    decode: dstats,
                    presented: self.presented,
                    passes: self.passes,
                    upload,
                    cpu: &mut self.cpu,
                    shown: self.shown.as_deref(),
                    pipeline: self.pipeline.snapshot(),
                    markers: self.markers.stats((self.stats_s * 1e6) as u64),
                    stats_s: self.stats_s,
                },
            );
        }
        // Keeps the status fresh when no frames come.
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
}

/// Whether the board triggers its frames at the rig's rate, by the mode it chose; yes before its
/// first state, as espion-cam.
fn triggers(s: &Stats) -> bool {
    s.state.is_none_or(|st| {
        camera::build_mode(&st.camera, true).is_ok_and(|m| camera::mode_info(&m) == st.mode)
    })
}
