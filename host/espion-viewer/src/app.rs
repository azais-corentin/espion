//! The window: a status bar with the replay's controls, the session panel on the left
//! (calibration, simulation, truth), the health panel on the right, the 3D view and the camera
//! panels in the middle.

use std::{path::PathBuf, sync::mpsc::Sender, thread::JoinHandle, time::Duration};

use eframe::egui::{self, Color32, RichText, Ui};

use crate::{
    cameras2d, health,
    orbit::Orbit,
    scene3d,
    session::{self, Controls},
    style::{self, Colours},
    worker::{self, Command, Mode, Shared, View},
};

/// Width of the health panel, points.
const HEALTH_WIDTH: f32 = 330.0;
/// Width of the session panel, points.
const SESSION_WIDTH: f32 = 330.0;
/// Share of the middle's height the 3D view takes.
const VIEW3D_SHARE: f32 = 0.62;

pub struct App {
    shared: Shared,
    /// The view as of this paint (copied from `shared`).
    view: View,
    orbit: Option<Orbit>,
    commands: Option<Sender<Command>>,
    worker: Option<JoinHandle<()>>,
    latency: Vec<i64>,
    controls: Controls,
}

impl App {
    pub fn new(
        shared: Shared,
        commands: Sender<Command>,
        worker: JoinHandle<()>,
        rig_path: PathBuf,
    ) -> Self {
        let view = worker::lock(&shared).clone();
        Self {
            shared,
            view,
            orbit: None,
            commands: Some(commands),
            worker: Some(worker),
            latency: Vec::new(),
            controls: Controls {
                rig_path: rig_path.display().to_string(),
                outage_s: 3.0,
                show_truth: true,
            },
        }
    }

    fn send(&self, c: Command) {
        if let Some(tx) = &self.commands {
            // A stopped thread has said why in the view.
            let _ = tx.send(c);
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            match &self.view.mode {
                Mode::Live {
                    boards,
                    recording,
                    simulated,
                } => {
                    let mut text = if *simulated {
                        format!("Simulation: {boards} boards")
                    } else {
                        format!("Live: {boards} boards")
                    };
                    if let Some(p) = recording {
                        text.push_str(&format!(", recording to {}", p.display()));
                    }
                    ui.label(text);
                }
                Mode::Replay {
                    file,
                    at_ns,
                    paused,
                    finished,
                } => {
                    let state = if *finished {
                        "finished"
                    } else if *paused {
                        "paused"
                    } else {
                        "playing"
                    };
                    ui.label(format!(
                        "Replay of {}: {:.3} s, {state}",
                        file.display(),
                        *at_ns as f64 * 1e-9
                    ));
                    let (paused, finished) = (*paused, *finished);
                    ui.add_enabled_ui(!finished, |ui| {
                        if paused {
                            if ui.button("Play replay").clicked() {
                                self.send(Command::Play);
                            }
                        } else if ui.button("Pause replay").clicked() {
                            self.send(Command::Pause);
                        }
                        if ui.button("Step one frame").clicked() {
                            self.send(Command::Step);
                        }
                    });
                }
            }
            ui.separator();
            let markers = self.view.frame.as_ref().map_or(0, |f| f.markers.len());
            ui.label(format!("Markers: {markers}"));
            ui.label(format!("Frames tracked: {}", self.view.frames));
            if ui.button("Reset 3D view").clicked() {
                self.orbit = None;
            }
            if let Some(e) = &self.view.error {
                ui.label(RichText::new(format!("Stopped: {e}")).color(style::FLAGGED));
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.view = worker::lock(&self.shared).clone();
        let colours = Colours::new(&self.view);
        egui::Panel::top("status").show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("session")
            .resizable(true)
            .default_size(SESSION_WIDTH)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let tx = &self.commands;
                        session::show(ui, &self.view, &mut self.controls, &mut |c| {
                            if let Some(tx) = tx {
                                let _ = tx.send(c);
                            }
                        });
                    });
            });
        egui::Panel::right("health")
            .resizable(true)
            .default_size(HEALTH_WIDTH)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        health::show(ui, &self.view, &colours, &mut self.latency);
                    });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Color32::from_rgb(24, 26, 31)))
            .show(ui, |ui| {
                let height = ui.available_height() * VIEW3D_SHARE;
                let width = ui.available_width();
                let (min, max) = scene3d::room(&self.view.rig);
                let orbit = self
                    .orbit
                    .get_or_insert_with(|| Orbit::looking_at(min, max));
                ui.allocate_ui(egui::vec2(width, height), |ui| {
                    scene3d::show(ui, &self.view, orbit, &colours, self.controls.show_truth);
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| cameras2d::show(ui, &self.view, &colours));
            });
        // Keeps the status fresh when nothing arrives.
        ui.ctx().request_repaint_after(Duration::from_millis(250));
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
