use crate::backend::Backend;
use crate::state::*;
use crate::theme;
use crate::widgets::{self, Variant};
use eframe::egui::{self, ScrollArea, Ui};

/// System page.
pub fn show(ui: &mut Ui, st: &mut AppState, be: &Backend) {
    widgets::page_header(ui, "System", "Engine details, updates, clean up and appearance.", |_| {});
    // Check for updates the first time the page is shown.
    if st.updates == hullr_update::Status::Idle {
        st.updates = hullr_update::Status::Checking;
        be.check_update();
    }
    let Some(info) = st.data.info.clone() else {
        // Updates do not need the engine.
        update_card(ui, st, be);
        ui.add_space(6.0);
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
        update_card(ui, st, be);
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

/// Installed version, what the last check found, and the update buttons.
fn update_card(ui: &mut Ui, st: &mut AppState, be: &Backend) {
    use hullr_update::Status;
    let p = theme::of(ui);
    widgets::card(ui, |ui| {
        widgets::strong_label(ui, "Updates");
        widgets::muted_label(ui, "New releases come from github.com/faulker/hullr.");
        ui.add_space(4.0);
        let (text, color) = match &st.updates {
            Status::Idle | Status::Checking => ("Checking for updates...".to_string(), p.muted_foreground),
            Status::UpToDate => ("You have the latest version.".to_string(), p.success),
            Status::Available(r) => (format!("Version {} is available.", r.version), p.warning),
            Status::Installing(r) => (format!("Installing {}...", r.version), p.muted_foreground),
            Status::Installed(v) => (format!("{v} is installed. Restart hullr to use it."), p.success),
            Status::Failed(e) => (format!("Update failed: {e}"), p.destructive),
        };
        egui::Grid::new("update_grid").num_columns(2).spacing([32.0, 8.0]).show(ui, |ui| {
            widgets::muted_label(ui, "Installed");
            ui.label(hullr_update::CURRENT);
            ui.end_row();
            widgets::muted_label(ui, "Status");
            ui.colored_label(color, text);
            ui.end_row();
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if let Status::Available(rel) = &st.updates {
                let rel = rel.clone();
                if widgets::button(ui, Variant::Primary, &format!("Update to {}", rel.version)).clicked() {
                    st.confirm = Some(Confirm::Update(rel.clone()));
                }
                ui.hyperlink_to("Release notes", &rel.url);
            }
            if widgets::button_enabled(ui, !st.updates.busy(), Variant::Outline, "Check again").clicked() {
                st.updates = Status::Checking;
                be.check_update();
            }
        });
    });
}
