//! The window: the top bar (the source, the replay's transport, the rig's state in a line, the
//! live figures, the activity log, the side panels' switches), the session panel on the left
//! (calibration, refinement, simulation, ground truth), the health panel on the right, and in
//! the middle the 3D view over the camera panels with a splitter between them. Events come up
//! as toasts at the top of the middle, and stay in the activity log.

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
    calib::CalibCommand,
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
/// Smallest share of the middle's height for the 3D view and for the cameras, points.
const MIN_REGION: f32 = 220.0;
/// Share of the middle's height the 3D view takes unless moved.
const SPLIT: f32 = 0.6;

/// What the window keeps between paints.
pub struct UiState {
    /// Where "Save rig" writes (as typed).
    pub rig_path: String,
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
    /// The activity log is open.
    pub activity_open: bool,
    /// The cameras' pictures, as last decoded.
    pub pictures: cameras2d::Pictures,
}

/// What the 3D view and the camera panels draw, and what the live cameras do for it.
#[derive(Debug, Clone, Copy)]
pub struct Layers {
    pub truth: bool,
    pub trails: bool,
    pub labels: bool,
    pub coverage: bool,
    /// The live cameras' pictures behind their blobs.
    pub video: bool,
    /// The live cameras are exposed for the room's light, for their pictures.
    pub room_light: bool,
    /// The live cameras light their frames with their IR LEDs.
    pub leds: bool,
    pub legend: bool,
    /// The legend is folded to its title (`None`: folded in a small view, open otherwise).
    pub legend_folded: Option<bool>,
    /// The 3D view's layers panel is open.
    pub panel: bool,
}

/// An action waiting for the user's yes.
#[derive(Debug, Clone, PartialEq)]
pub enum Confirm {
    /// Writing over an existing file.
    Overwrite(PathBuf),
    /// Solving a session that has not met these requirements.
    SolveAnyway(Vec<String>),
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
    /// The newest event the user has seen in the log.
    read: u64,
    /// The top bar's right group's width last paint, points.
    right_w: f32,
}

impl App {
    pub fn new(
        shared: Shared,
        commands: Sender<Command>,
        worker: JoinHandle<()>,
        rig_path: PathBuf,
    ) -> Self {
        let view = worker::lock(&shared).clone();
        let rig_path = std::path::absolute(&rig_path).unwrap_or(rig_path);
        // On for real cameras and recordings; the simulation's pictures cost this computer their drawing.
        let video = matches!(
            view.mode,
            Mode::Live {
                simulated: false,
                ..
            } | Mode::Replay { .. }
        );
        // Uncalibrated, the 3D view has nothing to show yet and the pictures have.
        let split = if video && view.rig.cameras.is_empty() {
            0.25
        } else {
            SPLIT
        };
        let app = Self {
            shared,
            view,
            orbit: None,
            commands: Some(commands),
            worker: Some(worker),
            latency: Vec::new(),
            history: History::default(),
            state: UiState {
                rig_path: rig_path.display().to_string(),
                outage_s: 3.0,
                layers: Layers {
                    truth: true,
                    trails: true,
                    labels: true,
                    coverage: true,
                    video,
                    room_light: video,
                    leds: true,
                    legend: true,
                    legend_folded: None,
                    panel: false,
                },
                left_open: true,
                right_open: true,
                split,
                focus: None,
                confirm: None,
                activity_open: false,
                pictures: cameras2d::Pictures::default(),
            },
            installed: false,
            toasts: Vec::new(),
            seen: 0,
            read: 0,
            right_w: 420.0,
        };
        app.send_video();
        app.send(Command::Leds(app.state.layers.leds));
        app
    }

    /// Tells the live session what the cameras send.
    fn send_video(&self) {
        let l = &self.state.layers;
        self.send(Command::Video {
            on: l.video,
            room_light: l.room_light,
        });
    }

    fn send(&self, c: Command) {
        if let Some(tx) = &self.commands {
            // A stopped thread has said why in the view.
            let _ = tx.send(c);
        }
    }

    /// The keys: Escape closes what floats (a popover, a camera shown alone); with nothing
    /// focused, Space plays or pauses a replay, the arrows step it, Home restarts it, R frames
    /// the room.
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
        if esc {
            if self.state.activity_open || self.state.layers.panel {
                self.state.activity_open = false;
                self.state.layers.panel = false;
            } else {
                self.state.focus = None;
            }
        }
        // A focused control takes its own keys.
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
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
    }

    fn top_bar(&mut self, ui: &mut Ui, ident: &Ident) {
        let full = ui.max_rect();
        // The right group, laid out left to right (so Tab goes left to right) in the width it
        // took last time.
        let right = Rect::from_min_max(pos2(full.right() - self.right_w, full.top()), full.max);
        let used = ui
            .scope_builder(
                UiBuilder::new()
                    .max_rect(right)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let start = ui.cursor().left();
                    self.status(ui, ident);
                    ui.add_space(12.0);
                    self.figures(ui);
                    ui.add_space(12.0);
                    self.panel_switches(ui, ident);
                    ui.cursor().left() - start
                },
            )
            .inner;
        if (used - self.right_w).abs() > 0.5 {
            self.right_w = used;
            ui.ctx().request_repaint();
        }
        let left = Rect::from_min_max(full.min, pos2(right.left() - 12.0, full.bottom()));
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(left)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.add_space(4.0);
                brand(ui);
                ui.add_space(6.0);
                self.source(ui);
                if !self.transport_below(ui.ctx()) {
                    ui.add_space(8.0);
                    self.transport(ui);
                }
            },
        );
        ui.painter().line_segment(
            [full.left_bottom(), full.right_bottom()],
            Stroke::new(1.0, HAIRLINE),
        );
    }

    /// Whether a replay's transport goes in its own strip above the 3D view: a narrow
    /// window has no room for it in the top bar.
    fn transport_below(&self, ctx: &egui::Context) -> bool {
        matches!(self.view.mode, Mode::Replay { .. }) && ctx.content_rect().width() < 1360.0
    }

    /// The rig's state in one line; a click opens the health panel.
    fn status(&mut self, ui: &mut Ui, ident: &Ident) {
        let (tone, text) = health::summary(&self.view, ident, &self.history);
        let r = widgets::pill_with(ui, &text, tone, true)
            .on_hover_text("The rig's health: click to show the health panel")
            .on_hover_cursor(CursorIcon::PointingHand);
        if r.clicked() {
            self.state.right_open = true;
            if ui.ctx().content_rect().width() < 1250.0 {
                self.state.left_open = false;
            }
        }
    }

    fn panel_switches(&mut self, ui: &mut Ui, ident: &Ident) {
        let unread = self
            .view
            .events
            .iter()
            .filter(|e| e.seq > self.read)
            .count();
        let r = widgets::icon_button(
            ui,
            Icon::List,
            &if unread > 0 {
                format!("Activity log ({unread} new)")
            } else {
                "Activity log".to_owned()
            },
            true,
            self.state.activity_open,
        );
        if unread > 0 {
            count_badge(ui, r.rect, unread);
        }
        if r.clicked() {
            self.state.activity_open = !self.state.activity_open;
        }
        let r = widgets::icon_button(
            ui,
            Icon::PanelLeft,
            if self.state.left_open {
                "Hide the session panel"
            } else {
                "Show the session panel"
            },
            true,
            self.state.left_open,
        );
        // A narrow window keeps room for the middle: one side panel at a time.
        let narrow = ui.ctx().content_rect().width() < 1250.0;
        if r.clicked() {
            self.state.left_open = !self.state.left_open;
            if self.state.left_open && narrow {
                self.state.right_open = false;
            }
        }
        let (tone, _) = health::summary(&self.view, ident, &self.history);
        let r = widgets::icon_button(
            ui,
            Icon::PanelRight,
            if self.state.right_open {
                "Hide the health panel"
            } else {
                "Show the health panel"
            },
            true,
            self.state.right_open,
        );
        if !self.state.right_open && matches!(tone, Tone::Warn | Tone::Error) {
            ui.painter()
                .circle_filled(r.rect.right_top() + vec2(-5.0, 5.0), 4.0, tone.colour());
        }
        if r.clicked() {
            self.state.right_open = !self.state.right_open;
            if self.state.right_open && narrow {
                self.state.left_open = false;
            }
        }
    }

    /// Where the frames come from.
    fn source(&self, ui: &mut Ui) {
        match &self.view.mode {
            Mode::Live {
                boards,
                recording,
                simulated,
                discovered,
            } => {
                let answering = if self.view.links.is_empty() {
                    self.view.boards.len()
                } else {
                    self.view.links.iter().filter(|(_, s)| s.answered).count()
                };
                if *simulated {
                    widgets::pill(ui, "Simulation", Tone::Info).on_hover_text(
                        "A simulated rig runs in this window: its cameras, scene and faults",
                    );
                    widgets::caption(ui, format!("{boards} simulated cameras"));
                } else {
                    let tone = if answering == 0 { Tone::Warn } else { Tone::Ok };
                    widgets::pill(ui, "Live", tone)
                        .on_hover_text("Talking to the camera boards on the network");
                    let text = if answering == 0 {
                        format!("Asking {boards} addresses for cameras")
                    } else if *discovered || answering == *boards {
                        format!(
                            "{answering} camera{} answering",
                            if answering == 1 { "" } else { "s" }
                        )
                    } else {
                        format!("{answering} of {boards} answering")
                    };
                    widgets::caption(ui, text);
                }
                if let Some(p) = recording {
                    widgets::pill(ui, &format!("Recording {}", file_name(p)), Tone::Error)
                        .on_hover_text(format!("Every datagram is written to {}", p.display()));
                }
            }
            Mode::Replay { file, .. } => {
                widgets::pill(ui, "Replay", Tone::Info).on_hover_text("Playing back a recording");
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(file_name(file))
                            .font(theme::mono(12.0))
                            .color(TEXT_DIM),
                    )
                    .truncate(),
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
            frame_sets,
            ..
        } = self.view.mode.clone()
        else {
            return;
        };
        ui.spacing_mut().item_spacing.x = 2.0;
        if widgets::icon_button(
            ui,
            Icon::ToStart,
            "Back to the start (Home)",
            at_ns > 0,
            false,
        )
        .clicked()
        {
            self.send(Command::Restart);
        }
        if widgets::icon_button(
            ui,
            Icon::StepBack,
            "Previous frame set (←)",
            frame_sets > 1,
            false,
        )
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
        if widgets::icon_button(
            ui,
            Icon::StepForward,
            "Next frame set (→)",
            !finished,
            false,
        )
        .clicked()
        {
            self.send(Command::Step);
        }
        ui.add_space(8.0);
        let time_w = 150.0;
        let rest = 190.0;
        let width = (ui.available_width() - time_w - rest).clamp(80.0, 640.0);
        let (seek, preview) = widgets::scrubber(ui, width, at_ns, duration_ns);
        if let Some(t) = seek {
            self.send(Command::Seek(t));
        }
        ui.add_space(8.0);
        let shown = preview.unwrap_or(at_ns);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!(
                        "{} / {}",
                        fmt::clock_ms(shown),
                        fmt::clock(duration_ns)
                    ))
                    .font(theme::body(theme::BODY))
                    .color(TEXT),
                )
                .extend(),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("Frame set {}", fmt::count(frame_sets)))
                        .font(theme::body(theme::CAPTION))
                        .color(TEXT_FAINT),
                )
                .extend(),
            );
        });
        ui.add_space(8.0);
        let speeds = [
            (0.25, "0.25×"),
            (0.5, "0.5×"),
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
        let markers = match &self.view.frame {
            Some(f) if calibrated => f.markers.len().to_string(),
            _ => "—".to_owned(),
        };
        let span = self.history.span_s(&self.view);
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
        figure(
            ui,
            "Frame sets/s",
            &rate,
            "Frame sets tracked per second of frame time, over the last 10 s",
        );
        figure(
            ui,
            "Latency",
            &p50,
            "Median time from a frame's exposure to its frame set closing here",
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
        if self.state.activity_open {
            self.read = self.seen;
        }
    }

    /// The newest toasts at the top of `area`, newest first.
    fn toasts(&self, ui: &Ui, area: Rect, ident: &Ident) {
        let now = Instant::now();
        // Right-aligned under the 3D view's buttons, clear of its banner on the left.
        let mut y = area.top() + 56.0;
        for (seq, t) in self.toasts.iter().rev().take(3) {
            let Some(e) = self.view.events.iter().find(|e| e.seq == *seq) else {
                continue;
            };
            let tone: Tone = e.tone.into();
            let age = now.duration_since(*t).as_secs_f32();
            let fade = ((TOAST.as_secs_f32() - age) / 0.6).clamp(0.0, 1.0);
            let galley = widgets::truncated(
                ui,
                &ident.rename(&e.text),
                theme::body(theme::BODY),
                TEXT,
                (area.width() * 0.5 - 40.0).clamp(160.0, 460.0),
            );
            let size = vec2(galley.size().x + 40.0, 34.0);
            let rect = Rect::from_min_size(pos2(area.right() - 10.0 - size.x, y), size);
            y += size.y + 6.0;
            let p = ui.painter();
            p.rect(
                rect,
                8.0,
                theme::alpha(theme::SURFACE, 0.97 * fade),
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

    /// The activity log, under its button at the top right.
    fn activity(&mut self, ctx: &egui::Context, ident: &Ident) {
        if !self.state.activity_open {
            return;
        }
        let screen = ctx.content_rect();
        let area = egui::Area::new(egui::Id::unique("activity log"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(screen.right() - 392.0, BAR_H + 6.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::SURFACE)
                    .stroke(Stroke::new(1.0, LINE))
                    .corner_radius(10.0)
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(352.0);
                        ui.label(
                            egui::RichText::new("Activity")
                                .font(theme::semibold(theme::TITLE))
                                .color(TEXT),
                        );
                        ui.add_space(6.0);
                        if self.view.events.is_empty() {
                            widgets::caption(ui, "No activity yet.");
                            return;
                        }
                        egui::ScrollArea::vertical()
                            .max_height((screen.height() - BAR_H - 80.0).max(120.0))
                            .show(ui, |ui| {
                                for e in self.view.events.iter().rev() {
                                    let tone: Tone = e.tone.into();
                                    ui.horizontal_top(|ui| {
                                        let (rect, _) =
                                            ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
                                        ui.painter().circle_filled(
                                            rect.center() - vec2(0.0, 1.0),
                                            3.0,
                                            tone.colour(),
                                        );
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            widgets::text(
                                                ui,
                                                ident.rename(&e.text),
                                                if tone == Tone::Error {
                                                    theme::ERROR
                                                } else {
                                                    TEXT
                                                },
                                            );
                                            ui.label(
                                                egui::RichText::new(session::ago(e.at))
                                                    .font(theme::body(theme::CAPTION))
                                                    .color(TEXT_FAINT),
                                            );
                                        });
                                    });
                                    ui.add_space(4.0);
                                }
                            });
                    });
            });
        // A click elsewhere closes it (its own button toggles it).
        let r = area.response;
        if ctx.input(|i| i.pointer.any_click())
            && !r.hovered()
            && ctx.pointer_interact_pos().is_none_or(|p| p.y > BAR_H)
            && !r.contains_pointer()
        {
            self.state.activity_open = false;
        }
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        let Some(c) = self.state.confirm.clone() else {
            return;
        };
        let (title, body, yes) = match &c {
            Confirm::Overwrite(p) => (
                "Replace the rig file?",
                if self
                    .view
                    .calib
                    .saved
                    .as_ref()
                    .is_some_and(|x| x.at.is_none() && x.path == *p)
                {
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
            Confirm::SolveAnyway(missing) => (
                "Solve before the session is ready?",
                format!(
                    "Not met yet:\n• {}\n\nThe solve may fail or give a poor calibration. \
                     Capture goes on while it solves.",
                    missing.join("\n• ")
                ),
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
                ui.set_width(440.0);
                ui.label(
                    egui::RichText::new(title)
                        .font(theme::semibold(16.0))
                        .color(TEXT),
                );
                ui.add_space(6.0);
                widgets::text(ui, body, TEXT_DIM);
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    // Cancel first in the Tab order; the answer on the right.
                    let w = ui.available_width();
                    let cancel_w = 80.0;
                    let yes_w = 130.0;
                    ui.add_space((w - cancel_w - yes_w - 8.0).max(0.0));
                    if widgets::button(ui, "Cancel", None, Kind::Secondary, true).clicked() {
                        answer = Some(false);
                    }
                    if widgets::button(ui, yes, None, Kind::Primary, true).clicked() {
                        answer = Some(true);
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
                    Confirm::Overwrite(p) => self.send(Command::Calib(CalibCommand::Save(p))),
                    Confirm::SolveAnyway(_) => self.send(Command::Calib(CalibCommand::Solve)),
                }
            }
            Some(false) => self.state.confirm = None,
            None => {}
        }
    }

    /// The 3D view over the camera panels, with a splitter between them. The cameras take
    /// only the height their panels fill; the 3D view the rest.
    fn middle(&mut self, ui: &mut Ui, ident: &Ident) {
        let area = ui.max_rect();
        ui.painter().rect_filled(area, 0.0, BG);
        let mut inner = area.shrink(10.0);
        if self.transport_below(ui.ctx()) {
            let strip = Rect::from_min_size(inner.min, vec2(inner.width(), 36.0));
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(strip)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| self.transport(ui),
            );
            inner.min.y = strip.bottom() + 8.0;
        }
        let handle_h = 10.0;
        let min_3d = MIN_REGION.min(inner.height() * 0.4);
        let min_cams = MIN_REGION.min(inner.height() * 0.4);
        let mut h3d = (inner.height() * self.state.split)
            .clamp(min_3d, (inner.height() - min_cams - handle_h).max(min_3d));
        let cams_h = inner.height() - h3d - handle_h;
        let wanted =
            cameras2d::wanted_height(ui, &self.view, ident, &self.state, inner.width(), cams_h);
        if wanted < cams_h {
            h3d += cams_h - wanted;
        }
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
            self.state.split = ((h3d + r.drag_delta().y) / inner.height()).clamp(0.1, 0.9);
        }
        if r.double_clicked() {
            self.state.split = SPLIT;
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

        let before = self.state.layers;
        ui.scope_builder(UiBuilder::new().max_rect(rcams), |ui| {
            cameras2d::show(ui, &self.view, ident, &mut self.state);
        });
        let now = self.state.layers;
        if (now.video, now.room_light) != (before.video, before.room_light) {
            self.send_video();
        }
        if now.leds != before.leds {
            self.send(Command::Leds(now.leds));
        }
        self.toasts(ui, area, ident);
    }
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// A count on the corner of a button.
fn count_badge(ui: &Ui, rect: Rect, n: usize) {
    let text = if n > 9 {
        "9+".to_owned()
    } else {
        n.to_string()
    };
    let c = rect.right_top() + vec2(-4.0, 4.0);
    let w = if n > 9 { 18.0 } else { 14.0 };
    let r = Rect::from_center_size(c, vec2(w, 14.0));
    ui.painter().rect_filled(r, 7.0, AMBER);
    ui.painter().text(
        r.center() - vec2(0.0, 0.5),
        Align2::CENTER_CENTER,
        text,
        theme::semibold(10.0),
        theme::ON_AMBER,
    );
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

/// One live figure in the top bar: its label over its value, both right-aligned.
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

/// A side panel's title.
fn panel_title(ui: &mut Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .font(theme::medium(theme::CAPTION))
            .color(TEXT_FAINT),
    );
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.installed {
            theme::install(&ctx);
            // Big screens get bigger type; narrow windows start with the side panels closed.
            let w = ctx.content_rect().width();
            if w >= 2200.0 {
                ctx.set_zoom_factor(1.3);
            }
            let w = w / ctx.zoom_factor();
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
        let side = |share: f32| (width * share).clamp(280.0, 440.0);
        let tx = self.commands.clone();
        let mut send = move |c| {
            if let Some(tx) = &tx {
                let _ = tx.send(c);
            }
        };
        if self.state.left_open {
            egui::Panel::left("session")
                .resizable(true)
                .default_size(side(0.21))
                .size_range(280.0..=560.0)
                .frame(
                    Frame::new()
                        .fill(BG)
                        .inner_margin(Margin::symmetric(10, 10)),
                )
                .show(ui, |ui| {
                    panel_title(ui, "Session");
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            session::show(ui, &self.view, &ident, &mut self.state, &mut send);
                        });
                });
        }
        if self.state.right_open {
            egui::Panel::right("health")
                .resizable(true)
                .default_size(side(0.22))
                .size_range(300.0..=560.0)
                .frame(
                    Frame::new()
                        .fill(BG)
                        .inner_margin(Margin::symmetric(10, 10)),
                )
                .show(ui, |ui| {
                    panel_title(ui, "Health");
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            health::show(
                                ui,
                                &self.view,
                                &ident,
                                &self.history,
                                &mut self.latency,
                                &mut send,
                            );
                        });
                });
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| self.middle(ui, &ident));
        self.activity(&ctx, &ident);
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
