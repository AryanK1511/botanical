//! Sequence commands above the ruler, shared with the traditional timeline header.

use egui::{Align2, Rect, Response, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;

const BUTTON: f32 = 28.0;
const STEP: f32 = 30.0;
const HEIGHT: f32 = 36.0;

enum Glyph<'a> {
    Icon(Icon),
    Text(&'a str),
}

struct Control<'a> {
    id: &'static str,
    label: &'a str,
    glyph: Glyph<'a>,
}

impl<'a> Control<'a> {
    fn icon(id: &'static str, label: &'a str, icon: Icon) -> Self {
        Self { id, label, glyph: Glyph::Icon(icon) }
    }

    fn text(id: &'static str, label: &'a str, text: &'a str) -> Self {
        Self { id, label, glyph: Glyph::Text(text) }
    }

    fn button(&self, app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, command: &str, enabled: bool, checked: Option<bool>) -> Response {
        let t = app.tokens;
        let shortcut = app.session.shortcuts.primary(command).map(|keys| crate::menus::shortcut_text(&keys));
        let tooltip = shortcut.as_ref().map_or_else(|| self.label.to_owned(), |keys| format!("{} ({keys})", self.label));
        let id = ui.scope_id().with(self.id);
        let resp = if enabled {
            ui.interact(rect, id, Sense::click())
        } else {
            ui.new_child(egui::UiBuilder::new().id_salt(self.id).max_rect(rect).disabled()).interact(rect, id, Sense::click())
        }
        .on_hover_text(tooltip);
        resp.widget_info(|| match checked {
            Some(on) => egui::WidgetInfo::selected(egui::Role::Button, enabled, on, self.label),
            None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, self.label),
        });
        if let Some(keys) = shortcut {
            ui.ctx().accesskit_node_builder(resp.id, |node| node.set_keyboard_shortcut(keys));
        }
        app.auto.add_response(self.id, &resp, self.label);
        let p = ui.painter();
        let ink = if checked == Some(true) {
            p.rect_filled(rect, t.radius_sm, t.accent);
            crate::theme::accent_ink(t.accent)
        } else if enabled {
            if resp.hovered() {
                p.rect_filled(rect, t.radius_sm, t.hover);
            }
            t.icon
        } else {
            t.text_faint
        };
        match self.glyph {
            Glyph::Icon(icon) => icons::paint(p, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), icon, ink),
            Glyph::Text(text) => {
                p.text(rect.center(), Align2::CENTER_CENTER, text, Tokens::ui(13.0), ink);
            }
        }
        if resp.has_focus() {
            p.rect_stroke(rect.shrink(1.0), t.radius_sm, Stroke::new(1.5, t.focus), StrokeKind::Inside);
        }
        if resp.gained_focus() {
            resp.scroll_to_me(None);
        }
        resp
    }

    fn command(&self, app: &mut FilmcraftApp, ui: &mut egui::Ui, at: Rect, id: &str, enabled: bool, checked: Option<bool>) {
        if self.button(app, ui, at, id, enabled, checked).clicked()
            && let Err(error) = crate::menus::invoke_command(app, ui.ctx(), id, json!({}))
        {
            app.ui.status = error;
        }
    }
}

#[derive(Clone, Copy)]
enum SequenceControl {
    Nest,
    Snap,
    Linked,
    Captions,
    Marker,
    Settings,
}

impl SequenceControl {
    fn show(self, app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, has_sequence: bool) {
        match self {
            Self::Nest => Control::icon("timeline.toggle.nest", tl!("Insert and overwrite sequences as nests or individual clips"), Icon::Nest).command(
                app,
                ui,
                rect,
                "sequence.nestSequences",
                true,
                Some(!app.session.state.sequences_as_clips),
            ),
            Self::Snap => Control::icon("timeline.toggle.snap", tl!("Snap in Timeline"), Icon::Magnet).command(
                app,
                ui,
                rect,
                "sequence.snap",
                true,
                Some(app.session.state.snapping),
            ),
            Self::Linked => Control::icon("timeline.toggle.linked", tl!("Linked Selection"), Icon::Link).command(
                app,
                ui,
                rect,
                "sequence.linkedSelection",
                true,
                Some(app.session.state.linked_selection),
            ),
            Self::Captions => {
                Control::icon("timeline.toggle.captions", tl!("Caption track options"), Icon::Captions).button(app, ui, rect, "", false, None);
            }
            Self::Marker => {
                let marker = Control::icon("timeline.toggle.marker", tl!("Add Marker"), Icon::Marker);
                if marker.button(app, ui, rect, "markers.add", has_sequence, None).clicked()
                    && let Err(error) = crate::menus::invoke(app, ui.ctx(), "markers.add", json!({"target": "program"}))
                {
                    app.ui.status = error;
                }
            }
            Self::Settings => {
                let settings = Control::icon("timeline.toggle.settings", tl!("Timeline Display Settings"), Icon::Wrench);
                let response = settings.button(app, ui, rect, "", true, None);
                egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| super::ruler::timeline_settings(app, ui));
            }
        }
    }
}

fn slot(x: f32, y: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(BUTTON, BUTTON))
}

pub(super) fn legacy(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    use SequenceControl::*;
    for (i, control) in [Nest, Snap, Linked, Captions, Marker, Settings].into_iter().enumerate() {
        control.show(app, ui, slot(rect.min.x + 12.0 + i as f32 * STEP, rect.min.y + 26.0), true);
    }
}

/// Draw one toolbar row and return the remaining body for the timeline, including its ruler.
pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, mut body: Rect) -> Rect {
    use SequenceControl::*;
    let has_sequence = app.session.active_sequence().is_some();
    let bar = Rect::from_min_max(body.min, pos2(body.max.x, (body.min.y + HEIGHT).min(body.max.y)));
    body.min.y = bar.max.y;
    if bar.height() < BUTTON {
        return body;
    }

    let t = app.tokens;
    ui.painter().rect_filled(bar, 0.0, t.panel_bg);
    ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, t.separator));
    let mut row = ui.new_child(
        egui::UiBuilder::new().id_salt("timeline-toolbar").max_rect(bar).accessibility_role(egui::Role::Toolbar).accessibility_label(tl!("Timeline Toolbar")),
    );
    row.shrink_clip_rect(bar);
    egui::ScrollArea::horizontal().auto_shrink([false, false]).show(&mut row, |ui| {
        let tools_width = crate::panels::tools::row_width();
        let split = tl!("Split");
        let split_width = ui.painter().layout_no_wrap(split.to_owned(), Tokens::ui(13.0), t.text).size().x + 16.0;
        let left_width = tools_width + split_width + 2.0 * STEP + 16.0;
        let right_width = 8.0 * STEP + 12.0;
        let width = bar.width().max(left_width + right_width);
        let bounds = ui.allocate_exact_size(vec2(width, BUTTON), Sense::hover()).0;
        let y = bounds.min.y + (bar.height() - BUTTON) / 2.0;
        let x = bounds.min.x;
        let tools = Rect::from_min_size(pos2(x, y - 2.0), vec2(tools_width, 32.0));
        crate::panels::tools::show(app, ui, tools);

        let x = x + tools_width + 4.0;
        let split_rect = Rect::from_min_size(pos2(x, y), vec2(split_width, BUTTON));
        Control::text("timeline.splitAtPlayhead", tl!("Split at Playhead"), split).command(app, ui, split_rect, "sequence.addEdit", has_sequence, None);
        let x = split_rect.right() + 4.0;
        Control::icon("timeline.undo", tl!("Undo"), Icon::Undo).command(app, ui, slot(x, y), "edit.undo", app.session.history.can_undo(), None);
        Control::icon("timeline.redo", tl!("Redo"), Icon::Redo).command(app, ui, slot(x + STEP, y), "edit.redo", app.session.history.can_redo(), None);

        let x = bounds.right() - right_width;
        for (i, control) in [Nest, Marker, Settings, Snap, Linked].into_iter().enumerate() {
            let gap = if i >= 3 { 6.0 } else { 0.0 };
            control.show(app, ui, slot(x + i as f32 * STEP + gap, y), has_sequence);
        }
        let x = x + 5.0 * STEP + 8.0;
        Control::icon("timeline.zoom.fit", tl!("Zoom to Sequence"), Icon::Fullscreen).command(app, ui, slot(x, y), "view.zoomToSequence", has_sequence, None);
        Control::text("timeline.zoom.out", tl!("Zoom Out"), "−").command(app, ui, slot(x + STEP, y), "view.zoomOut", has_sequence, None);
        Control::text("timeline.zoom.in", tl!("Zoom In"), "+").command(app, ui, slot(x + 2.0 * STEP, y), "view.zoomIn", has_sequence, None);
    });
    body
}
