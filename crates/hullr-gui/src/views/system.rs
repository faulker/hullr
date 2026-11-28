use crate::backend::Backend;
use crate::state::*;
use crate::theme;
use crate::widgets::{self, Variant};
use eframe::egui::{self, ScrollArea, Ui};

/// System page.
pub fn show(ui: &mut Ui, st: &mut AppState, _be: &Backend) {
    widgets::page_header(ui, "System", "Engine details, clean up and appearance.", |_| {});
    let Some(info) = st.data.info.clone() else {
        match &st.data.error {
            Some(e) => widgets::empty_state(ui, "Can't reach the engine", e, None),
            None => widgets::empty_state(ui, "Loading system info...", "", None),
        };
        return;
    };
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        if !info.warnings.is_empty() {
            widgets::alert(ui, "Heads up", &info.warnings, theme::of(ui).warning);
            ui.add_space(6.0);
        }
        widgets::card(ui, |ui| {
            widgets::strong_label(ui, "Engine");
            ui.add_space(4.0);
            egui::Grid::new("sys_grid").num_columns(2).spacing([32.0, 8.0]).show(ui, |ui| {
                let row = |ui: &mut Ui, k: &str, v: String| {
                    widgets::muted_label(ui, k);
                    ui.label(v);
                    ui.end_row();
                };
                row(ui, "Version", info.version.clone());
                row(ui, "Host", format!("{} ({})", info.os, info.host_platform));
                row(ui, "Mode", info.mode.clone());
                row(ui, "Rootless", if info.rootless { "yes" } else { "no" }.into());
                row(ui, "Data folder", info.data_root.display().to_string());
                row(
                    ui,
                    "Can emulate",
                    if info.emulated_platforms.is_empty() { "nothing (native platform only)".into() } else { info.emulated_platforms.join(", ") },
                );
                row(ui, "Containers", format!("{} ({} running)", info.containers, info.running));
                row(ui, "Images", info.images.to_string());
            });
        });
        ui.add_space(6.0);
        widgets::card(ui, |ui| {
            widgets::strong_label(ui, "Clean up");
            widgets::muted_label(ui, "Prune removes stopped containers and unused images. Deep prune also removes unused volumes.");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if widgets::button(ui, Variant::Outline, "Prune unused").on_hover_text("Remove stopped containers and unused images. Volumes are kept.").clicked() {
                    st.confirm = Some(Confirm::Prune { deep: false });
                }
                if widgets::button(ui, Variant::Destructive, "Deep prune...").on_hover_text("Also removes all unused images and unused volumes").clicked() {
                    st.confirm = Some(Confirm::Prune { deep: true });
                }
            });
        });
        ui.add_space(6.0);
        widgets::card(ui, |ui| {
            widgets::strong_label(ui, "Appearance");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                widgets::tabs(ui, &mut st.theme, &[(ThemeChoice::System, "Follow system"), (ThemeChoice::Light, "Light"), (ThemeChoice::Dark, "Dark")]);
            });
        });
    });
}
