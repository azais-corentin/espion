//! The cameras' panels, laid out to fill the space under the 3D view: each one a header (its
//! badge, name, status, size) over its image: the blobs of its frame in the newest set with
//! their board IDs (those masked as ambient light as grey crosses), the tracked markers
//! reprojected through its calibration with a line to the blob each was triangulated from,
//! and during a wand session the cells of the image the wand has covered. A double click (or
//! its expand button) shows one camera alone; Escape goes back. A legend runs underneath.

use eframe::egui::{
    self, Align2, Pos2, Rect, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use espion_calib::Mac;
use espion_proto::cam::SUBPIXEL;

use crate::{
    a11y::label,
    app::UiState,
    calib::CoverageView,
    fmt,
    ident::{self, Ident},
    theme::{
        self, AMBER, AMBIENT, CAPTION, COVERAGE, INK, SURFACE, TEXT, TEXT_DIM, TEXT_FAINT, Tone,
    },
    widgets::{self, Icon},
    worker::{Mode, View},
};

/// Gap between panels, points.
const GAP: f32 = 8.0;
/// A panel's header, points.
const HEADER: f32 = 28.0;
/// The legend's strip, points.
const LEGEND: f32 = 26.0;
/// Window size of a board without a calibration or a state yet.
const DEFAULT_SIZE: (u16, u16) = (640, 400);

pub fn show(ui: &mut Ui, view: &View, ident: &Ident, s: &mut UiState) {
    let area = ui.max_rect();
    let macs: Vec<Mac> = ident.macs().to_vec();
    if macs.is_empty() {
        no_camera(ui, view, area);
        return;
    }
    let grid = Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - LEGEND));
    if let Some(m) = s.focus.filter(|m| macs.contains(m)) {
        tile(ui, view, ident, s, m, grid, true);
    } else {
        s.focus = None;
        let aspect = macs
            .iter()
            .map(|&m| {
                let (w, h) = window(view, m);
                f32::from(w) / f32::from(h.max(1))
            })
            .fold(0.0_f32, f32::max)
            .max(0.5);
        let (cols, w) = layout(grid.size(), macs.len(), aspect);
        let h = w / aspect + HEADER;
        let rows = macs.len().div_ceil(cols);
        let used = vec2(
            cols as f32 * w + (cols - 1) as f32 * GAP,
            rows as f32 * h + (rows - 1) as f32 * GAP,
        );
        let origin = pos2(grid.center().x - used.x / 2.0, grid.top());
        for (i, &m) in macs.iter().enumerate() {
            let (c, r) = (i % cols, i / cols);
            let rect = Rect::from_min_size(
                origin + vec2(c as f32 * (w + GAP), r as f32 * (h + GAP)),
                vec2(w, h),
            );
            tile(ui, view, ident, s, m, rect, false);
        }
    }
    legend(
        ui,
        view,
        s,
        Rect::from_min_max(pos2(area.left(), area.bottom() - LEGEND), area.max),
    );
}

/// The columns and panel width that make `n` panels of `aspect` (image width over height,
/// under a header) largest in `size`.
fn layout(size: Vec2, n: usize, aspect: f32) -> (usize, f32) {
    let mut best = (1, 0.0_f32);
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let by_w = (size.x - (cols - 1) as f32 * GAP) / cols as f32;
        let by_h = ((size.y - (rows - 1) as f32 * GAP) / rows as f32 - HEADER) * aspect;
        let w = by_w.min(by_h);
        if w > best.1 {
            best = (cols, w);
        }
    }
    (best.0, best.1.max(60.0))
}

/// The window's size of the camera: its calibration's, else its state's.
fn window(view: &View, mac: Mac) -> (u16, u16) {
    if let Some(c) = view.rig.cameras.iter().find(|c| c.mac == mac) {
        return (c.intrinsics.width, c.intrinsics.height);
    }
    view.boards
        .iter()
        .find(|b| b.mac == mac)
        .and_then(|b| b.state)
        .map_or(DEFAULT_SIZE, |s| (s.camera.width, s.camera.height))
}

fn no_camera(ui: &mut Ui, view: &View, area: Rect) {
    let p = ui.painter();
    p.rect_filled(area, 10.0, SURFACE);
    let c = area.center() - vec2(0.0, 30.0);
    let (title, lines): (&str, &[&str]) = match view.mode {
        Mode::Replay { .. } => (
            "Waiting for the recording's cameras",
            &["Play or step the replay."],
        ),
        Mode::Live {
            simulated: true, ..
        } => ("Starting the simulated cameras", &[]),
        Mode::Live { .. } => (
            "Looking for cameras",
            &[
                "Check that each camera is powered and its network cable is in.",
                "This computer must be on the cameras' network.",
                "To name them yourself, start with --boards and their addresses.",
            ],
        ),
    };
    p.text(c, Align2::CENTER_BOTTOM, title, theme::semibold(15.0), TEXT);
    for (i, l) in lines.iter().enumerate() {
        p.text(
            c + vec2(0.0, 10.0 + i as f32 * 20.0),
            Align2::CENTER_TOP,
            *l,
            theme::body(13.0),
            TEXT_DIM,
        );
    }
    let r = ui.interact(area, ui.scope_id().with("no camera"), Sense::hover());
    r.widget_info(|| {
        WidgetInfo::labeled(Role::Label, true, format!("{title}. {}", lines.join(" ")))
    });
}

#[expect(clippy::too_many_lines, reason = "one panel, drawn top to bottom")]
fn tile(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    s: &mut UiState,
    mac: Mac,
    rect: Rect,
    focused: bool,
) {
    let name = ident.name(mac);
    let colour = ident.colour(mac);
    let i = view.boards.iter().position(|b| b.mac == mac);
    let b = i.map(|i| &view.boards[i]);
    let link = b
        .and_then(|b| b.addr)
        .and_then(|a| view.links.iter().find(|(l, _)| *l == a))
        .map(|(_, s)| s);
    let camera = i.and_then(|i| view.cameras.get(i)).and_then(Option::as_ref);
    let status = ident::status(b, link, view.calib.drift(mac), camera.is_some(), None);
    let (w, h) = window(view, mac);

    // The header.
    let head = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER));
    let image = Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max);
    let p = ui.painter();
    p.rect_filled(
        head,
        egui::CornerRadius {
            nw: 8,
            ne: 8,
            sw: 0,
            se: 0,
        },
        SURFACE,
    );
    widgets::paint_badge(
        p,
        Rect::from_min_size(head.left_center() + vec2(8.0, -9.0), vec2(20.0, 18.0)),
        ident.number(mac),
        colour,
    );
    let title = p.text(
        head.left_center() + vec2(34.0, 0.0),
        Align2::LEFT_CENTER,
        &name,
        theme::medium(13.0),
        TEXT,
    );
    let mut right = head.right() - 4.0;
    // Expand or collapse.
    let button = Rect::from_min_size(pos2(right - 24.0, head.top() + 2.0), vec2(24.0, 24.0));
    right -= 28.0;
    let size_text = format!("{w}×{h}");
    let size_r = p.text(
        pos2(right, head.center().y),
        Align2::RIGHT_CENTER,
        &size_text,
        theme::body(CAPTION),
        TEXT_FAINT,
    );
    right = size_r.left() - 8.0;
    let room_for_mac = right - title.right() > 150.0;
    if status.tone != Tone::Ok {
        let colour = status.tone.colour();
        let g = p.layout_no_wrap(status.label.to_owned(), theme::medium(CAPTION), colour);
        let pill = Rect::from_min_size(
            pos2(right - g.size().x - 20.0, head.center().y - 10.0),
            vec2(g.size().x + 20.0, 20.0),
        );
        if pill.left() > title.right() + 6.0 {
            p.rect_filled(pill, 10.0, theme::alpha(colour, 0.14));
            p.circle_filled(pos2(pill.left() + 8.0, pill.center().y), 3.0, colour);
            p.galley(
                pos2(pill.left() + 14.0, pill.center().y - g.size().y / 2.0),
                g,
                colour,
            );
            right = pill.left() - 8.0;
        }
    }
    if room_for_mac && right - title.right() > 70.0 {
        p.text(
            title.right_center() + vec2(8.0, 0.5),
            Align2::LEFT_CENTER,
            fmt::short_mac(mac),
            theme::mono(11.0),
            TEXT_FAINT,
        );
    }
    let toggle = ui.interact(button, ui.scope_id().with(("expand", mac)), Sense::click());
    let label_text = if focused {
        "Back to all cameras (Escape)".to_owned()
    } else {
        format!("Show {name} alone")
    };
    toggle.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label_text));
    if toggle.hovered() {
        p.rect_filled(button, 6.0, theme::RAISED);
    }
    widgets::paint_icon(
        p,
        button.shrink(6.0),
        if focused {
            Icon::Collapse
        } else {
            Icon::Expand
        },
        if toggle.hovered() { TEXT } else { TEXT_DIM },
    );
    let toggled = toggle.clicked();
    let _ = toggle
        .on_hover_text(label_text)
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    // The image.
    let scale = (image.width() / f32::from(w.max(1))).min(image.height() / f32::from(h.max(1)));
    let pic = Rect::from_center_size(image.center(), vec2(f32::from(w), f32::from(h)) * scale);
    let p = ui.painter_at(image);
    p.rect_filled(
        image,
        egui::CornerRadius {
            nw: 0,
            ne: 0,
            sw: 8,
            se: 8,
        },
        INK,
    );
    let response = ui.interact(image, ui.scope_id().with(("camera", mac)), Sense::click());
    let coverage = view
        .calib
        .coverage(mac)
        .filter(|_| view.calib.session && s.layers.coverage);
    if let Some(c) = coverage {
        heat_map(&p, pic, c);
    }
    let border = if status.flagged() {
        Stroke::new(1.5, status.tone.colour())
    } else {
        Stroke::new(1.0, theme::alpha(colour, 0.45))
    };
    ui.painter()
        .rect_stroke(rect, 8.0, border, StrokeKind::Inside);
    // Pixel centres at integer coordinates: pixel (0, 0) covers -0.5..0.5.
    let at = |x: f64, y: f64| {
        pos2(
            pic.left() + (x as f32 + 0.5) * scale,
            pic.top() + (y as f32 + 0.5) * scale,
        )
    };
    let frame = i.and_then(|i| {
        view.frame.as_ref().and_then(|f| {
            f.set
                .frames
                .iter()
                .find(|bf| bf.board == i)
                .map(|bf| (f, bf))
        })
    });
    let mut blobs = 0;
    let mut ambient = 0;
    let mut reprojected = 0;
    let mut placed: Vec<Pos2> = Vec::new();
    match frame {
        None => {
            p.text(
                image.center(),
                Align2::CENTER_CENTER,
                if b.is_none() {
                    "Waiting for its first frame"
                } else {
                    "Not in the newest frame set"
                },
                theme::body(CAPTION),
                TEXT_FAINT,
            );
        }
        Some((f, bf)) => {
            let sub = f64::from(SUBPIXEL);
            for (j, blob) in bf.blobs.iter().enumerate() {
                let (x, y) = (f64::from(blob.x) / sub, f64::from(blob.y) / sub);
                let c = at(x, y);
                if bf.ambient.get(j).copied().unwrap_or(false) {
                    let arm = 3.5;
                    let cross = Stroke::new(1.0, AMBIENT);
                    p.line_segment([c - Vec2::splat(arm), c + Vec2::splat(arm)], cross);
                    p.line_segment([c + vec2(-arm, arm), c + vec2(arm, -arm)], cross);
                    label(
                        ui,
                        c,
                        ("blob", mac, j),
                        format!(
                            "{name} blob {} (ID {}): ambient, x {x:.2} y {y:.2} px",
                            j + 1,
                            blob.id
                        ),
                    );
                    ambient += 1;
                    continue;
                }
                let r = ((2.0 * f64::from(blob.width) / sub) as f32 * scale).max(3.0);
                p.circle_stroke(c, r, Stroke::new(1.2, colour));
                let text_at = c + vec2(r + 2.0, -2.0);
                if image.shrink(4.0).contains(text_at) && free(&mut placed, text_at) {
                    p.text(
                        text_at,
                        Align2::LEFT_BOTTOM,
                        blob.id.to_string(),
                        theme::body(10.5),
                        theme::alpha(colour, 0.85),
                    );
                }
                label(
                    ui,
                    c,
                    ("blob", mac, j),
                    format!(
                        "{name} blob {} (ID {}): x {x:.2} y {y:.2} px",
                        j + 1,
                        blob.id
                    ),
                );
                blobs += 1;
            }
            if let (Some(cam), Some(i)) = (camera, i) {
                for m in &f.markers {
                    let Some(q) = cam.project(&m.pos) else {
                        continue;
                    };
                    if !(-0.5..f64::from(w) - 0.5).contains(&q.x)
                        || !(-0.5..f64::from(h) - 0.5).contains(&q.y)
                    {
                        continue;
                    }
                    let c = at(q.x, q.y);
                    let arm = 4.5;
                    let cross = Stroke::new(1.5, AMBER);
                    p.line_segment([c - Vec2::X * arm, c + Vec2::X * arm], cross);
                    p.line_segment([c - Vec2::Y * arm, c + Vec2::Y * arm], cross);
                    // The blob this camera gave the marker's point, if it did.
                    let blob = m
                        .point
                        .and_then(|pi| f.points.get(pi))
                        .and_then(|pt| pt.views.iter().find(|v| v.board == i))
                        .and_then(|v| bf.blobs.get(v.blob));
                    let residual = blob.map(|blob| {
                        let sub = f64::from(SUBPIXEL);
                        let (x, y) = (f64::from(blob.x) / sub, f64::from(blob.y) / sub);
                        p.line_segment([c, at(x, y)], Stroke::new(1.0, AMBER));
                        (x - q.x).hypot(y - q.y)
                    });
                    label(
                        ui,
                        c,
                        ("reprojection", mac, m.id),
                        format!(
                            "{name} marker {}: reprojected x {:.2} y {:.2} px, {}",
                            m.id,
                            q.x,
                            q.y,
                            residual
                                .map_or("no blob".to_owned(), |r| format!("residual {r:.3} px"))
                        ),
                    );
                    reprojected += 1;
                }
            }
        }
    }
    let summary = format!(
        "{}, {w}×{h}, {}: {blobs} blobs, {ambient} ambient, {reprojected} markers reprojected{}",
        ident.long_name(mac),
        status.label,
        coverage.map_or(String::new(), |c| format!(
            ", wand coverage {} of {} cells",
            c.cells.iter().filter(|&&n| n > 0).count(),
            c.cells.len()
        ))
    );
    response.widget_info(|| WidgetInfo {
        label: Some(format!("{name} panel")),
        current_text_value: Some(summary.clone()),
        ..WidgetInfo::new(Role::Image)
    });
    let double = response.double_clicked();
    let _ = response.on_hover_text(format!(
        "{}\n{}\nDouble-click to {}",
        ident.long_name(mac),
        status.detail,
        if focused {
            "go back to all cameras"
        } else {
            "show it alone"
        }
    ));
    if toggled || double {
        s.focus = if focused { None } else { Some(mac) };
    }
}

/// Whether a label at `at` stays clear of the labels in `placed` (then it is added there).
fn free(placed: &mut Vec<Pos2>, at: Pos2) -> bool {
    let clear = placed
        .iter()
        .all(|p| (p.x - at.x).abs() > 18.0 || (p.y - at.y).abs() > 11.0);
    if clear {
        placed.push(at);
    }
    clear
}

/// The wand's coverage over the image: each cell the wand visited tinted, more for more
/// markers seen there (saturating at 20).
fn heat_map(painter: &egui::Painter, rect: Rect, c: &CoverageView) {
    let (cw, ch) = (
        rect.width() / c.cols.max(1) as f32,
        rect.height() / c.rows.max(1) as f32,
    );
    for (i, &n) in c.cells.iter().enumerate() {
        if n == 0 {
            continue;
        }
        let (col, row) = (i % c.cols, i / c.cols);
        let a = 0.06 + 0.16 * (n.min(20) as f32 / 20.0);
        painter.rect_filled(
            Rect::from_min_size(
                pos2(rect.left() + col as f32 * cw, rect.top() + row as f32 * ch),
                vec2(cw, ch),
            ),
            0.0,
            theme::alpha(COVERAGE, a),
        );
    }
}

/// What the marks in the panels mean, with the coverage's switch during a wand session.
fn legend(ui: &mut Ui, view: &View, s: &mut UiState, strip: Rect) {
    let mut x = strip.left() + 4.0;
    let y = strip.center().y + 2.0;
    let item = |ui: &mut Ui, x: &mut f32, glyph: &dyn Fn(&egui::Painter, Pos2), text: &str| {
        let p = ui.painter();
        glyph(p, pos2(*x + 6.0, y));
        let r = p.text(
            pos2(*x + 16.0, y),
            Align2::LEFT_CENTER,
            text,
            theme::body(CAPTION),
            TEXT_DIM,
        );
        *x = r.right() + 18.0;
    };
    item(
        ui,
        &mut x,
        &|p, c| {
            p.circle_stroke(c, 4.0, Stroke::new(1.2, theme::CAMERA_COLOURS[0]));
        },
        "Blob and its ID",
    );
    item(
        ui,
        &mut x,
        &|p, c| {
            let s = Stroke::new(1.0, AMBIENT);
            p.line_segment([c - Vec2::splat(3.5), c + Vec2::splat(3.5)], s);
            p.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], s);
        },
        "Ambient light, ignored",
    );
    item(
        ui,
        &mut x,
        &|p, c| {
            let s = Stroke::new(1.5, AMBER);
            p.line_segment([c - Vec2::X * 4.5, c + Vec2::X * 4.5], s);
            p.line_segment([c - Vec2::Y * 4.5, c + Vec2::Y * 4.5], s);
        },
        "Tracked marker seen from here, line to its blob",
    );
    let r = ui.interact(strip, ui.scope_id().with("cam legend"), Sense::hover());
    r.widget_info(|| {
        WidgetInfo::labeled(
            Role::Label,
            true,
            "Camera legend: circle, a blob and its ID; grey cross, ambient light, ignored; amber cross, a tracked marker seen from the camera, with a line to its blob",
        )
    });
    if view.calib.session {
        let rest = Rect::from_min_max(pos2(x, strip.top()), strip.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(rest), |ui| {
            ui.horizontal_centered(|ui| {
                let (g, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                ui.painter()
                    .rect_filled(g, 2.0, theme::alpha(COVERAGE, 0.5));
                widgets::toggle(ui, &mut s.layers.coverage, "Wand coverage");
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_fills_the_space() {
        // Five 16:10 panels in a wide, low strip: one row.
        let (cols, w) = layout(vec2(1400.0, 260.0), 5, 1.6);
        assert_eq!(cols, 5);
        assert!(w > 250.0);
        // In a tall, narrow column: one per row.
        let (cols, _) = layout(vec2(300.0, 1200.0), 5, 1.6);
        assert_eq!(cols, 1);
        // In a square: a grid.
        let (cols, _) = layout(vec2(900.0, 700.0), 5, 1.6);
        assert!((2..=3).contains(&cols));
    }
}
