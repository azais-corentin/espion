//! The cameras' panels, laid out to fill the space under the 3D view: each one a header (its
//! badge, name, status, MAC and size, the less important dropped first when narrow) over its
//! image: its live picture if it sends one, with what that takes of the network, the sensor's
//! outline, the blobs of its frame in the newest set (of the picture's own frame when the board's
//! frames cannot be grouped, having no locked clock) with their board IDs
//! (those masked as ambient light as grey crosses), the tracked markers reprojected through
//! its calibration with a line to the blob each was triangulated from, and during a wand
//! session the cells of the image the wand has covered. Hovering a blob names it. A double
//! click (or its expand button) shows one camera alone; Escape goes back. A legend runs
//! underneath.

use std::{collections::HashMap, sync::Arc};

use eframe::egui::{
    self, Align2, Pos2, Rect, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use espion_calib::Mac;
use espion_proto::cam::{Blob, SUBPIXEL};
use espion_server::video::{self, Picture, VideoHealth};

use crate::{
    a11y::label,
    app::UiState,
    calib::CoverageView,
    fmt,
    ident::{self, Ident},
    theme::{
        self, AMBER, AMBIENT, CAPTION, COVERAGE, INK, LINE, SURFACE, TEXT, TEXT_DIM, TEXT_FAINT,
        Tone,
    },
    widgets::{self, Icon},
    worker::{Mode, View},
};

/// Gap between panels, points.
const GAP: f32 = 8.0;
/// A panel's header, points.
const HEADER: f32 = 28.0;
/// One line of the legend, points.
const LEGEND_ROW: f32 = 22.0;
/// The margin around a camera's sensor inside its panel, points.
const MARGIN: f32 = 8.0;
/// Window size of a board without a calibration or a state yet.
const DEFAULT_SIZE: (u16, u16) = (640, 400);
/// How near the pointer must be to a blob to name it, points.
const PICK: f32 = 9.0;

/// The legend's items: each one's text (its glyph is drawn by [`glyph`]).
const LEGEND_ITEMS: [&str; 3] = [
    "Blob and its ID",
    "Ambient light, ignored",
    "Tracked marker seen from here, line to its blob",
];

/// The width of the live pictures' switches in the legend, points.
const VIDEO_SWITCHES: f32 = 262.0;

/// The cameras' newest pictures as textures.
#[derive(Default)]
pub struct Pictures {
    shown: HashMap<Mac, Shown>,
    /// A decoded picture, reused.
    pixels: Vec<u8>,
}

struct Shown {
    picture: Arc<Picture>,
    texture: egui::TextureHandle,
    /// How much brighter than sent it is shown.
    gain: f32,
}

/// The brightness ([`video::level`]) a picture of the room is shown at, as far as [`GAIN_MAX`]
/// goes.
const SHOWN_LEVEL: f32 = 200.0;
/// The most a dark picture is brightened: beyond, only its noise shows.
const GAIN_MAX: f32 = 8.0;
/// How far each picture moves the gain towards its own, so that it does not flicker.
const GAIN_STEP: f32 = 0.1;

impl Pictures {
    /// The texture of `mac`'s picture `p`, decoded once, brightened if `brighten`; `None` for one
    /// that does not decode.
    fn texture(
        &mut self,
        ui: &Ui,
        mac: Mac,
        p: &Arc<Picture>,
        brighten: bool,
    ) -> Option<egui::TextureId> {
        if let Some(s) = self.shown.get(&mac)
            && Arc::ptr_eq(&s.picture, p)
        {
            return Some(s.texture.id());
        }
        if let Err(e) = p.pixels(&mut self.pixels) {
            tracing::warn!("camera {mac}, picture {}: {e}", p.frame);
            return None;
        }
        let gain = if brighten {
            let level = f32::from(video::level(&self.pixels)).max(1.0);
            let own = (SHOWN_LEVEL / level).clamp(1.0, GAIN_MAX);
            let last = self.shown.get(&mac).map_or(own, |s| s.gain);
            last + (own - last) * GAIN_STEP
        } else {
            1.0
        };
        if gain > 1.0 {
            // A float to integer cast saturates.
            let table: [u8; 256] = std::array::from_fn(|l| (l as f32 * gain) as u8);
            for l in &mut self.pixels {
                *l = table[usize::from(*l)];
            }
        }
        let size = [usize::from(p.width), usize::from(p.height)];
        let image = egui::ColorImage::from_gray(size, &self.pixels);
        let options = egui::TextureOptions::LINEAR;
        if let Some(s) = self.shown.get_mut(&mac) {
            s.texture.set(image, options);
            s.picture = p.clone();
            s.gain = gain;
            return Some(s.texture.id());
        }
        let texture = ui
            .ctx()
            .load_texture(format!("camera {mac}"), image, options);
        let id = texture.id();
        let picture = p.clone();
        self.shown.insert(
            mac,
            Shown {
                picture,
                texture,
                gain,
            },
        );
        Some(id)
    }
}

/// The widest image aspect (width over height) among the cameras.
fn aspect(view: &View, macs: &[Mac]) -> f32 {
    macs.iter()
        .map(|&m| {
            let (w, h) = window(view, m);
            f32::from(w) / f32::from(h.max(1))
        })
        .fold(0.0_f32, f32::max)
        .max(0.5)
}

/// The legend's height in `width`, points.
fn legend_height(ui: &Ui, view: &View, width: f32) -> f32 {
    let mut rows = 1;
    let mut x = 0.0;
    let mut items: Vec<f32> = LEGEND_ITEMS
        .iter()
        .map(|t| {
            ui.painter()
                .layout_no_wrap((*t).to_owned(), theme::body(CAPTION), TEXT_DIM)
                .size()
                .x
                + 34.0
        })
        .collect();
    if matches!(view.mode, Mode::Live { .. }) {
        items.push(VIDEO_SWITCHES);
    }
    if view.calib.session {
        items.push(170.0);
    }
    for w in items {
        if x > 0.0 && x + w > width {
            rows += 1;
            x = 0.0;
        }
        x += w;
    }
    rows as f32 * LEGEND_ROW + 4.0
}

/// The height the cameras fill in `width` when they may take up to `max_h`.
pub fn wanted_height(
    ui: &Ui,
    view: &View,
    ident: &Ident,
    s: &UiState,
    width: f32,
    max_h: f32,
) -> f32 {
    let macs = ident.macs();
    if macs.is_empty() || s.focus.is_some_and(|m| macs.contains(&m)) {
        return max_h;
    }
    let legend = legend_height(ui, view, width);
    let a = aspect(view, macs);
    let (cols, w) = layout(vec2(width, max_h - legend), macs.len(), a);
    let rows = macs.len().div_ceil(cols);
    let h = (w - 2.0 * MARGIN) / a + 2.0 * MARGIN + HEADER;
    (rows as f32 * h + (rows - 1) as f32 * GAP + legend + 4.0).min(max_h)
}

pub fn show(ui: &mut Ui, view: &View, ident: &Ident, s: &mut UiState) {
    let area = ui.max_rect();
    let macs: Vec<Mac> = ident.macs().to_vec();
    if macs.is_empty() {
        no_camera(ui, view, area);
        return;
    }
    let legend_h = legend_height(ui, view, area.width());
    let grid = Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - legend_h));
    if let Some(m) = s.focus.filter(|m| macs.contains(m)) {
        tile(ui, view, ident, s, m, grid, true);
    } else {
        s.focus = None;
        let a = aspect(view, &macs);
        let (cols, w) = layout(grid.size(), macs.len(), a);
        let h = (w - 2.0 * MARGIN) / a + 2.0 * MARGIN + HEADER;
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
        Rect::from_min_max(pos2(area.left(), area.bottom() - legend_h), area.max),
    );
}

/// The columns and panel width that make `n` panels of `aspect` (image width over height,
/// in a margin, under a header) largest in `size`.
fn layout(size: Vec2, n: usize, aspect: f32) -> (usize, f32) {
    let mut best = (1, 0.0_f32);
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let by_w = (size.x - (cols - 1) as f32 * GAP) / cols as f32;
        let by_h = ((size.y - (rows - 1) as f32 * GAP) / rows as f32 - HEADER - 2.0 * MARGIN)
            * aspect
            + 2.0 * MARGIN;
        let w = by_w.min(by_h);
        if w > best.1 {
            best = (cols, w);
        }
    }
    (best.0, best.1.max(80.0))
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
    let c = area.center() - vec2(0.0, 40.0);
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
                "If they still do not show, start the viewer with their addresses:",
            ],
        ),
    };
    p.text(c, Align2::CENTER_BOTTOM, title, theme::semibold(15.0), TEXT);
    let mut y = c.y + 10.0;
    for l in lines {
        p.text(
            pos2(c.x, y),
            Align2::CENTER_TOP,
            *l,
            theme::body(13.0),
            TEXT_DIM,
        );
        y += 20.0;
    }
    if matches!(
        view.mode,
        Mode::Live {
            simulated: false,
            ..
        }
    ) {
        let cmd = "espion-viewer --boards '[fe80::…%eth0]:5009,[fe80::…%eth0]:5009'";
        let r = Rect::from_center_size(pos2(c.x, y + 16.0), vec2(area.width().min(520.0), 24.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
            ui.vertical_centered(|ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(cmd).font(theme::mono(12.0)).color(TEXT))
                        .selectable(true),
                )
                .on_hover_text("Select and copy it, with your cameras' addresses");
            });
        });
    }
    let r = ui.interact(area, ui.scope_id().with("no camera"), Sense::hover());
    r.widget_info(|| {
        WidgetInfo::labeled(Role::Label, true, format!("{title}. {}", lines.join(" ")))
    });
}

/// The header's pieces, dropped right to left when the panel is narrow.
fn header(
    ui: &Ui,
    head: Rect,
    ident: &Ident,
    mac: Mac,
    status: &ident::CamStatus,
    size_text: &str,
) {
    let p = ui.painter();
    let name = ident.name(mac);
    let colour = ident.colour(mac);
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
    // Room between the badge and the expand button.
    let left = head.left() + 34.0;
    let right = head.right() - 32.0;
    let room = right - left;
    let font = theme::medium(13.0);
    let name_g = p.layout_no_wrap(name, font, TEXT);
    let pill_g = p.layout_no_wrap(
        status.label.to_owned(),
        theme::medium(CAPTION),
        status.tone.colour(),
    );
    let mac_g = p.layout_no_wrap(fmt::short_mac(mac), theme::mono(11.0), TEXT_FAINT);
    let size_g = p.layout_no_wrap(size_text.to_owned(), theme::body(CAPTION), TEXT_FAINT);
    let show_status = status.tone != Tone::Ok;
    // A bare dot says only "look here": kept for warnings and errors.
    let dot_ok = matches!(status.tone, Tone::Warn | Tone::Error);
    let pill_w = pill_g.size().x + 22.0;
    let dot_w = 12.0;
    let mut used = name_g.size().x;
    let fits = |used: f32, more: f32| used + 8.0 + more <= room;
    let mut with_pill = false;
    let mut with_dot = false;
    if show_status {
        if fits(used, pill_w) {
            with_pill = true;
            used += 8.0 + pill_w;
        } else if dot_ok && fits(used, dot_w) {
            with_dot = true;
            used += 8.0 + dot_w;
        }
    }
    let with_size = fits(used, size_g.size().x);
    if with_size {
        used += 8.0 + size_g.size().x;
    }
    let with_mac = fits(used, mac_g.size().x);
    let cy = head.center().y;
    if name_g.size().x <= room {
        let nw = name_g.size().x;
        p.galley(pos2(left, cy - name_g.size().y / 2.0), name_g, TEXT);
        if with_mac {
            p.galley(
                pos2(left + nw + 8.0, cy - mac_g.size().y / 2.0 + 0.5),
                mac_g,
                TEXT_FAINT,
            );
        }
    } else if dot_ok {
        with_dot = true;
    }
    let mut x = right;
    if with_size {
        x -= size_g.size().x;
        p.galley(pos2(x, cy - size_g.size().y / 2.0), size_g, TEXT_FAINT);
        x -= 8.0;
    }
    let c = status.tone.colour();
    if with_pill {
        let pill = Rect::from_min_size(pos2(x - pill_w, cy - 10.0), vec2(pill_w, 20.0));
        p.rect_filled(pill, 10.0, theme::alpha(c, 0.14));
        p.circle_filled(pos2(pill.left() + 9.0, pill.center().y), 3.0, c);
        p.galley(
            pos2(pill.left() + 16.0, pill.center().y - pill_g.size().y / 2.0),
            pill_g,
            c,
        );
    } else if with_dot {
        p.circle_filled(pos2(x - 5.0, cy), 4.5, c);
    }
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
    let status = ident::status(
        b,
        link,
        view.calib.drift(mac),
        camera.is_some(),
        None,
        view.calib.drift_limit_px,
    );
    let (w, h) = window(view, mac);

    let head = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER));
    let image = Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max);
    header(ui, head, ident, mac, &status, &format!("{w}×{h}"));

    // Expand or collapse.
    let button = Rect::from_min_size(
        pos2(head.right() - 28.0, head.top() + 2.0),
        vec2(24.0, 24.0),
    );
    let toggle = ui.interact(button, ui.scope_id().with(("expand", mac)), Sense::click());
    let label_text = if focused {
        "Back to all cameras (Escape)".to_owned()
    } else {
        format!("Show {name} alone (or double-click its image)")
    };
    toggle.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label_text));
    widgets::settle(ui, &toggle);
    let p = ui.painter();
    if toggle.hovered() || widgets::focused(ui, &toggle) {
        p.rect_filled(button, 6.0, theme::RAISED);
    }
    if widgets::focused(ui, &toggle) {
        p.rect_stroke(button, 6.0, Stroke::new(2.0, AMBER), StrokeKind::Outside);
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

    // The image: the sensor in a margin.
    let inside = image.shrink(MARGIN);
    let scale = (inside.width() / f32::from(w.max(1))).min(inside.height() / f32::from(h.max(1)));
    let pic = Rect::from_center_size(inside.center(), vec2(f32::from(w), f32::from(h)) * scale);
    let picture = b
        .and_then(|b| b.picture.as_ref())
        .filter(|p| s.layers.video && (p.width, p.height) == (w, h));
    let texture = picture.and_then(|p| s.pictures.texture(ui, mac, p, s.layers.room_light));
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
    if let Some(t) = texture {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        p.image(t, pic, uv, egui::Color32::WHITE);
    }
    p.rect_stroke(pic, 0.0, Stroke::new(1.0, LINE), StrokeKind::Outside);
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
    let pointer = response.hover_pos();
    let mut near: Option<(f32, String)> = None;
    let mut consider = |c: Pos2, text: String| {
        if let Some(ptr) = pointer {
            let d = c.distance(ptr);
            if d < PICK && near.as_ref().is_none_or(|(best, _)| d < *best) {
                near = Some((d, text));
            }
        }
    };
    // Grouped with the other cameras' frames, or this camera's alone.
    let alone = frame.is_none().then(|| {
        picture
            .and_then(|p| p.spots.as_ref())
            .or_else(|| b.and_then(|b| b.spots.as_ref()))
            .filter(|s| (s.width, s.height) == (w, h))
    });
    let alone = alone.flatten();
    let (found, masks): (&[Blob], &[bool]) = match (frame, alone) {
        (Some((_, bf)), _) => (&bf.blobs, &bf.ambient),
        (None, Some(s)) => (&s.blobs, &[]),
        (None, None) => (&[], &[]),
    };
    if frame.is_none() && alone.is_none() && texture.is_none() {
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
    let sub = f64::from(SUBPIXEL);
    for (j, blob) in found.iter().enumerate() {
        let (x, y) = (f64::from(blob.x) / sub, f64::from(blob.y) / sub);
        let c = at(x, y);
        if masks.get(j).copied().unwrap_or(false) {
            let arm = 3.5;
            let cross = Stroke::new(1.0, AMBIENT);
            p.line_segment([c - Vec2::splat(arm), c + Vec2::splat(arm)], cross);
            p.line_segment([c + vec2(-arm, arm), c + vec2(arm, -arm)], cross);
            let text = format!(
                "{name} blob {} (ID {}): ambient light, ignored; x {x:.1}, y {y:.1} px",
                j + 1,
                blob.id
            );
            consider(c, text.clone());
            label(ui, c, ("blob", mac, j), text);
            ambient += 1;
            continue;
        }
        let r = ((2.0 * f64::from(blob.width) / sub) as f32 * scale).max(3.0);
        p.circle_stroke(c, r, Stroke::new(1.2, colour));
        let text_at = c + vec2(r + 2.0, -2.0);
        if image.shrink(2.0).contains(text_at) && free(&mut placed, text_at) {
            p.text(
                text_at,
                Align2::LEFT_BOTTOM,
                blob.id.to_string(),
                theme::body(10.5),
                theme::alpha(colour, 0.85),
            );
        }
        let text = format!(
            "{name} blob {} (ID {}): x {x:.1}, y {y:.1} px, {:.1} px wide",
            j + 1,
            blob.id,
            f64::from(blob.width) / sub
        );
        consider(c, text.clone());
        label(ui, c, ("blob", mac, j), text);
        blobs += 1;
    }
    if let (Some((f, bf)), Some(cam), Some(i)) = (frame, camera, i) {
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
            let text = format!(
                "{name}: marker #{} seen here at x {:.1}, y {:.1} px, {}",
                m.id,
                q.x,
                q.y,
                residual.map_or("no blob".to_owned(), |r| format!(
                    "{} from its blob",
                    fmt::px(r)
                ))
            );
            consider(c, text.clone());
            label(ui, c, ("reprojection", mac, m.id), text);
            reprojected += 1;
        }
    }
    let traffic = b
        .filter(|_| texture.is_some())
        .map(|b| video_text(&b.video))
        .unwrap_or_default();
    if !traffic.is_empty() {
        let g = p.layout_no_wrap(traffic.clone(), theme::body(10.5), TEXT);
        let at = pic.left_bottom() + vec2(5.0, -5.0 - g.size().y);
        p.rect_filled(
            Rect::from_min_size(at, g.size()).expand2(vec2(4.0, 2.0)),
            3.0,
            theme::alpha(INK, 0.7),
        );
        p.galley(at, g, TEXT);
    }
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let summary = format!(
        "{}, {w}×{h}, {}: {}, {} ambient, {} reprojected{}{}",
        ident.long_name(mac),
        status.label,
        plural(blobs, "blob", "blobs"),
        ambient,
        plural(reprojected, "marker", "markers"),
        coverage.map_or(String::new(), |c| format!(
            ", wand coverage {} of {} cells",
            c.cells.iter().filter(|&&n| n > 0).count(),
            c.cells.len()
        )),
        if traffic.is_empty() {
            String::new()
        } else {
            format!(", video {traffic}")
        }
    );
    response.widget_info(|| WidgetInfo {
        label: Some(format!("{name} panel")),
        current_text_value: Some(summary.clone()),
        ..WidgetInfo::new(Role::Image)
    });
    let double = response.double_clicked();
    if let Some((_, text)) = near {
        let _ = response.on_hover_text_at_pointer(text);
    }
    if toggled || double {
        s.focus = if focused { None } else { Some(mac) };
    }
}

/// What a camera's video does: `58 fps, 12.3 Mbit/s`, and the pictures cut short since the start.
pub fn video_text(v: &VideoHealth) -> String {
    let mut t = format!("{} fps, {:.1} Mbit/s", v.fps, f64::from(v.kbps) / 1000.0);
    if v.cut > 0 {
        t.push_str(&format!(", {} lost", fmt::count(v.cut)));
    }
    t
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

/// The wand's coverage over the image: the grid's cells faintly outlined, each cell the wand
/// visited filled, more for more markers seen there (saturating at 20).
fn heat_map(painter: &egui::Painter, rect: Rect, c: &CoverageView) {
    let (cw, ch) = (
        rect.width() / c.cols.max(1) as f32,
        rect.height() / c.rows.max(1) as f32,
    );
    let grid = Stroke::new(1.0, theme::alpha(COVERAGE, 0.12));
    for col in 1..c.cols {
        let x = rect.left() + col as f32 * cw;
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], grid);
    }
    for row in 1..c.rows {
        let y = rect.top() + row as f32 * ch;
        painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
    }
    for (i, &n) in c.cells.iter().enumerate() {
        if n == 0 {
            continue;
        }
        let (col, row) = (i % c.cols, i / c.cols);
        let a = 0.16 + 0.30 * (n.min(20) as f32 / 20.0);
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

/// An item's mark in the legend.
fn glyph(p: &egui::Painter, i: usize, c: Pos2) {
    match i {
        0 => {
            p.circle_stroke(c, 4.0, Stroke::new(1.2, theme::CAMERA_COLOURS[0]));
        }
        1 => {
            let s = Stroke::new(1.0, AMBIENT);
            p.line_segment([c - Vec2::splat(3.5), c + Vec2::splat(3.5)], s);
            p.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], s);
        }
        _ => {
            let s = Stroke::new(1.5, AMBER);
            p.line_segment([c - Vec2::X * 4.5, c + Vec2::X * 4.5], s);
            p.line_segment([c - Vec2::Y * 4.5, c + Vec2::Y * 4.5], s);
        }
    }
}

/// What the marks in the panels mean, wrapping onto more lines when narrow, with the
/// live pictures' switches and the coverage's during a wand session.
fn legend(ui: &mut Ui, view: &View, s: &mut UiState, strip: Rect) {
    let mut x = strip.left() + 4.0;
    let mut y = strip.top() + 4.0 + LEGEND_ROW / 2.0;
    for (i, text) in LEGEND_ITEMS.iter().enumerate() {
        let g = ui
            .painter()
            .layout_no_wrap((*text).to_owned(), theme::body(CAPTION), TEXT_DIM);
        let w = g.size().x + 34.0;
        if x > strip.left() + 4.0 && x + w > strip.right() {
            x = strip.left() + 4.0;
            y += LEGEND_ROW;
        }
        let p = ui.painter();
        glyph(p, i, pos2(x + 6.0, y));
        p.galley(pos2(x + 16.0, y - g.size().y / 2.0), g, TEXT_DIM);
        x += w;
    }
    let r = ui.interact(strip, ui.scope_id().with("cam legend"), Sense::hover());
    r.widget_info(|| {
        WidgetInfo::labeled(
            Role::Label,
            true,
            "Camera legend: circle, a blob and its ID; grey cross, ambient light, ignored; \
             amber cross, a tracked marker seen from the camera, with a line to its blob",
        )
    });
    let live = matches!(view.mode, Mode::Live { .. });
    // A recording may have pictures.
    if live || view.boards.iter().any(|b| b.picture.is_some()) {
        if x > strip.left() + 4.0 && x + VIDEO_SWITCHES > strip.right() {
            x = strip.left() + 4.0;
            y += LEGEND_ROW;
        }
        let rest = Rect::from_min_size(
            pos2(x, y - LEGEND_ROW / 2.0),
            vec2(VIDEO_SWITCHES, LEGEND_ROW),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(rest), |ui| {
            ui.horizontal_centered(|ui| {
                // A take sets the cameras up itself.
                if view.takes.as_ref().is_some_and(|t| t.running.is_some()) {
                    ui.disable();
                }
                // The simulated cameras have none to turn off.
                if view
                    .boards
                    .iter()
                    .any(|b| b.state.is_some_and(|s| s.leds.is_some()))
                {
                    widgets::toggle(ui, &mut s.layers.leds, "LEDs").on_hover_text(
                        "Light the markers with the cameras' own infrared LEDs, in flashes of at \
                         most 0.5 ms with each frame. They are invisible: don't look into them \
                         from close by.",
                    );
                }
                widgets::toggle(ui, &mut s.layers.video, "Video").on_hover_text(if live {
                    "Each camera's live picture. The cameras share this computer's network link \
                     equally: a camera with a detailed picture sends it in lower quality."
                } else {
                    "Each camera's pictures, as recorded."
                });
                if s.layers.video && !live {
                    widgets::toggle(ui, &mut s.layers.room_light, "Brighten")
                        .on_hover_text("Brighten dark pictures here.");
                } else if s.layers.video {
                    widgets::toggle(ui, &mut s.layers.room_light, "Room light").on_hover_text(
                        "Expose the cameras for the room's light, and brighten a dark picture \
                         here, so that the room can be seen. Off: \
                         exposed for the markers under the cameras' own LEDs, which leaves the \
                         room dark.",
                    );
                }
            });
        });
        x += VIDEO_SWITCHES;
    }
    if view.calib.session {
        if x + 170.0 > strip.right() {
            x = strip.left() + 4.0;
            y += LEGEND_ROW;
        }
        let rest = Rect::from_min_size(pos2(x, y - LEGEND_ROW / 2.0), vec2(170.0, LEGEND_ROW));
        ui.scope_builder(egui::UiBuilder::new().max_rect(rest), |ui| {
            ui.horizontal_centered(|ui| {
                let (g, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                ui.painter()
                    .rect_filled(g, 2.0, theme::alpha(COVERAGE, 0.6));
                widgets::toggle(ui, &mut s.layers.coverage, "Wand coverage").on_hover_text(
                    "Where each camera has seen the wand: filled cells, brighter for more \
                     sightings. Each camera needs enough of its image covered.",
                );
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
