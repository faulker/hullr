use crate::backend::Backend;
use crate::state::*;
use crate::widgets::{self, Col, Variant};
use eframe::egui::{self, RichText, Ui};
use hullr_core::container::human_duration;

/// Volumes page.
pub fn show(ui: &mut Ui, st: &mut AppState, be: &Backend) {
    widgets::page_header(ui, "Volumes", "Storage that outlives containers.", |_| {});
    ui.horizontal(|ui| {
        let name = st.new_volume.get_or_insert_with(String::new);
        let resp = widgets::input(ui, name, "New volume name", 280.0);
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ok = !name.trim().is_empty();
        if (widgets::button_enabled(ui, ok, Variant::Primary, "Create").clicked() || (enter && ok)) && ok {
            let n = name.trim().to_string();
            name.clear();
            be.create_volume(n);
        }
    });
    ui.add_space(4.0);
    if st.data.volumes.is_empty() {
        let (title, hint) = if let Some(e) = &st.data.error {
            ("Can't reach the engine".to_string(), e.clone())
        } else if !st.data.loaded[2] {
            ("Loading volumes...".into(), String::new())
        } else {
            ("No volumes yet".into(), "Type a name above and press Create. Volumes keep data after a container is deleted.".into())
        };
        widgets::empty_state(ui, &title, &hint, None);
        return;
    }
    let now = hullr_core::now_unix();
    let vols = st.data.volumes.clone();
    let cols = [Col("Name", 180.0, 2.0), Col("Location", 220.0, 3.0), Col("Created", 120.0, 1.0), Col("", 100.0, 0.0)];
    widgets::table(ui, "volumes", &cols, vols.len(), None, |ui, i, col| {
        let v = &vols[i];
        match col {
            0 => {
                widgets::strong_label(ui, &v.name);
            }
            1 => {
                ui.label(RichText::new(v.path.display().to_string()).monospace());
            }
            2 => widgets::muted_label(ui, format!("{} ago", human_duration(now - v.created))),
            _ => {
                if widgets::small_button(ui, Variant::Destructive, "Delete").clicked() {
                    st.confirm = Some(Confirm::RemoveVolume { name: v.name.clone() });
                }
            }
        }
    });
}
