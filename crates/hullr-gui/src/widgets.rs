//! Reusable widgets, styled after shadcn/ui components (button, badge, card,
//! tabs, table, progress, alert), plus the painter-based line plot.

use crate::state::Page;
use crate::theme::{self, Palette};
use eframe::egui::{
    self, epaint::Mesh, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, Response, RichText, ScrollArea, Sense,
    Shape, Stroke, StrokeKind, Ui, UiBuilder,
};
use std::collections::VecDeque;

/// shadcn button variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Primary,
    Outline,
    Ghost,
    Destructive,
}

/// (fill, hover fill, border, text) for a button variant.
fn variant_colors(p: &Palette, v: Variant) -> (Color32, Color32, Color32, Color32) {
    let none = Color32::TRANSPARENT;
    match v {
        Variant::Primary => (p.primary, p.primary_hover, none, p.primary_foreground),
        Variant::Outline => (p.input_bg, p.accent, p.input, p.foreground),
        Variant::Ghost => (none, p.accent, none, p.foreground),
        Variant::Destructive => (p.destructive.gamma_multiply(0.10), p.destructive.gamma_multiply(0.20), none, p.destructive),
    }
}

/// Shared button body; `size` is (height, horizontal padding, font size).
fn button_sized(ui: &mut Ui, enabled: bool, variant: Variant, text: &str, size: (f32, f32, f32)) -> Response {
    let (fill, hover, border, fg) = variant_colors(theme::of(ui), variant);
    ui.scope(|ui| {
        let ring = theme::of(ui).ring;
        ui.spacing_mut().button_padding = vec2(size.1, 0.0);
        ui.spacing_mut().interact_size.y = size.0;
        let w = &mut ui.visuals_mut().widgets;
        for (s, f, b) in [(&mut w.inactive, fill, border), (&mut w.hovered, hover, border), (&mut w.active, hover, ring)] {
            s.weak_bg_fill = f;
            s.bg_stroke = Stroke::new(1.0_f32, b);
            s.fg_stroke.color = fg;
            s.corner_radius = theme::RADIUS_MD;
        }
        ui.add_enabled(enabled, egui::Button::new(RichText::new(text).font(theme::medium(size.2))).min_size(vec2(0.0, size.0)))
    })
    .inner
}

/// A standard button.
pub fn button(ui: &mut Ui, variant: Variant, text: &str) -> Response {
    button_enabled(ui, true, variant, text)
}

/// A standard button that can be disabled.
pub fn button_enabled(ui: &mut Ui, enabled: bool, variant: Variant, text: &str) -> Response {
    button_sized(ui, enabled, variant, text, (theme::CONTROL_H, 12.0, 14.0))
}

/// A compact button for table rows and inline actions.
pub fn small_button(ui: &mut Ui, variant: Variant, text: &str) -> Response {
    button_sized(ui, true, variant, text, (26.0, 9.0, 12.5))
}

/// A single-line text input.
pub fn input(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(width).margin(Margin::symmetric(10, 7)))
}

/// A checkbox with shadcn's tighter corner radius.
pub fn checkbox(ui: &mut Ui, value: &mut bool, text: &str) -> Response {
    ui.scope(|ui| {
        let ring = theme::of(ui).ring;
        let w = &mut ui.visuals_mut().widgets;
        for s in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            s.bg_stroke.color = ring;
            s.corner_radius = CornerRadius::same(4);
        }
        ui.checkbox(value, text)
    })
    .inner
}

/// A tinted pill with a status dot.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let font = theme::medium(12.0);
    let avail = (ui.available_width() - 30.0).max(20.0);
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(avail);
    let galley = ui.fonts(|f| f.layout_job(job));
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 27.0, 22.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(11), color.gamma_multiply(0.12));
    p.circle_filled(pos2(rect.left() + 11.0, rect.center().y), 3.0, color);
    p.galley(pos2(rect.left() + 18.0, rect.center().y - galley.size().y / 2.0), galley, color);
    let label = text.to_string();
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &label));
    resp.on_hover_text(text)
}

/// A bordered card that fills the available width.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = theme::of(ui);
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(theme::RADIUS_XL)
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Page title and subtitle on the left, `actions` right-aligned.
pub fn page_header(ui: &mut Ui, title: &str, subtitle: &str, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(title).font(theme::medium(22.0)));
            muted_label(ui, subtitle);
        });
        ui.with_layout(Layout::right_to_left(Align::Center), actions);
    });
    ui.add_space(8.0);
}

/// A segmented tab control.
pub fn tabs<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, items: &[(T, &str)]) {
    let p = theme::of(ui);
    egui::Frame::new().fill(p.muted).corner_radius(theme::RADIUS_LG).inner_margin(Margin::same(3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (v, label) in items {
                let on = value == v;
                let fill = if on { p.background } else { Color32::TRANSPARENT };
                let stroke = if on { p.border } else { Color32::TRANSPARENT };
                let fg = if on { p.foreground } else { p.muted_foreground };
                let text = RichText::new(*label).font(theme::medium(13.0)).color(fg);
                let b = egui::Button::new(text).fill(fill).stroke(Stroke::new(1.0_f32, stroke)).min_size(vec2(0.0, 26.0));
                let r = ui.add(b);
                r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, *label));
                if r.clicked() {
                    *value = *v;
                }
            }
        });
    });
}

/// A tinted callout box.
pub fn alert(ui: &mut Ui, title: &str, lines: &[String], color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.08))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.4)))
        .corner_radius(theme::RADIUS_LG)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).font(theme::medium(14.0)).color(color));
            for l in lines {
                ui.label(l);
            }
        });
}

/// A thin progress bar; `None` animates an indeterminate sweep.
pub fn progress(ui: &mut Ui, fraction: Option<f32>, width: f32) {
    let p = theme::of(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    let radius = CornerRadius::same(3);
    ui.painter().rect_filled(rect, radius, p.muted);
    let fill = match fraction {
        Some(f) => Rect::from_min_size(rect.min, vec2(rect.width() * f.clamp(0.0, 1.0), rect.height())),
        None => {
            ui.ctx().request_repaint();
            let t = (ui.input(|i| i.time) % 1.4 / 1.4) as f32;
            let x = rect.left() + rect.width() * (t * 1.3 - 0.3);
            Rect::from_min_size(pos2(x, rect.top()), vec2(rect.width() * 0.3, rect.height())).intersect(rect)
        }
    };
    if fill.width() > 0.0 {
        ui.painter().rect_filled(fill, radius, p.primary);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ProgressIndicator, true, "progress"));
}

/// Column of a [`table`]: header, minimum width, and share of spare width.
pub struct Col(pub &'static str, pub f32, pub f32);

/// Column widths: every column gets its minimum, spare space goes by weight.
pub fn column_widths(cols: &[Col], avail: f32) -> Vec<f32> {
    let spare = (avail - cols.iter().map(|c| c.1).sum::<f32>()).max(0.0);
    let weight = cols.iter().map(|c| c.2).sum::<f32>().max(f32::EPSILON);
    cols.iter().map(|c| c.1 + spare * c.2 / weight).collect()
}

const ROW_H: f32 = 44.0;
const CELL_PAD: f32 = 12.0;

/// A bordered data table with hover rows. `cell` draws one (row, column) cell.
/// When `selected` is given the rows are clickable (it says which are active);
/// returns the clicked row.
pub fn table(ui: &mut Ui, id: &str, cols: &[Col], rows: usize, selected: Option<&dyn Fn(usize) -> bool>, mut cell: impl FnMut(&mut Ui, usize, usize)) -> Option<usize> {
    let p = theme::of(ui);
    let mut clicked = None;
    egui::Frame::new().stroke(Stroke::new(1.0_f32, p.border)).corner_radius(theme::RADIUS_LG).inner_margin(Margin::same(1)).show(ui, |ui| {
        let widths = column_widths(cols, ui.available_width());
        let total: f32 = widths.iter().sum();
        ScrollArea::both().id_salt(id).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            // Cell rectangles for a row, inset by the cell padding.
            let cells = |row: Rect| {
                let mut x = row.left();
                widths
                    .iter()
                    .map(|w| {
                        let r = Rect::from_min_size(pos2(x, row.top()), vec2(*w, row.height())).shrink2(vec2(CELL_PAD, 0.0));
                        x += w;
                        r
                    })
                    .collect::<Vec<_>>()
            };
            let (head, _) = ui.allocate_exact_size(vec2(total, 38.0), Sense::hover());
            for (c, r) in cols.iter().zip(cells(head)) {
                ui.painter().text(r.left_center(), Align2::LEFT_CENTER, c.0, theme::medium(13.0), p.muted_foreground);
            }
            for i in 0..rows {
                let (row, _) = ui.allocate_exact_size(vec2(total, ROW_H), Sense::hover());
                if !ui.is_rect_visible(row) {
                    continue;
                }
                ui.painter().hline(row.x_range(), row.top(), Stroke::new(1.0_f32, p.border));
                let mut on = false;
                if let Some(sel) = selected {
                    on = sel(i);
                    let resp = ui.interact(row, ui.id().with((id, i)), Sense::click());
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, format!("row {}", i + 1)));
                    if resp.has_focus() {
                        ui.painter().rect_stroke(row, theme::RADIUS_SM, Stroke::new(1.0_f32, p.ring), StrokeKind::Inside);
                    }
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                }
                let fill = if on {
                    p.accent
                } else if ui.rect_contains_pointer(row) {
                    p.accent.gamma_multiply(0.5)
                } else {
                    Color32::TRANSPARENT
                };
                // Keep clear of the frame's rounded corners on the last row.
                let radius = if i + 1 == rows { CornerRadius { sw: 9, se: 9, ..CornerRadius::ZERO } } else { CornerRadius::ZERO };
                ui.painter().rect_filled(row.with_min_y(row.top() + 1.0), radius, fill);
                for (j, r) in cells(row).into_iter().enumerate() {
                    let layout = Layout::left_to_right(Align::Center);
                    let mut child = ui.new_child(UiBuilder::new().id_salt((id, i, j)).max_rect(r).layout(layout));
                    child.shrink_clip_rect(r.expand2(vec2(4.0, 0.0)));
                    child.spacing_mut().item_spacing.x = 6.0;
                    child.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    // Selectable labels would swallow the row click.
                    child.style_mut().interaction.selectable_labels = selected.is_none();
                    cell(&mut child, i, j);
                }
            }
        });
    });
    clicked
}

/// Sidebar entry with icon and count. Returns true when clicked.
pub fn nav_item(ui: &mut Ui, page: Page, active: bool, count: Option<usize>) -> bool {
    let p = theme::of(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    let hot = active || resp.hovered() || resp.has_focus();
    if hot {
        ui.painter().rect_filled(rect, theme::RADIUS_MD, if p.sidebar == p.accent { p.border } else { p.accent });
    }
    if active && !ui.visuals().dark_mode {
        ui.painter().rect_stroke(rect, theme::RADIUS_MD, Stroke::new(1.0_f32, p.border), StrokeKind::Inside);
    }
    let fg = if hot { p.foreground } else { p.muted_foreground };
    let icon = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(16.0, 16.0));
    page_icon(ui.painter(), icon, page, Stroke::new(1.4_f32, fg));
    let font = if active { theme::medium(14.0) } else { FontId::proportional(14.0) };
    ui.painter().text(pos2(rect.left() + 36.0, rect.center().y), Align2::LEFT_CENTER, page.title(), font, fg);
    if let Some(n) = count {
        ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, n, FontId::proportional(12.0), p.muted_foreground);
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, active, page.title()));
    resp.clicked()
}

/// Line icons drawn on a 16x16 grid, in the spirit of Lucide.
fn page_icon(painter: &egui::Painter, rect: Rect, page: Page, st: Stroke) {
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * (rect.width() / 16.0);
    let line = |pts: &[(f32, f32)]| {
        painter.add(Shape::line(pts.iter().map(|(x, y)| at(*x, *y)).collect(), st));
    };
    let square = |x: f32, y: f32, w: f32, h: f32| {
        painter.rect_stroke(Rect::from_min_max(at(x, y), at(x + w, y + h)), CornerRadius::same(1), st, StrokeKind::Middle);
    };
    match page {
        Page::Containers => {
            line(&[(8.0, 1.0), (14.5, 4.5), (14.5, 11.5), (8.0, 15.0), (1.5, 11.5), (1.5, 4.5), (8.0, 1.0)]);
            line(&[(1.5, 4.5), (8.0, 8.0), (14.5, 4.5)]);
            line(&[(8.0, 8.0), (8.0, 15.0)]);
        }
        Page::Images => {
            line(&[(8.0, 1.5), (15.0, 5.0), (8.0, 8.5), (1.0, 5.0), (8.0, 1.5)]);
            line(&[(1.0, 8.3), (8.0, 11.8), (15.0, 8.3)]);
            line(&[(1.0, 11.5), (8.0, 15.0), (15.0, 11.5)]);
        }
        Page::Volumes => {
            painter.add(Shape::ellipse_stroke(at(8.0, 3.5), vec2(6.0, 2.3), st));
            for y in [8.0, 12.5] {
                line(&[(2.0, y), (4.5, y + 1.8), (8.0, y + 2.3), (11.5, y + 1.8), (14.0, y)]);
            }
            line(&[(2.0, 3.5), (2.0, 12.5)]);
            line(&[(14.0, 3.5), (14.0, 12.5)]);
        }
        Page::Networks => {
            for (x, y) in [(8.0, 3.0), (3.0, 12.5), (13.0, 12.5)] {
                painter.circle_stroke(at(x, y), 1.9, st);
            }
            line(&[(8.0, 4.9), (8.0, 8.0), (3.0, 8.0), (3.0, 10.6)]);
            line(&[(8.0, 8.0), (13.0, 8.0), (13.0, 10.6)]);
        }
        Page::Compose => {
            square(5.5, 1.0, 5.0, 4.5);
            square(1.0, 10.5, 5.0, 4.5);
            square(10.0, 10.5, 5.0, 4.5);
            line(&[(8.0, 5.5), (8.0, 8.0)]);
            line(&[(3.5, 10.5), (3.5, 8.0), (12.5, 8.0), (12.5, 10.5)]);
        }
        Page::System => {
            for (y, knob) in [(3.0, 10.5), (8.0, 5.0), (13.0, 11.0)] {
                line(&[(1.0, y), (knob - 1.8, y)]);
                line(&[(knob + 1.8, y), (15.0, y)]);
                painter.circle_stroke(at(knob, y), 1.8, st);
            }
        }
    }
}

/// A filled status dot.
pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// Centered friendly message for an empty page. Returns true if the button
/// (when given) was clicked.
pub fn empty_state(ui: &mut Ui, title: &str, hint: &str, action: Option<&str>) -> bool {
    let mut clicked = false;
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.3).clamp(16.0, 180.0));
        ui.label(RichText::new(title).font(theme::medium(18.0)));
        muted_label(ui, hint);
        if let Some(b) = action {
            ui.add_space(10.0);
            clicked = button(ui, Variant::Primary, b).clicked();
        }
    });
    clicked
}

/// Secondary text.
pub fn muted_label(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).color(theme::of(ui).muted_foreground));
}

/// Section title or row name in medium weight.
pub fn strong_label(ui: &mut Ui, text: &str) -> Response {
    ui.label(RichText::new(text).font(theme::medium(14.0)))
}

/// Pick a plot ceiling: at least `floor`, rounded up to a tidy number.
pub fn nice_max(value_max: f32, floor: f32) -> f32 {
    let v = value_max.max(floor).max(f32::EPSILON);
    let mag = 10f32.powf(v.log10().floor());
    let n = v / mag;
    let step = if n <= 1.0 { 1.0 } else if n <= 2.0 { 2.0 } else if n <= 5.0 { 5.0 } else { 10.0 };
    step * mag
}

/// Map samples to points inside `rect`: oldest on the left, newest on the
/// right edge, `y_max` at the top. A single sample is drawn as a flat line.
pub fn plot_points(values: &[f32], rect: Rect, y_max: f32) -> Vec<Pos2> {
    let n = values.len();
    if n == 0 || y_max <= 0.0 {
        return vec![];
    }
    let x_at = |i: usize| if n == 1 { rect.right() } else { rect.left() + rect.width() * i as f32 / (n - 1) as f32 };
    let pts: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| pos2(x_at(i), rect.bottom() - rect.height() * (v / y_max).clamp(0.0, 1.0)))
        .collect();
    if n == 1 {
        return vec![pos2(rect.left(), pts[0].y), pts[0]];
    }
    pts
}

/// A card with a title, the current value and an area plot.
pub fn line_plot(ui: &mut Ui, values: &VecDeque<f32>, size: egui::Vec2, color: Color32, y_max: f32, title: &str, current: &str) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    let p = theme::of(ui);
    painter.rect(rect, theme::RADIUS_LG, p.card, Stroke::new(1.0_f32, p.border), StrokeKind::Inside);
    let inner = Rect::from_min_max(rect.min + vec2(14.0, 40.0), rect.max - vec2(14.0, 12.0));
    for f in [0.0, 0.5, 1.0] {
        painter.hline(inner.x_range(), inner.bottom() - inner.height() * f, Stroke::new(1.0_f32, p.border));
    }
    let vals: Vec<f32> = values.iter().copied().collect();
    let pts = plot_points(&vals, inner, y_max);
    if pts.len() >= 2 {
        // Gradient fill as a triangle strip (the area is not convex).
        let mut mesh = Mesh::default();
        for pt in &pts {
            mesh.colored_vertex(*pt, color.gamma_multiply(0.25));
            mesh.colored_vertex(pos2(pt.x, inner.bottom()), color.gamma_multiply(0.02));
        }
        for i in 0..(pts.len() as u32 - 1) * 2 {
            mesh.add_triangle(i, i + 1, i + 2);
        }
        painter.add(Shape::mesh(mesh));
        painter.add(Shape::line(pts, Stroke::new(1.8_f32, color)));
    }
    painter.text(rect.left_top() + vec2(14.0, 12.0), Align2::LEFT_TOP, title, FontId::proportional(13.0), p.muted_foreground);
    painter.text(rect.right_top() + vec2(-14.0, 11.0), Align2::RIGHT_TOP, current, theme::medium(14.0), p.foreground);
    painter.text(inner.left_top() + vec2(0.0, 2.0), Align2::LEFT_TOP, format!("max {}", trim_float(y_max)), FontId::proportional(10.0), p.muted_foreground);
}

/// Plot ceiling label: byte counts for large values, whole numbers otherwise.
fn trim_float(v: f32) -> String {
    if v >= 1_000_000.0 {
        hullr_core::container::human_bytes(v as u64)
    } else {
        format!("{v:.0}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_max_rounds_up() {
        assert_eq!(nice_max(0.0, 100.0), 100.0);
        assert_eq!(nice_max(130.0, 100.0), 200.0);
        assert_eq!(nice_max(420.0, 100.0), 500.0);
        assert_eq!(nice_max(900.0, 100.0), 1000.0);
        assert!(nice_max(0.0, 0.0) > 0.0);
        assert_eq!(nice_max(3.0e8, 0.0), 5.0e8);
    }

    #[test]
    fn points_span_the_rect() {
        let rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 50.0));
        let pts = plot_points(&[0.0, 50.0, 100.0], rect, 100.0);
        assert_eq!(pts, vec![pos2(0.0, 50.0), pos2(50.0, 25.0), pos2(100.0, 0.0)]);
        // Values above the ceiling clamp to the top.
        assert_eq!(plot_points(&[0.0, 500.0], rect, 100.0)[1].y, 0.0);
        assert!(plot_points(&[], rect, 100.0).is_empty());
        let single = plot_points(&[100.0], rect, 100.0);
        assert_eq!(single.len(), 2);
        assert_eq!(single[0].y, single[1].y);
    }

    #[test]
    fn columns_share_spare_width() {
        let cols = [Col("a", 100.0, 1.0), Col("b", 50.0, 3.0), Col("c", 50.0, 0.0)];
        assert_eq!(column_widths(&cols, 300.0), vec![125.0, 125.0, 50.0]);
        // Too narrow: minimums win and the table scrolls.
        assert_eq!(column_widths(&cols, 10.0), vec![100.0, 50.0, 50.0]);
    }
}
