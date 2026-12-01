//! Accessible names for what the views paint, so the egui MCP tools find each camera, marker
//! and blob by its label.

use eframe::egui::{Pos2, Rect, Role, Sense, Ui, Vec2, WidgetInfo};

/// A label named `name` for something painted at `at` (a hover target of 10 points).
pub fn label(ui: &Ui, at: Pos2, id: impl std::hash::Hash + std::fmt::Debug, name: String) {
    ui.interact(
        Rect::from_center_size(at, Vec2::splat(10.0)),
        ui.make_persistent_id(id),
        Sense::hover(),
    )
    .widget_info(|| WidgetInfo::labeled(Role::Label, true, &name));
}
