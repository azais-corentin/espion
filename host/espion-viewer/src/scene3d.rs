//! The 3D view: the room and its floor grid, each calibrated camera's frustum, the markers with
//! their IDs and their trails over the last second; in a simulated session the truth over it
//! (the true markers as grey crosses with their true IDs, the true cameras as thin outlines). Drag turns it, the secondary button pans,
//! the wheel zooms, a double click goes back to the whole room.

use eframe::egui::{
    Align2, Color32, FontId, PointerButton, Pos2, Rect, Response, Role, Sense, Stroke, Ui, Vec2,
    WidgetInfo,
};
use espion_calib::{Camera, Rig};
use nalgebra::{Point2, Point3, Vector3};

use crate::{
    a11y::label,
    orbit::Orbit,
    style::{self, Colours},
    worker::{TRAIL_NS, View},
};

/// The room when the rig has no camera: 4 x 4 m, 2.5 m high, centred on the origin.
const DEFAULT_ROOM: (Point3<f64>, Point3<f64>) =
    (Point3::new(-2.0, -2.0, 0.0), Point3::new(2.0, 2.0, 2.5));
/// Spacing of the floor grid, m.
const GRID_M: f64 = 0.5;
/// Depth of a camera's frustum as drawn, m.
const FRUSTUM_M: f64 = 0.35;
/// Length of the world axes drawn at the origin, m.
const AXES_M: f64 = 0.3;

/// The room: the floor (z = 0) under the rig's cameras, up to the highest one, or
/// [`DEFAULT_ROOM`].
pub fn room(rig: &Rig) -> (Point3<f64>, Point3<f64>) {
    let mut centres = rig.cameras.iter().map(Camera::centre);
    let Some(first) = centres.next() else {
        return DEFAULT_ROOM;
    };
    let (mut min, mut max) = (first, first);
    for c in centres {
        min = min.inf(&c);
        max = max.sup(&c);
    }
    // The floor, a margin around the cameras, and at least a metre across.
    let grow = |lo: f64, hi: f64| {
        let pad = ((1.0 - (hi - lo)) / 2.0).max(0.0) + 0.1;
        (lo - pad, hi + pad)
    };
    let (x0, x1) = grow(min.x, max.x);
    let (y0, y1) = grow(min.y, max.y);
    (
        Point3::new(x0, y0, min.z.min(0.0)),
        Point3::new(x1, y1, max.z.max(0.5) + 0.1),
    )
}

/// Draws the view into the space left in `ui`, after taking the pointer's turns, pans and
/// zooms into `orbit`.
pub fn show(ui: &mut Ui, view: &View, orbit: &mut Orbit, colours: &Colours, truth: bool) {
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let (min, max) = room(&view.rig);
    steer(ui, &response, rect, orbit, min, max);
    let markers = view.frame.as_ref().map_or(0, |f| f.markers.len());
    response.widget_info(|| WidgetInfo {
        label: Some("3D view".to_owned()),
        current_text_value: Some(format!(
            "{markers} markers, {} cameras; drag to turn, secondary drag to pan, wheel to \
             zoom, double click for the whole room",
            view.rig.cameras.len()
        )),
        ..WidgetInfo::new(Role::Image)
    });

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, style::BACKGROUND);
    let p = orbit.projector(rect);
    let line = |a: Point3<f64>, b: Point3<f64>, stroke: Stroke| {
        if let Some(s) = p.segment(&a, &b) {
            painter.line_segment(s, stroke);
        }
    };

    // The floor grid and the room's edges.
    let grid = Stroke::new(1.0, style::GRID);
    let mut x = (min.x / GRID_M).ceil() * GRID_M;
    while x <= max.x {
        line(Point3::new(x, min.y, 0.0), Point3::new(x, max.y, 0.0), grid);
        x += GRID_M;
    }
    let mut y = (min.y / GRID_M).ceil() * GRID_M;
    while y <= max.y {
        line(Point3::new(min.x, y, 0.0), Point3::new(max.x, y, 0.0), grid);
        y += GRID_M;
    }
    let corner = |i: usize| {
        Point3::new(
            if i & 1 == 0 { min.x } else { max.x },
            if i & 2 == 0 { min.y } else { max.y },
            if i & 4 == 0 { min.z } else { max.z },
        )
    };
    let room = Stroke::new(1.0, style::ROOM);
    for i in 0..8 {
        for bit in [1, 2, 4] {
            if i & bit == 0 {
                line(corner(i), corner(i | bit), room);
            }
        }
    }
    let o = Point3::origin();
    for (axis, colour) in [
        (Vector3::x(), Color32::from_rgb(220, 80, 80)),
        (Vector3::y(), Color32::from_rgb(80, 200, 100)),
        (Vector3::z(), Color32::from_rgb(90, 140, 255)),
    ] {
        line(o, o + axis * AXES_M, Stroke::new(2.0, colour));
    }

    for cam in &view.rig.cameras {
        let board = view.boards.iter().find(|b| b.mac == cam.mac);
        let flagged = board.is_some_and(|b| style::flagged(b, view.calib.drift(cam.mac)));
        let colour = if flagged {
            style::FLAGGED
        } else {
            colours.of(cam.mac)
        };
        frustum(cam, Stroke::new(1.5, colour), &line);
        let c = cam.centre();
        let Some(at) = p.project(&c) else {
            continue;
        };
        painter.text(
            at + Vec2::new(6.0, -6.0),
            Align2::LEFT_BOTTOM,
            cam.mac.to_string(),
            FontId::proportional(11.0),
            colour,
        );
        let state = match board {
            None => "no board",
            Some(_) if flagged => "flagged",
            Some(_) => "ok",
        };
        let name = format!(
            "Camera {} in 3D: x {:.3} y {:.3} z {:.3} m, {state}",
            cam.mac, c.x, c.y, c.z
        );
        label(ui, at, ("camera 3d", cam.mac), name);
    }

    // Where texts went, so close ones are not written over each other.
    let mut placed: Vec<Pos2> = Vec::new();
    if truth && let Some(t) = &view.truth {
        let thin = Stroke::new(1.0, style::TRUTH.gamma_multiply(0.6));
        for cam in &t.rig.cameras {
            frustum(cam, thin, &line);
            if let Some(at) = p.project(&cam.centre()) {
                let c = cam.centre();
                label(
                    ui,
                    at,
                    ("true camera", cam.mac),
                    format!(
                        "True camera {}: x {:.3} y {:.3} z {:.3} m",
                        cam.mac, c.x, c.y, c.z
                    ),
                );
            }
        }
        for m in &t.markers {
            let Some(at) = p.project(&m.pos) else {
                continue;
            };
            let arm = 4.0;
            let cross = Stroke::new(1.2, style::TRUTH);
            painter.line_segment([at - Vec2::splat(arm), at + Vec2::splat(arm)], cross);
            painter.line_segment(
                [at + Vec2::new(-arm, arm), at + Vec2::new(arm, -arm)],
                cross,
            );
            if free(&mut placed, at) {
                painter.text(
                    at + Vec2::new(-arm - 2.0, 0.0),
                    Align2::RIGHT_CENTER,
                    format!("t{}", m.id),
                    FontId::monospace(10.0),
                    style::TRUTH,
                );
            }
            label(
                ui,
                at,
                ("true marker", m.id),
                format!(
                    "True {} (ID {}): x {:.3} y {:.3} z {:.3} m",
                    m.label, m.id, m.pos.x, m.pos.y, m.pos.z
                ),
            );
        }
    }

    // Trails: each marker's points of the last second, fading with age.
    let Some(frame) = &view.frame else {
        return;
    };
    for m in &frame.markers {
        let mut prev: Option<Pos2> = None;
        for t in view.trails.iter().filter(|t| t.id == m.id) {
            let at = p.project(&t.pos);
            if let (Some(a), Some(b)) = (prev, at) {
                let age = frame.t_ns.saturating_sub(t.t_ns) as f32 / TRAIL_NS as f32;
                let alpha = ((1.0 - age).clamp(0.0, 1.0) * 200.0) as u8;
                painter.line_segment(
                    [a, b],
                    Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 214, 92, alpha)),
                );
            }
            prev = at;
        }
    }
    let mut ids: Vec<Pos2> = Vec::new();
    for m in &frame.markers {
        let Some(at) = p.project(&m.pos) else {
            continue;
        };
        let r = (p.scale_at(&m.pos) * 0.007).clamp(3.0, 12.0) as f32;
        if m.seen {
            painter.circle_filled(at, r, style::MARKER);
        } else {
            painter.circle_stroke(at, r, Stroke::new(1.5, style::MARKER));
        }
        if free(&mut ids, at) {
            painter.text(
                at + Vec2::new(r + 3.0, 0.0),
                Align2::LEFT_CENTER,
                m.id.to_string(),
                FontId::monospace(12.0),
                style::MARKER,
            );
        }
        let name = format!(
            "Marker {}: x {:.3} y {:.3} z {:.3} m{}",
            m.id,
            m.pos.x,
            m.pos.y,
            m.pos.z,
            if m.seen { "" } else { ", coasting" }
        );
        label(ui, at, ("marker 3d", m.id), name);
    }
}

/// Whether a text at `at` stays clear of the texts in `placed` (then it is added there).
fn free(placed: &mut Vec<Pos2>, at: Pos2) -> bool {
    let clear = placed
        .iter()
        .all(|p| (p.x - at.x).abs() > 36.0 || (p.y - at.y).abs() > 12.0);
    if clear {
        placed.push(at);
    }
    clear
}

/// Turns, pans and zooms `orbit` with the pointer on the view's `response`.
fn steer(
    ui: &Ui,
    response: &Response,
    rect: Rect,
    orbit: &mut Orbit,
    min: Point3<f64>,
    max: Point3<f64>,
) {
    if response.double_clicked() {
        *orbit = Orbit::looking_at(min, max);
        return;
    }
    if response.dragged_by(PointerButton::Primary) {
        orbit.rotate(response.drag_delta());
    }
    if response.dragged_by(PointerButton::Secondary) {
        orbit.pan(response.drag_delta(), rect.height());
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            orbit.zoom(scroll);
        }
    }
}

/// A camera's frustum: its centre joined to its image's corners at [`FRUSTUM_M`] along the
/// view axis, and those corners joined.
fn frustum(cam: &Camera, stroke: Stroke, line: &impl Fn(Point3<f64>, Point3<f64>, Stroke)) {
    let (w, h) = (
        f64::from(cam.intrinsics.width),
        f64::from(cam.intrinsics.height),
    );
    let axis = cam.axis();
    let corners = [
        (-0.5, -0.5),
        (w - 0.5, -0.5),
        (w - 0.5, h - 0.5),
        (-0.5, h - 0.5),
    ]
    .map(|(u, v)| {
        cam.ray(Point2::new(u, v)).map(|(o, d)| {
            let along = d.dot(&axis).max(1e-3);
            o + d.into_inner() * (FRUSTUM_M / along)
        })
    });
    let c = cam.centre();
    for (i, k) in corners.iter().enumerate() {
        let Some(k) = *k else { continue };
        line(c, k, stroke);
        if let Some(next) = corners[(i + 1) % 4] {
            line(k, next, stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use espion_calib::{Intrinsics, Mac};
    use nalgebra::{Isometry3, Translation3, UnitQuaternion};

    use super::*;

    #[test]
    fn the_room_holds_the_cameras_on_the_floor() {
        assert_eq!(room(&Rig::default()), DEFAULT_ROOM);
        let cam = |x, y, z| Camera {
            mac: Mac([2, 0, 0, 0, 0, 1]),
            intrinsics: Intrinsics::pinhole(640, 400, 489.5),
            pose: Isometry3::from_parts(Translation3::new(x, y, z), UnitQuaternion::identity()),
        };
        let rig = Rig {
            cameras: vec![
                cam(-1.9, -1.9, 2.4),
                cam(1.9, 1.9, 2.4),
                cam(0.0, 0.0, 0.05),
            ],
        };
        let (min, max) = room(&rig);
        assert!((min.x + 2.0).abs() < 1e-9 && (max.y - 2.0).abs() < 1e-9);
        assert_eq!(min.z, 0.0);
        assert!((max.z - 2.5).abs() < 1e-9);
    }
}
