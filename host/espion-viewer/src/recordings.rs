//! The recordings card: the takes to make, the one under way, and how whole each came out.

use eframe::egui::{RichText, Ui};
use espion_server::take::Kind;

use crate::{
    fmt,
    takes::{EMPTY_HALF, Running, TakesView, title},
    theme::{self, AMBER, BODY, TEXT, TEXT_DIM, Tone},
    widgets::{self, Check, Icon},
    worker::{Command, View},
};

/// What to do during a take.
const fn how(kind: Kind) -> &'static str {
    match kind {
        Kind::Wand => {
            "First take shiny and bright things out of the cameras' view. Wave the wand through the whole room for about 100 s, into every corner of every \
             camera's picture. Then lay it on the floor, the foot of its handle down, and leave it still for 5 s."
        }
        Kind::WandCheck => {
            "The same again, moving differently. It is never calibrated from, so it can check a \
             calibration."
        }
        Kind::ExactPixels => {
            "Move the wand slowly for about 60 s, near and far, with short stops. About 13 exact \
             pictures a second."
        }
        Kind::EmptyRoom => {
            "Put the wand away and leave the cameras' view. 20 s with the LEDs lit, then 20 s \
             dark; it stops by itself."
        }
    }
}

/// `main`: the next recording is what to do now.
pub fn show(ui: &mut Ui, view: &View, t: &TakesView, main: bool, send: &mut dyn FnMut(Command)) {
    let (state, tone) = match &t.running {
        Some(r) if r.since.is_some() => ("Recording", Tone::Error),
        Some(_) => ("Getting ready", Tone::Info),
        None if t.finishing > 0 => ("Checking", Tone::Info),
        None => ("Ready", Tone::Neutral),
    };
    widgets::card(
        ui,
        "Recordings",
        |ui| {
            widgets::pill(ui, state, tone);
        },
        |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            if let Some(r) = &t.running {
                running(ui, r, send);
                return;
            }
            // The next one to make is the main action.
            let next = Kind::ALL
                .into_iter()
                .find(|&k| !t.done.iter().any(|d| d.kind == k && d.good))
                .filter(|_| main);
            for kind in Kind::ALL {
                take(ui, view, t, kind, next == Some(kind), send);
            }
            widgets::caption(ui, format!("Saved in {}", t.root.display()));
        },
    );
}

fn take(
    ui: &mut Ui,
    view: &View,
    t: &TakesView,
    kind: Kind,
    next: bool,
    send: &mut dyn FnMut(Command),
) {
    let last = t.done.iter().rev().find(|d| d.kind == kind);
    let good = last.is_some_and(|d| d.good);
    let mark = if good { Check::Done } else { Check::Pending };
    widgets::check_row(ui, mark, title(kind), "");
    if let Some(d) = last {
        let colour = if d.good { TEXT_DIM } else { theme::WARN };
        widgets::text(ui, &d.text, colour);
    }
    if next {
        widgets::text(ui, how(kind), TEXT_DIM);
    }
    let look = if next {
        widgets::Kind::Primary
    } else {
        widgets::Kind::Quiet
    };
    let label = format!(
        "{} {}",
        if last.is_some() {
            "Record again:"
        } else {
            "Record:"
        },
        title(kind).to_lowercase()
    );
    let ready = !view.boards.is_empty() && !view.calib.solving;
    if widgets::button(ui, &label, Some(Icon::Play), look, ready)
        .on_hover_text(how(kind))
        .clicked()
    {
        send(Command::Record(kind));
    }
}

fn running(ui: &mut Ui, r: &Running, send: &mut dyn FnMut(Command)) {
    ui.label(
        RichText::new(title(r.kind))
            .font(theme::medium(BODY))
            .color(TEXT),
    );
    widgets::text(ui, how(r.kind), TEXT_DIM);
    let Some(since) = r.since else {
        ui.horizontal(|ui| {
            widgets::spinner(ui, 16.0, AMBER);
            ui.label(RichText::new("Setting the cameras up, a few seconds").color(TEXT));
        });
        if widgets::button(ui, "Cancel", None, widgets::Kind::Quiet, true).clicked() {
            send(Command::StopRecording);
        }
        return;
    };
    let at = since.elapsed();
    ui.label(
        RichText::new(format!(
            "{}   {:.0} MB",
            fmt::clock(at.as_nanos() as u64),
            r.bytes as f64 * 1e-6
        ))
        .font(theme::semibold(22.0))
        .color(TEXT),
    );
    if r.kind == Kind::EmptyRoom {
        let lit = at < EMPTY_HALF;
        widgets::caption(ui, if lit { "LEDs lit" } else { "LEDs dark" });
    }
    if r.left_out > 0 {
        widgets::text(
            ui,
            format!(
                "{} datagrams lost: the disk is too slow",
                fmt::count(r.left_out)
            ),
            theme::WARN,
        );
    }
    if widgets::button(ui, "Stop recording", None, widgets::Kind::Primary, true).clicked() {
        send(Command::StopRecording);
    }
}
