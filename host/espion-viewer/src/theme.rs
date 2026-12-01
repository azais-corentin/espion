//! The look: a dark instrument console. Slate-blue chrome around darkroom viewports where the
//! markers glow amber like the IR retroreflectors they are; amber is also the colour of the
//! one action that moves the work on. Each camera has a cool identity colour and a number,
//! so colour is never the only way to tell cameras apart. Status colours (ok, warning,
//! error) are kept for health alone.
//!
//! Type is IBM Plex Sans (tabular figures by default, so live numbers do not jitter) with
//! IBM Plex Mono for MACs, addresses and paths; the fonts are embedded (`assets/fonts`, OFL).

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow,
    Stroke, TextStyle, Vec2,
};

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// The viewports' darkroom.
pub const INK: Color32 = rgb(0x0A0E15);
/// The window's chrome.
pub const BG: Color32 = rgb(0x111722);
/// Cards and groups on the chrome.
pub const SURFACE: Color32 = rgb(0x172030);
/// Inputs, hovered rows, tracks of meters.
pub const RAISED: Color32 = rgb(0x1F2A3D);
/// Borders.
pub const LINE: Color32 = rgb(0x2A374B);
/// Hairlines inside a card.
pub const HAIRLINE: Color32 = rgb(0x1F293A);

pub const TEXT: Color32 = rgb(0xE6EBF2);
pub const TEXT_DIM: Color32 = rgb(0x9BA7B9);
pub const TEXT_FAINT: Color32 = rgb(0x6B788D);

/// The markers' light, and the primary action.
pub const AMBER: Color32 = rgb(0xFFB84D);
/// Text on amber.
pub const ON_AMBER: Color32 = rgb(0x1A1206);

pub const OK: Color32 = rgb(0x4CCB94);
pub const WARN: Color32 = rgb(0xFF9155);
pub const ERROR: Color32 = rgb(0xFF5468);
pub const INFO: Color32 = rgb(0x7FB0FF);

/// The ground truth drawn over the scene.
pub const TRUTH: Color32 = rgb(0xC7CEDA);
/// Blobs masked as ambient light.
pub const AMBIENT: Color32 = rgb(0x7A8496);
/// The wand's coverage in a camera's image.
pub const COVERAGE: Color32 = rgb(0x3D8BFF);
/// The 3D view's floor grid and the room's edges.
pub const GRID: Color32 = rgb(0x1E2838);
pub const ROOM: Color32 = rgb(0x34425A);

/// Camera identity colours: cool and distinct from amber (markers) and the status colours.
pub const CAMERA_COLOURS: [Color32; 8] = [
    rgb(0x5EB8FF),
    rgb(0x4FD6B0),
    rgb(0xB18CFF),
    rgb(0xF07DC4),
    rgb(0xB5DD63),
    rgb(0x8C9EFF),
    rgb(0x5ADCE8),
    rgb(0xD8C3A0),
];

/// The weight of a tone: what a pill, a note or a status says about its subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Info,
    Ok,
    Warn,
    Error,
}

impl Tone {
    pub fn colour(self) -> Color32 {
        match self {
            Tone::Neutral => TEXT_DIM,
            Tone::Info => INFO,
            Tone::Ok => OK,
            Tone::Warn => WARN,
            Tone::Error => ERROR,
        }
    }
}

impl From<crate::worker::Tone> for Tone {
    fn from(t: crate::worker::Tone) -> Self {
        match t {
            crate::worker::Tone::Info => Tone::Info,
            crate::worker::Tone::Success => Tone::Ok,
            crate::worker::Tone::Warning => Tone::Warn,
            crate::worker::Tone::Error => Tone::Error,
        }
    }
}

/// `c` at `alpha` (0–1) over whatever is below.
pub fn alpha(c: Color32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (alpha * 255.0) as u8)
}

/// `c` mixed towards `bg` by `t` (opaque).
pub fn mix(c: Color32, bg: Color32, t: f32) -> Color32 {
    let m = |a: u8, b: u8| (f32::from(a) * (1.0 - t) + f32::from(b) * t).round() as u8;
    Color32::from_rgb(m(c.r(), bg.r()), m(c.g(), bg.g()), m(c.b(), bg.b()))
}

// The type scale (points).
pub const CAPTION: f32 = 11.5;
pub const BODY: f32 = 13.0;
pub const TITLE: f32 = 14.5;
pub const METRIC: f32 = 20.0;

const MEDIUM: &str = "plex-medium";
const SEMIBOLD: &str = "plex-semibold";

pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// Installs the fonts and the style.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, style);
}

fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::default();
    let mut add = |name: &str, bytes: &'static [u8]| {
        f.font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    };
    add(
        "plex-regular",
        include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf"),
    );
    add(
        MEDIUM,
        include_bytes!("../assets/fonts/IBMPlexSans-Medium.ttf"),
    );
    add(
        SEMIBOLD,
        include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf"),
    );
    add(
        "plex-mono",
        include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf"),
    );
    // egui's own fonts stay behind as fallbacks for any glyph Plex lacks.
    let fallbacks = f
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let family = |first: &str| {
        let mut v = vec![first.to_owned()];
        v.extend(fallbacks.iter().cloned());
        v
    };
    f.families
        .insert(FontFamily::Proportional, family("plex-regular"));
    f.families
        .insert(FontFamily::Name(MEDIUM.into()), family(MEDIUM));
    f.families
        .insert(FontFamily::Name(SEMIBOLD.into()), family(SEMIBOLD));
    let mut mono = vec!["plex-mono".to_owned()];
    mono.extend(
        f.families
            .get(&FontFamily::Monospace)
            .cloned()
            .unwrap_or_default(),
    );
    f.families.insert(FontFamily::Monospace, mono);
    f
}

fn style(s: &mut egui::Style) {
    s.text_styles = [
        (TextStyle::Small, body(CAPTION)),
        (TextStyle::Body, body(BODY)),
        (TextStyle::Button, medium(BODY)),
        (TextStyle::Heading, semibold(TITLE)),
        (TextStyle::Monospace, mono(12.0)),
    ]
    .into();
    let sp = &mut s.spacing;
    sp.item_spacing = Vec2::new(8.0, 6.0);
    sp.button_padding = Vec2::new(12.0, 6.0);
    sp.interact_size = Vec2::new(28.0, 28.0);
    sp.window_margin = Margin::same(16);
    sp.menu_margin = Margin::same(8);
    sp.scroll.bar_width = 6.0;
    sp.scroll.floating = false;
    sp.tooltip_width = 320.0;
    s.interaction.tooltip_delay = 0.35;

    let v = &mut s.visuals;
    v.dark_mode = true;
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, LINE);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: Color32::from_black_alpha(120),
    };
    v.extreme_bg_color = INK;
    v.faint_bg_color = SURFACE;
    v.text_edit_bg_color = Some(INK);
    v.code_bg_color = RAISED;
    v.hyperlink_color = INFO;
    v.warn_fg_color = WARN;
    v.error_fg_color = ERROR;
    v.override_text_color = None;
    v.selection.bg_fill = alpha(AMBER, 0.30);
    v.selection.stroke = Stroke::new(1.5, AMBER);
    v.text_cursor.stroke = Stroke::new(1.5, AMBER);
    let r = CornerRadius::same(6);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = RAISED;
    w.inactive.weak_bg_fill = RAISED;
    w.inactive.bg_stroke = Stroke::new(1.0, LINE);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = mix(RAISED, TEXT, 0.06);
    w.hovered.weak_bg_fill = mix(RAISED, TEXT, 0.06);
    w.hovered.bg_stroke = Stroke::new(1.0, mix(LINE, TEXT, 0.25));
    w.hovered.fg_stroke = Stroke::new(1.5, TEXT);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = mix(RAISED, TEXT, 0.12);
    w.active.weak_bg_fill = mix(RAISED, TEXT, 0.12);
    w.active.bg_stroke = Stroke::new(1.5, AMBER);
    w.active.fg_stroke = Stroke::new(1.5, TEXT);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open = w.active;
}
