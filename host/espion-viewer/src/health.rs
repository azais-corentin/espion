//! The health panel: each camera as one row (its badge, name and status) that opens on its
//! figures (network, clock, frames over the last 10 s, ambient light, calibration), the
//! pipeline's frame sets, and the capture-to-close latency.

use eframe::egui::{
    self, Align2, Id, RichText, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use espion_calib::Mac;
use espion_server::{pipeline::BoardHealth, session::LinkStatus};

use crate::{
    fmt,
    history::{History, Rates, WINDOW},
    ident::{self, Ident},
    theme::{self, AMBER, BODY, CAPTION, INK, LINE, TEXT, TEXT_DIM, TEXT_FAINT, Tone},
    widgets,
    worker::View,
};

/// Bars of the latency histogram.
const BINS: usize = 28;

pub fn show(ui: &mut Ui, view: &View, ident: &Ident, history: &History, scratch: &mut Vec<i64>) {
    ui.spacing_mut().item_spacing.y = 10.0;
    cameras(ui, view, ident, history);
    pipeline(ui, view, history);
    latency(ui, view, scratch);
}

/// The board with this MAC and its link.
fn board(view: &View, mac: Mac) -> (Option<&BoardHealth>, Option<&LinkStatus>) {
    let b = view.boards.iter().find(|b| b.mac == mac);
    let link = b
        .and_then(|b| b.addr)
        .and_then(|a| view.links.iter().find(|(l, _)| *l == a))
        .map(|(_, s)| s);
    (b, link)
}

fn cameras(ui: &mut Ui, view: &View, ident: &Ident, history: &History) {
    let statuses: Vec<(Mac, ident::CamStatus)> = ident
        .macs()
        .iter()
        .map(|&mac| {
            let (b, link) = board(view, mac);
            let rates = b.and_then(|b| history.board(b));
            let calibrated = view.rig.cameras.iter().any(|c| c.mac == mac);
            (
                mac,
                ident::status(b, link, view.calib.drift(mac), calibrated, rates.as_ref()),
            )
        })
        .collect();
    let flagged = statuses.iter().filter(|(_, s)| s.flagged()).count();
    widgets::card(
        ui,
        "Cameras",
        |ui| {
            if statuses.is_empty() {
                return;
            }
            let healthy = statuses.iter().filter(|(_, s)| s.tone == Tone::Ok).count();
            if flagged > 0 {
                widgets::pill(
                    ui,
                    &format!(
                        "{flagged} need{} attention",
                        if flagged == 1 { "s" } else { "" }
                    ),
                    Tone::Warn,
                );
            } else if healthy == statuses.len() {
                widgets::pill(ui, "All healthy", Tone::Ok);
            } else {
                widgets::pill(
                    ui,
                    &format!("{healthy} of {} healthy", statuses.len()),
                    Tone::Neutral,
                );
            }
        },
        |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if statuses.is_empty() {
                widgets::text(ui, "No camera has answered yet.", TEXT_DIM);
            }
            for (mac, status) in &statuses {
                camera(ui, view, ident, history, *mac, status);
            }
            // Addresses asked for that have not said who they are.
            let unknown: Vec<_> = view
                .links
                .iter()
                .filter(|(a, _)| !view.boards.iter().any(|b| b.addr == Some(*a)))
                .collect();
            if !unknown.is_empty() {
                widgets::hairline(ui);
                widgets::caption(
                    ui,
                    format!(
                        "{} address{} without a camera yet",
                        unknown.len(),
                        if unknown.len() == 1 { "" } else { "es" }
                    ),
                );
                for (addr, s) in unknown {
                    let (tone, text) = ident::link_text(s);
                    widgets::kv(ui, "Address", &addr.to_string(), &text, Some(tone), "");
                }
            }
        },
    );
}

fn camera(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    history: &History,
    mac: Mac,
    status: &ident::CamStatus,
) {
    let name = ident.name(mac);
    let id = Id::unique(("camera health", mac));
    widgets::disclosure(
        ui,
        id,
        status.flagged(),
        &format!("{name} details"),
        |ui| {
            widgets::badge(ui, ident.number(mac), ident.colour(mac), &name);
            ui.label(RichText::new(&name).font(theme::medium(BODY)).color(TEXT));
            ui.label(
                RichText::new(fmt::short_mac(mac))
                    .font(theme::mono(11.5))
                    .color(TEXT_FAINT),
            )
            .on_hover_text(mac.to_string());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                widgets::pill(ui, status.label, status.tone).widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Label,
                        true,
                        format!("{name} status: {}", status.label),
                    )
                });
            });
        },
        |ui| details(ui, view, ident, history, mac, status),
    );
}

fn group(ui: &mut Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(title)
            .font(theme::medium(CAPTION))
            .color(TEXT_FAINT),
    );
}

fn details(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    history: &History,
    mac: Mac,
    status: &ident::CamStatus,
) {
    let name = ident.name(mac);
    let (b, link) = board(view, mac);
    ui.horizontal(|ui| {
        ui.add_space(22.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            widgets::text(
                ui,
                status.detail.clone(),
                if status.tone == Tone::Ok || status.tone == Tone::Neutral {
                    TEXT_DIM
                } else {
                    status.tone.colour()
                },
            );
            let kv = |ui: &mut Ui, key: &str, value: String, tone: Option<Tone>, tip: &str| {
                widgets::kv(ui, &name, key, &value, tone, tip);
            };
            group(ui, "Network");
            kv(
                ui,
                "MAC",
                mac.to_string(),
                None,
                "The board's hardware address",
            );
            if let Some(b) = b {
                kv(
                    ui,
                    "Address",
                    b.addr.map_or("—".to_owned(), |a| a.to_string()),
                    None,
                    "Where its frames come from",
                );
                kv(
                    ui,
                    "Delay vs fastest",
                    fmt::ms(b.transit_ns),
                    None,
                    "How much longer its frames take to arrive than the fastest camera's",
                );
            }
            if let Some(s) = link {
                let (tone, text) = ident::link_text(s);
                kv(
                    ui,
                    "Link",
                    text,
                    Some(tone),
                    "Whether it answers and runs as tracking needs",
                );
            }
            let Some(b) = b else {
                return;
            };
            group(ui, "Clock");
            match b.ptp() {
                Some(p) => {
                    let locked = matches!(
                        p.port,
                        espion_proto::cam::PtpPort::Slave | espion_proto::cam::PtpPort::Master
                    );
                    kv(
                        ui,
                        "State",
                        ident::clock_text(p.port).to_owned(),
                        Some(if locked { Tone::Ok } else { Tone::Warn }),
                        "Its clock follows the reference camera's so frames can be matched",
                    );
                    kv(
                        ui,
                        "Offset",
                        p.offset_ns.map_or("—".to_owned(), fmt::offset),
                        None,
                        "Its clock's last measured offset from the reference",
                    );
                    let g = p.grandmaster;
                    // A clock identity is its MAC with ff:fe in the middle.
                    let gm = Mac([g[0], g[1], g[2], g[5], g[6], g[7]]);
                    let reference = if ident.number(gm) > 0 {
                        ident.long_name(gm)
                    } else {
                        g.iter().map(|x| format!("{x:02x}")).collect::<String>()
                    };
                    kv(
                        ui,
                        "Reference",
                        reference,
                        None,
                        "The camera whose clock every camera follows",
                    );
                }
                None => kv(ui, "State", "no clock".to_owned(), Some(Tone::Warn), ""),
            }
            let rates = history.board(b).unwrap_or_default();
            let span = history.span_s();
            group(
                ui,
                &format!(
                    "Frames, last {} s",
                    span.round().clamp(1.0, WINDOW.as_secs_f64())
                ),
            );
            frames(ui, &name, b, &rates, span);
            group(ui, "Ambient light");
            kv(
                ui,
                "Spots learnt",
                b.ambient.len().to_string(),
                None,
                "Steady IR sources (lamps, reflections) learnt from its LEDs-off frames",
            );
            kv(
                ui,
                "Blobs ignored",
                fmt::count(rates.masked),
                None,
                "Blobs on a learnt spot, left out of tracking, over the window",
            );
            group(ui, "Calibration");
            let calibrated = view.rig.cameras.iter().any(|c| c.mac == mac);
            kv(
                ui,
                "In the rig",
                if calibrated { "yes" } else { "no" }.to_owned(),
                Some(if calibrated { Tone::Ok } else { Tone::Neutral }),
                "The rig's calibration has this camera",
            );
            kv(
                ui,
                "Reprojection",
                if calibrated && view.frame.is_some() {
                    fmt::px(b.reprojection_px)
                } else {
                    "—".to_owned()
                },
                (calibrated && b.reprojection_px > ident::REPROJECTION_FLAG_PX)
                    .then_some(Tone::Warn),
                "How far its blobs are from the triangulated markers, smoothed over about 1 s",
            );
            if let Some(d) = view.calib.drift(mac) {
                let (text, tone) = match d.status {
                    espion_calib::drift::Status::Ok => match d.baseline_px {
                        Some(base) => (
                            format!("steady ({} vs {})", fmt::px(d.rms_px), fmt::px(base)),
                            Tone::Ok,
                        ),
                        None => ("learning its baseline".to_owned(), Tone::Neutral),
                    },
                    espion_calib::drift::Status::Drift { rms_px } => {
                        (format!("drifted to {}", fmt::px(rms_px)), Tone::Warn)
                    }
                    espion_calib::drift::Status::Bumped => ("bumped".to_owned(), Tone::Error),
                };
                kv(
                    ui,
                    "Watch",
                    text,
                    Some(tone),
                    "Its error against the baseline learnt after the calibration",
                );
            }
            kv(
                ui,
                "Knock sensor",
                if b.bumped { "felt a knock" } else { "quiet" }.to_owned(),
                Some(if b.bumped { Tone::Error } else { Tone::Ok }),
                "Its accelerometer felt a knock since tracking started",
            );
        });
    });
    ui.add_space(4.0);
}

fn frames(ui: &mut Ui, name: &str, b: &BoardHealth, r: &Rates, span: f64) {
    let kv = |ui: &mut Ui, key: &str, value: String, tone: Option<Tone>, tip: &str| {
        widgets::kv(ui, name, key, &value, tone, tip);
    };
    let warn = |n: u64| (n > 0).then_some(Tone::Warn);
    kv(
        ui,
        "Received",
        if span > 0.5 {
            format!("{:.0}/s", r.frames as f64 / span)
        } else {
            "—".to_owned()
        },
        None,
        &format!("{} frames since the start", fmt::count(b.frames)),
    );
    kv(
        ui,
        "Lost",
        fmt::share(r.lost, r.frames + r.lost),
        warn(r.lost),
        &format!(
            "Frames that never arrived; {} since the start",
            fmt::count(b.lost)
        ),
    );
    kv(
        ui,
        "Late",
        fmt::share(r.late, r.frames),
        warn(r.late),
        &format!(
            "Frames that arrived after their frame set closed; {} since the start",
            fmt::count(b.late)
        ),
    );
    kv(
        ui,
        "Clock not locked",
        fmt::count(r.unlocked),
        warn(r.unlocked),
        &format!(
            "Frames taken while its clock was not locked, not used; {} since the start",
            fmt::count(b.unlocked)
        ),
    );
    kv(
        ui,
        "Without time",
        fmt::count(r.unsynced),
        warn(r.unsynced),
        "Frames without a timestamp, not used",
    );
    kv(
        ui,
        "LEDs off",
        fmt::count(r.dark),
        None,
        "Frames taken with its LEDs off on purpose to learn ambient light: normal",
    );
    if b.size_mismatch > 0 {
        kv(
            ui,
            "Wrong size",
            fmt::count(r.size_mismatch),
            warn(r.size_mismatch),
            "Frames whose size is not the calibrated camera's, not used",
        );
    }
}

fn pipeline(ui: &mut Ui, view: &View, history: &History) {
    widgets::card(
        ui,
        "Frame sets",
        |_| {},
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let p = history.pipeline(view).unwrap_or_default();
            let span = history.span_s();
            let sets = p.complete + p.incomplete;
            let kv = |ui: &mut Ui, key: &str, value: String, tone: Option<Tone>, tip: &str| {
                widgets::kv(ui, "Frame sets", key, &value, tone, tip);
            };
            widgets::caption(
                ui,
                format!(
                    "One frame set per instant: every camera's frame of it. Last {:.0} s.",
                    span.clamp(1.0, WINDOW.as_secs_f64())
                ),
            );
            ui.add_space(4.0);
            kv(
                ui,
                "Tracked",
                fmt::count(view.frames),
                None,
                "Frame sets tracked since the start",
            );
            kv(
                ui,
                "Incomplete",
                fmt::share(p.incomplete, sets),
                (p.incomplete > 0).then_some(Tone::Warn),
                "Frame sets closed with a camera's frame missing",
            );
            kv(
                ui,
                "Frames too late",
                fmt::count(p.late),
                (p.late > 0).then_some(Tone::Warn),
                "Frames that came after their set had closed",
            );
            kv(
                ui,
                "Frames twice",
                fmt::count(p.duplicate),
                None,
                "Frames received twice (a repeated datagram), the copy ignored",
            );
            kv(
                ui,
                "From unknown boards",
                fmt::count(p.unknown),
                None,
                "Frames from a board that has not said who it is yet: normal for a moment at the start",
            );
            kv(
                ui,
                "Unreadable",
                fmt::count(p.malformed),
                (p.malformed > 0).then_some(Tone::Warn),
                "Datagrams that did not decode",
            );
            kv(
                ui,
                "Tracks ended",
                fmt::count(view.health.tracks_ended),
                None,
                "Markers lost for good since the start",
            );
        },
    );
}

/// The latency's quantile `q` of the sorted `v`, ns.
fn quantile(v: &[i64], q: f64) -> i64 {
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn latency(ui: &mut Ui, view: &View, scratch: &mut Vec<i64>) {
    widgets::card(
        ui,
        "Latency",
        |_| {},
        |ui| {
            scratch.clear();
            scratch.extend(view.latency_ns.iter().copied());
            if scratch.is_empty() {
                widgets::caption(ui, "No frame set tracked yet.");
                return;
            }
            scratch.sort_unstable();
            let (p50, p95, max) = (
                quantile(scratch, 0.5),
                quantile(scratch, 0.95),
                scratch[scratch.len() - 1],
            );
            widgets::caption(
                ui,
                format!(
                    "From a frame's exposure to its set closing here, last {} sets.",
                    fmt::count(scratch.len() as u64)
                ),
            );
            let w = (ui.available_width() - 16.0) / 3.0;
            ui.horizontal(|ui| {
                widgets::stat(
                    ui,
                    w,
                    "Median",
                    &fmt::ms(p50),
                    "",
                    None,
                    "Half the frame sets closed faster than this",
                );
                widgets::stat(
                    ui,
                    w,
                    "95th percentile",
                    &fmt::ms(p95),
                    "",
                    None,
                    "95 % of the frame sets closed faster than this",
                );
                widgets::stat(
                    ui,
                    w,
                    "Slowest",
                    &fmt::ms(max),
                    "",
                    None,
                    "The slowest frame set in the window",
                );
            });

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
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 76.0), Sense::hover());
            let plot = egui::Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 16.0));
            let painter = ui.painter();
            painter.rect_filled(plot, 6.0, INK);
            let inner = plot.shrink2(vec2(6.0, 4.0));
            let bar_w = inner.width() / BINS as f32;
            for (i, &c) in counts.iter().enumerate() {
                if c == 0 {
                    continue;
                }
                let h = (inner.height() * c as f32 / top as f32).max(1.0);
                let x = inner.left() + i as f32 * bar_w;
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        pos2(x + 1.0, inner.bottom() - h),
                        pos2(x + bar_w - 1.0, inner.bottom()),
                    ),
                    1.5,
                    theme::alpha(AMBER, 0.75),
                );
            }
            let x_of = |v: i64| inner.left() + inner.width() * ((v - lo) as f32 / span as f32);
            // The median and the 95th percentile (the tiles above give their values).
            for v in [p50, p95] {
                let x = x_of(v);
                painter.add(egui::Shape::dashed_line(
                    &[pos2(x, plot.top() + 3.0), pos2(x, plot.bottom() - 3.0)],
                    Stroke::new(1.0, TEXT_DIM),
                    3.0,
                    2.0,
                ));
            }
            painter.rect_stroke(plot, 6.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
            painter.text(
                pos2(inner.left(), rect.bottom()),
                Align2::LEFT_BOTTOM,
                fmt::ms(lo),
                theme::body(CAPTION),
                TEXT_DIM,
            );
            painter.text(
                pos2(inner.right(), rect.bottom()),
                Align2::RIGHT_BOTTOM,
                fmt::ms(max),
                theme::body(CAPTION),
                TEXT_DIM,
            );
            response.widget_info(|| WidgetInfo {
                label: Some("Latency histogram".to_owned()),
                current_text_value: Some(format!(
                    "{BINS} bars from {} to {}, tallest {top} frame sets",
                    fmt::ms(lo),
                    fmt::ms(max)
                )),
                ..WidgetInfo::new(Role::Image)
            });
            let _ = response.on_hover_text(format!(
                "How many frame sets took each latency, from {} to {}; the tallest bar holds {top}; dashed lines at the median and the 95th percentile",
                fmt::ms(lo),
                fmt::ms(max)
            ));
        },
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
    }
}
