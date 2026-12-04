//! Floating UI: modal dialogs, the activity window and toasts.

use crate::backend::Backend;
use crate::state::*;
use crate::theme;
use crate::widgets::{self, Variant};
use eframe::egui::{self, Align2, Context, RichText, Ui};
use hullr_core::container::human_bytes;

pub fn show_all(ctx: &Context, st: &mut AppState, be: &Backend) {
    run_dialog(ctx, st, be);
    pull_dialog(ctx, st, be);
    compose_dialog(ctx, st, be);
    confirm_dialog(ctx, st, be);
    activity(ctx, st);
    toasts(ctx, st);
}

fn platform_combo(ui: &mut Ui, id: &str, value: &mut PlatformChoice) {
    egui::ComboBox::from_id_salt(id).selected_text(value.label()).show_ui(ui, |ui| {
        for p in PlatformChoice::ALL {
            ui.selectable_value(value, p, p.label());
        }
    });
}

/// Dialog buttons, right-aligned; the first one added ends up rightmost.
fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add));
}

/// "Run a container" form.
fn run_dialog(ctx: &Context, st: &mut AppState, be: &Backend) {
    let Some(mut d) = st.run.take() else { return };
    let mut submit = false;
    let mut cancel = false;
    let resp = egui::Modal::new(egui::Id::new("run_dialog")).frame(theme::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.spacing_mut().interact_size.y = theme::CONTROL_H;
        ui.heading("Run a container");
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height(ctx.screen_rect().height() * 0.7).show(ui, |ui| {
            egui::Grid::new("run_basic").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                ui.label("Image");
                widgets::input(ui, &mut d.image, "nginx:latest", f32::INFINITY);
                ui.end_row();
                ui.label("Name");
                widgets::input(ui, &mut d.name, "optional", f32::INFINITY);
                ui.end_row();
                ui.label("Command");
                widgets::input(ui, &mut d.command, "optional, replaces the image default", f32::INFINITY);
                ui.end_row();
                ui.label("Platform");
                platform_combo(ui, "run_platform", &mut d.platform);
                ui.end_row();
                ui.label("Restart");
                egui::ComboBox::from_id_salt("run_restart").selected_text(d.restart.label()).show_ui(ui, |ui| {
                    for r in RestartChoice::ALL {
                        ui.selectable_value(&mut d.restart, r, r.label());
                    }
                });
                ui.end_row();
            });
            ui.add_space(8.0);

            widgets::strong_label(ui, "Ports");
            let mut remove = None;
            for (i, r) in d.ports.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    widgets::input(ui, &mut r.host, "host", 80.0);
                    ui.label("->");
                    widgets::input(ui, &mut r.container, "container", 80.0);
                    widgets::checkbox(ui, &mut r.udp, "UDP");
                    if widgets::small_button(ui, Variant::Ghost, "Remove").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                d.ports.remove(i);
            }
            if widgets::small_button(ui, Variant::Outline, "+ Add port").clicked() {
                d.ports.push(PortRow::default());
            }
            ui.add_space(8.0);

            widgets::strong_label(ui, "Environment");
            let mut remove = None;
            for (i, r) in d.env.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    widgets::input(ui, &mut r.key, "NAME", 150.0);
                    ui.label("=");
                    widgets::input(ui, &mut r.value, "value", 250.0);
                    if widgets::small_button(ui, Variant::Ghost, "Remove").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                d.env.remove(i);
            }
            if widgets::small_button(ui, Variant::Outline, "+ Add variable").clicked() {
                d.env.push(EnvRow::default());
            }
            ui.add_space(8.0);

            widgets::strong_label(ui, "Volumes");
            let mut remove = None;
            for (i, r) in d.volumes.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    widgets::input(ui, &mut r.source, "folder or volume name", 190.0);
                    ui.label(":");
                    widgets::input(ui, &mut r.target, "/path/in/container", 170.0);
                    widgets::checkbox(ui, &mut r.read_only, "Read-only");
                    if widgets::small_button(ui, Variant::Ghost, "Remove").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                d.volumes.remove(i);
            }
            if widgets::small_button(ui, Variant::Outline, "+ Add volume").clicked() {
                d.volumes.push(VolumeRow::default());
            }
            ui.add_space(8.0);
            widgets::checkbox(ui, &mut d.detach, "Run in the background (detach)");
            if !d.detach {
                widgets::muted_label(ui, "The container's logs open once it starts.");
            }
            widgets::checkbox(ui, &mut d.auto_remove, "Delete the container when it exits");
        });
        if let Some(e) = &d.error {
            ui.add_space(6.0);
            ui.label(RichText::new(e).color(theme::of(ui).destructive));
        }
        ui.add_space(10.0);
        footer(ui, |ui| {
            if widgets::button(ui, Variant::Primary, "Run").clicked() {
                submit = true;
            }
            if widgets::button(ui, Variant::Outline, "Cancel").clicked() {
                cancel = true;
            }
        });
    });
    if resp.should_close() {
        cancel = true;
    }
    if cancel {
        return;
    }
    if submit {
        match d.to_spec(&st.cwd) {
            Ok(spec) => {
                let show = !d.detach;
                let op = st.start_op(format!("Starting {}", spec.name.clone().unwrap_or_else(|| spec.image.clone())));
                be.run_container(op, spec, show);
                return;
            }
            Err(e) => d.error = Some(e),
        }
    }
    st.run = Some(d);
}

fn pull_dialog(ctx: &Context, st: &mut AppState, be: &Backend) {
    let Some(mut d) = st.pull.take() else { return };
    let (mut submit, mut cancel) = (false, false);
    let resp = egui::Modal::new(egui::Id::new("pull_dialog")).frame(theme::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(440.0);
        ui.heading("Pull an image");
        ui.add_space(6.0);
        let r = widgets::input(ui, &mut d.reference, "nginx:latest or ghcr.io/org/app:1.2", f32::INFINITY);
        r.request_focus();
        if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit = true;
        }
        ui.horizontal(|ui| {
            ui.label("Platform");
            platform_combo(ui, "pull_platform", &mut d.platform);
        });
        if let Some(e) = &d.error {
            ui.label(RichText::new(e).color(theme::of(ui).destructive));
        }
        ui.add_space(8.0);
        footer(ui, |ui| {
            if widgets::button(ui, Variant::Primary, "Pull").clicked() {
                submit = true;
            }
            if widgets::button(ui, Variant::Outline, "Cancel").clicked() {
                cancel = true;
            }
        });
    });
    if cancel || resp.should_close() {
        return;
    }
    if submit {
        let r = d.reference.trim().to_string();
        if r.is_empty() {
            d.error = Some("Enter an image name, for example nginx:latest".into());
        } else {
            let op = st.start_op(format!("Pulling {r}"));
            be.pull(op, r, d.platform.platform());
            return;
        }
    }
    st.pull = Some(d);
}

fn compose_dialog(ctx: &Context, st: &mut AppState, be: &Backend) {
    let Some(mut path) = st.compose_path.take() else { return };
    let (mut submit, mut cancel) = (false, false);
    let mut error = None;
    let resp = egui::Modal::new(egui::Id::new("compose_dialog")).frame(theme::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(520.0);
        ui.heading("Open compose file");
        ui.add_space(4.0);
        widgets::muted_label(ui, "Type the path of a compose.yaml, or of the folder that contains one.");
        let r = widgets::input(ui, &mut path, "~/projects/shop/compose.yaml", f32::INFINITY);
        r.request_focus();
        if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit = true;
        }
        ui.add_space(8.0);
        footer(ui, |ui| {
            if widgets::button(ui, Variant::Primary, "Bring up").clicked() {
                submit = true;
            }
            if widgets::button(ui, Variant::Outline, "Cancel").clicked() {
                cancel = true;
            }
        });
    });
    if cancel || resp.should_close() {
        return;
    }
    if submit {
        match compose_opts_from_path(&path) {
            Ok(opts) => {
                let op = st.start_op(format!("Compose up: {}", opts.project_dir.display()));
                be.compose_up(op, opts);
                return;
            }
            Err(e) => error = Some(e),
        }
    }
    if let Some(e) = error {
        st.toasts.push(Level::Error, e, st.now);
    }
    st.compose_path = Some(path);
}

fn confirm_dialog(ctx: &Context, st: &mut AppState, be: &Backend) {
    let Some(c) = st.confirm.clone() else { return };
    let (mut yes, mut no) = (false, false);
    let resp = egui::Modal::new(egui::Id::new("confirm_dialog")).frame(theme::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.heading("Are you sure?");
        ui.add_space(6.0);
        ui.label(c.message());
        ui.add_space(10.0);
        footer(ui, |ui| {
            let variant = if c.destructive() { Variant::Destructive } else { Variant::Primary };
            if widgets::button(ui, variant, c.button()).clicked() {
                yes = true;
            }
            if widgets::button(ui, Variant::Outline, "Cancel").clicked() {
                no = true;
            }
        });
    });
    if no || resp.should_close() {
        st.confirm = None;
    }
    if yes {
        st.confirm = None;
        match c {
            Confirm::RemoveContainer { id, name, running } => be.remove_container(id, name, running),
            Confirm::RemoveImage { reference, label } => be.remove_image(reference, label),
            Confirm::RemoveVolume { name } => be.remove_volume(name),
            Confirm::Prune { deep } => be.prune(deep),
            Confirm::ComposeDown { project } => {
                let opts = st.known.projects.get(&project).cloned().unwrap_or_else(|| hullr_core::ComposeOptions {
                    project_dir: st.cwd.clone(),
                    ..Default::default()
                });
                let op = st.start_op(format!("Compose down: {project}"));
                be.compose_down(op, project, opts);
            }
            Confirm::Update(rel) => {
                let op = st.start_op(format!("Update hullr to {}", rel.version));
                st.updates = hullr_update::Status::Installing(rel.clone());
                be.install_update(op, rel);
            }
        }
    }
}

/// Floating progress for pulls, runs and compose operations.
fn activity(ctx: &Context, st: &mut AppState) {
    if st.ops.is_empty() {
        return;
    }
    let dark = ctx.style().visuals.dark_mode;
    let mut dismiss = None;
    egui::Window::new("Activity")
        .anchor(Align2::LEFT_BOTTOM, [236.0, -12.0])
        .collapsible(true)
        .resizable(false)
        .default_width(420.0)
        .show(ctx, |ui| {
            for op in &st.ops {
                ui.horizontal(|ui| {
                    widgets::strong_label(ui, &op.title);
                    if !matches!(op.status, OpStatus::Running) && widgets::small_button(ui, Variant::Ghost, "Dismiss").clicked() {
                        dismiss = Some(op.id);
                    }
                });
                match &op.status {
                    OpStatus::Running => {
                        let fraction = op.progress.fraction();
                        widgets::progress(ui, fraction, 400.0);
                        match (fraction, op.progress.bytes()) {
                            (Some(_), Some((c, t))) => widgets::muted_label(ui, format!("{} / {}", human_bytes(c), human_bytes(t))),
                            _ => widgets::muted_label(ui, "Working..."),
                        }
                        if let Some(l) = op.progress.lines.back() {
                            widgets::muted_label(ui, crate::state_text::clip(l, 70));
                        }
                        if !op.progress.layers.is_empty() {
                            egui::CollapsingHeader::new(format!("Layers ({} of {} done)", op.progress.layers_done(), op.progress.layers.len()))
                                .id_salt(("layers", op.id))
                                .show(ui, |ui| {
                                    for l in &op.progress.layers {
                                        let id: String = l.id.trim_start_matches("sha256:").chars().take(12).collect();
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(id).monospace());
                                            let text = if l.total > 0 { human_bytes(l.total) } else { "?".into() };
                                            widgets::progress(ui, Some(l.fraction()), 200.0);
                                            widgets::muted_label(ui, text);
                                        });
                                    }
                                });
                        }
                    }
                    OpStatus::Done(m) => {
                        ui.label(RichText::new(m).color(theme::palette(dark).success));
                    }
                    OpStatus::Failed(e) => {
                        ui.label(RichText::new(e).color(theme::palette(dark).destructive));
                    }
                }
                ui.separator();
            }
        });
    if let Some(id) = dismiss {
        st.dismiss_op(id);
    }
    // Finished successes tidy themselves up after a while via toasts; keep
    // the rows until dismissed so errors stay readable.
}

fn toasts(ctx: &Context, st: &mut AppState) {
    st.toasts.expire(st.now);
    if st.toasts.items.is_empty() {
        return;
    }
    let dark = ctx.style().visuals.dark_mode;
    let mut dismiss = None;
    egui::Area::new(egui::Id::new("toasts")).anchor(Align2::RIGHT_BOTTOM, [-16.0, -16.0]).order(egui::Order::Foreground).show(ctx, |ui| {
        ui.set_max_width(380.0);
        for t in &st.toasts.items {
            let color = match t.level {
                Level::Info => theme::palette(dark).info,
                Level::Success => theme::palette(dark).success,
                Level::Error => theme::palette(dark).destructive,
            };
            egui::Frame::popup(ui.style()).corner_radius(theme::RADIUS_LG).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    widgets::dot(ui, color);
                    // Bound the text so the Dismiss button always fits.
                    ui.vertical(|ui| {
                        ui.set_max_width(250.0);
                        ui.add(egui::Label::new(&t.text).wrap());
                    });
                    if widgets::small_button(ui, Variant::Ghost, "Dismiss").clicked() {
                        dismiss = Some(t.id);
                    }
                });
            });
            ui.add_space(4.0);
        }
    });
    if let Some(id) = dismiss {
        st.toasts.dismiss(id);
    }
}
