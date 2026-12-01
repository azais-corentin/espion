//! One small panel per board, in the shape of its camera's window: the blobs of its frame in
//! the newest set with their board IDs (those masked as ambient light as grey crosses), the
//! tracked markers reprojected through its calibration with a residual line to the blob each
//! was triangulated from, and during a wand session the cells of the image the wand has
//! covered.

use eframe::egui::{
    self, Align2, Color32, FontId, Rect, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo,
    pos2,
};
use espion_proto::cam::SUBPIXEL;
use espion_server::pipeline::BoardHealth;

use crate::{
    a11y::label,
    calib::CoverageView,
    style::{self, Colours},
    worker::View,
};

/// Narrowest panel, points.
const MIN_WIDTH: f32 = 220.0;
/// Gap between panels, points.
const GAP: f32 = 8.0;
/// Window size of a board without a calibration or a state yet.
const DEFAULT_SIZE: (u16, u16) = (640, 400);

/// The panels, as many per row as fit at [`MIN_WIDTH`].
pub fn show(ui: &mut Ui, view: &View, colours: &Colours) {
    let n = view.boards.len();
    if n == 0 {
        ui.label("No board has answered yet.");
        return;
    }
    let width = ui.available_width();
    let per_row = (((width + GAP) / (MIN_WIDTH + GAP)).floor() as usize).clamp(1, n);
    let panel_w = (width - GAP * (per_row - 1) as f32) / per_row as f32;
    for start in (0..n).step_by(per_row) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for i in start..(start + per_row).min(n) {
                panel(ui, view, i, panel_w, colours);
            }
        });
        ui.add_space(GAP);
    }
}

/// The window's size of board `i`: its calibration's, else its state's.
fn window(view: &View, i: usize) -> (u16, u16) {
    if let Some(Some(c)) = view.cameras.get(i) {
        return (c.intrinsics.width, c.intrinsics.height);
    }
    view.boards[i]
        .state
        .map_or(DEFAULT_SIZE, |s| (s.camera.width, s.camera.height))
}

fn panel(ui: &mut Ui, view: &View, i: usize, width: f32, colours: &Colours) {
    let b: &BoardHealth = &view.boards[i];
    let (w, h) = window(view, i);
    let scale = width / f32::from(w.max(1));
    let size = Vec2::new(width, f32::from(h) * scale);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    let colour = if style::flagged(b, view.calib.drift(b.mac)) {
        style::FLAGGED
    } else {
        colours.of(b.mac)
    };
    painter.rect_filled(rect, 2.0, style::BACKGROUND);
    let coverage = view.calib.coverage(b.mac).filter(|_| view.calib.session);
    if let Some(c) = coverage {
        heat_map(&painter, rect, c);
    }
    painter.rect_stroke(rect, 2.0, Stroke::new(1.5, colour), StrokeKind::Inside);
    // Pixel centres at integer coordinates: pixel (0, 0) covers -0.5..0.5.
    let at = |x: f64, y: f64| {
        pos2(
            rect.left() + (x as f32 + 0.5) * scale,
            rect.top() + (y as f32 + 0.5) * scale,
        )
    };
    let frame = view.frame.as_ref().and_then(|f| {
        f.set
            .frames
            .iter()
            .find(|bf| bf.board == i)
            .map(|bf| (f, bf))
    });
    let camera = view.cameras.get(i).and_then(Option::as_ref);

    let mut title = format!("{} {w}x{h}", b.mac);
    if camera.is_none() {
        title.push_str(", uncalibrated");
    }
    match frame {
        None => title.push_str(", not in this set"),
        Some((_, bf)) if bf.dark => title.push_str(", dark"),
        Some((_, bf)) if !bf.locked => title.push_str(", unlocked"),
        _ => {}
    }
    painter.text(
        rect.left_top() + Vec2::new(6.0, 4.0),
        Align2::LEFT_TOP,
        &title,
        FontId::proportional(11.0),
        colour,
    );

    let mut blobs = 0;
    let mut ambient = 0;
    let mut reprojected = 0;
    if let Some((f, bf)) = frame {
        let sub = f64::from(SUBPIXEL);
        for (j, blob) in bf.blobs.iter().enumerate() {
            let (x, y) = (f64::from(blob.x) / sub, f64::from(blob.y) / sub);
            let p = at(x, y);
            if bf.ambient.get(j).copied().unwrap_or(false) {
                let arm = 3.5;
                let cross = Stroke::new(1.0, style::AMBIENT);
                painter.line_segment([p - Vec2::splat(arm), p + Vec2::splat(arm)], cross);
                painter.line_segment([p + Vec2::new(-arm, arm), p + Vec2::new(arm, -arm)], cross);
                label(
                    ui,
                    p,
                    ("blob", b.mac, j),
                    format!(
                        "Camera {} blob {} (ID {}): ambient, x {x:.2} y {y:.2} px",
                        b.mac,
                        j + 1,
                        blob.id
                    ),
                );
                ambient += 1;
                continue;
            }
            let r = (2.0 * f64::from(blob.width) / sub) as f32 * scale;
            painter.circle_stroke(p, r.max(3.0), Stroke::new(1.0, colour));
            painter.text(
                p + Vec2::new(r.max(3.0) + 2.0, -2.0),
                Align2::LEFT_BOTTOM,
                blob.id.to_string(),
                FontId::monospace(10.0),
                colour,
            );
            label(
                ui,
                p,
                ("blob", b.mac, j),
                format!(
                    "Camera {} blob {} (ID {}): x {x:.2} y {y:.2} px",
                    b.mac,
                    j + 1,
                    blob.id
                ),
            );
            blobs += 1;
        }
        if let Some(cam) = camera {
            for m in &f.markers {
                let Some(q) = cam.project(&m.pos) else {
                    continue;
                };
                if !(-0.5..f64::from(w) - 0.5).contains(&q.x)
                    || !(-0.5..f64::from(h) - 0.5).contains(&q.y)
                {
                    continue;
                }
                let p = at(q.x, q.y);
                let arm = 4.0;
                let cross = Stroke::new(1.5, style::MARKER);
                painter.line_segment([p - Vec2::X * arm, p + Vec2::X * arm], cross);
                painter.line_segment([p - Vec2::Y * arm, p + Vec2::Y * arm], cross);
                // The blob this camera gave the marker's point, if it did.
                let blob = m
                    .point
                    .and_then(|pi| f.points.get(pi))
                    .and_then(|pt| pt.views.iter().find(|v| v.board == i))
                    .and_then(|v| bf.blobs.get(v.blob));
                let residual = blob.map(|blob| {
                    let sub = f64::from(SUBPIXEL);
                    let (x, y) = (f64::from(blob.x) / sub, f64::from(blob.y) / sub);
                    painter.line_segment([p, at(x, y)], Stroke::new(1.0, style::MARKER));
                    (x - q.x).hypot(y - q.y)
                });
                let name = format!(
                    "Camera {} marker {}: reprojected x {:.2} y {:.2} px, {}",
                    b.mac,
                    m.id,
                    q.x,
                    q.y,
                    residual.map_or("no blob".to_owned(), |r| format!("residual {r:.3} px"))
                );
                label(ui, p, ("reprojection", b.mac, m.id), name);
                reprojected += 1;
            }
        }
    }
    response.widget_info(|| WidgetInfo {
        label: Some(format!("Camera {} panel", b.mac)),
        current_text_value: Some(format!(
            "{title}: {blobs} blobs, {ambient} ambient, {reprojected} markers reprojected{}",
            coverage.map_or(String::new(), |c| format!(
                ", wand coverage {} of {} cells",
                c.cells.iter().filter(|&&n| n > 0).count(),
                c.cells.len()
            ))
        )),
        ..WidgetInfo::new(Role::Image)
    });
}

/// The wand's coverage over the panel: each cell the wand visited tinted, more for more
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
        let alpha = 30 + (n.min(20) * 4) as u8;
        painter.rect_filled(
            Rect::from_min_size(
                pos2(rect.left() + col as f32 * cw, rect.top() + row as f32 * ch),
                Vec2::new(cw, ch),
            )
            .shrink(0.5),
            0.0,
            Color32::from_rgba_unmultiplied(70, 150, 255, alpha),
        );
    }
}
