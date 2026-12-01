//! The 3D view: the floor grid with the room's corner posts and the world axes, each calibrated
//! camera's frustum with its numbered badge, the markers glowing with their IDs and their
//! trails over the last second; with a ground truth, the true markers as crosses and the true
//! cameras dashed. Over it: the view's tools (frame the room, layers), a legend, the
//! navigation keys, and a word when there is nothing to show. Hovering a marker or a camera
//! says what and where it is. Drag turns, the secondary button pans, the wheel zooms, a
//! double click frames the room.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, PointerButton, Pos2, Rect,
    Response, Role, Sense, Shape, Stroke, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};
use espion_calib::{Camera, Mac, Rig};
use nalgebra::{Point2, Point3, Vector3};

use crate::{
    a11y::label,
    app::Layers,
    fmt,
    ident::{self, Ident},
    orbit::Orbit,
    theme::{
        self, AMBER, CAPTION, GRID, INK, LINE, ROOM, SURFACE, TEXT, TEXT_DIM, TEXT_FAINT, TRUTH,
        Tone,
    },
    widgets::{self, Icon},
    worker::{TRAIL_NS, View},
};

/// The room when the rig has no camera: 4 x 4 m, 2.5 m high, centred on the origin.
const DEFAULT_ROOM: (Point3<f64>, Point3<f64>) =
    (Point3::new(-2.0, -2.0, 0.0), Point3::new(2.0, 2.0, 2.5));
/// Spacing of the floor grid, m.
pub const GRID_M: f64 = 0.5;
/// Depth of a camera's frustum as drawn, m.
const FRUSTUM_M: f64 = 0.35;
/// Length of the world axes drawn at the origin, m.
const AXES_M: f64 = 0.3;
/// How near the pointer must be to a thing to name it, points.
const PICK: f32 = 12.0;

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

/// What the pointer is over.
enum Hit {
    Marker {
        id: u32,
        pos: Point3<f64>,
        seen: bool,
    },
    True {
        id: u32,
        label: String,
        pos: Point3<f64>,
    },
    Camera {
        mac: Mac,
        pos: Point3<f64>,
        truth: bool,
    },
}

/// Draws the view into `ui`'s whole rect after taking the pointer's turns, pans and zooms
/// into `orbit`; `true` when the user asked to frame the room.
pub fn show(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    orbit: &mut Orbit,
    layers: &mut Layers,
) -> bool {
    let full = ui.max_rect();
    let (rect, response) = ui.allocate_exact_size(full.size(), Sense::click_and_drag());
    let (min, max) = room(&view.rig);
    let mut reset = steer(ui, &response, rect, orbit);
    let markers = view.frame.as_ref().map_or(0, |f| f.markers.len());
    response.widget_info(|| WidgetInfo {
        label: Some("3D view".to_owned()),
        current_text_value: Some(format!(
            "{markers} markers, {} calibrated cameras; drag to turn, right-drag to pan, scroll \
             to zoom, double-click to frame the room",
            view.rig.cameras.len()
        )),
        ..WidgetInfo::new(Role::Image)
    });

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 10.0, INK);
    let p = orbit.projector(rect);
    let line = |a: Point3<f64>, b: Point3<f64>, stroke: Stroke| {
        if let Some(s) = p.segment(&a, &b) {
            painter.line_segment(s, stroke);
        }
    };
    let pointer = response.hover_pos();
    // Where marks and texts went, so marker IDs keep clear of them.
    let mut taken: Vec<Pos2> = Vec::new();
    let mut hit: Option<(f32, Hit)> = None;
    let mut consider = |at: Pos2, h: Hit| {
        if let Some(ptr) = pointer {
            let d = at.distance(ptr);
            if d < PICK && hit.as_ref().is_none_or(|(best, _)| d < *best) {
                hit = Some((d, h));
            }
        }
    };

    // The floor grid, its edge and the room's corner posts (no ceiling: it would hang
    // over everything).
    let grid = Stroke::new(1.0, GRID);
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
    let floor = [
        Point3::new(min.x, min.y, 0.0),
        Point3::new(max.x, min.y, 0.0),
        Point3::new(max.x, max.y, 0.0),
        Point3::new(min.x, max.y, 0.0),
    ];
    for i in 0..4 {
        line(floor[i], floor[(i + 1) % 4], Stroke::new(1.0, ROOM));
        line(
            floor[i],
            floor[i] + Vector3::z() * max.z,
            Stroke::new(1.0, theme::alpha(ROOM, 0.45)),
        );
    }
    let o = Point3::origin();
    for (axis, colour, name) in [
        (Vector3::x(), Color32::from_rgb(235, 96, 96), "X"),
        (Vector3::y(), Color32::from_rgb(96, 205, 120), "Y"),
        (Vector3::z(), Color32::from_rgb(100, 150, 255), "Z"),
    ] {
        line(o, o + axis * AXES_M, Stroke::new(2.0, colour));
        if let Some(at) = p.project(&(o + axis * (AXES_M + 0.06))) {
            painter.text(
                at,
                Align2::CENTER_CENTER,
                name,
                theme::semibold(11.0),
                colour,
            );
            taken.push(at);
        }
    }

    // The calibrated cameras; one that needs attention dashed in its status colour.
    for cam in &view.rig.cameras {
        let board = view.boards.iter().find(|b| b.mac == cam.mac);
        let colour = ident.colour(cam.mac);
        let status = board.map(|b| {
            ident::status(
                Some(b),
                None,
                view.calib.drift(cam.mac),
                true,
                None,
                view.calib.drift_limit_px,
            )
        });
        let flagged = status.as_ref().is_some_and(ident::CamStatus::flagged);
        if let Some(s) = status.as_ref().filter(|s| s.flagged()) {
            dashed_frustum(cam, Stroke::new(1.8, s.tone.colour()), &p, &painter);
        } else {
            frustum(cam, Stroke::new(1.5, colour), &line);
        }
        let c = cam.centre();
        let Some(at) = p.project(&c) else {
            continue;
        };
        camera_badge(&painter, at, ident.number(cam.mac), colour, flagged, false);
        taken.push(at + vec2(0.0, -16.0));
        consider(
            at,
            Hit::Camera {
                mac: cam.mac,
                pos: c,
                truth: false,
            },
        );
        let state = match board {
            None => "no board",
            Some(_) if flagged => "needs attention",
            Some(_) => "ok",
        };
        label(
            ui,
            at,
            ("camera 3d", cam.mac),
            format!(
                "{} in 3D: x {:.3} y {:.3} z {:.3} m, {state}",
                ident.name(cam.mac),
                c.x,
                c.y,
                c.z
            ),
        );
    }

    // The truth.
    if layers.truth
        && let Some(t) = &view.truth
    {
        let uncalibrated = view.rig.cameras.is_empty();
        for cam in &t.rig.cameras {
            let colour = if uncalibrated {
                ident.colour(cam.mac)
            } else {
                TRUTH
            };
            dashed_frustum(
                cam,
                Stroke::new(1.0, theme::alpha(colour, 0.7)),
                &p,
                &painter,
            );
            let c = cam.centre();
            if let Some(at) = p.project(&c) {
                if uncalibrated {
                    camera_badge(&painter, at, ident.number(cam.mac), colour, false, true);
                }
                consider(
                    at,
                    Hit::Camera {
                        mac: cam.mac,
                        pos: c,
                        truth: true,
                    },
                );
                label(
                    ui,
                    at,
                    ("true camera", cam.mac),
                    format!(
                        "True {}: x {:.3} y {:.3} z {:.3} m",
                        ident.name(cam.mac),
                        c.x,
                        c.y,
                        c.z
                    ),
                );
            }
        }
        for m in &t.markers {
            let Some(at) = p.project(&m.pos) else {
                continue;
            };
            let arm = 3.5;
            let cross = Stroke::new(1.2, TRUTH);
            painter.line_segment([at - Vec2::splat(arm), at + Vec2::splat(arm)], cross);
            painter.line_segment(
                [at + Vec2::new(-arm, arm), at + Vec2::new(arm, -arm)],
                cross,
            );
            consider(
                at,
                Hit::True {
                    id: m.id,
                    label: m.label.clone(),
                    pos: m.pos,
                },
            );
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

    // Trails: each marker's points of the last second, fading with age; the hovered marker's
    // stands out.
    if let Some(frame) = &view.frame {
        let hovered = pointer.and_then(|ptr| {
            frame
                .markers
                .iter()
                .filter_map(|m| p.project(&m.pos).map(|a| (a.distance(ptr), m.id)))
                .filter(|(d, _)| *d < PICK)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, id)| id)
        });
        if layers.trails {
            for m in &frame.markers {
                let (width, dim) = match hovered {
                    Some(h) if h == m.id => (2.5, 1.0),
                    Some(_) => (1.2, 0.35),
                    None => (1.5, 0.8),
                };
                let mut prev: Option<Pos2> = None;
                for t in view.trails.iter().filter(|t| t.id == m.id) {
                    let at = p.project(&t.pos);
                    if let (Some(a), Some(b)) = (prev, at) {
                        let age = frame.t_ns.saturating_sub(t.t_ns) as f32 / TRAIL_NS as f32;
                        let alpha = (1.0 - age).clamp(0.0, 1.0) * dim;
                        painter
                            .line_segment([a, b], Stroke::new(width, theme::alpha(AMBER, alpha)));
                    }
                    prev = at;
                }
            }
        }
        for m in &frame.markers {
            let Some(at) = p.project(&m.pos) else {
                continue;
            };
            let r = (p.scale_at(&m.pos) * 0.007).clamp(3.0, 10.0) as f32;
            if m.seen {
                painter.circle_filled(at, r * 2.6, theme::alpha(AMBER, 0.10));
                painter.circle_filled(at, r * 1.6, theme::alpha(AMBER, 0.18));
                painter.circle_filled(at, r, AMBER);
            } else {
                painter.circle_stroke(at, r, Stroke::new(1.5, AMBER));
            }
            let text_at = at + Vec2::new(r + 4.0, -1.0);
            if layers.labels && free(&mut taken, text_at) {
                painter.text(
                    text_at,
                    Align2::LEFT_CENTER,
                    format!("#{}", m.id),
                    theme::medium(12.0),
                    theme::mix(AMBER, TEXT, 0.35),
                );
            }
            consider(
                at,
                Hit::Marker {
                    id: m.id,
                    pos: m.pos,
                    seen: m.seen,
                },
            );
            label(
                ui,
                at,
                ("marker 3d", m.id),
                format!(
                    "Marker {}: x {:.3} y {:.3} z {:.3} m{}",
                    m.id,
                    m.pos.x,
                    m.pos.y,
                    m.pos.z,
                    if m.seen { "" } else { ", coasting" }
                ),
            );
        }
    }

    // What the pointer is over.
    if let Some((_, h)) = hit
        && !response.dragged()
    {
        let (title, body) = match h {
            Hit::Marker { id, pos, seen } => {
                let mut body = format!(
                    "{}\n{}",
                    xyz(&pos),
                    if seen {
                        "Seen now"
                    } else {
                        "Not seen for a moment: its position is predicted"
                    }
                );
                if let Some(t) = view.truth.as_ref().filter(|_| layers.truth) {
                    let nearest = t
                        .markers
                        .iter()
                        .map(|m| ((m.pos - pos).norm(), m))
                        .min_by(|a, b| a.0.total_cmp(&b.0));
                    if let Some((d, m)) = nearest {
                        body.push_str(&format!(
                            "\n{:.1} mm from the true {} (its ID {})",
                            d * 1e3,
                            m.label,
                            m.id
                        ));
                    }
                }
                (format!("Marker #{id}"), body)
            }
            Hit::True { id, label, pos } => (
                format!("True position: {label}"),
                format!(
                    "{}\nThe simulation's ID {id}: its own numbering, not tracking's",
                    xyz(&pos)
                ),
            ),
            Hit::Camera { mac, pos, truth } => (
                if truth {
                    format!("True {}", ident.long_name(mac))
                } else {
                    ident.long_name(mac)
                },
                xyz(&pos),
            ),
        };
        response.clone().on_hover_ui_at_pointer(|ui| {
            ui.set_min_width(260.0);
            ui.label(
                egui::RichText::new(title)
                    .font(theme::semibold(13.0))
                    .color(TEXT),
            );
            ui.add(
                egui::Label::new(egui::RichText::new(body).color(TEXT_DIM))
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
    }

    // The empty state.
    let calibrated = !view.rig.cameras.is_empty();
    if view.boards.is_empty() && view.truth.is_none() {
        empty(
            &painter,
            rect,
            "No camera yet",
            "Cameras appear here once they answer.",
        );
    } else if !calibrated {
        empty(
            &painter,
            rect,
            "Not calibrated",
            "Markers are tracked in 3D once the rig is calibrated: start a wand session.",
        );
    }

    // The tools.
    let tools = Rect::from_min_size(rect.right_top() + vec2(-80.0, 10.0), vec2(70.0, 34.0));
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(tools)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            overlay_frame().show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if widgets::icon_button(
                    ui,
                    Icon::Layers,
                    "Layers: what the view shows",
                    true,
                    layers.panel,
                )
                .clicked()
                {
                    layers.panel = !layers.panel;
                }
                if widgets::icon_button(
                    ui,
                    Icon::Recenter,
                    "Frame the room (R, or double-click)",
                    true,
                    false,
                )
                .clicked()
                {
                    reset = true;
                }
            });
        },
    );
    if layers.panel {
        let panel = Rect::from_min_size(rect.right_top() + vec2(-230.0, 52.0), vec2(220.0, 160.0));
        let inner = ui
            .scope_builder(UiBuilder::new().max_rect(panel), |ui| {
                overlay_frame()
                    .show(ui, |ui| {
                        ui.set_width(196.0);
                        ui.spacing_mut().item_spacing.y = 6.0;
                        widgets::toggle(ui, &mut layers.labels, "Marker IDs");
                        widgets::toggle(ui, &mut layers.trails, "Trails");
                        if view.truth.is_some() {
                            widgets::toggle(ui, &mut layers.truth, "True positions");
                        }
                        widgets::toggle(ui, &mut layers.legend, "Legend");
                    })
                    .response
                    .rect
            })
            .inner;
        // A click anywhere else closes it (the Layers button toggles it itself).
        let clicked_elsewhere = ui.input(|i| {
            i.pointer.any_click()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !inner.contains(p) && !tools.contains(p))
        });
        if clicked_elsewhere {
            layers.panel = false;
        }
    }

    let legend_w = if layers.legend {
        legend(
            ui,
            rect,
            view.truth.is_some() && layers.truth,
            &mut layers.legend_folded,
        )
    } else {
        0.0
    };
    // The navigation keys, when they fit beside the legend.
    let hint = painter.layout_no_wrap(
        "Drag to turn   Right-drag to pan   Scroll to zoom   Double-click to frame".to_owned(),
        theme::body(CAPTION),
        TEXT_FAINT,
    );
    if hint.size().x + legend_w + 40.0 < rect.width() {
        let at = rect.right_bottom() + vec2(-12.0 - hint.size().x, -10.0 - hint.size().y);
        painter.galley(at, hint, TEXT_FAINT);
    }
    reset
}

fn overlay_frame() -> Frame {
    Frame::new()
        .fill(theme::alpha(SURFACE, 0.92))
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(2))
}

/// "x 1.234   y −0.500   z 0.120 m".
fn xyz(p: &Point3<f64>) -> String {
    format!(
        "x {}   y {}   z {} m",
        fmt::signed(p.x, 3),
        fmt::signed(p.y, 3),
        fmt::signed(p.z, 3)
    )
}

/// A camera's number on its colour where it is in the view; ringed when it needs attention,
/// outlined for a true camera.
fn camera_badge(
    p: &egui::Painter,
    at: Pos2,
    n: usize,
    colour: Color32,
    flagged: bool,
    outline: bool,
) {
    let rect = Rect::from_center_size(at + vec2(0.0, -16.0), vec2(18.0, 16.0));
    if outline {
        p.rect_filled(rect, 4.0, INK);
        p.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.2, colour),
            egui::StrokeKind::Inside,
        );
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            n.to_string(),
            theme::semibold(11.0),
            colour,
        );
    } else {
        widgets::paint_badge(p, rect, n, colour);
    }
    if flagged {
        p.rect_stroke(
            rect.expand(2.5),
            6.0,
            Stroke::new(2.0, Tone::Error.colour()),
            egui::StrokeKind::Outside,
        );
    }
    p.circle_filled(at, 2.5, colour);
}

/// A notice in the top left corner, clear of the scene's middle.
fn empty(p: &egui::Painter, rect: Rect, title: &str, body: &str) {
    let t = p.layout_no_wrap(title.to_owned(), theme::semibold(13.5), TEXT);
    let b = p.layout(
        body.to_owned(),
        theme::body(CAPTION),
        TEXT_DIM,
        (rect.width() - 140.0).clamp(160.0, 380.0),
    );
    let size = vec2(
        t.size().x.max(b.size().x) + 28.0,
        t.size().y + b.size().y + 24.0,
    );
    let r = Rect::from_min_size(rect.left_top() + vec2(10.0, 10.0), size);
    p.rect(
        r,
        8.0,
        theme::alpha(SURFACE, 0.92),
        Stroke::new(1.0, LINE),
        egui::StrokeKind::Inside,
    );
    p.rect_filled(
        Rect::from_min_size(r.min, vec2(3.0, r.height())).shrink2(vec2(0.0, 8.0)),
        1.5,
        theme::WARN,
    );
    let tb = t.size().y;
    p.galley(r.left_top() + vec2(16.0, 10.0), t, TEXT);
    p.galley(r.left_top() + vec2(16.0, 14.0 + tb), b, TEXT_DIM);
}

/// A legend row's mark, drawn centred on a point.
type Glyph = fn(&egui::Painter, Pos2);

/// What the marks mean, in the bottom left corner; it folds to its title (by a click on it,
/// or by itself in a small view until unfolded). Returns its width.
fn legend(ui: &mut Ui, rect: Rect, truth: bool, folded: &mut Option<bool>) -> f32 {
    let mut rows: Vec<(&str, Glyph)> = vec![
        ("Tracked marker", |p, c| {
            p.circle_filled(c, 7.0, theme::alpha(AMBER, 0.15));
            p.circle_filled(c, 3.5, AMBER);
        }),
        ("Marker not seen for a moment", |p, c| {
            p.circle_stroke(c, 3.5, Stroke::new(1.5, AMBER));
        }),
        ("Trail, last second", |p, c| {
            p.line_segment(
                [c - vec2(7.0, -3.0), c + vec2(7.0, -3.0)],
                Stroke::new(1.5, AMBER),
            );
        }),
        ("Camera and its number", |p, c| {
            widgets::paint_badge(
                p,
                Rect::from_center_size(c, vec2(14.0, 12.0)),
                1,
                theme::CAMERA_COLOURS[0],
            );
        }),
        ("Camera needing attention", |p, c| {
            let r = Rect::from_center_size(c, vec2(14.0, 12.0));
            widgets::paint_badge(p, r, 1, theme::CAMERA_COLOURS[0]);
            p.rect_stroke(
                r.expand(2.0),
                4.0,
                Stroke::new(1.5, Tone::Error.colour()),
                egui::StrokeKind::Outside,
            );
        }),
    ];
    if truth {
        rows.push(("True position (simulation)", |p, c| {
            let s = Stroke::new(1.2, TRUTH);
            p.line_segment([c - Vec2::splat(3.5), c + Vec2::splat(3.5)], s);
            p.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], s);
        }));
        rows.push(("True camera", |p, c| {
            p.add(Shape::dashed_line(
                &[c - vec2(7.0, 0.0), c + vec2(7.0, 0.0)],
                Stroke::new(1.2, TRUTH),
                3.0,
                2.0,
            ));
        }));
    }
    let small = rect.width() < 640.0 || rect.height() < 400.0;
    let is_folded = folded.unwrap_or(small);
    let row_h = 18.0;
    let head_h = 26.0;
    let size = if is_folded {
        vec2(96.0, head_h)
    } else {
        vec2(220.0, head_h + rows.len() as f32 * row_h + 26.0)
    };
    let r = Rect::from_min_size(rect.left_bottom() + vec2(10.0, -10.0 - size.y), size);
    let p = ui.painter_at(rect);
    p.rect(
        r,
        8.0,
        theme::alpha(SURFACE, 0.9),
        Stroke::new(1.0, LINE),
        egui::StrokeKind::Inside,
    );
    let head = Rect::from_min_size(r.min, vec2(r.width(), head_h));
    widgets::paint_icon(
        &p,
        Rect::from_center_size(pos2(head.left() + 14.0, head.center().y), Vec2::splat(9.0)),
        if is_folded {
            Icon::ChevronRight
        } else {
            Icon::ChevronDown
        },
        TEXT_DIM,
    );
    p.text(
        pos2(head.left() + 26.0, head.center().y),
        Align2::LEFT_CENTER,
        "Legend",
        theme::medium(CAPTION),
        TEXT,
    );
    let toggle = ui.interact(head, ui.scope_id().with("legend fold"), Sense::click());
    toggle.widget_info(|| {
        WidgetInfo::selected(
            Role::DisclosureTriangle,
            true,
            !is_folded,
            if is_folded {
                "Legend (folded)"
            } else {
                "Legend (open)"
            },
        )
    });
    widgets::settle(ui, &toggle);
    if toggle.clicked() {
        *folded = Some(!is_folded);
    }
    let _ = toggle
        .on_hover_text(if is_folded {
            "Show what the marks mean"
        } else {
            "Fold the legend"
        })
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if is_folded {
        return r.width();
    }
    for (i, (text, glyph)) in rows.iter().enumerate() {
        let y = head.bottom() + i as f32 * row_h + row_h / 2.0;
        glyph(&p, pos2(r.left() + 18.0, y));
        p.text(
            pos2(r.left() + 34.0, y),
            Align2::LEFT_CENTER,
            *text,
            theme::body(CAPTION),
            TEXT_DIM,
        );
    }
    p.text(
        pos2(r.left() + 12.0, r.bottom() - 11.0),
        Align2::LEFT_CENTER,
        format!("Floor grid: {GRID_M} m squares"),
        theme::body(CAPTION),
        TEXT_FAINT,
    );
    let body = Rect::from_min_max(pos2(r.left(), head.bottom()), r.max);
    let resp = ui.interact(body, ui.scope_id().with("legend"), Sense::hover());
    resp.widget_info(|| {
        WidgetInfo::labeled(
            Role::Label,
            true,
            format!(
                "Legend: {}; floor grid {GRID_M} m squares",
                rows.iter().map(|(t, _)| *t).collect::<Vec<_>>().join(", "),
            ),
        )
    });
    r.width()
}

/// Whether a text at `at` stays clear of the texts in `placed` (then it is added there).
fn free(placed: &mut Vec<Pos2>, at: Pos2) -> bool {
    let clear = placed
        .iter()
        .all(|p| (p.x - at.x).abs() > 28.0 || (p.y - at.y).abs() > 14.0);
    if clear {
        placed.push(at);
    }
    clear
}

/// Turns, pans and zooms `orbit` with the pointer on the view's `response`; `true` on a
/// double click.
fn steer(ui: &Ui, response: &Response, rect: Rect, orbit: &mut Orbit) -> bool {
    if response.double_clicked() {
        return true;
    }
    if response.dragged_by(PointerButton::Primary) {
        orbit.rotate(response.drag_delta());
    }
    if response.dragged_by(PointerButton::Secondary) || response.dragged_by(PointerButton::Middle) {
        orbit.pan(response.drag_delta(), rect.height());
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            orbit.zoom(scroll);
        }
    }
    false
}

/// The corners of a camera's image at [`FRUSTUM_M`] along its view axis.
fn corners(cam: &Camera) -> [Option<Point3<f64>>; 4] {
    let (w, h) = (
        f64::from(cam.intrinsics.width),
        f64::from(cam.intrinsics.height),
    );
    let axis = cam.axis();
    [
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
    })
}

/// A camera's frustum: its centre joined to its image's corners, and those corners joined.
fn frustum(cam: &Camera, stroke: Stroke, line: &impl Fn(Point3<f64>, Point3<f64>, Stroke)) {
    let corners = corners(cam);
    let c = cam.centre();
    for (i, k) in corners.iter().enumerate() {
        let Some(k) = *k else { continue };
        line(c, k, stroke);
        if let Some(next) = corners[(i + 1) % 4] {
            line(k, next, stroke);
        }
    }
}

/// A frustum in dashes (a true camera).
fn dashed_frustum(
    cam: &Camera,
    stroke: Stroke,
    p: &crate::orbit::Projector,
    painter: &egui::Painter,
) {
    let corners = corners(cam);
    let c = cam.centre();
    let dash = |a: Point3<f64>, b: Point3<f64>| {
        if let Some(s) = p.segment(&a, &b) {
            painter.add(Shape::dashed_line(&s, stroke, 4.0, 3.0));
        }
    };
    for (i, k) in corners.iter().enumerate() {
        let Some(k) = *k else { continue };
        dash(c, k);
        if let Some(next) = corners[(i + 1) % 4] {
            dash(k, next);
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
