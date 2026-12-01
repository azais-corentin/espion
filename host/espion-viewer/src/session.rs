//! The session panel: the calibration as four steps (capture the wand, solve, apply, save),
//! the upkeep's refinement, the simulation's faults, the ground truth's score and the
//! activity so far.

use std::path::PathBuf;

use eframe::egui::{self, DragValue, RichText, TextEdit, Ui, vec2};

use crate::{
    app::{Confirm, UiState},
    calib::CalibCommand,
    fmt,
    ident::Ident,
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
    calibration(ui, view, ident, s, send);
    if !view.rig.cameras.is_empty() {
        upkeep(ui, view, send);
    }
    if let Some(t) = &view.truth
        && !t.boards.is_empty()
    {
        simulation(ui, view, ident, s, send);
    }
    if view.truth.is_some() {
        truth(ui, view, s, send);
    }
    activity(ui, view);
}

/// A step's number and title, its state on the right.
fn step_header(ui: &mut Ui, n: usize, title: &str, state: Check, active: bool) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), egui::Sense::hover());
        let p = ui.painter();
        match state {
            Check::Done => {
                p.circle_filled(rect.center(), 11.0, theme::alpha(OK, 0.18));
                widgets::paint_icon(p, rect.shrink(6.0), Icon::Check, OK);
            }
            _ => {
                let (fill, fg) = if active {
                    (AMBER, theme::ON_AMBER)
                } else {
                    (RAISED, TEXT_FAINT)
                };
                p.circle_filled(rect.center(), 11.0, fill);
                p.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    n.to_string(),
                    theme::semibold(12.0),
                    fg,
                );
            }
        }
        ui.label(RichText::new(title).font(theme::medium(BODY)).color(
            if active || state == Check::Done {
                TEXT
            } else {
                TEXT_FAINT
            },
        ));
    });
}

/// The content under a step, indented past its number.
fn step_body(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(30.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            body(ui);
        });
    });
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
            let answering = view.boards.len();
            let solved = cal.solution.is_some();
            let applied = cal.solution.as_ref().is_some_and(|x| x.applied);
            let ready = cal.progress.as_ref().is_some_and(|p| p.ready());

            // 1. Capture.
            let captured = solved || (calibrated && !cal.session);
            step_header(
                ui,
                1,
                "Capture the wand",
                if captured && !cal.session {
                    Check::Done
                } else {
                    Check::Pending
                },
                !captured || cal.session,
            );
            step_body(ui, |ui| capture(ui, view, ident, s, answering, send));

            // 2. Solve.
            step_header(
                ui,
                2,
                "Solve",
                if solved && !cal.solving {
                    Check::Done
                } else {
                    Check::Pending
                },
                cal.solving || (ready && !solved),
            );
            if cal.solving || solved {
                step_body(ui, |ui| solve(ui, view, ident, send));
            }

            // 3. Apply.
            step_header(
                ui,
                3,
                "Apply to tracking",
                if applied { Check::Done } else { Check::Pending },
                solved && !applied,
            );
            if solved {
                step_body(ui, |ui| {
                    if applied {
                        widgets::caption(ui, "Tracking uses this calibration.");
                    } else {
                        widgets::caption(
                            ui,
                            "Tracking keeps its current calibration until you apply this one.",
                        );
                        if widgets::button(
                            ui,
                            "Apply calibration",
                            None,
                            Kind::Primary,
                            !cal.solving,
                        )
                        .clicked()
                        {
                            send(Command::Calib(CalibCommand::Apply));
                        }
                    }
                });
            }

            // 4. Save.
            step_header(
                ui,
                4,
                "Save the rig",
                Check::Pending,
                calibrated && (applied || !solved),
            );
            step_body(ui, |ui| save(ui, view, s, send));
        },
    );
}

fn capture(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    s: &mut UiState,
    answering: usize,
    send: &mut dyn FnMut(Command),
) {
    let cal = &view.calib;
    let simulated = view.truth.as_ref().is_some_and(|t| !t.boards.is_empty());
    let Some(p) = &cal.progress else {
        widgets::text(
            ui,
            "Wave the wand through the whole room so each camera sees it everywhere in its \
             image, then lay it flat on the floor and leave it still.",
            TEXT_DIM,
        );
        if simulated {
            widgets::caption(
                ui,
                "In the simulation the wand is waved and laid down for you.",
            );
        }
        let enough = answering >= MIN_CAMERAS;
        let r = widgets::button(
            ui,
            if view.rig.cameras.is_empty() {
                "Start wand session"
            } else {
                "Start a new wand session"
            },
            Some(Icon::Play),
            if view.rig.cameras.is_empty() {
                Kind::Primary
            } else {
                Kind::Secondary
            },
            enough && !cal.solving,
        );
        let r = if enough {
            r.on_hover_text("Starts collecting the wand's frames from every camera")
        } else {
            r.on_hover_text(format!(
                "Needs at least {MIN_CAMERAS} cameras sending frames ({answering} now)"
            ))
        };
        if r.clicked() {
            send(Command::Calib(CalibCommand::Start));
        }
        if matches!(view.mode, Mode::Replay { .. }) {
            widgets::caption(ui, "Calibrating from the recording's frames.");
        }
        return;
    };
    let need = p.need_coverage;
    // The checklist.
    let worst = p
        .cameras
        .iter()
        .min_by(|a, b| a.coverage.total_cmp(&b.coverage));
    widgets::check_row(
        ui,
        if p.covered {
            Check::Done
        } else {
            Check::Pending
        },
        &format!("Each camera {} covered", fmt::percent(need)),
        &worst.map_or(String::new(), |c| {
            if p.covered {
                String::new()
            } else {
                format!("{} at {}", ident.name(c.mac), fmt::percent(c.coverage))
            }
        }),
    );
    let stillest = p.cameras.iter().map(|c| c.still_s).fold(0.0_f64, f64::max);
    widgets::check_row(
        ui,
        if p.floor { Check::Done } else { Check::Pending },
        &format!("Wand still on the floor {:.1} s", p.need_still_s),
        &if p.floor {
            String::new()
        } else {
            format!(
                "{:.1} / {:.1} s",
                stillest.min(p.need_still_s),
                p.need_still_s
            )
        },
    );
    // Each camera's coverage.
    ui.add_space(2.0);
    let mut cams: Vec<_> = p.cameras.iter().collect();
    cams.sort_by_key(|c| ident.number(c.mac));
    for c in cams {
        ui.horizontal(|ui| {
            let name = ident.name(c.mac);
            widgets::badge(ui, ident.number(c.mac), ident.colour(c.mac), &name);
            let w = (ui.available_width() - 48.0).max(40.0);
            let colour = if c.coverage >= need { OK } else { theme::COVERAGE };
            widgets::meter(ui, w, c.coverage as f32, Some(need as f32), colour).on_hover_text(
                format!(
                    "{}: the wand was found in {} of {} frames, its image {} covered (needs {}); still for {:.1} s{}",
                    ident.long_name(c.mac),
                    fmt::count(c.stats.found),
                    fmt::count(c.stats.frames),
                    fmt::percent(c.coverage),
                    fmt::percent(need),
                    c.still_s,
                    c.rms_px.map_or(String::new(), |r| format!("; {} since the solve", fmt::px(r)))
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
    if let Some(w) = view.truth.as_ref().and_then(|t| t.wand) {
        ui.horizontal(|ui| {
            let text = match w {
                WandPhase::Waving { left_s } => {
                    format!("Simulated wand: waving, {left_s:.0} s left")
                }
                WandPhase::Laying { left_s } => {
                    format!("Simulated wand: being laid down, {left_s:.0} s left")
                }
                WandPhase::Resting => "Simulated wand: lying still on the floor".to_owned(),
            };
            widgets::caption(ui, text);
        });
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
    ui.horizontal_wrapped(|ui| {
        let ready = p.ready();
        let again = cal.solution.is_some();
        if widgets::button(
            ui,
            if again { "Solve again" } else { "Solve" },
            None,
            if again {
                Kind::Secondary
            } else {
                Kind::Primary
            },
            ready && !cal.solving,
        )
        .on_hover_text(if ready {
            "Computes every camera's lens and pose from the wand's frames"
        } else {
            "Ready once both requirements above are met"
        })
        .clicked()
        {
            send(Command::Calib(CalibCommand::Solve));
        }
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
        .clicked()
        {
            send(Command::Calib(CalibCommand::Start));
        }
        if !ready
            && p.frames > 0
            && !cal.solving
            && widgets::button(ui, "Solve anyway…", None, Kind::Quiet, true)
                .on_hover_text("Solves with what there is; asks first")
                .clicked()
        {
            s.confirm = Some(Confirm::SolveAnyway);
        }
    });
}

fn solve(ui: &mut Ui, view: &View, ident: &Ident, send: &mut dyn FnMut(Command)) {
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
    }
    let Some(sol) = &cal.solution else {
        return;
    };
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
        "Root mean square distance between the wand's blobs and where the solved cameras put them",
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
        "Views dropped",
        &fmt::count(sol.outliers as u64),
        None,
        "Single camera views of the wand left out as outliers",
    );
    widgets::caption(ui, "Each camera's error");
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(10.0, 4.0);
        let mut cams: Vec<_> = sol.cameras.iter().collect();
        cams.sort_by_key(|(m, _)| ident.number(*m));
        for (mac, rms) in cams {
            let name = ident.name(*mac);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                widgets::badge(ui, ident.number(*mac), ident.colour(*mac), &name);
                let r = ui.label(
                    RichText::new(fmt::px(*rms))
                        .font(theme::body(CAPTION))
                        .color(if *rms <= 0.3 { OK } else { theme::WARN }),
                );
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Label,
                        true,
                        format!("{name} solve error {}", fmt::px(*rms)),
                    )
                });
                r.on_hover_text("This camera's reprojection error in the solve");
            });
        }
    });
    widgets::caption(ui, "World frame");
    widgets::text(ui, sol.world.clone(), TEXT);
    for w in &sol.warnings {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), egui::Sense::hover());
            widgets::paint_icon(ui.painter(), rect, Icon::Warn, theme::WARN);
            widgets::text(ui, w.clone(), theme::WARN);
        });
    }
}

fn save(ui: &mut Ui, view: &View, s: &mut UiState, send: &mut dyn FnMut(Command)) {
    let calibrated = !view.rig.cameras.is_empty();
    if let Some(l) = &s.loaded {
        widgets::caption(ui, format!("Started with {}", l.display()));
    }
    let label = widgets::caption(ui, "Save to");
    let edit = ui
        .add(
            TextEdit::singleline(&mut s.rig_path)
                .font(theme::mono(12.0))
                .desired_width(ui.available_width())
                .margin(vec2(8.0, 6.0)),
        )
        .labelled_by(label.id);
    if edit.has_focus() {
        ui.painter().rect_stroke(
            edit.rect.expand(1.0),
            6.0,
            egui::Stroke::new(1.5, AMBER),
            egui::StrokeKind::Outside,
        );
    }
    let path = PathBuf::from(s.rig_path.trim());
    let path = std::path::absolute(&path).unwrap_or(path);
    let folder_ok = path
        .parent()
        .is_none_or(|d| d.as_os_str().is_empty() || d.is_dir());
    if !s.rig_path.trim().is_empty() && !folder_ok {
        widgets::text(
            ui,
            format!(
                "The folder {} does not exist",
                path.parent()
                    .map_or(String::new(), |d| d.display().to_string())
            ),
            theme::WARN,
        );
    }
    let can = calibrated && !s.rig_path.trim().is_empty() && folder_ok;
    let r = widgets::button(ui, "Save rig", None, Kind::Secondary, can);
    let r = if calibrated {
        r.on_hover_text("Writes the calibration tracking uses now")
    } else {
        r.on_hover_text("Nothing to save before the rig is calibrated")
    };
    if r.clicked() {
        if path.exists() {
            s.confirm = Some(Confirm::Overwrite(path));
        } else {
            send(Command::Calib(CalibCommand::Save(path)));
        }
    }
}

fn upkeep(ui: &mut Ui, view: &View, send: &mut dyn FnMut(Command)) {
    widgets::card(
        ui,
        "Refine extrinsics",
        |_| {},
        |ui| {
            widgets::text(
                ui,
                "Adjusts the cameras' poses to the markers tracked since the calibration, \
                 after a camera was bumped or drifted. Move markers through the whole room first.",
                TEXT_DIM,
            );
            let Some(r) = view.calib.refine else {
                return;
            };
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 70.0).max(40.0);
                let frac = r.places as f32 / r.needed.max(1) as f32;
                widgets::meter(
                    ui,
                    w,
                    frac,
                    None,
                    if r.places >= r.needed {
                        OK
                    } else {
                        theme::COVERAGE
                    },
                );
                ui.label(
                    RichText::new(format!("{} / {}", r.places.min(99_999), r.needed))
                        .font(theme::body(CAPTION))
                        .color(TEXT_DIM),
                )
                .on_hover_text(
                    "Distinct places markers have been seen at, and how many a refinement needs",
                );
            });
            let enough = r.places >= r.needed;
            let b = widgets::button(ui, "Refine extrinsics", None, Kind::Secondary, enough);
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
                "No camera has been bumped"
            } else {
                "Every bumped camera goes back to where it was"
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
            format!("Bump {name}{}", if bumped { " (bumped)" } else { "" }),
        )
    });
    let p = ui.painter();
    let hot = r.hovered() || r.has_focus();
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
    if r.has_focus() {
        p.rect_stroke(
            rect.expand(2.0),
            8.0,
            egui::Stroke::new(1.5, AMBER),
            egui::StrokeKind::Outside,
        );
    }
    r.on_hover_text(format!(
        "{}{}",
        ident.long_name(mac),
        if bumped {
            ": bumped; click to knock it again"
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
            let misses = sc.misses as f64 / sc.visible.max(1) as f64;
            ui.horizontal(|ui| {
                widgets::stat(
                    ui,
                    w,
                    "Position error",
                    &format!("{:.2}", sc.rms_mm),
                    "mm",
                    Some(if sc.rms_mm < 2.0 {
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
                    &fmt::percent(misses),
                    "",
                    Some(if misses < 0.02 { Tone::Ok } else { Tone::Warn }),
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
            widgets::caption(ui, format!("Drawn in the {} frame.", t.frame));
        },
    );
}

fn activity(ui: &mut Ui, view: &View) {
    widgets::card(
        ui,
        "Activity",
        |_| {},
        |ui| {
            if view.events.is_empty() {
                widgets::caption(ui, "What you do and what comes of it shows here.");
                return;
            }
            let now = std::time::SystemTime::now();
            for e in view.events.iter().rev().take(8) {
                let tone: Tone = e.tone.into();
                ui.horizontal_top(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 18.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(rect.center() - vec2(0.0, 1.0), 3.0, tone.colour());
                    let ago = now.duration_since(e.at).map_or(0, |d| d.as_secs());
                    let when = if ago < 5 {
                        "now".to_owned()
                    } else if ago < 60 {
                        format!("{ago} s ago")
                    } else if ago < 3600 {
                        format!("{} min ago", ago / 60)
                    } else {
                        format!("{} h ago", ago / 3600)
                    };
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        widgets::text(
                            ui,
                            e.text.clone(),
                            if tone == Tone::Error {
                                theme::ERROR
                            } else {
                                TEXT
                            },
                        );
                        ui.label(
                            RichText::new(when)
                                .font(theme::body(CAPTION))
                                .color(TEXT_FAINT),
                        );
                    });
                });
            }
        },
    );
}
