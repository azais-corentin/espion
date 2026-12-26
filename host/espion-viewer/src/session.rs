//! The session panel: the calibration as four steps (capture the wand, solve, apply, save)
//! or, with a rig already in use, its summary; the refinement of the camera positions; the
//! simulation's faults; the ground truth's score.

use std::{path::PathBuf, time::SystemTime};

use eframe::egui::{self, DragValue, RichText, TextEdit, Ui, vec2};

use crate::{
    app::{Confirm, UiState},
    calib::CalibCommand,
    fmt,
    ident::Ident,
    recordings,
    theme::{self, AMBER, BODY, CAPTION, LINE, OK, RAISED, TEXT, TEXT_DIM, TEXT_FAINT, Tone},
    truth::{SimCommand, WandPhase},
    widgets::{self, Check, Icon, Kind},
    worker::{Command, Mode, View},
};

/// How many cameras a wand session needs.
const MIN_CAMERAS: usize = 2;

pub fn show(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    s: &mut UiState,
    send: &mut dyn FnMut(Command),
) {
    ui.spacing_mut().item_spacing.y = 10.0;
    // The wand recorded, its calibration comes before the next recording.
    let solve_first =
        view.calib.session && view.takes.as_ref().is_some_and(|t| t.running.is_none());
    if solve_first {
        calibration(ui, view, ident, s, send);
    }
    if let Some(t) = &view.takes {
        recordings::show(ui, view, t, !solve_first, send);
    }
    if !solve_first {
        calibration(ui, view, ident, s, send);
    }
    if !view.rig.cameras.is_empty() {
        refine(ui, view, send);
    }
    if let Some(t) = &view.truth
        && !t.boards.is_empty()
    {
        simulation(ui, view, ident, s, send);
    }
    if view.truth.is_some() {
        truth(ui, view, s, send);
    }
}

/// "12 s ago", "3 min ago".
pub fn ago(at: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(at)
        .map_or(0, |d| d.as_secs());
    if secs < 5 {
        "just now".to_owned()
    } else if secs < 60 {
        format!("{secs} s ago")
    } else if secs < 3600 {
        format!("{} min ago", secs / 60)
    } else {
        format!("{} h ago", secs / 3600)
    }
}

/// A step's number (or its check) and title; only the current step is lit.
fn step_header(ui: &mut Ui, n: usize, title: &str, done: bool, current: bool) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), egui::Sense::hover());
        let p = ui.painter();
        if done && !current {
            p.circle_filled(rect.center(), 11.0, theme::alpha(OK, 0.18));
            widgets::paint_icon(p, rect.shrink(6.0), Icon::Check, OK);
        } else {
            let (fill, fg) = if current {
                (AMBER, theme::ON_AMBER)
            } else {
                (RAISED, TEXT_FAINT)
            };
            p.circle_filled(rect.center(), 11.0, fill);
            p.text(
                rect.center() - vec2(0.0, 1.0),
                egui::Align2::CENTER_CENTER,
                n.to_string(),
                theme::semibold(12.0),
                fg,
            );
        }
        ui.label(
            RichText::new(title)
                .font(theme::medium(BODY))
                .color(if current || done { TEXT } else { TEXT_FAINT }),
        )
        .widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Label,
                true,
                format!(
                    "Step {n}: {title}{}",
                    if current {
                        " (current)"
                    } else if done {
                        " (done)"
                    } else {
                        ""
                    }
                ),
            )
        });
    });
}

/// The content under a step, indented past its number, never wider than the panel.
fn step_body(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let width = ui.available_width() - 30.0;
    ui.horizontal(|ui| {
        ui.add_space(30.0);
        ui.vertical(|ui| {
            ui.set_max_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            body(ui);
        });
    });
}

/// What is missing before the session is ready, in words.
fn missing(view: &View, ident: &Ident) -> Vec<String> {
    let Some(p) = &view.calib.progress else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if !p.covered {
        for c in p.cameras.iter().filter(|c| c.coverage < p.need_coverage) {
            out.push(format!(
                "{} is {} covered (needs {})",
                ident.name(c.mac),
                fmt::percent(c.coverage),
                fmt::percent(p.need_coverage)
            ));
        }
    }
    if !p.floor {
        out.push(format!(
            "The wand has not lain still on the floor for {:.1} s yet",
            p.need_still_s
        ));
    }
    out
}

fn calibration(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    s: &mut UiState,
    send: &mut dyn FnMut(Command),
) {
    let cal = &view.calib;
    let calibrated = !view.rig.cameras.is_empty();
    let (state, tone) = if cal.solving {
        ("Solving", Tone::Info)
    } else if cal.running {
        ("Capturing", Tone::Info)
    } else if cal.session {
        ("Capture paused", Tone::Neutral)
    } else if calibrated {
        ("Calibrated", Tone::Ok)
    } else {
        ("Uncalibrated", Tone::Warn)
    };
    widgets::card(
        ui,
        "Calibration",
        |ui| {
            widgets::pill(ui, state, tone);
        },
        |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let solution = cal.solution.as_ref();
            // A rig in use and no work under way: its summary.
            if calibrated && !cal.session && solution.is_none() {
                summary(ui, view, s, send);
                return;
            }
            let ready = cal.progress.as_ref().is_some_and(|p| p.ready());
            let solved = solution.is_some() && !cal.solving;
            let applied = solution.is_some_and(|x| x.applied);
            let saved = cal
                .saved
                .as_ref()
                .is_some_and(|x| x.current && x.at.is_some());
            let done = [ready || solved, solved, applied, saved];
            // Every step done: none is current.
            let current = done.iter().position(|d| !d).unwrap_or(done.len());

            step_header(ui, 1, "Capture the wand", done[0], current == 0);
            step_body(ui, |ui| capture(ui, view, ident, s, send));

            step_header(ui, 2, "Solve", done[1], current == 1);
            if cal.progress.is_some() || solution.is_some() {
                step_body(ui, |ui| solve(ui, view, ident, s, send));
            }

            step_header(ui, 3, "Apply to tracking", done[2], current == 2);
            if let Some(sol) = solution.filter(|_| !cal.solving) {
                step_body(ui, |ui| {
                    if sol.applied {
                        widgets::caption(ui, "Tracking uses this calibration.");
                    } else if sol.warnings.is_empty() {
                        widgets::caption(
                            ui,
                            "Tracking keeps its current calibration until you apply this one.",
                        );
                        if widgets::button(ui, "Apply calibration", None, Kind::Primary, true)
                            .clicked()
                        {
                            send(Command::Calib(CalibCommand::Apply));
                        }
                    } else {
                        widgets::text(
                            ui,
                            "The solve has warnings (above): tracking may be off with it.",
                            theme::WARN,
                        );
                        if widgets::button(ui, "Apply anyway", None, Kind::Secondary, true)
                            .clicked()
                        {
                            send(Command::Calib(CalibCommand::Apply));
                        }
                    }
                });
            }

            step_header(ui, 4, "Save the rig", done[3], current == 3);
            if calibrated {
                step_body(ui, |ui| save(ui, view, s, send));
            }
        },
    );
}

/// The rig in use, where it comes from, and what can be done with it.
fn summary(ui: &mut Ui, view: &View, s: &mut UiState, send: &mut dyn FnMut(Command)) {
    let cal = &view.calib;
    let n = view.rig.cameras.len();
    let text = match &cal.saved {
        Some(x) if x.at.is_none() => format!(
            "Tracking uses the rig loaded from {}{} ({n} cameras).",
            file_name(&x.path),
            if x.current { "" } else { ", changed since" }
        ),
        Some(x) => format!(
            "Tracking uses the rig saved to {}{} ({n} cameras).",
            file_name(&x.path),
            if x.current { "" } else { ", changed since" }
        ),
        None => format!("Tracking uses a rig of {n} cameras, not saved yet."),
    };
    widgets::text(ui, text, TEXT);
    let enough = view.boards.len() >= MIN_CAMERAS;
    if view.takes.is_none() {
        let b = widgets::button(
            ui,
            "Start a new wand session",
            Some(Icon::Play),
            Kind::Secondary,
            enough && !cal.solving,
        );
        let b = if enough {
            b.on_hover_text(
                "Calibrates the rig again from scratch; tracking keeps this rig meanwhile",
            )
        } else {
            b.on_hover_text(start_blocked(view))
        };
        if b.clicked() {
            send(Command::Calib(CalibCommand::Start));
        }
    }
    widgets::hairline(ui);
    save(ui, view, s, send);
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Why a wand session cannot start.
fn start_blocked(view: &View) -> String {
    let n = view.boards.len();
    match view.mode {
        Mode::Replay { paused, .. } if n == 0 && paused => {
            "Play the replay first: no camera has sent frames yet".to_owned()
        }
        _ => format!("Needs at least {MIN_CAMERAS} cameras sending frames ({n} now)"),
    }
}

fn capture(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    s: &mut UiState,
    send: &mut dyn FnMut(Command),
) {
    let _ = s;
    let cal = &view.calib;
    let simulated = view.truth.as_ref().is_some_and(|t| !t.boards.is_empty());
    let Some(p) = &cal.progress else {
        widgets::text(
            ui,
            "Wave the wand through the whole room so each camera sees it everywhere in its \
             image, then lay it on the floor, the foot of its handle down, and leave it still.",
            TEXT_DIM,
        );
        if simulated {
            widgets::caption(
                ui,
                "In the simulation the wand is waved and laid down for you.",
            );
        }
        if view.takes.is_some() {
            widgets::caption(ui, "Starts with the recording “Wand calibration” above.");
            return;
        }
        let enough = view.boards.len() >= MIN_CAMERAS;
        let r = widgets::button(
            ui,
            "Start wand session",
            Some(Icon::Play),
            Kind::Primary,
            enough && !cal.solving,
        );
        let r = if enough {
            r.on_hover_text("Starts collecting the wand's frames from every camera")
        } else {
            r.on_hover_text(start_blocked(view))
        };
        if r.clicked() {
            send(Command::Calib(CalibCommand::Start));
        }
        if matches!(view.mode, Mode::Replay { .. }) {
            widgets::caption(ui, "Calibrates from the recording's frames.");
        }
        return;
    };
    let need = p.need_coverage;
    // The requirements, each with how far along it is under it.
    let worst = p
        .cameras
        .iter()
        .filter(|c| c.coverage < need)
        .min_by(|a, b| a.coverage.total_cmp(&b.coverage));
    widgets::check_row(
        ui,
        if p.covered {
            Check::Done
        } else {
            Check::Pending
        },
        &format!("Each camera {} covered", fmt::percent(need)),
        "",
    );
    if let Some(c) = worst.filter(|_| !p.covered) {
        requirement_detail(
            ui,
            &format!(
                "Lowest: {} at {}",
                ident.name(c.mac),
                fmt::percent(c.coverage)
            ),
        );
    }
    let stillest = p.cameras.iter().map(|c| c.still_s).fold(0.0_f64, f64::max);
    widgets::check_row(
        ui,
        if p.floor { Check::Done } else { Check::Pending },
        &format!("Wand still on the floor {:.1} s", p.need_still_s),
        "",
    );
    if !p.floor {
        requirement_detail(
            ui,
            &format!(
                "Still for {:.1} of {:.1} s",
                stillest.min(p.need_still_s),
                p.need_still_s
            ),
        );
    }
    // Each camera's coverage.
    ui.add_space(2.0);
    let mut cams: Vec<_> = p.cameras.iter().collect();
    cams.sort_by_key(|c| ident.number(c.mac));
    for c in cams {
        ui.horizontal(|ui| {
            let name = ident.name(c.mac);
            widgets::badge(ui, ident.number(c.mac), ident.colour(c.mac), &name);
            let w = (ui.available_width() - 52.0).max(40.0);
            let colour = if c.coverage >= need {
                OK
            } else {
                theme::COVERAGE
            };
            widgets::meter(ui, w, c.coverage as f32, Some(need as f32), colour).on_hover_text(
                format!(
                    "{}: the wand was found in {} of {} frames; {} of its image covered \
                     (needs {}); still for {:.1} s",
                    ident.long_name(c.mac),
                    fmt::count(c.stats.found),
                    fmt::count(c.stats.frames),
                    fmt::percent(c.coverage),
                    fmt::percent(need),
                    c.still_s,
                ),
            );
            ui.label(
                RichText::new(fmt::percent(c.coverage))
                    .font(theme::body(CAPTION))
                    .color(TEXT_DIM),
            )
            .widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Label,
                    true,
                    format!("{name} coverage {}", fmt::percent(c.coverage)),
                )
            });
        });
    }
    widgets::caption(
        ui,
        format!(
            "{} frames with the wand in two cameras or more",
            fmt::count(p.frames as u64)
        ),
    );
    if cal.running {
        if widgets::button(
            ui,
            "Pause capture",
            Some(Icon::Pause),
            Kind::Secondary,
            true,
        )
        .on_hover_text("Stops collecting frames; the frames so far are kept")
        .clicked()
        {
            send(Command::Calib(CalibCommand::Stop));
        }
    } else if widgets::button(
        ui,
        "Resume capture",
        Some(Icon::Play),
        Kind::Secondary,
        !cal.solving,
    )
    .on_hover_text("Collects the wand's frames again, adding to those so far")
    .clicked()
    {
        send(Command::Calib(CalibCommand::Start));
    }
    if let Some(w) = view.truth.as_ref().and_then(|t| t.wand) {
        simulated_wand(ui, w, send);
    }
}

/// A line under a checklist row: how far along it is.
fn requirement_detail(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add_space(24.0);
        widgets::caption(ui, text);
    });
}

/// The simulated wand's phase and its restart, set apart from the real controls.
fn simulated_wand(ui: &mut Ui, w: WandPhase, send: &mut dyn FnMut(Command)) {
    widgets::hairline(ui);
    let text = match w {
        WandPhase::Waving { left_s } => format!("Simulated wand: waving, {left_s:.0} s left"),
        WandPhase::Laying { left_s } => {
            format!("Simulated wand: being laid down, {left_s:.0} s left")
        }
        WandPhase::Resting => "Simulated wand: lying still on the floor".to_owned(),
    };
    widgets::caption(ui, text);
    if widgets::button(
        ui,
        "Wave the wand again",
        Some(Icon::Restart),
        Kind::Quiet,
        true,
    )
    .on_hover_text("The simulated wand is waved through the room again, then laid down")
    .clicked()
    {
        send(Command::Sim(SimCommand::RestartWand));
    }
}

fn solve(ui: &mut Ui, view: &View, ident: &Ident, s: &mut UiState, send: &mut dyn FnMut(Command)) {
    let cal = &view.calib;
    if cal.solving {
        ui.horizontal(|ui| {
            widgets::spinner(ui, 16.0, AMBER);
            let secs = cal.solve_started.map_or(0, |t| t.elapsed().as_secs());
            ui.label(RichText::new(format!("Solving… {secs} s")).color(TEXT));
            if widgets::button(ui, "Cancel", None, Kind::Quiet, true)
                .on_hover_text("Abandons this solve; the session keeps its frames")
                .clicked()
            {
                send(Command::Calib(CalibCommand::CancelSolve));
            }
        });
        if cal.running {
            widgets::caption(ui, "Capture goes on while it solves.");
        }
        return;
    }
    if let Some(sol) = &cal.solution {
        results(ui, ident, sol);
    }
    let Some(p) = &cal.progress else {
        return;
    };
    let ready = p.ready();
    let again = cal.solution.is_some();
    ui.horizontal_wrapped(|ui| {
        let r = widgets::button(
            ui,
            if again { "Solve again" } else { "Solve" },
            None,
            if again {
                Kind::Secondary
            } else {
                Kind::Primary
            },
            ready,
        );
        let r = if ready {
            r.on_hover_text("Computes every camera's lens and position from the wand's frames")
        } else {
            r.on_hover_text(format!(
                "Ready once step 1's requirements are met: {}",
                missing(view, ident).join("; ")
            ))
        };
        if r.clicked() {
            send(Command::Calib(CalibCommand::Solve));
        }
        if !ready
            && p.frames > 0
            && widgets::button(ui, "Solve anyway…", None, Kind::Quiet, true)
                .on_hover_text("Solves with what there is; asks first")
                .clicked()
        {
            s.confirm = Some(Confirm::SolveAnyway(missing(view, ident)));
        }
    });
}

fn results(ui: &mut Ui, ident: &Ident, sol: &crate::calib::SolutionView) {
    let tone = if sol.rms_px <= 0.3 {
        Tone::Ok
    } else {
        Tone::Warn
    };
    widgets::kv(
        ui,
        "Solution",
        "Reprojection error",
        &fmt::px(sol.rms_px),
        Some(tone),
        "Root mean square distance between the wand's blobs and where the solved cameras put \
         them",
    );
    widgets::kv(
        ui,
        "Solution",
        "Frames used",
        &format!(
            "{} of {}",
            fmt::count(sol.selected as u64),
            fmt::count(sol.frames as u64)
        ),
        None,
        "Frames the solve picked from those with the wand in two cameras or more",
    );
    widgets::kv(
        ui,
        "Solution",
        "Outlier views left out",
        &fmt::count(sol.outliers as u64),
        None,
        "Single camera views of the wand that disagreed with the rest and were left out",
    );
    widgets::caption(ui, "Each camera's reprojection error");
    // Each chip is one widget: a nested layout would not wrap and would widen the panel.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(10.0, 4.0);
        let mut cams: Vec<_> = sol.cameras.iter().collect();
        cams.sort_by_key(|(m, _)| ident.number(*m));
        for (mac, rms) in cams {
            let name = ident.name(*mac);
            let colour = if *rms <= 0.3 { OK } else { theme::WARN };
            let galley = ui
                .painter()
                .layout_no_wrap(fmt::px(*rms), theme::body(CAPTION), colour);
            let (rect, r) =
                ui.allocate_exact_size(vec2(24.0 + galley.size().x, 18.0), egui::Sense::hover());
            let p = ui.painter();
            widgets::paint_badge(
                p,
                egui::Rect::from_min_size(rect.min, vec2(20.0, 18.0)),
                ident.number(*mac),
                ident.colour(*mac),
            );
            p.galley(
                egui::pos2(rect.left() + 24.0, rect.center().y - galley.size().y / 2.0),
                galley,
                colour,
            );
            r.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Label,
                    true,
                    format!("{name} solve error {}", fmt::px(*rms)),
                )
            });
            r.on_hover_text(format!("{name}: its reprojection error in the solve"));
        }
    });
    let world = widgets::caption(ui, "Floor and axes");
    let _ = world.on_hover_text(
        "Where the room's floor and axes come from: the wand lying still on the floor sets \
         the origin and the floor",
    );
    widgets::text(ui, ident.rename(&sol.world), TEXT);
    for w in &sol.warnings {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), egui::Sense::hover());
            widgets::paint_icon(ui.painter(), rect, Icon::Warn, theme::WARN);
            widgets::text(ui, ident.rename(w), theme::WARN);
        });
    }
}

fn save(ui: &mut Ui, view: &View, s: &mut UiState, send: &mut dyn FnMut(Command)) {
    let cal = &view.calib;
    let calibrated = !view.rig.cameras.is_empty();
    let label = widgets::caption(ui, "Save to");
    let path = PathBuf::from(s.rig_path.trim());
    let path = std::path::absolute(&path).unwrap_or(path);
    let problem = if s.rig_path.trim().is_empty() {
        Some("Enter a file name".to_owned())
    } else if path.is_dir() {
        Some(format!(
            "{} is a folder: add a file name, e.g. {}",
            path.display(),
            path.join("rig.toml").display()
        ))
    } else if path
        .parent()
        .is_some_and(|d| !d.as_os_str().is_empty() && !d.is_dir())
    {
        Some(format!(
            "The folder {} does not exist",
            path.parent()
                .map_or(String::new(), |d| d.display().to_string())
        ))
    } else {
        None
    };
    let edit = ui
        .add(
            TextEdit::singleline(&mut s.rig_path)
                .font(theme::mono(12.0))
                .desired_width(ui.available_width())
                .margin(vec2(8.0, 6.0)),
        )
        .labelled_by(label.id);
    let ring = if problem.is_some() {
        Some(theme::WARN)
    } else if widgets::focused(ui, &edit) {
        Some(AMBER)
    } else {
        None
    };
    if let Some(c) = ring {
        ui.painter().rect_stroke(
            edit.rect.expand(1.0),
            6.0,
            egui::Stroke::new(1.5, c),
            egui::StrokeKind::Outside,
        );
    }
    if let Some(p) = &problem {
        widgets::text(ui, p.clone(), theme::WARN);
    }
    // Nothing to write: the rig in use is the one in that very file.
    let unchanged = cal.saved.as_ref().filter(|x| x.current && x.path == path);
    let can = calibrated && problem.is_none() && unchanged.is_none();
    ui.horizontal_wrapped(|ui| {
        let r = widgets::button(ui, "Save rig", None, Kind::Secondary, can);
        let r = if !calibrated {
            r.on_hover_text("Nothing to save before the rig is calibrated")
        } else if let Some(x) = unchanged {
            r.on_hover_text(if x.at.is_none() {
                "Nothing changed since this file was loaded"
            } else {
                "Nothing changed since this file was saved"
            })
        } else if let Some(p) = &problem {
            r.on_hover_text(p.clone())
        } else {
            r.on_hover_text("Writes the calibration tracking uses now")
        };
        if r.clicked() {
            if path.exists() {
                s.confirm = Some(Confirm::Overwrite(path.clone()));
            } else {
                send(Command::Calib(CalibCommand::Save(path.clone())));
            }
        }
        if let Some(x) = &cal.saved {
            let text = match x.at {
                Some(at) if x.current => format!("Saved {}", ago(at)),
                Some(_) => "Changed since the last save".to_owned(),
                None if x.current => "As loaded".to_owned(),
                None => "Changed since it was loaded".to_owned(),
            };
            widgets::caption(ui, text).on_hover_text(x.path.display().to_string());
        }
    });
    if let Some(e) = &cal.save_error {
        widgets::text(ui, format!("Not saved: {e}"), theme::ERROR);
    }
}

fn refine(ui: &mut Ui, view: &View, send: &mut dyn FnMut(Command)) {
    widgets::card(
        ui,
        "Refine camera positions",
        |_| {},
        |ui| {
            widgets::text(
                ui,
                "Adjusts the cameras' positions to the markers tracked since the calibration, \
                 after a camera was bumped or drifted. Move markers through the whole room \
                 first.",
                TEXT_DIM,
            );
            let Some(r) = view.calib.refine else {
                return;
            };
            let enough = r.places >= r.needed;
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 96.0).max(40.0);
                let frac = r.places as f32 / r.needed.max(1) as f32;
                widgets::meter(ui, w, frac, None, if enough { OK } else { theme::COVERAGE });
                ui.label(
                    RichText::new(if enough {
                        "Ready".to_owned()
                    } else {
                        format!("{} of {} places", r.places, r.needed)
                    })
                    .font(theme::body(CAPTION))
                    .color(TEXT_DIM),
                )
                .on_hover_text(format!(
                    "Distinct places markers have been seen at: {} so far, {} needed",
                    fmt::count(r.places as u64),
                    r.needed
                ));
            });
            let b = widgets::button(ui, "Refine camera positions", None, Kind::Secondary, enough);
            let b = if enough {
                b.on_hover_text(
                    "Refines now; keeps the rig unless the result is better on held-back markers",
                )
            } else {
                b.on_hover_text(format!(
                    "Needs markers at {} distinct places ({} so far): move them through the room",
                    r.needed, r.places
                ))
            };
            if b.clicked() {
                send(Command::Calib(CalibCommand::Refine));
            }
            if !enough && view.truth.as_ref().is_some_and(|t| t.wand.is_some()) {
                widgets::caption(
                    ui,
                    "In this simulation only the wand is in the room: wave it again to move \
                     markers through the room.",
                );
                if widgets::button(
                    ui,
                    "Wave the wand again",
                    Some(Icon::Restart),
                    Kind::Quiet,
                    true,
                )
                .clicked()
                {
                    send(Command::Sim(SimCommand::RestartWand));
                }
            }
        },
    );
}

fn simulation(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    s: &mut UiState,
    send: &mut dyn FnMut(Command),
) {
    let Some(t) = &view.truth else {
        return;
    };
    widgets::card(
        ui,
        "Simulation",
        |ui| {
            widgets::pill(ui, "Faults", Tone::Neutral);
        },
        |ui| {
            ui.label(
                RichText::new("Bump a camera")
                    .font(theme::medium(BODY))
                    .color(TEXT),
            );
            widgets::caption(ui, "Knocks it by 1° and 5 mm, as a hand or a door would.");
            ui.horizontal_wrapped(|ui| {
                let mut order: Vec<(usize, espion_calib::Mac)> =
                    t.boards.iter().copied().enumerate().collect();
                order.sort_by_key(|(_, m)| ident.number(*m));
                for (i, mac) in order {
                    let bumped = t.bumped.contains(&mac);
                    if bump_chip(ui, ident, mac, bumped).clicked() {
                        send(Command::Sim(SimCommand::Bump(i)));
                    }
                }
            });
            if widgets::button(
                ui,
                "Put the cameras back",
                Some(Icon::Restart),
                Kind::Secondary,
                !t.bumped.is_empty(),
            )
            .on_hover_text(if t.bumped.is_empty() {
                "No camera has been moved"
            } else {
                "Every bumped camera goes back to where it was. Its knock stays flagged until \
                 you clear it in its health details."
            })
            .clicked()
            {
                send(Command::Sim(SimCommand::ResetBumps));
            }
            widgets::hairline(ui);
            ui.label(
                RichText::new("Reference clock failover")
                    .font(theme::medium(BODY))
                    .color(TEXT),
            );
            widgets::caption(
                ui,
                "The camera whose clock the others follow goes silent; another takes over.",
            );
            if let Some(left) = t.outage_left_s {
                ui.horizontal(|ui| {
                    widgets::spinner(ui, 14.0, theme::WARN);
                    widgets::text(
                        ui,
                        format!("Reference clock down, {left:.1} s left"),
                        theme::WARN,
                    );
                });
            } else {
                ui.horizontal(|ui| {
                    let label = widgets::caption(ui, "Outage (s)");
                    ui.add(
                        DragValue::new(&mut s.outage_s)
                            .range(0.5..=60.0)
                            .speed(0.1)
                            .max_decimals(1),
                    )
                    .labelled_by(label.id)
                    .on_hover_text("How long the reference clock is down: 0.5 to 60 s");
                    if widgets::button(ui, "Fail the reference clock", None, Kind::Danger, true)
                        .clicked()
                    {
                        send(Command::Sim(SimCommand::Failover(s.outage_s)));
                    }
                });
            }
        },
    );
}

/// A camera's bump button: its badge and name; marked when it is bumped.
fn bump_chip(ui: &mut Ui, ident: &Ident, mac: espion_calib::Mac, bumped: bool) -> egui::Response {
    let name = ident.name(mac);
    let size = vec2(76.0, 28.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    r.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!("Bump {name}{}", if bumped { " (moved)" } else { "" }),
        )
    });
    widgets::settle(ui, &r);
    let p = ui.painter();
    let hot = r.hovered() || widgets::focused(ui, &r);
    p.rect(
        rect,
        6.0,
        if hot {
            theme::mix(RAISED, TEXT, 0.07)
        } else {
            RAISED
        },
        egui::Stroke::new(1.0, if bumped { theme::ERROR } else { LINE }),
        egui::StrokeKind::Inside,
    );
    widgets::paint_badge(
        p,
        egui::Rect::from_min_size(rect.left_center() + vec2(8.0, -9.0), vec2(20.0, 18.0)),
        ident.number(mac),
        ident.colour(mac),
    );
    p.text(
        rect.left_center() + vec2(34.0, 0.0),
        egui::Align2::LEFT_CENTER,
        if bumped { "Again" } else { "Bump" },
        theme::medium(CAPTION),
        if bumped { theme::ERROR } else { TEXT },
    );
    if widgets::focused(ui, &r) {
        p.rect_stroke(
            rect.expand(2.0),
            8.0,
            egui::Stroke::new(2.0, AMBER),
            egui::StrokeKind::Outside,
        );
    }
    r.on_hover_text(format!(
        "{}{}",
        ident.long_name(mac),
        if bumped {
            ": moved by a bump; click to knock it again"
        } else {
            ""
        }
    ))
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn truth(ui: &mut Ui, view: &View, s: &mut UiState, send: &mut dyn FnMut(Command)) {
    let Some(t) = &view.truth else {
        return;
    };
    widgets::card(
        ui,
        "Ground truth",
        |_| {},
        |ui| {
            widgets::toggle(ui, &mut s.layers.truth, "Show true positions in 3D");
            let Some(sc) = &t.score else {
                widgets::caption(
                    ui,
                    if t.k.is_none() {
                        "Waiting for the first frame."
                    } else {
                        "Tracking is scored against the truth once the rig is calibrated."
                    },
                );
                return;
            };
            let w = (ui.available_width() - 8.0) / 2.0;
            let scored = sc.matched > 0;
            let misses = sc.misses as f64 / sc.visible.max(1) as f64;
            let dash = "—".to_owned();
            ui.horizontal(|ui| {
                widgets::stat(
                    ui,
                    w,
                    "Position error",
                    &if scored {
                        format!("{:.2}", sc.rms_mm)
                    } else {
                        dash.clone()
                    },
                    if scored { "mm" } else { "" },
                    scored.then_some(if sc.rms_mm < 2.0 {
                        Tone::Ok
                    } else {
                        Tone::Warn
                    }),
                    "Root mean square distance between tracked markers and their true positions",
                );
                widgets::stat(
                    ui,
                    w,
                    "Missed",
                    &if sc.visible > 0 {
                        fmt::percent(misses)
                    } else {
                        dash.clone()
                    },
                    "",
                    (sc.visible > 0).then_some(if misses < 0.02 { Tone::Ok } else { Tone::Warn }),
                    &format!(
                        "{} of {} visible true markers had no tracked marker",
                        fmt::count(sc.misses),
                        fmt::count(sc.visible)
                    ),
                );
            });
            ui.horizontal(|ui| {
                widgets::stat(
                    ui,
                    w,
                    "Ghosts",
                    &fmt::count(sc.ghosts),
                    "",
                    Some(if sc.ghosts == 0 { Tone::Ok } else { Tone::Warn }),
                    "Tracked markers with no true marker near them",
                );
                widgets::stat(
                    ui,
                    w,
                    "ID switches",
                    &fmt::count(sc.id_switches),
                    "",
                    Some(if sc.id_switches == 0 {
                        Tone::Ok
                    } else {
                        Tone::Warn
                    }),
                    "Times a true marker's tracked ID changed",
                );
            });
            ui.horizontal(|ui| {
                widgets::caption(
                    ui,
                    format!(
                        "Over {} frames, {} markers matched",
                        fmt::count(sc.frames),
                        fmt::count(sc.matched)
                    ),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::button(ui, "Reset score", None, Kind::Quiet, true)
                        .on_hover_text("Scores from now on, leaving out what happened before")
                        .clicked()
                    {
                        send(Command::ResetScore);
                    }
                });
            });
            let floor = t.frame == "floor wand";
            widgets::caption(
                ui,
                if floor {
                    "True positions use the rig's axes, set from the floor wand."
                } else {
                    "True positions use the room's axes, as the rig does."
                },
            )
            .on_hover_text(
                "The truth is drawn in the same axes as the rig's calibration, so true and \
                 tracked positions can be compared",
            );
        },
    );
}
