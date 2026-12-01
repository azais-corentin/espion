//! The window: the top bar (the source, the replay's transport, the live figures, the side
//! panels' switches), the session panel on the left (calibration, upkeep, simulation, ground
//! truth, activity), the health panel on the right, and in the middle the 3D view over the
//! camera panels with a splitter between them. Events come up as toasts over the 3D view.

use std::{
    path::PathBuf,
    sync::mpsc::Sender,
    thread::JoinHandle,
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align, Align2, CursorIcon, Frame, Key, Layout, Margin, Rect, Sense, Stroke, Ui,
    UiBuilder, pos2, vec2,
};

use crate::{
    cameras2d, fmt, health,
    history::History,
    ident::Ident,
    orbit::Orbit,
    scene3d, session,
    theme::{self, AMBER, BG, HAIRLINE, INK, LINE, TEXT, TEXT_DIM, TEXT_FAINT, Tone},
    widgets::{self, Icon, Kind},
    worker::{self, Command, Mode, Shared, View},
};

/// How long a toast stays.
const TOAST: Duration = Duration::from_secs(6);
/// Top bar height, points.
const BAR_H: f32 = 52.0;

/// What the window keeps between paints.
pub struct UiState {
    /// Where "Save rig" writes (as typed).
    pub rig_path: String,
    /// The rig file given at the start, if any.
    pub loaded: Option<PathBuf>,
    /// A failover's outage, s.
    pub outage_s: f64,
    pub layers: Layers,
    pub left_open: bool,
    pub right_open: bool,
    /// Share of the middle's height the 3D view takes.
    pub split: f32,
    /// One camera shown alone in the camera area.
    pub focus: Option<espion_calib::Mac>,
    /// A question the user must answer first.
    pub confirm: Option<Confirm>,
}

/// What the 3D view and the camera panels draw.
#[derive(Debug, Clone, Copy)]
pub struct Layers {
    pub truth: bool,
    pub trails: bool,
    pub labels: bool,
    pub coverage: bool,
    pub legend: bool,
    /// The 3D view's layers panel is open.
    pub panel: bool,
}

/// An action waiting for the user's yes.
#[derive(Debug, Clone, PartialEq)]
pub enum Confirm {
    /// Writing over an existing file.
    Overwrite(PathBuf),
    /// Solving a session that has not met its requirements.
    SolveAnyway,
}

pub struct App {
    shared: Shared,
    /// The view as of this paint (copied from `shared`).
    view: View,
    orbit: Option<Orbit>,
    commands: Option<Sender<Command>>,
    worker: Option<JoinHandle<()>>,
    latency: Vec<i64>,
    history: History,
    state: UiState,
    installed: bool,
    /// Each event's first paint, for its toast.
    toasts: Vec<(u64, Instant)>,
    seen: u64,
}

impl App {
    pub fn new(
        shared: Shared,
        commands: Sender<Command>,
        worker: JoinHandle<()>,
        rig_path: PathBuf,
        loaded: Option<PathBuf>,
    ) -> Self {
        let view = worker::lock(&shared).clone();
        let rig_path = std::path::absolute(&rig_path).unwrap_or(rig_path);
        Self {
            shared,
            view,
            orbit: None,
            commands: Some(commands),
            worker: Some(worker),
            latency: Vec::new(),
            history: History::default(),
            state: UiState {
                rig_path: rig_path.display().to_string(),
                loaded: loaded.map(|p| std::path::absolute(&p).unwrap_or(p)),
                outage_s: 3.0,
                layers: Layers {
                    truth: true,
                    trails: true,
                    labels: true,
                    coverage: true,
                    legend: true,
                    panel: false,
                },
                left_open: true,
                right_open: true,
                split: 0.6,
                focus: None,
                confirm: None,
            },
            installed: false,
            toasts: Vec::new(),
            seen: 0,
        }
    }

    fn send(&self, c: Command) {
        if let Some(tx) = &self.commands {
            // A stopped thread has said why in the view.
            let _ = tx.send(c);
        }
    }

    /// The keys: space plays or pauses a replay, the arrows step it, Home restarts it, R
    /// frames the room, Escape leaves a camera shown alone.
    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.state.confirm.is_some() {
            return;
        }
        let (space, left, right, home, r, esc) = ctx.input(|i| {
            (
                i.key_pressed(Key::Space),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::Home),
                i.key_pressed(Key::R),
                i.key_pressed(Key::Escape),
            )
        });
        if let Mode::Replay {
            paused, finished, ..
        } = &self.view.mode
        {
            if space {
                self.send(if *paused || *finished {
                    Command::Play
                } else {
                    Command::Pause
                });
            }
            if left {
                self.send(Command::StepBack);
            }
            if right && !*finished {
                self.send(Command::Step);
            }
            if home {
                self.send(Command::Restart);
            }
        }
        if r {
            self.orbit = None;
        }
        if esc {
            self.state.focus = None;
        }
    }

    fn top_bar(&mut self, ui: &mut Ui, ident: &Ident) {
        let full = ui.max_rect();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.add_space(4.0);
            brand(ui);
            ui.add_space(6.0);
            self.source(ui, ident);
            ui.add_space(8.0);
            // The right side first, so the transport takes what is left.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if widgets::icon_button(
                    ui,
                    Icon::PanelRight,
                    if self.state.right_open {
                        "Hide the health panel"
                    } else {
                        "Show the health panel"
                    },
                    true,
                    self.state.right_open,
                )
                .clicked()
                {
                    self.state.right_open = !self.state.right_open;
                }
                if widgets::icon_button(
                    ui,
                    Icon::PanelLeft,
                    if self.state.left_open {
                        "Hide the session panel"
                    } else {
                        "Show the session panel"
                    },
                    true,
                    self.state.left_open,
                )
                .clicked()
                {
                    self.state.left_open = !self.state.left_open;
                }
                ui.add_space(10.0);
                self.figures(ui);
                ui.add_space(10.0);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    self.transport(ui);
                });
            });
        });
        ui.painter().line_segment(
            [full.left_bottom(), full.right_bottom()],
            Stroke::new(1.0, HAIRLINE),
        );
    }

    /// Where the frames come from.
    fn source(&self, ui: &mut Ui, _ident: &Ident) {
        match &self.view.mode {
            Mode::Live {
                boards,
                recording,
                simulated,
            } => {
                let answering = if self.view.links.is_empty() {
                    self.view.boards.len()
                } else {
                    self.view.links.iter().filter(|(_, s)| s.answered).count()
                };
                if *simulated {
                    widgets::pill(ui, "Simulation", Tone::Info).on_hover_text(
                        "A simulated rig runs in this window: its boards, scene and faults",
                    );
                    widgets::caption(ui, format!("{boards} simulated cameras"));
                } else {
                    let tone = if answering == 0 { Tone::Warn } else { Tone::Ok };
                    widgets::pill(ui, "Live", tone)
                        .on_hover_text("Talking to the camera boards on the network");
                    let text = if answering == *boards {
                        format!("{boards} cameras answering")
                    } else {
                        format!("{answering} of {boards} answering")
                    };
                    widgets::caption(ui, text);
                }
                if let Some(p) = recording {
                    let name = p.file_name().map_or_else(
                        || p.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    widgets::pill(ui, &format!("Recording {name}"), Tone::Error)
                        .on_hover_text(format!("Every datagram is written to {}", p.display()));
                }
            }
            Mode::Replay { file, .. } => {
                widgets::pill(ui, "Replay", Tone::Info).on_hover_text("Playing back a recording");
                let name = file.file_name().map_or_else(
                    || file.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                ui.label(
                    egui::RichText::new(name)
                        .font(theme::mono(12.0))
                        .color(TEXT_DIM),
                )
                .on_hover_text(file.display().to_string());
            }
        }
        if let Some(e) = &self.view.error {
            widgets::pill(ui, "Stopped", Tone::Error)
                .on_hover_text(format!("The pipeline stopped: {e}"));
        }
    }

    fn transport(&mut self, ui: &mut Ui) {
        let Mode::Replay {
            at_ns,
            duration_ns,
            paused,
            finished,
            speed,
            looping,
            ..
        } = self.view.mode.clone()
        else {
            return;
        };
        ui.spacing_mut().item_spacing.x = 2.0;
        if widgets::icon_button(ui, Icon::Restart, "Back to the start (Home)", true, false)
            .clicked()
        {
            self.send(Command::Restart);
        }
        if widgets::icon_button(ui, Icon::StepBack, "Previous frame (←)", at_ns > 0, false)
            .clicked()
        {
            self.send(Command::StepBack);
        }
        let playing = !paused && !finished;
        let (icon, label) = if playing {
            (Icon::Pause, "Pause (Space)")
        } else if finished {
            (Icon::Play, "Play again from the start (Space)")
        } else {
            (Icon::Play, "Play (Space)")
        };
        if widgets::icon_button(ui, icon, label, true, playing).clicked() {
            self.send(if playing {
                Command::Pause
            } else {
                Command::Play
            });
        }
        if widgets::icon_button(ui, Icon::StepForward, "Next frame (→)", !finished, false).clicked()
        {
            self.send(Command::Step);
        }
        ui.add_space(8.0);
        let time_w = 92.0;
        let rest = 150.0 + 36.0;
        let width = (ui.available_width() - time_w - rest).clamp(80.0, 560.0);
        let (seek, preview) = widgets::scrubber(ui, width, at_ns, duration_ns);
        if let Some(t) = seek {
            self.send(Command::Seek(t));
        }
        ui.add_space(6.0);
        let shown = preview.unwrap_or(at_ns);
        ui.label(
            egui::RichText::new(format!(
                "{} / {}",
                fmt::clock(shown),
                fmt::clock(duration_ns)
            ))
            .font(theme::body(theme::BODY))
            .color(TEXT),
        );
        ui.add_space(8.0);
        let speeds = [
            (0.25, "¼×"),
            (0.5, "½×"),
            (1.0, "1×"),
            (2.0, "2×"),
            (4.0, "4×"),
        ];
        if let Some(s) = widgets::segmented(ui, "Speed", speed, &speeds) {
            self.send(Command::Speed(s));
        }
        ui.add_space(4.0);
        if widgets::icon_button(
            ui,
            Icon::Loop,
            if looping {
                "Loop is on: the replay starts over at the end"
            } else {
                "Loop is off: the replay stops at the end"
            },
            true,
            looping,
        )
        .clicked()
        {
            self.send(Command::Loop(!looping));
        }
    }

    /// The live figures: markers, frame rate, latency.
    fn figures(&mut self, ui: &mut Ui) {
        let calibrated = !self.view.rig.cameras.is_empty();
        let markers = if calibrated {
            self.view
                .frame
                .as_ref()
                .map_or("0".to_owned(), |f| f.markers.len().to_string())
        } else {
            "—".to_owned()
        };
        let span = self.history.span_s();
        let rate = self
            .history
            .pipeline(&self.view)
            .filter(|_| span > 0.9)
            .map_or("—".to_owned(), |p| {
                format!("{:.0}", p.frames as f64 / span)
            });
        let p50 = if self.view.latency_ns.is_empty() {
            "—".to_owned()
        } else {
            let mut v: Vec<i64> = self.view.latency_ns.iter().copied().collect();
            let mid = v.len() / 2;
            let (_, m, _) = v.select_nth_unstable(mid);
            fmt::ms(*m)
        };
        // Right to left.
        figure(
            ui,
            "Latency",
            &p50,
            "Median time from a frame's exposure to its frame set closing here",
        );
        figure(
            ui,
            "Frame sets/s",
            &rate,
            "Frame sets tracked per second, over the last 10 s",
        );
        figure(
            ui,
            "Markers",
            &markers,
            if calibrated {
                "Markers tracked in 3D in the newest frame set"
            } else {
                "Markers are tracked once the rig is calibrated"
            },
        );
    }

    /// The events the user has not seen as toasts yet.
    fn take_events(&mut self) {
        let now = Instant::now();
        for e in &self.view.events {
            if e.seq > self.seen {
                self.toasts.push((e.seq, now));
                self.seen = e.seq;
            }
        }
        self.toasts.retain(|(_, t)| now.duration_since(*t) < TOAST);
    }

    fn toasts(&self, ui: &Ui, area: Rect) {
        let now = Instant::now();
        let mut y = area.bottom() - 14.0;
        for (seq, t) in self.toasts.iter().rev().take(3) {
            let Some(e) = self.view.events.iter().find(|e| e.seq == *seq) else {
                continue;
            };
            let tone: Tone = e.tone.into();
            let age = now.duration_since(*t).as_secs_f32();
            let fade = ((TOAST.as_secs_f32() - age) / 0.6).clamp(0.0, 1.0);
            let galley = widgets::truncated(
                ui,
                &e.text,
                theme::body(theme::BODY),
                TEXT,
                (area.width() - 80.0).min(620.0),
            );
            let size = vec2(galley.size().x + 40.0, 34.0);
            let rect = Rect::from_min_size(pos2(area.center().x - size.x / 2.0, y - size.y), size);
            y -= size.y + 8.0;
            let p = ui.painter();
            p.rect(
                rect,
                8.0,
                theme::alpha(theme::SURFACE, 0.96 * fade),
                Stroke::new(1.0, theme::alpha(LINE, fade)),
                egui::StrokeKind::Inside,
            );
            p.rect_filled(
                Rect::from_min_size(rect.min, vec2(4.0, rect.height())).shrink2(vec2(0.0, 6.0)),
                2.0,
                theme::alpha(tone.colour(), fade),
            );
            p.galley(
                pos2(rect.left() + 20.0, rect.center().y - galley.size().y / 2.0),
                galley,
                theme::alpha(TEXT, fade),
            );
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        let Some(c) = self.state.confirm.clone() else {
            return;
        };
        let (title, body, yes) = match &c {
            Confirm::Overwrite(p) => (
                "Replace the rig file?",
                if self.state.loaded.as_deref() == Some(p.as_path()) {
                    format!(
                        "{} already exists and is the rig this session was started with. \
                         Saving replaces it with the rig tracking uses now.",
                        p.display()
                    )
                } else {
                    format!(
                        "{} already exists. Saving replaces it with the rig tracking uses now.",
                        p.display()
                    )
                },
                "Replace",
            ),
            Confirm::SolveAnyway => (
                "Solve before the session is ready?",
                "Not every requirement is met: the solve may fail, or give a poor calibration. \
                 Capture goes on while it solves."
                    .to_owned(),
                "Solve anyway",
            ),
        };
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("confirm"))
            .backdrop_color(theme::alpha(INK, 0.6))
            .frame(
                Frame::new()
                    .fill(theme::SURFACE)
                    .stroke(Stroke::new(1.0, LINE))
                    .corner_radius(12.0)
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(
                    egui::RichText::new(title)
                        .font(theme::semibold(16.0))
                        .color(TEXT),
                );
                ui.add_space(6.0);
                widgets::text(ui, body, TEXT_DIM);
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button(ui, yes, None, Kind::Primary, true).clicked() {
                        answer = Some(true);
                    }
                    if widgets::button(ui, "Cancel", None, Kind::Secondary, true).clicked() {
                        answer = Some(false);
                    }
                });
            });
        if modal.should_close() {
            answer = answer.or(Some(false));
        }
        match answer {
            Some(true) => {
                self.state.confirm = None;
                match c {
                    Confirm::Overwrite(p) => {
                        self.send(Command::Calib(crate::calib::CalibCommand::Save(p)));
                    }
                    Confirm::SolveAnyway => {
                        self.send(Command::Calib(crate::calib::CalibCommand::Solve));
                    }
                }
            }
            Some(false) => self.state.confirm = None,
            None => {}
        }
    }

    /// The 3D view over the camera panels, with a splitter between them.
    fn middle(&mut self, ui: &mut Ui, ident: &Ident) {
        let area = ui.max_rect();
        ui.painter().rect_filled(area, 0.0, BG);
        let inner = area.shrink(10.0);
        let handle_h = 10.0;
        let min_3d = 160.0_f32.min(inner.height() * 0.5);
        let min_cams = 120.0_f32.min(inner.height() * 0.4);
        let h3d = (inner.height() * self.state.split)
            .clamp(min_3d, (inner.height() - min_cams - handle_h).max(min_3d));
        let r3d = Rect::from_min_size(inner.min, vec2(inner.width(), h3d));
        let handle = Rect::from_min_size(
            pos2(inner.left(), r3d.bottom()),
            vec2(inner.width(), handle_h),
        );
        let rcams = Rect::from_min_max(pos2(inner.left(), handle.bottom()), inner.max);

        let (min, max) = scene3d::room(&self.view.rig);
        let orbit = self
            .orbit
            .get_or_insert_with(|| Orbit::looking_at(min, max));
        let mut reset = false;
        ui.scope_builder(UiBuilder::new().max_rect(r3d), |ui| {
            reset = scene3d::show(ui, &self.view, ident, orbit, &mut self.state.layers);
        });
        if reset {
            self.orbit = None;
        }
        self.toasts(ui, r3d);

        // The splitter.
        let r = ui.interact(handle, ui.scope_id().with("split"), Sense::click_and_drag());
        r.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Splitter,
                true,
                "Splitter between the 3D view and the cameras",
            )
        });
        if r.dragged() {
            self.state.split = ((h3d + r.drag_delta().y) / inner.height()).clamp(0.15, 0.9);
        }
        if r.double_clicked() {
            self.state.split = 0.6;
        }
        let hot = r.hovered() || r.dragged();
        ui.painter().rect_filled(
            Rect::from_center_size(handle.center(), vec2(44.0, 4.0)),
            2.0,
            if hot { AMBER } else { LINE },
        );
        let _ = r.on_hover_cursor(CursorIcon::ResizeVertical).on_hover_text(
            "Drag to share the height between the 3D view and the cameras; double-click to reset",
        );

        ui.scope_builder(UiBuilder::new().max_rect(rcams), |ui| {
            cameras2d::show(ui, &self.view, ident, &mut self.state);
        });
    }
}

/// The product's mark: a ring with a lit centre (a marker seen by a camera), and the name.
fn brand(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    p.circle_filled(c, 10.0, theme::alpha(AMBER, 0.12));
    p.circle_stroke(c, 8.0, Stroke::new(1.5, theme::alpha(AMBER, 0.7)));
    p.circle_filled(c, 3.5, AMBER);
    ui.label(
        egui::RichText::new("espion")
            .font(theme::semibold(16.0))
            .color(TEXT),
    );
}

/// One live figure in the top bar: its label over its value.
fn figure(ui: &mut Ui, label: &str, value: &str, tip: &str) {
    let lw = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::body(theme::CAPTION), TEXT_DIM)
        .size()
        .x;
    let vw = ui
        .painter()
        .layout_no_wrap(value.to_owned(), theme::semibold(15.0), TEXT)
        .size()
        .x;
    let w = lw.max(vw).max(56.0) + 8.0;
    let (rect, r) = ui.allocate_exact_size(vec2(w, 38.0), Sense::hover());
    r.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{label}: {value}"))
    });
    let p = ui.painter();
    p.text(
        pos2(rect.right(), rect.top() + 2.0),
        Align2::RIGHT_TOP,
        label,
        theme::body(theme::CAPTION),
        TEXT_FAINT,
    );
    p.text(
        pos2(rect.right(), rect.bottom() - 1.0),
        Align2::RIGHT_BOTTOM,
        value,
        theme::semibold(15.0),
        TEXT,
    );
    let _ = r.on_hover_text(tip);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.installed {
            theme::install(&ctx);
            // Narrow windows start with the side panels closed.
            let w = ctx.content_rect().width();
            self.state.left_open = w >= 1180.0;
            self.state.right_open = w >= 1380.0;
            self.installed = true;
        }
        self.view = worker::lock(&self.shared).clone();
        self.history.update(&self.view, Instant::now());
        self.take_events();
        let ident = Ident::new(&self.view);
        self.keys(&ctx);

        egui::Panel::top("top")
            .exact_size(BAR_H)
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(12, 0)))
            .show_separator_line(false)
            .show(ui, |ui| self.top_bar(ui, &ident));
        let width = ctx.content_rect().width();
        let side = |share: f32| (width * share).clamp(280.0, 400.0);
        if self.state.left_open {
            egui::Panel::left("session")
                .resizable(true)
                .default_size(side(0.21))
                .size_range(260.0..=520.0)
                .frame(
                    Frame::new()
                        .fill(BG)
                        .inner_margin(Margin::symmetric(10, 10)),
                )
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            let tx = self.commands.clone();
                            session::show(ui, &self.view, &ident, &mut self.state, &mut |c| {
                                if let Some(tx) = &tx {
                                    let _ = tx.send(c);
                                }
                            });
                        });
                });
        }
        if self.state.right_open {
            egui::Panel::right("health")
                .resizable(true)
                .default_size(side(0.22))
                .size_range(260.0..=520.0)
                .frame(
                    Frame::new()
                        .fill(BG)
                        .inner_margin(Margin::symmetric(10, 10)),
                )
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            health::show(ui, &self.view, &ident, &self.history, &mut self.latency);
                        });
                });
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| self.middle(ui, &ident));
        self.confirm(&ctx);
        // Keeps the figures fresh when nothing arrives.
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

impl Drop for App {
    /// Stops the pipeline's thread and waits for it, so a recording is finished.
    fn drop(&mut self) {
        self.commands = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
