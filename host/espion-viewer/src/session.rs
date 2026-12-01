//! The session panel: the calibration (the wand session's progress per camera, the solve and
//! its report, applying and saving the rig, refining the extrinsics), the simulation's controls
//! (bump a camera, a grandmaster failover) and the ground truth's live scores.

use std::path::PathBuf;

use eframe::egui::{DragValue, RichText, TextEdit, Ui};

use crate::{
    a11y::named,
    calib::CalibCommand,
    style,
    truth::SimCommand,
    worker::{Command, View},
};

/// What the panel keeps between paints.
#[derive(Debug, Clone)]
pub struct Controls {
    /// Where "Save rig" writes.
    pub rig_path: String,
    /// A failover's outage, s.
    pub outage_s: f64,
    /// The truth is drawn in the 3D view.
    pub show_truth: bool,
}

pub fn show(ui: &mut Ui, view: &View, c: &mut Controls, send: &mut dyn FnMut(Command)) {
    calibration(ui, view, c, send);
    if let Some(t) = &view.truth
        && !t.boards.is_empty()
    {
        ui.separator();
        simulation(ui, view, c, send);
    }
    if view.truth.is_some() {
        ui.separator();
        truth(ui, view, c);
    }
}

fn line(ui: &mut Ui, section: &str, text: String) {
    named(
        ui,
        RichText::new(&text).color(eframe::egui::Color32::LIGHT_GRAY),
        format!("{section} {text}"),
    );
}

fn calibration(ui: &mut Ui, view: &View, c: &mut Controls, send: &mut dyn FnMut(Command)) {
    ui.heading("Calibration");
    let cal = &view.calib;
    let state = if cal.solving {
        "solving"
    } else if cal.running {
        "wand session running"
    } else if cal.session {
        "wand session stopped"
    } else if view.rig.cameras.is_empty() {
        "uncalibrated"
    } else {
        "calibrated"
    };
    line(ui, "Calibration", format!("state: {state}"));
    ui.horizontal(|ui| {
        if cal.running {
            if ui.button("Stop wand session").clicked() {
                send(Command::Calib(CalibCommand::Stop));
            }
        } else {
            let text = if cal.session {
                "Resume wand session"
            } else {
                "Start wand session"
            };
            if ui
                .add_enabled(!cal.solving, eframe::egui::Button::new(text))
                .clicked()
            {
                send(Command::Calib(CalibCommand::Start));
            }
        }
    });
    if let Some(p) = &cal.progress {
        line(
            ui,
            "Wand session",
            format!("frames with the wand in two cameras: {}", p.frames),
        );
        for cp in &p.cameras {
            let text = format!(
                "{}: wand in {} of {} frames, coverage {:.0} %, still {:.1} s{}",
                cp.mac,
                cp.stats.found,
                cp.stats.frames,
                cp.coverage * 100.0,
                cp.still_s,
                cp.rms_px
                    .map_or(String::new(), |r| format!(", RMS {r:.3} px"))
            );
            line(ui, "Wand session", text);
        }
        line(
            ui,
            "Wand session",
            format!(
                "images covered: {}; wand still on the floor: {}",
                yes(p.covered),
                yes(p.floor)
            ),
        );
        let text = if p.ready() {
            "Solve"
        } else {
            "Solve now (not ready)"
        };
        if ui
            .add_enabled(
                !cal.solving && p.frames > 0,
                eframe::egui::Button::new(text),
            )
            .clicked()
        {
            send(Command::Calib(CalibCommand::Solve));
        }
    }
    if let Some(s) = &cal.solution {
        ui.add_space(4.0);
        ui.label(RichText::new("Solution").strong());
        line(
            ui,
            "Solution",
            format!(
                "{} frames, {} used, {} views dropped; RMS {:.3} px",
                s.frames, s.selected, s.outliers, s.rms_px
            ),
        );
        for (mac, rms) in &s.cameras {
            line(ui, "Solution", format!("{mac}: RMS {rms:.3} px"));
        }
        line(ui, "Solution", format!("world: {}", s.world));
        for w in &s.warnings {
            named(
                ui,
                RichText::new(format!("warning: {w}")).color(style::FLAGGED),
                format!("Solution warning: {w}"),
            );
        }
        if s.applied {
            line(ui, "Solution", "applied".to_owned());
        } else if ui.button("Apply calibration").clicked() {
            send(Command::Calib(CalibCommand::Apply));
        }
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let label = ui.label("Rig file");
        ui.add(TextEdit::singleline(&mut c.rig_path).desired_width(ui.available_width()))
            .labelled_by(label.id);
    });
    ui.horizontal(|ui| {
        let calibrated = !view.rig.cameras.is_empty();
        if ui
            .add_enabled(
                calibrated && !c.rig_path.is_empty(),
                eframe::egui::Button::new("Save rig"),
            )
            .clicked()
        {
            send(Command::Calib(CalibCommand::Save(PathBuf::from(
                c.rig_path.trim(),
            ))));
        }
        if ui
            .add_enabled(
                !cal.drift.is_empty(),
                eframe::egui::Button::new("Refine extrinsics"),
            )
            .clicked()
        {
            send(Command::Calib(CalibCommand::Refine));
        }
    });
    if let Some(n) = &cal.note {
        line(ui, "Calibration note:", n.clone());
    }
}

fn simulation(ui: &mut Ui, view: &View, c: &mut Controls, send: &mut dyn FnMut(Command)) {
    ui.heading("Simulation");
    let Some(t) = &view.truth else {
        return;
    };
    for (i, mac) in t.boards.iter().enumerate() {
        if ui
            .button(format!("Bump camera {} ({mac})", i + 1))
            .clicked()
        {
            send(Command::Sim(SimCommand::Bump(i)));
        }
    }
    ui.horizontal(|ui| {
        let label = ui.label("Outage, s");
        ui.add(
            DragValue::new(&mut c.outage_s)
                .range(0.5..=60.0)
                .speed(0.1)
                .max_decimals(1),
        )
        .labelled_by(label.id);
        if ui.button("Grandmaster failover").clicked() {
            send(Command::Sim(SimCommand::Failover(c.outage_s)));
        }
    });
    if let Some(n) = &view.sim_note {
        line(ui, "Simulation note:", n.clone());
    }
}

fn truth(ui: &mut Ui, view: &View, c: &mut Controls) {
    ui.heading("Ground truth");
    let Some(t) = &view.truth else {
        return;
    };
    ui.checkbox(&mut c.show_truth, "Show the truth in 3D");
    line(
        ui,
        "Truth",
        format!(
            "frame {}, {} true markers, drawn in the {} frame",
            t.k.map_or("-".to_owned(), |k| k.to_string()),
            t.markers.len(),
            t.frame
        ),
    );
    match &t.score {
        Some(s) => {
            line(
                ui,
                "Score",
                format!(
                    "{} frames, {} visible, {} matched",
                    s.frames, s.visible, s.matched
                ),
            );
            line(ui, "Score", format!("RMS error {:.2} mm", s.rms_mm));
            line(
                ui,
                "Score",
                format!(
                    "misses {} ({:.2} %), ghosts {}, ID switches {}",
                    s.misses,
                    s.misses as f64 * 100.0 / s.visible.max(1) as f64,
                    s.ghosts,
                    s.id_switches
                ),
            );
        }
        None => line(ui, "Score", "none until the rig is calibrated".to_owned()),
    }
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}
