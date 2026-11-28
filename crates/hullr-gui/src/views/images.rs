use crate::backend::Backend;
use crate::state::*;
use crate::theme;
use crate::widgets::{self, Col, Variant};
use eframe::egui::{RichText, Ui};
use hullr_core::container::{human_bytes, human_duration};

/// Images page.
pub fn show(ui: &mut Ui, st: &mut AppState, _be: &Backend) {
    widgets::page_header(ui, "Images", "Pulled and built images on this machine.", |ui| {
        if widgets::button(ui, Variant::Primary, "Pull image...").clicked() {
            st.pull = Some(PullDialog::default());
        }
    });
    widgets::input(ui, &mut st.filter, "Filter images", 280.0);
    ui.add_space(4.0);
    let rows = st.image_rows();
    if rows.is_empty() {
        let (title, hint, button) = if let Some(e) = &st.data.error {
            ("Can't reach the engine".to_string(), e.clone(), None)
        } else if !st.data.loaded[1] {
            ("Loading images...".into(), String::new(), None)
        } else if !st.filter.is_empty() {
            (format!("No images match '{}'", st.filter), "Clear the filter to see everything.".into(), None)
        } else {
            ("No images yet".into(), "Pull one, for example nginx:latest or alpine.".into(), Some("Pull an image"))
        };
        if widgets::empty_state(ui, &title, &hint, button) {
            st.pull = Some(PullDialog::default());
        }
        return;
    }
    let now = hullr_core::now_unix();
    let cols = [Col("Image", 200.0, 3.0), Col("Size", 90.0, 0.0), Col("Created", 120.0, 1.0), Col("Platform", 130.0, 1.0), Col("ID", 120.0, 0.0), Col("", 140.0, 0.0)];
    widgets::table(ui, "images", &cols, rows.len(), None, |ui, i, col| {
        let r = &rows[i];
        match col {
            0 => {
                widgets::strong_label(ui, &r.label);
            }
            1 => widgets::muted_label(ui, human_bytes(r.info.size)),
            2 => widgets::muted_label(ui, format!("{} ago", human_duration(now - r.info.created))),
            3 => widgets::muted_label(ui, r.info.platform.to_string()),
            4 => {
                ui.label(RichText::new(r.info.short_id()).monospace().color(theme::of(ui).muted_foreground));
            }
            _ => {
                if widgets::small_button(ui, Variant::Outline, "Run").clicked() {
                    st.run = Some(RunDialog::for_image(&r.label));
                }
                if widgets::small_button(ui, Variant::Destructive, "Delete").clicked() {
                    st.confirm = Some(Confirm::RemoveImage { reference: r.reference.clone(), label: r.label.clone() });
                }
            }
        }
    });
}
