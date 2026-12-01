//! The health panel: each board's figures (identity, its link's set-up, calibration and the
//! upkeep's verdict, PTP lock, frames, loss and lateness, unusable frames, ambient spots,
//! reprojection error, bump), the pipeline's frame sets, and the distribution of the frames'
//! capture-to-close latency.

use eframe::egui::{
    Color32, RichText, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, pos2,
};
use espion_server::{pipeline::BoardHealth, session::LinkStatus};

use crate::{
    a11y::named,
    style::{self, Colours},
    worker::View,
};

/// Bars of the latency histogram.
const BINS: usize = 24;

pub fn show(ui: &mut Ui, view: &View, colours: &Colours, scratch: &mut Vec<i64>) {
    ui.heading("Boards");
    if view.boards.is_empty() {
        ui.label("No board has answered yet.");
    }
    for b in &view.boards {
        let link = b
            .addr
            .and_then(|a| view.links.iter().find(|(l, _)| *l == a))
            .map(|(_, s)| s);
        board(ui, b, link, view, colours);
    }
    // Boards asked for that have not said who they are yet.
    for (addr, s) in &view.links {
        if !view.boards.iter().any(|b| b.addr == Some(*addr)) {
            let text = format!("{addr}: {}", link_text(s));
            named(ui, text.clone(), format!("Board at {text}"));
        }
    }
    ui.separator();
    pipeline(ui, view);
    ui.separator();
    latency(ui, view, scratch);
}

fn percent(n: u64, of: u64) -> String {
    if of == 0 {
        "-".to_owned()
    } else {
        format!("{:.2} %", n as f64 * 100.0 / of as f64)
    }
}

/// A link's set-up in words.
fn link_text(s: &LinkStatus) -> String {
    if let Some(v) = s.version {
        return format!("speaks protocol {v}, not {}", espion_proto::VERSION);
    }
    if let Some(e) = s.refused {
        return format!("refused the set-up: {e:?}");
    }
    match (s.answered, s.ready) {
        (false, _) => "not answering".to_owned(),
        (true, false) => "being set up".to_owned(),
        (true, true) => "ready".to_owned(),
    }
}

fn board(ui: &mut Ui, b: &BoardHealth, link: Option<&LinkStatus>, view: &View, colours: &Colours) {
    let mac = b.mac;
    let drift = view.calib.drift(mac);
    let flagged = style::flagged(b, drift);
    let colour = if flagged {
        style::FLAGGED
    } else {
        colours.of(mac)
    };
    ui.add_space(4.0);
    named(
        ui,
        RichText::new(mac.to_string()).strong().color(colour),
        format!("Board {mac}{}", if flagged { ", flagged" } else { "" }),
    );
    let mut line = |field: &str, value: String| {
        let text = format!("{field}: {value}");
        named(
            ui,
            RichText::new(&text).color(Color32::LIGHT_GRAY),
            format!("{mac} {text}"),
        );
    };
    line("address", b.addr.map_or("-".to_owned(), |a| a.to_string()));
    if let Some(s) = link {
        line("link", link_text(s));
    }
    line(
        "calibrated",
        if b.calibrated { "yes" } else { "no" }.to_owned(),
    );
    if let Some(d) = drift {
        line("upkeep", style::drift_text(d));
    }
    match b.ptp() {
        Some(p) => {
            line("PTP", format!("{:?}", p.port));
            line(
                "offset",
                p.offset_ns.map_or("-".to_owned(), |o| format!("{o:+} ns")),
            );
            let g = p.grandmaster;
            line(
                "grandmaster",
                format!(
                    "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    g[0], g[1], g[2], g[3], g[4], g[5], g[6], g[7]
                ),
            );
        }
        None => line("PTP", "none".to_owned()),
    }
    line("frames", b.frames.to_string());
    line("lost", percent(b.lost, b.frames + b.lost));
    line("late", percent(b.late, b.frames));
    line("unlocked", b.unlocked.to_string());
    line("dark", b.dark.to_string());
    line("unsynced", b.unsynced.to_string());
    line(
        "ambient",
        format!("{} spots, {} blobs masked", b.ambient.len(), b.masked),
    );
    line(
        "transit",
        format!("{:.3} ms above the least", b.transit_ns as f64 * 1e-6),
    );
    line("size mismatch", b.size_mismatch.to_string());
    line("reprojection", format!("{:.3} px", b.reprojection_px));
    line("bumped", if b.bumped { "yes" } else { "no" }.to_owned());
}

fn pipeline(ui: &mut Ui, view: &View) {
    ui.heading("Pipeline");
    let g = view.health.group;
    for (field, value) in [
        ("frames tracked", view.frames),
        ("sets complete", g.complete),
        ("sets incomplete", g.incomplete),
        ("frames late for their set", g.late),
        ("frames duplicated", g.duplicate),
        ("frames from unknown boards", view.health.unknown),
        ("datagrams malformed", view.health.malformed),
        ("tracks ended", view.health.tracks_ended),
    ] {
        let text = format!("{field}: {value}");
        named(ui, text.clone(), format!("Pipeline {text}"));
    }
}

/// The latency's quantile `q` of the sorted `v`, ns.
fn quantile(v: &[i64], q: f64) -> i64 {
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn latency(ui: &mut Ui, view: &View, scratch: &mut Vec<i64>) {
    ui.heading("Latency");
    scratch.clear();
    scratch.extend(view.latency_ns.iter().copied());
    if scratch.is_empty() {
        ui.label("No frame tracked yet.");
        return;
    }
    scratch.sort_unstable();
    let ms = |ns: i64| ns as f64 * 1e-6;
    let (p50, p95, max) = (
        quantile(scratch, 0.5),
        quantile(scratch, 0.95),
        scratch[scratch.len() - 1],
    );
    let summary = format!(
        "capture to set closed: p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms ({} frames)",
        ms(p50),
        ms(p95),
        ms(max),
        scratch.len()
    );
    named(ui, summary.clone(), format!("Latency {summary}"));

    // Histogram from the smallest to the largest.
    let lo = scratch[0];
    let span = (max - lo).max(1);
    let mut counts = [0u32; BINS];
    for &v in scratch.iter() {
        let i = ((v - lo) as f64 / span as f64 * (BINS - 1) as f64).round() as usize;
        counts[i.min(BINS - 1)] += 1;
    }
    let top = counts.iter().copied().max().unwrap_or(1).max(1);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 70.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, style::BACKGROUND);
    painter.rect_stroke(rect, 2.0, Stroke::new(1.0, style::GRID), StrokeKind::Inside);
    let bar_w = rect.width() / BINS as f32;
    for (i, &c) in counts.iter().enumerate() {
        let h = (rect.height() - 4.0) * c as f32 / top as f32;
        let x = rect.left() + i as f32 * bar_w;
        painter.rect_filled(
            eframe::egui::Rect::from_min_max(
                pos2(x + 1.0, rect.bottom() - h),
                pos2(x + bar_w - 1.0, rect.bottom()),
            ),
            0.0,
            style::MARKER,
        );
    }
    response.widget_info(|| WidgetInfo {
        label: Some("Latency histogram".to_owned()),
        current_text_value: Some(format!(
            "{BINS} bars from {:.2} to {:.2} ms, tallest {top} frames",
            ms(lo),
            ms(max)
        )),
        ..WidgetInfo::new(Role::Image)
    });
    ui.label(
        RichText::new(format!("{:.2} ms … {:.2} ms", ms(lo), ms(max)))
            .small()
            .color(style::MUTED),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_of_a_sorted_list() {
        let v: Vec<i64> = (1..=101).collect();
        assert_eq!(quantile(&v, 0.5), 51);
        assert_eq!(quantile(&v, 0.95), 96);
        assert_eq!(quantile(&v, 1.0), 101);
        assert_eq!(quantile(&[7], 0.95), 7);
        assert_eq!(percent(1, 0), "-");
        assert_eq!(percent(1, 200), "0.50 %");
    }
}
