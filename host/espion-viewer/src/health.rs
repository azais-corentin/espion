//! The health panel: each camera as one row (its badge, name and status) that opens on its
//! figures (network, clock, frames over the last 10 s, ambient light, calibration), the
//! pipeline's frame sets, and the capture-to-close latency. [`summary`] rolls it all up into
//! one line for the top bar.

use eframe::egui::{
    self, Align2, Id, RichText, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use espion_calib::{Mac, drift::Status};
use espion_proto::cam::{LedStatus, PtpPort};
use espion_server::{pipeline::BoardHealth, session::LinkStatus};

use crate::{
    cameras2d, fmt,
    history::{History, Rates, WINDOW},
    ident::{self, CamStatus, Ident},
    theme::{self, AMBER, BODY, CAPTION, INK, LINE, TEXT, TEXT_DIM, TEXT_FAINT, Tone},
    widgets::{self, Kind},
    worker::{Command, View},
};

/// Bars of the latency histogram.
const BINS: usize = 28;
/// Share of incomplete frame sets that is worth a word, over the window.
const INCOMPLETE_FLAG: f64 = 0.01;

pub fn show(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    history: &History,
    scratch: &mut Vec<i64>,
    send: &mut dyn FnMut(Command),
) {
    ui.spacing_mut().item_spacing.y = 10.0;
    let statuses = statuses(view, ident, history);
    cameras(ui, view, ident, history, &statuses, send);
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

/// Every camera's status, in order.
pub fn statuses(view: &View, ident: &Ident, history: &History) -> Vec<(Mac, CamStatus)> {
    ident
        .macs()
        .iter()
        .map(|&mac| {
            let (b, link) = board(view, mac);
            let rates = b.and_then(|b| history.board(b));
            let calibrated = view.rig.cameras.iter().any(|c| c.mac == mac);
            (
                mac,
                ident::status(
                    b,
                    link,
                    view.calib.drift(mac),
                    calibrated,
                    rates.as_ref(),
                    view.calib.drift_limit_px,
                ),
            )
        })
        .collect()
}

/// The cameras' state in a few words and its tone.
fn cameras_summary(statuses: &[(Mac, CamStatus)]) -> (Tone, String) {
    let n = statuses.len();
    let flagged: Vec<&CamStatus> = statuses
        .iter()
        .map(|(_, s)| s)
        .filter(|s| s.flagged())
        .collect();
    if n == 0 {
        return (Tone::Neutral, "No camera yet".to_owned());
    }
    if !flagged.is_empty() {
        let tone = if flagged.iter().any(|s| s.tone == Tone::Error) {
            Tone::Error
        } else {
            Tone::Warn
        };
        return (
            tone,
            format!(
                "{} camera{} need{} attention",
                flagged.len(),
                if flagged.len() == 1 { "" } else { "s" },
                if flagged.len() == 1 { "s" } else { "" }
            ),
        );
    }
    let uncalibrated = statuses
        .iter()
        .filter(|(_, s)| s.label == "Uncalibrated")
        .count();
    if uncalibrated == n {
        return (Tone::Neutral, format!("{n} cameras, not calibrated yet"));
    }
    let healthy = statuses.iter().filter(|(_, s)| s.tone == Tone::Ok).count();
    if healthy == n {
        (Tone::Ok, "All cameras healthy".to_owned())
    } else {
        (Tone::Neutral, format!("{healthy} of {n} cameras healthy"))
    }
}

/// Everything in one line: the cameras, then the frame sets.
pub fn summary(view: &View, ident: &Ident, history: &History) -> (Tone, String) {
    let statuses = statuses(view, ident, history);
    let (tone, text) = cameras_summary(&statuses);
    if matches!(tone, Tone::Warn | Tone::Error) {
        return (tone, text);
    }
    if let Some(p) = history.pipeline(view) {
        let sets = p.complete + p.incomplete;
        let share = p.incomplete as f64 / sets.max(1) as f64;
        if sets > 0 && share >= INCOMPLETE_FLAG {
            return (
                Tone::Warn,
                format!("{text}; {} of frame sets incomplete", fmt::percent(share)),
            );
        }
    }
    (tone, text)
}

fn cameras(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    history: &History,
    statuses: &[(Mac, CamStatus)],
    send: &mut dyn FnMut(Command),
) {
    let (tone, text) = cameras_summary(statuses);
    widgets::card(
        ui,
        "Cameras",
        |ui| {
            if !statuses.is_empty() {
                widgets::pill(ui, &text, tone);
            }
        },
        |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if statuses.is_empty() && view.links.is_empty() {
                widgets::text(ui, "No camera has answered yet.", TEXT_DIM);
            }
            let bumped: Vec<Mac> = statuses
                .iter()
                .filter(|(_, s)| s.label == "Bumped")
                .map(|(m, _)| *m)
                .collect();
            for (mac, status) in statuses {
                camera(ui, view, ident, history, *mac, status, &bumped, send);
            }
            // Addresses asked for that have not said who they are.
            let unknown: Vec<_> = view
                .links
                .iter()
                .filter(|(a, _)| !view.boards.iter().any(|b| b.addr == Some(*a)))
                .collect();
            if !unknown.is_empty() {
                if !statuses.is_empty() {
                    widgets::hairline(ui);
                }
                widgets::caption(
                    ui,
                    format!(
                        "Asking {} network address{} for a camera",
                        unknown.len(),
                        if unknown.len() == 1 { "" } else { "es" }
                    ),
                );
                ui.add_space(4.0);
                for (addr, s) in unknown {
                    let (tone, text) = if s.answered {
                        ident::link_text(s)
                    } else {
                        (Tone::Neutral, "no reply yet".to_owned())
                    };
                    let addr = addr.to_string();
                    ui.horizontal(|ui| {
                        let r = ui.add(
                            egui::Label::new(
                                RichText::new(&addr).font(theme::mono(11.0)).color(TEXT_DIM),
                            )
                            .truncate(),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::Label, true, format!("{addr}: {text}"))
                        });
                        r.on_hover_text(format!("{addr}: {text}"));
                    });
                    ui.label(RichText::new(&text).font(theme::body(CAPTION)).color(
                        if tone == Tone::Neutral {
                            TEXT_FAINT
                        } else {
                            tone.colour()
                        },
                    ));
                    ui.add_space(2.0);
                }
            }
        },
    );
}

#[expect(clippy::too_many_arguments, reason = "the row's whole context")]
fn camera(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    history: &History,
    mac: Mac,
    status: &CamStatus,
    bumped: &[Mac],
    send: &mut dyn FnMut(Command),
) {
    let name = ident.name(mac);
    // Only while it sends: its last temperature says nothing about a board that fell silent.
    let chip = board(view, mac)
        .0
        .filter(|b| history.board(b).is_some_and(|r| r.frames > 0))
        .and_then(|b| b.state?.chip_temp_mc);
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
                if let Some(mc) = chip {
                    let text = fmt::celsius(mc);
                    let label = format!("{name} chip temperature: {text}");
                    ui.label(RichText::new(text).font(theme::mono(11.5)).color(TEXT_DIM))
                        .on_hover_text(CHIP_TEMP_TIP)
                        .widget_info(|| WidgetInfo::labeled(Role::Label, true, label.clone()));
                }
            });
        },
        |ui| details(ui, view, ident, history, mac, status, bumped, send),
    );
}

/// What the chip's temperature is and is not.
const CHIP_TEMP_TIP: &str = "Temperature of its processor chip, within 2 °C from 20 to 100 °C. \
     The LEDs, the other parts and the air in the case are not measured.";

fn group(ui: &mut Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(
        RichText::new(title)
            .font(theme::semibold(12.0))
            .color(TEXT_DIM),
    );
    ui.add_space(2.0);
}

/// Sentence case: the first letter up.
fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

#[expect(clippy::too_many_arguments, reason = "the details' whole context")]
#[expect(clippy::too_many_lines, reason = "one group after the other")]
fn details(
    ui: &mut Ui,
    view: &View,
    ident: &Ident,
    history: &History,
    mac: Mac,
    status: &CamStatus,
    bumped: &[Mac],
    send: &mut dyn FnMut(Command),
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
                if matches!(status.tone, Tone::Ok | Tone::Neutral) {
                    TEXT_DIM
                } else {
                    status.tone.colour()
                },
            );
            if status.label == "Drifting" && bumped.iter().any(|m| *m != mac) {
                ui.add_space(4.0);
                let others: Vec<String> = bumped
                    .iter()
                    .filter(|m| **m != mac)
                    .map(|m| ident.name(*m))
                    .collect();
                widgets::text(
                    ui,
                    format!(
                        "Probably not this camera: {} was bumped, which shifts every tracked \
                         marker. Deal with {} first.",
                        others.join(" and "),
                        if others.len() == 1 { "it" } else { "them" }
                    ),
                    TEXT_DIM,
                );
            }
            if let Some(b) = b
                && b.bumped
            {
                ui.add_space(6.0);
                if widgets::button(ui, "Clear the knock", None, Kind::Secondary, true)
                    .on_hover_text(
                        "You checked the camera and it did not move: stop flagging this knock",
                    )
                    .clicked()
                {
                    send(Command::ClearBump(mac));
                }
            }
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
                    capital(&text),
                    Some(tone),
                    "Whether it answers and runs as tracking needs",
                );
            }
            let Some(b) = b else {
                return;
            };
            if let Some(mc) = b.state.and_then(|s| s.chip_temp_mc) {
                group(ui, "Board");
                kv(
                    ui,
                    "Chip temperature",
                    fmt::celsius(mc),
                    None,
                    CHIP_TEMP_TIP,
                );
            }
            if let Some(l) = b.state.and_then(|s| s.leds) {
                group(ui, "LEDs");
                let (tone, text) = ident::led_text(l.status);
                kv(
                    ui,
                    "State",
                    capital(text),
                    Some(tone),
                    "The infrared LEDs around the lens, which light the markers. After a fault \
                     they stay off until the LEDs switch is turned off and on",
                );
                if l.status == LedStatus::On {
                    kv(
                        ui,
                        "Flash",
                        fmt::ms(i64::from(l.pulse_ns)),
                        None,
                        "How long they light each frame: it follows the exposure, at most 0.5 ms",
                    );
                }
            }
            group(ui, "Clock");
            match b.ptp() {
                Some(p) => {
                    let locked = matches!(p.port, PtpPort::Slave | PtpPort::Master);
                    kv(
                        ui,
                        "State",
                        capital(ident::clock_text(p.port)),
                        Some(if locked { Tone::Ok } else { Tone::Warn }),
                        "Its clock follows the reference camera's so frames can be matched",
                    );
                    if p.port != PtpPort::Master {
                        kv(
                            ui,
                            "Offset",
                            p.offset_ns.map_or("—".to_owned(), fmt::offset),
                            None,
                            "Its clock's last measured offset from the reference",
                        );
                    }
                    let g = p.grandmaster;
                    let gm = ident::clock_mac(g);
                    let reference = match gm {
                        Some(gm) if gm == mac => "This camera".to_owned(),
                        Some(gm) if ident.number(gm) > 0 => ident.long_name(gm),
                        _ => g.iter().map(|x| format!("{x:02x}")).collect::<String>(),
                    };
                    kv(
                        ui,
                        "Reference",
                        reference,
                        None,
                        "The camera whose clock every camera follows",
                    );
                }
                None => kv(ui, "State", "No clock".to_owned(), Some(Tone::Warn), ""),
            }
            let rates = history.board(b).unwrap_or_default();
            let span = history.span_s(view);
            group(
                ui,
                &if history.full(view) {
                    format!("Frames, last {} s", WINDOW.as_secs())
                } else {
                    format!("Frames, last {:.0} s (filling up)", span.max(0.0))
                },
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
                if calibrated { "Yes" } else { "No" }.to_owned(),
                Some(if calibrated { Tone::Ok } else { Tone::Neutral }),
                "The rig's calibration has this camera",
            );
            kv(
                ui,
                "Reprojection error",
                if calibrated && view.frame.is_some() {
                    fmt::px(b.reprojection_px)
                } else {
                    "—".to_owned()
                },
                (calibrated && b.reprojection_px > ident::REPROJECTION_FLAG_PX)
                    .then_some(Tone::Warn),
                "How far its blobs are from the triangulated markers in the newest frames, \
                 smoothed over about 1 s",
            );
            if let Some(d) = view.calib.drift(mac) {
                let limit = fmt::px(view.calib.drift_limit_px);
                let (text, tone) = match d.status {
                    Status::Ok => match d.baseline_px {
                        Some(_) => (
                            format!("Steady, {} (limit {limit})", fmt::px(d.rms_px)),
                            Tone::Ok,
                        ),
                        None => ("Learning its baseline".to_owned(), Tone::Neutral),
                    },
                    Status::Drift { rms_px } => (
                        format!("Drifted, {} (limit {limit})", fmt::px(rms_px)),
                        Tone::Warn,
                    ),
                    Status::Bumped => ("Bumped".to_owned(), Tone::Error),
                };
                kv(
                    ui,
                    "Drift check",
                    text,
                    Some(tone),
                    &format!(
                        "Its error over a longer stretch, against the baseline learnt after \
                         the calibration ({}): drift is flagged over {limit}",
                        d.baseline_px.map_or("being learnt".to_owned(), fmt::px)
                    ),
                );
            }
            kv(
                ui,
                "Knock sensor",
                if b.bumped { "Felt a knock" } else { "Quiet" }.to_owned(),
                Some(if b.bumped { Tone::Error } else { Tone::Ok }),
                "Its accelerometer felt a knock since tracking started or the knock was cleared",
            );
        });
    });
    ui.add_space(6.0);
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
            format!("{:.0} fps", r.frames as f64 / span)
        } else {
            "—".to_owned()
        },
        None,
        &format!(
            "Frames per second; {} frames since the start",
            fmt::count(b.frames)
        ),
    );
    kv(
        ui,
        "Lost",
        fmt::share(r.lost, r.frames + r.lost),
        warn(r.lost),
        &format!(
            "Frames whose blobs never came: skipped by the camera for lack of time, or lost on the \
             way; {} since the start",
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
    if b.picture.is_some() {
        kv(
            ui,
            "Video",
            cameras2d::video_text(&b.video),
            None,
            &format!(
                "Its live picture, over the last second; {} pictures since the start, {} lost",
                fmt::count(b.video.whole),
                fmt::count(b.video.cut)
            ),
        );
    }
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
    let full = history.full(view);
    let span = history.span_s(view);
    widgets::card(
        ui,
        "Frame sets",
        |ui| {
            widgets::caption(
                ui,
                if full {
                    format!("last {} s", WINDOW.as_secs())
                } else if span > 0.0 {
                    format!("last {span:.0} s, filling up")
                } else {
                    "no frame yet".to_owned()
                },
            );
        },
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let p = history.pipeline(view).unwrap_or_default();
            let sets = p.complete + p.incomplete;
            let kv = |ui: &mut Ui, key: &str, value: String, tone: Option<Tone>, tip: &str| {
                widgets::kv(ui, "Frame sets", key, &value, tone, tip);
            };
            widgets::caption(ui, "A frame set is every camera's frame of one instant.");
            if view.calib.solving {
                widgets::text(
                    ui,
                    "A solve is running: it competes with tracking for the computer, so some \
                     frame sets may close late or incomplete meanwhile.",
                    TEXT_DIM,
                );
            }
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
                (sets > 0 && p.incomplete as f64 / sets as f64 >= INCOMPLETE_FLAG)
                    .then_some(Tone::Warn),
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
                "Frames from a board that has not said who it is yet: normal for a moment at \
                 the start",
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
                    "95 %",
                    &fmt::ms(p95),
                    "",
                    None,
                    "95 % of the frame sets closed faster than this",
                );
                widgets::stat(
                    ui,
                    w,
                    "Max",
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
                "How many frame sets took each latency, from {} to {}; the tallest bar holds \
                 {top}; dashed lines at the median and the 95th percentile",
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
