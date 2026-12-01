//! The viewer's own controls, painted with egui's painter in the [`theme`]'s tokens: buttons,
//! icon buttons, pills, camera badges, cards, key/value rows, meters, stat tiles, a switch, a
//! segmented choice, the replay's scrubber, a checklist row, a spinner. Each one names itself
//! for accessibility (and the egui MCP tools) by its visible text, or by what it shows.

use std::f32::consts::TAU;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Frame, Id, Margin, Pos2, Rect, Response, Role,
    Sense, Shape, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, pos2, text::LayoutJob, vec2,
};

use crate::theme::{
    self, AMBER, BODY, CAPTION, HAIRLINE, INK, LINE, METRIC, ON_AMBER, RAISED, SURFACE, TEXT,
    TEXT_DIM, TEXT_FAINT, TITLE, Tone, alpha, mix,
};

/// Icons, drawn as strokes in a square.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    StepForward,
    StepBack,
    Restart,
    /// Back to the start: a bar and a triangle pointing at it.
    ToStart,
    Loop,
    /// A list: the activity log.
    List,
    Recenter,
    PanelLeft,
    PanelRight,
    Check,
    Warn,
    ChevronDown,
    ChevronRight,
    Layers,
    Expand,
    Collapse,
}

/// Paints `icon` in `rect` (a square) with `colour`.
pub fn paint_icon(p: &egui::Painter, rect: Rect, icon: Icon, colour: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 2.0;
    let at = |x: f32, y: f32| pos2(c.x + x * s, c.y + y * s);
    let stroke = Stroke::new((s * 0.16).clamp(1.3, 2.0), colour);
    let poly = |pts: Vec<Pos2>| {
        p.add(Shape::convex_polygon(pts, colour, Stroke::NONE));
    };
    let line = |pts: Vec<Pos2>| {
        p.add(Shape::line(pts, stroke));
    };
    match icon {
        Icon::Play => poly(vec![at(-0.45, -0.6), at(0.65, 0.0), at(-0.45, 0.6)]),
        Icon::Pause => {
            for x in [-0.42, 0.18] {
                p.rect_filled(
                    Rect::from_min_max(at(x, -0.55), at(x + 0.26, 0.55)),
                    1.0,
                    colour,
                );
            }
        }
        Icon::StepForward => {
            poly(vec![at(-0.55, -0.55), at(0.3, 0.0), at(-0.55, 0.55)]);
            p.rect_filled(
                Rect::from_min_max(at(0.36, -0.55), at(0.56, 0.55)),
                1.0,
                colour,
            );
        }
        Icon::StepBack => {
            poly(vec![at(0.55, -0.55), at(-0.3, 0.0), at(0.55, 0.55)]);
            p.rect_filled(
                Rect::from_min_max(at(-0.56, -0.55), at(-0.36, 0.55)),
                1.0,
                colour,
            );
        }
        Icon::ToStart => {
            p.rect_filled(
                Rect::from_min_max(at(-0.72, -0.55), at(-0.54, 0.55)),
                1.0,
                colour,
            );
            poly(vec![at(0.05, -0.55), at(-0.5, 0.0), at(0.05, 0.55)]);
            poly(vec![at(0.65, -0.55), at(0.1, 0.0), at(0.65, 0.55)]);
        }
        Icon::List => {
            for y in [-0.45, 0.0, 0.45] {
                p.circle_filled(at(-0.6, y), s * 0.09, colour);
                line(vec![at(-0.35, y), at(0.65, y)]);
            }
        }
        Icon::Restart | Icon::Loop => {
            let (start, end) = if icon == Icon::Restart {
                (-0.6 * TAU / 2.0, 0.75 * TAU)
            } else {
                (0.1 * TAU, 0.95 * TAU)
            };
            let pts: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let a = start + (end - start) * i as f32 / 20.0;
                    at(0.55 * a.cos(), 0.55 * a.sin())
                })
                .collect();
            let tip = pts[pts.len() - 1];
            line(pts);
            let a = end;
            let (dx, dy) = (-a.sin(), a.cos());
            let (nx, ny) = (a.cos(), a.sin());
            let q =
                |u: f32, v: f32| pos2(tip.x + (dx * u + nx * v) * s, tip.y + (dy * u + ny * v) * s);
            poly(vec![q(0.42, 0.0), q(-0.12, 0.34), q(-0.12, -0.34)]);
        }
        Icon::Recenter => {
            p.circle_stroke(c, s * 0.42, stroke);
            for (x0, y0, x1, y1) in [
                (0.0, -0.95, 0.0, -0.6),
                (0.0, 0.6, 0.0, 0.95),
                (-0.95, 0.0, -0.6, 0.0),
                (0.6, 0.0, 0.95, 0.0),
            ] {
                line(vec![at(x0, y0), at(x1, y1)]);
            }
            p.circle_filled(c, s * 0.12, colour);
        }
        Icon::PanelLeft | Icon::PanelRight => {
            let r = Rect::from_min_max(at(-0.8, -0.65), at(0.8, 0.65));
            p.rect_stroke(r, 2.0, stroke, StrokeKind::Middle);
            let x = if icon == Icon::PanelLeft { -0.25 } else { 0.25 };
            line(vec![at(x, -0.65), at(x, 0.65)]);
            let (x0, x1) = if icon == Icon::PanelLeft {
                (-0.8, -0.25)
            } else {
                (0.25, 0.8)
            };
            p.rect_filled(
                Rect::from_min_max(at(x0, -0.65), at(x1, 0.65)),
                1.0,
                alpha(colour, 0.35),
            );
        }
        Icon::Check => line(vec![at(-0.55, 0.02), at(-0.15, 0.42), at(0.58, -0.4)]),
        Icon::Warn => {
            p.add(Shape::closed_line(
                vec![at(0.0, -0.75), at(0.75, 0.6), at(-0.75, 0.6)],
                stroke,
            ));
            line(vec![at(0.0, -0.25), at(0.0, 0.15)]);
            p.circle_filled(at(0.0, 0.38), s * 0.09, colour);
        }
        Icon::ChevronDown => line(vec![at(-0.45, -0.2), at(0.0, 0.25), at(0.45, -0.2)]),
        Icon::ChevronRight => line(vec![at(-0.2, -0.45), at(0.25, 0.0), at(-0.2, 0.45)]),
        Icon::Layers => {
            for dy in [-0.3, 0.05, 0.4] {
                p.add(Shape::closed_line(
                    vec![
                        at(0.0, dy - 0.32),
                        at(0.7, dy),
                        at(0.0, dy + 0.32),
                        at(-0.7, dy),
                    ],
                    stroke,
                ));
            }
        }
        Icon::Expand | Icon::Collapse => {
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let (corner, a, b) = if icon == Icon::Expand {
                    (
                        at(sx * 0.75, sy * 0.75),
                        at(sx * 0.75, sy * 0.3),
                        at(sx * 0.3, sy * 0.75),
                    )
                } else {
                    (
                        at(sx * 0.25, sy * 0.25),
                        at(sx * 0.25, sy * 0.7),
                        at(sx * 0.7, sy * 0.25),
                    )
                };
                line(vec![a, corner, b]);
            }
        }
    }
}

/// Whether `r` holds the keyboard focus. Unlike `Response::has_focus`, this does not also
/// need the window to have the system's focus, so the ring stays visible while another
/// window (a terminal, a screenshot tool) is in front.
pub fn focused(ui: &Ui, r: &Response) -> bool {
    ui.memory(|m| m.has_focus(r.id))
}

/// Keyboard focus is scrolled into view and ringed; a pointer click does not leave the ring
/// behind (the focus goes back).
fn focus_ring(ui: &Ui, r: &Response, radius: f32) {
    settle(ui, r);
    if focused(ui, r) {
        ui.painter().rect_stroke(
            r.rect.expand(2.0),
            radius + 2.0,
            Stroke::new(2.0, AMBER),
            StrokeKind::Outside,
        );
    }
}

/// See [`focus_ring`].
pub fn settle(ui: &Ui, r: &Response) {
    if r.gained_focus() {
        r.scroll_to_me(None);
    }
    if r.clicked() && ui.input(|i| i.pointer.any_released()) {
        r.surrender_focus();
    }
}

/// A square button with an icon; `label` names it and is its tooltip.
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool, on: bool) -> Response {
    let size = Vec2::splat(30.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, r) = ui.allocate_exact_size(size, sense);
    r.widget_info(|| {
        if on {
            WidgetInfo::selected(Role::Button, enabled, true, label)
        } else {
            WidgetInfo::labeled(Role::Button, enabled, label)
        }
    });
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hot = enabled && (r.hovered() || focused(ui, &r));
        let fill = if on {
            alpha(AMBER, 0.16)
        } else if r.is_pointer_button_down_on() && enabled {
            mix(RAISED, TEXT, 0.12)
        } else if hot {
            RAISED
        } else {
            Color32::TRANSPARENT
        };
        p.rect_filled(rect, 6.0, fill);
        let colour = if !enabled {
            TEXT_FAINT
        } else if on {
            AMBER
        } else if hot {
            TEXT
        } else {
            TEXT_DIM
        };
        paint_icon(p, rect.shrink(8.0), icon, colour);
        focus_ring(ui, &r, 6.0);
    }
    let r = r.on_hover_text(label);
    if enabled {
        r.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        r
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The one action that moves the work on.
    Primary,
    Secondary,
    /// Low-key, for actions beside a primary one.
    Quiet,
    /// Breaks something on purpose (the simulation's faults).
    Danger,
}

/// A text button, with an optional leading icon.
pub fn button(ui: &mut Ui, text: &str, icon: Option<Icon>, kind: Kind, enabled: bool) -> Response {
    let font = theme::medium(BODY);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    let pad = 12.0;
    let icon_w = if icon.is_some() { 18.0 } else { 0.0 };
    let size = vec2(galley.size().x + 2.0 * pad + icon_w, 30.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, r) = ui.allocate_exact_size(size, sense);
    r.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, text));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hot = enabled && (r.hovered() || focused(ui, &r));
        let down = enabled && r.is_pointer_button_down_on();
        let (fill, stroke, fg) = match kind {
            Kind::Primary => (
                if down {
                    mix(AMBER, INK, 0.15)
                } else if hot {
                    mix(AMBER, TEXT, 0.2)
                } else {
                    AMBER
                },
                Stroke::NONE,
                ON_AMBER,
            ),
            Kind::Secondary => (
                if hot { mix(RAISED, TEXT, 0.07) } else { RAISED },
                Stroke::new(1.0, if hot { mix(LINE, TEXT, 0.3) } else { LINE }),
                TEXT,
            ),
            Kind::Quiet => (
                if hot { RAISED } else { Color32::TRANSPARENT },
                Stroke::NONE,
                if hot { TEXT } else { TEXT_DIM },
            ),
            Kind::Danger => (
                alpha(theme::ERROR, if hot { 0.22 } else { 0.12 }),
                Stroke::new(1.0, alpha(theme::ERROR, 0.55)),
                mix(theme::ERROR, TEXT, 0.3),
            ),
        };
        let (fill, stroke, fg) = if enabled {
            (fill, stroke, fg)
        } else {
            (
                if kind == Kind::Quiet {
                    Color32::TRANSPARENT
                } else {
                    mix(RAISED, theme::BG, 0.4)
                },
                Stroke::new(1.0, HAIRLINE),
                TEXT_FAINT,
            )
        };
        p.rect(rect, 6.0, fill, stroke, StrokeKind::Inside);
        let mut x = rect.left() + pad;
        if let Some(i) = icon {
            paint_icon(
                p,
                Rect::from_center_size(pos2(x + 6.0, rect.center().y), Vec2::splat(12.0)),
                i,
                fg,
            );
            x += icon_w;
        }
        p.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
        focus_ring(ui, &r, 6.0);
    }
    if enabled {
        r.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        r
    }
}

/// A rounded tag in a tone: a status.
pub fn pill(ui: &mut Ui, text: &str, tone: Tone) -> Response {
    pill_with(ui, text, tone, false)
}

/// A pill that is also a button (`clickable`): focusable, ringed when focused.
pub fn pill_with(ui: &mut Ui, text: &str, tone: Tone, clickable: bool) -> Response {
    let font = theme::medium(CAPTION);
    let colour = tone.colour();
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, colour);
    let size = vec2(galley.size().x + 22.0, 20.0);
    let sense = if clickable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, r) = ui.allocate_exact_size(size, sense);
    r.widget_info(|| {
        WidgetInfo::labeled(
            if clickable { Role::Button } else { Role::Label },
            true,
            text,
        )
    });
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hot = clickable && r.hovered();
        p.rect_filled(rect, 10.0, alpha(colour, if hot { 0.24 } else { 0.14 }));
        p.circle_filled(pos2(rect.left() + 9.0, rect.center().y), 3.0, colour);
        p.galley(
            pos2(rect.left() + 16.0, rect.center().y - galley.size().y / 2.0),
            galley,
            colour,
        );
        if clickable {
            focus_ring(ui, &r, 10.0);
        }
    }
    r
}

/// Paints a camera's badge: its number on its colour.
pub fn paint_badge(p: &egui::Painter, rect: Rect, number: usize, colour: Color32) {
    p.rect_filled(rect, 4.0, colour);
    p.text(
        rect.center() - vec2(0.0, rect.height() * 0.06),
        Align2::CENTER_CENTER,
        number.to_string(),
        theme::semibold(rect.height() * 0.68),
        INK,
    );
}

/// A camera's badge as a widget, `name` (e.g. "Cam 2") its label.
pub fn badge(ui: &mut Ui, number: usize, colour: Color32, name: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(20.0, 18.0), Sense::hover());
    r.widget_info(|| WidgetInfo::labeled(Role::Label, true, name));
    paint_badge(ui.painter(), rect, number, colour);
    r
}

/// Text that fits `width`, cut with an ellipsis.
pub fn truncated(
    ui: &Ui,
    text: &str,
    font: FontId,
    colour: Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, colour);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(8.0));
    ui.painter().layout_job(job)
}

/// A card: a titled group on the chrome. `trailing` goes on the title's right.
pub fn card<R>(
    ui: &mut Ui,
    title: &str,
    trailing: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui) -> R,
) -> R {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(10.0)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(title)
                        .font(theme::semibold(TITLE))
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), trailing);
            });
            ui.add_space(4.0);
            body(ui)
        })
        .inner
}

/// A row that opens and closes what follows it; `header` paints the row's content (after the
/// chevron). The state is kept under `id`.
pub fn disclosure(
    ui: &mut Ui,
    id: Id,
    default_open: bool,
    label: &str,
    header: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui),
) {
    let mut open = ui.data_mut(|d| *d.get_persisted_mut_or(id, default_open));
    let row = ui
        .horizontal(|ui| {
            ui.set_min_height(28.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
            paint_icon(
                ui.painter(),
                rect.shrink(2.0),
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                TEXT_DIM,
            );
            header(ui);
        })
        .response;
    let r = ui.interact(row.rect, id.with("row"), Sense::click());
    r.widget_info(|| {
        WidgetInfo::selected(
            Role::DisclosureTriangle,
            true,
            open,
            format!("{label} ({})", if open { "open" } else { "closed" }),
        )
    });
    if r.hovered() {
        ui.painter()
            .rect_filled(row.rect.expand2(vec2(4.0, 1.0)), 6.0, alpha(TEXT, 0.04));
    }
    if r.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_persisted(id, open));
    }
    focus_ring(ui, &r, 6.0);
    let _ = r.on_hover_cursor(CursorIcon::PointingHand);
    if open {
        body(ui);
    }
}

/// One key/value row: the key on the left, the value right-aligned in `tone`; `scope` makes
/// its accessible name unique (e.g. "Cam 2"), `tip` explains the key.
pub fn kv(ui: &mut Ui, scope: &str, key: &str, value: &str, tone: Option<Tone>, tip: &str) {
    let width = ui.available_width();
    let (rect, r) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
    r.widget_info(|| {
        WidgetInfo::labeled(
            Role::Label,
            true,
            if scope.is_empty() {
                format!("{key}: {value}")
            } else {
                format!("{scope} {key}: {value}")
            },
        )
    });
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let colour = tone.map_or(TEXT, Tone::colour);
        let v = truncated(ui, value, theme::body(BODY), colour, width * 0.62);
        let vw = v.size().x;
        let k = truncated(ui, key, theme::body(BODY), TEXT_DIM, width - vw - 12.0);
        p.galley(
            pos2(rect.left(), rect.center().y - k.size().y / 2.0),
            k,
            TEXT_DIM,
        );
        p.galley(
            pos2(rect.right() - vw, rect.center().y - v.size().y / 2.0),
            v,
            colour,
        );
    }
    if !tip.is_empty() {
        r.on_hover_text(tip);
    }
}

/// A bar `frac` full (0–1) in `tone`, with a tick at `need` (the share that is enough).
pub fn meter(ui: &mut Ui, width: f32, frac: f32, need: Option<f32>, colour: Color32) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 6.0));
        p.rect_filled(track, 3.0, RAISED);
        let f = frac.clamp(0.0, 1.0);
        if f > 0.0 {
            let mut fill = track;
            fill.set_right(track.left() + track.width() * f);
            p.rect_filled(fill, 3.0, colour);
        }
        if let Some(n) = need {
            let x = track.left() + track.width() * n.clamp(0.0, 1.0);
            p.line_segment(
                [pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)],
                Stroke::new(1.5, TEXT),
            );
        }
    }
    r
}

/// A tile with a small label over a large figure; `scope` names it.
pub fn stat(
    ui: &mut Ui,
    width: f32,
    label: &str,
    value: &str,
    unit: &str,
    tone: Option<Tone>,
    tip: &str,
) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 52.0), Sense::hover());
    r.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{label}: {value} {unit}")));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, 8.0, theme::INK);
        p.text(
            rect.left_top() + vec2(10.0, 7.0),
            Align2::LEFT_TOP,
            label,
            theme::body(CAPTION),
            TEXT_DIM,
        );
        let colour = tone.map_or(TEXT, Tone::colour);
        let v = p.text(
            rect.left_bottom() + vec2(10.0, -6.0),
            Align2::LEFT_BOTTOM,
            value,
            theme::semibold(if width < 100.0 {
                METRIC - 5.0
            } else {
                METRIC - 2.0
            }),
            colour,
        );
        if !unit.is_empty() {
            p.text(
                pos2(v.right() + 3.0, v.bottom() - 3.0),
                Align2::LEFT_BOTTOM,
                unit,
                theme::body(CAPTION),
                TEXT_DIM,
            );
        }
    }
    if tip.is_empty() {
        r
    } else {
        r.on_hover_text(tip)
    }
}

/// A switch with its label after it.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::body(BODY), TEXT);
    let size = vec2(30.0 + 8.0 + galley.size().x, 22.0);
    let (rect, mut r) = ui.allocate_exact_size(size, Sense::click());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r.widget_info(|| WidgetInfo::selected(Role::Switch, true, *on, label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let t = ui.ctx().animate_bool(r.id, *on);
        let track = Rect::from_min_size(pos2(rect.left(), rect.center().y - 8.0), vec2(30.0, 16.0));
        p.rect_filled(track, 8.0, mix(RAISED, AMBER, t * 0.85));
        let x = egui::lerp(track.left() + 8.0..=track.right() - 8.0, t);
        p.circle_filled(
            pos2(x, track.center().y),
            6.0,
            if *on { ON_AMBER } else { TEXT_DIM },
        );
        p.galley(
            pos2(track.right() + 8.0, rect.center().y - galley.size().y / 2.0),
            galley,
            TEXT,
        );
        if focused(ui, &r) {
            p.rect_stroke(
                track.expand(2.0),
                10.0,
                Stroke::new(2.0, AMBER),
                StrokeKind::Outside,
            );
        }
        settle(ui, &r);
    }
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// One of `options`, side by side; returns the one clicked. `name` prefixes each option's
/// accessible name.
pub fn segmented<T: Copy + PartialEq>(
    ui: &mut Ui,
    name: &str,
    current: T,
    options: &[(T, &str)],
) -> Option<T> {
    let font = theme::medium(CAPTION);
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, t)| {
            ui.painter()
                .layout_no_wrap((*t).to_owned(), font.clone(), TEXT)
                .size()
                .x
                + 14.0
        })
        .collect();
    let total: f32 = widths.iter().sum::<f32>() + 4.0;
    let (outer, _) = ui.allocate_exact_size(vec2(total, 26.0), Sense::hover());
    ui.painter().rect_filled(outer, 6.0, theme::INK);
    let mut x = outer.left() + 2.0;
    let mut picked = None;
    for ((value, text), w) in options.iter().zip(widths) {
        let rect = Rect::from_min_size(pos2(x, outer.top() + 2.0), vec2(w, 22.0));
        x += w;
        let r = ui.interact(rect, ui.scope_id().with((name, text)), Sense::click());
        let on = *value == current;
        r.widget_info(|| WidgetInfo::selected(Role::Button, true, on, format!("{name} {text}")));
        let p = ui.painter();
        if on {
            p.rect_filled(rect, 4.0, RAISED);
        } else if r.hovered() {
            p.rect_filled(rect, 4.0, alpha(TEXT, 0.05));
        }
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            *text,
            font.clone(),
            if on { AMBER } else { TEXT_DIM },
        );
        if r.clicked() {
            picked = Some(*value);
        }
        if focused(ui, &r) {
            p.rect_stroke(rect, 4.0, Stroke::new(2.0, AMBER), StrokeKind::Outside);
        }
        settle(ui, &r);
        let _ = r.on_hover_cursor(CursorIcon::PointingHand);
    }
    picked
}

/// The replay's timeline: where it is in `duration_ns`; a click or the end of a drag returns
/// the time asked for. While dragging, the handle follows the pointer.
pub fn scrubber(
    ui: &mut Ui,
    width: f32,
    at_ns: u64,
    duration_ns: u64,
) -> (Option<u64>, Option<u64>) {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 24.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 4.0));
    let to_ns = |x: f32| -> u64 {
        let f = ((x - track.left()) / track.width()).clamp(0.0, 1.0);
        (f64::from(f) * duration_ns as f64) as u64
    };
    let preview = r
        .interact_pointer_pos()
        .filter(|_| r.dragged() || r.is_pointer_button_down_on())
        .map(|p| to_ns(p.x));
    let shown = preview.unwrap_or(at_ns);
    let frac = if duration_ns == 0 {
        0.0
    } else {
        (shown as f64 / duration_ns as f64).clamp(0.0, 1.0) as f32
    };
    r.widget_info(|| WidgetInfo {
        label: Some("Replay position".to_owned()),
        current_text_value: Some(format!(
            "{} of {}",
            crate::fmt::clock(shown),
            crate::fmt::clock(duration_ns)
        )),
        value: Some(f64::from(frac)),
        ..WidgetInfo::new(Role::Slider)
    });
    let p = ui.painter();
    p.rect_filled(track, 2.0, RAISED);
    let mut done = track;
    done.set_right(track.left() + track.width() * frac);
    p.rect_filled(done, 2.0, AMBER);
    let hot = r.hovered() || r.dragged();
    p.circle_filled(
        pos2(done.right(), track.center().y),
        if hot { 7.0 } else { 5.5 },
        if hot { mix(AMBER, TEXT, 0.25) } else { AMBER },
    );
    let seek = if r.drag_stopped() || r.clicked() {
        r.interact_pointer_pos().map(|p| to_ns(p.x)).or(preview)
    } else {
        None
    };
    if focused(ui, &r) {
        p.rect_stroke(rect, 6.0, Stroke::new(2.0, AMBER), StrokeKind::Outside);
    }
    settle(ui, &r);
    let r = r.on_hover_cursor(CursorIcon::PointingHand);
    if preview.is_none()
        && let Some(h) = r.hover_pos()
    {
        let _ = r.on_hover_text_at_pointer(format!("Go to {}", crate::fmt::clock(to_ns(h.x))));
    }
    (seek, preview)
}

/// The state of a checklist item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Done,
    Pending,
}

/// A checklist row: a mark, the requirement, and on its right how far along it is.
pub fn check_row(ui: &mut Ui, state: Check, text: &str, detail: &str) {
    let width = ui.available_width();
    let (rect, r) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
    r.widget_info(|| {
        WidgetInfo::labeled(
            Role::Label,
            true,
            format!(
                "{} {text}{}",
                match state {
                    Check::Done => "Done:",
                    Check::Pending => "To do:",
                },
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({detail})")
                }
            ),
        )
    });
    let p = ui.painter();
    let mark = Rect::from_center_size(pos2(rect.left() + 8.0, rect.center().y), Vec2::splat(16.0));
    match state {
        Check::Done => {
            p.circle_filled(mark.center(), 8.0, alpha(theme::OK, 0.18));
            paint_icon(p, mark.shrink(3.5), Icon::Check, theme::OK);
        }
        Check::Pending => {
            p.circle_stroke(mark.center(), 7.0, Stroke::new(1.5, TEXT_FAINT));
        }
    }
    let d = truncated(ui, detail, theme::body(CAPTION), TEXT_DIM, width * 0.4);
    let dw = d.size().x;
    let t = truncated(
        ui,
        text,
        theme::body(BODY),
        if state == Check::Done { TEXT_DIM } else { TEXT },
        width - 26.0 - dw - 8.0,
    );
    let p = ui.painter();
    p.galley(
        pos2(rect.left() + 24.0, rect.center().y - t.size().y / 2.0),
        t,
        TEXT,
    );
    p.galley(
        pos2(rect.right() - dw, rect.center().y - d.size().y / 2.0),
        d,
        TEXT_DIM,
    );
}

/// A spinning arc, for work that takes a while.
pub fn spinner(ui: &mut Ui, size: f32, colour: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let t = ui.input(|i| i.time) as f32;
    let start = t * 4.0;
    let r = size / 2.0 - 1.5;
    let pts: Vec<Pos2> = (0..=24)
        .map(|i| {
            let a = start + i as f32 / 24.0 * TAU * 0.7;
            rect.center() + r * vec2(a.cos(), a.sin())
        })
        .collect();
    ui.painter().add(Shape::line(pts, Stroke::new(2.0, colour)));
    ui.ctx().request_repaint();
}

/// Secondary text in the caption size.
pub fn caption(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.label(
        egui::RichText::new(text.into())
            .font(theme::body(CAPTION))
            .color(TEXT_DIM),
    )
}

/// Body text in `colour`, wrapping.
pub fn text(ui: &mut Ui, text: impl Into<String>, colour: Color32) -> Response {
    ui.add(egui::Label::new(egui::RichText::new(text.into()).color(colour)).wrap())
}

/// A thin rule between groups inside a card.
pub fn hairline(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    ui.painter().line_segment(
        [
            pos2(rect.left(), rect.center().y),
            pos2(rect.right(), rect.center().y),
        ],
        Stroke::new(1.0, HAIRLINE),
    );
}
