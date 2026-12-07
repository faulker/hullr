use super::open;
use crate::backend::Backend;
use crate::state::*;
use crate::widgets::{self, Col, Variant};
use crate::{sys, theme};
use eframe::egui::{self, RichText, ScrollArea, Ui};
use hullr_core::container::human_bytes;
use hullr_core::{ContainerInfo, ContainerState};

/// Containers page: table on top, detail pane below when one is selected.
pub fn show(ui: &mut Ui, st: &mut AppState, be: &Backend) {
    widgets::page_header(ui, "Containers", "Run, inspect and manage containers.", |ui| {
        if widgets::button(ui, Variant::Primary, "Run container...").clicked() {
            st.run = Some(RunDialog::default());
        }
    });
    ui.horizontal(|ui| {
        widgets::input(ui, &mut st.filter, "Filter by name, image or id", 280.0);
        if widgets::checkbox(ui, &mut st.show_all, "Show stopped").changed() {
            st.refresh_now = true;
        }
    });
    ui.add_space(4.0);

    if st.selected_container().is_some() {
        egui::TopBottomPanel::bottom("container_detail")
            .resizable(true)
            .default_height(ui.available_height() * 0.5)
            .min_height(160.0)
            .frame(egui::Frame::new().inner_margin(egui::Margin { top: 12, ..Default::default() }))
            .show_inside(ui, |ui| detail(ui, st, be));
    }
    egui::CentralPanel::default().frame(egui::Frame::NONE).show_inside(ui, |ui| table(ui, st, be));
}

fn table(ui: &mut Ui, st: &mut AppState, be: &Backend) {
    let list: Vec<ContainerInfo> = st.visible_containers().into_iter().cloned().collect();
    if list.is_empty() {
        let (title, hint, button) = if let Some(e) = &st.data.error {
            ("Can't reach the engine".to_string(), e.clone(), None)
        } else if !st.data.loaded[0] {
            ("Loading containers...".into(), String::new(), None)
        } else if !st.filter.is_empty() {
            (format!("No containers match '{}'", st.filter), "Clear the filter to see everything.".into(), None)
        } else if !st.show_all && !st.data.containers.is_empty() {
            ("No running containers".into(), "Tick 'Show stopped' to see the others, or run a new one.".into(), Some("Run container..."))
        } else {
            ("No containers yet".into(), "Run one from an image. Press the button to get started.".into(), Some("Run your first container"))
        };
        if widgets::empty_state(ui, &title, &hint, button) {
            st.run = Some(RunDialog::default());
        }
        return;
    }
    let cols = [Col("Name", 120.0, 2.0), Col("Image", 110.0, 2.0), Col("Status", 190.0, 1.0), Col("Ports", 80.0, 0.5), Col("", 210.0, 0.0)];
    let selected = st.selected.clone();
    let is_selected = |i: usize| selected.as_deref() == Some(list[i].id.as_str());
    let clicked = widgets::table(ui, "containers", &cols, list.len(), Some(&is_selected), |ui, i, col| {
        let c = &list[i];
        match col {
            0 => {
                widgets::strong_label(ui, &c.name);
            }
            1 => widgets::muted_label(ui, short_ref(&c.image)),
            2 => {
                let color = theme::state_color(c, ui.visuals().dark_mode);
                widgets::badge(ui, &c.status_text(hullr_core::now_unix()), color);
            }
            3 => port_links_row(ui, st, c),
            _ => actions(ui, st, be, c),
        }
    });
    if let Some(i) = clicked {
        st.selected = if is_selected(i) { None } else { Some(list[i].id.clone()) };
    }
}

/// Clickable TCP ports, plain UDP ones.
fn port_links_row(ui: &mut Ui, st: &mut AppState, c: &ContainerInfo) {
    let links = port_links(&c.spec.ports);
    if links.is_empty() && c.spec.ports.is_empty() {
        widgets::muted_label(ui, "none");
    }
    for (port, url) in links {
        if ui.link(format!(":{port}")).on_hover_text(format!("Open {url}")).clicked() {
            open(st, &url);
        }
    }
    for p in c.spec.ports.iter().filter(|p| p.protocol == hullr_core::Protocol::Udp) {
        widgets::muted_label(ui, format!(":{}/udp", p.host_port));
    }
}

/// Start/stop/restart/delete buttons for a table row.
fn actions(ui: &mut Ui, st: &mut AppState, be: &Backend, c: &ContainerInfo) {
    let running = c.state == ContainerState::Running;
    if running {
        if widgets::small_button(ui, Variant::Outline, "Stop").clicked() {
            be.stop(c.id.clone(), c.name.clone());
        }
        if widgets::small_button(ui, Variant::Outline, "Restart").clicked() {
            be.restart(c.id.clone(), c.name.clone());
        }
    } else if widgets::small_button(ui, Variant::Outline, "Start").clicked() {
        be.start(c.id.clone(), c.name.clone());
    }
    if widgets::small_button(ui, Variant::Destructive, "Delete").clicked() {
        st.confirm = Some(Confirm::RemoveContainer { id: c.id.clone(), name: c.name.clone(), running: running || c.state == ContainerState::Paused });
    }
}

/// Selected container: header, tabs and the active tab.
fn detail(ui: &mut Ui, st: &mut AppState, be: &Backend) {
    let Some(c) = st.selected_container().cloned() else { return };
    let dark = ui.visuals().dark_mode;
    // Fill the panel so it keeps its height when switching tabs.
    ui.set_min_height(ui.available_height());
    ui.horizontal(|ui| {
        ui.set_min_height(36.0);
        // Cap the name so long ones can't push the tabs and buttons off screen.
        ui.label(RichText::new(crate::state_text::clip(&c.name, 28)).heading()).on_hover_text(&c.name);
        widgets::badge(ui, &c.status_text(hullr_core::now_unix()), theme::state_color(&c, dark));
        ui.add_space(4.0);
        widgets::tabs(ui, &mut st.detail_tab, &[(DetailTab::Overview, "Overview"), (DetailTab::Logs, "Logs"), (DetailTab::Stats, "Stats")]);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::button(ui, Variant::Ghost, "Close").clicked() {
                st.selected = None;
            }
            let running = c.state == ContainerState::Running;
            if widgets::button_enabled(ui, running, Variant::Outline, "Open shell")
                .on_hover_text(if running { "Opens your terminal app running: hullr exec -it <id> sh" } else { "Start the container first" })
                .clicked()
            {
                match sys::open_shell_in_terminal(&c.id) {
                    Ok(_) => {}
                    Err(e) => st.toasts.push(Level::Error, e, st.now),
                }
            }
        });
    });
    ui.add_space(4.0);
    match st.detail_tab {
        DetailTab::Overview => overview(ui, st, &c),
        DetailTab::Logs => logs(ui, st),
        DetailTab::Stats => stats(ui, st, &c),
    }
    let _ = be;
}

fn overview(ui: &mut Ui, st: &mut AppState, c: &ContainerInfo) {
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let now = hullr_core::now_unix();
        egui::Grid::new("overview_grid").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
            let row = |ui: &mut Ui, k: &str, v: String| {
                widgets::muted_label(ui, k);
                ui.label(v);
                ui.end_row();
            };
            row(ui, "ID", c.id.clone());
            row(ui, "Image", c.image.clone());
            row(ui, "Command", c.command.join(" "));
            row(ui, "Created", format!("{} ({} ago)", fmt_datetime(c.created), hullr_core::container::human_duration(now - c.created)));
            row(ui, "State", c.status_text(now));
            if let Some(pid) = c.pid {
                row(ui, "PID", pid.to_string());
            }
            let native = if c.platform.is_native() { "native" } else { "emulated" };
            row(ui, "Platform", format!("{} ({native})", c.platform));
            row(ui, "Restart", format!("{:?}", c.spec.restart));
            row(ui, "Network", format!("{:?}", c.spec.network));
            for (k, v) in [("Aliases", &c.spec.aliases), ("DNS servers", &c.spec.dns), ("DNS search", &c.spec.dns_search), ("DNS options", &c.spec.dns_options)] {
                if !v.is_empty() {
                    row(ui, k, v.join(", "));
                }
            }
            if let Some(w) = &c.spec.working_dir {
                row(ui, "Workdir", w.clone());
            }
            if let Some(u) = &c.spec.user {
                row(ui, "User", u.clone());
            }
            widgets::muted_label(ui, "Ports");
            ui.horizontal_wrapped(|ui| {
                if c.spec.ports.is_empty() {
                    widgets::muted_label(ui, "none published");
                }
                for p in &c.spec.ports {
                    let label = format!("{}:{} -> {}/{}", p.host_ip.as_deref().unwrap_or("0.0.0.0"), p.host_port, p.container_port, if p.protocol == hullr_core::Protocol::Udp { "udp" } else { "tcp" });
                    if p.protocol == hullr_core::Protocol::Tcp {
                        if ui.link(label).on_hover_text("Open in browser").clicked() {
                            open(st, &format!("http://localhost:{}", p.host_port));
                        }
                    } else {
                        ui.label(label);
                    }
                }
            });
            ui.end_row();
        });
        ui.add_space(8.0);
        egui::CollapsingHeader::new(format!("Environment ({})", c.spec.env.len())).show(ui, |ui| {
            if c.spec.env.is_empty() {
                widgets::muted_label(ui, "No variables set on the container (the image's own are not listed).");
            }
            for e in &c.spec.env {
                ui.label(RichText::new(e).monospace());
            }
        });
        egui::CollapsingHeader::new(format!("Mounts ({})", c.spec.mounts.len())).default_open(!c.spec.mounts.is_empty()).show(ui, |ui| {
            if c.spec.mounts.is_empty() {
                widgets::muted_label(ui, "No mounts.");
            }
            for m in &c.spec.mounts {
                let src = if m.source.is_empty() { "(anonymous)" } else { m.source.as_str() };
                ui.label(RichText::new(format!("{:?}: {} -> {}{}", m.kind, src, m.target, if m.read_only { " (read-only)" } else { "" })).monospace());
            }
        });
        if !c.spec.labels.is_empty() {
            egui::CollapsingHeader::new(format!("Labels ({})", c.spec.labels.len())).show(ui, |ui| {
                for (k, v) in &c.spec.labels {
                    ui.label(RichText::new(format!("{k}={v}")).monospace());
                }
            });
        }
    });
}

fn logs(ui: &mut Ui, st: &mut AppState) {
    ui.horizontal(|ui| {
        widgets::input(ui, &mut st.logs.search, "Search logs", 260.0);
        widgets::checkbox(ui, &mut st.logs.autoscroll, "Autoscroll");
        if widgets::button(ui, Variant::Ghost, "Clear").clicked() {
            st.logs.lines.clear();
        }
        let shown = filter_logs(&st.logs.lines, &st.logs.search).len();
        widgets::muted_label(ui, format!("{shown} of {} lines", st.logs.lines.len()));
    });
    let dark = ui.visuals().dark_mode;
    let lines = filter_logs(&st.logs.lines, &st.logs.search);
    if lines.is_empty() {
        let msg = if st.logs.lines.is_empty() { "No output yet. New lines appear here as they are written." } else { "No lines match your search." };
        widgets::muted_label(ui, msg);
        return;
    }
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
    ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(st.logs.autoscroll).show_rows(ui, row_h, lines.len(), |ui, range| {
        for e in &lines[range] {
            let mut t = RichText::new(&e.text).monospace();
            if e.stderr {
                t = t.color(theme::palette(dark).destructive);
            }
            ui.add(egui::Label::new(t).wrap_mode(egui::TextWrapMode::Extend));
        }
    });
}

fn stats(ui: &mut Ui, st: &mut AppState, c: &ContainerInfo) {
    if c.state != ContainerState::Running {
        widgets::muted_label(ui, "Stats are shown while the container is running.");
        return;
    }
    let Some(last) = st.stats.last.clone() else {
        widgets::muted_label(ui, "Waiting for the first sample...");
        return;
    };
    let dark = ui.visuals().dark_mode;
    let width = ((ui.available_width() - 16.0) / 2.0).max(200.0);
    let cpu_max = widgets::nice_max(st.stats.cpu.iter().copied().fold(0.0, f32::max), 100.0);
    let mem_max = match last.memory_limit {
        Some(l) if l > 0 => l as f32,
        _ => widgets::nice_max(st.stats.mem.iter().copied().fold(0.0, f32::max) * 1.2, 1.0e6),
    };
    ui.horizontal(|ui| {
        widgets::line_plot(ui, &st.stats.cpu, egui::vec2(width, 130.0), theme::palette(dark).success, cpu_max, "CPU %", &format!("{:.1}%", last.cpu_percent));
        let mem_now = match last.memory_limit {
            Some(l) if l > 0 => format!("{} / {}", human_bytes(last.memory_bytes), human_bytes(l)),
            _ => human_bytes(last.memory_bytes),
        };
        widgets::line_plot(ui, &st.stats.mem, egui::vec2(width, 130.0), theme::palette(dark).info, mem_max, "Memory", &mem_now);
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(format!("Processes: {}", last.pids));
        ui.separator();
        ui.label(format!("Network in: {}", human_bytes(last.net_rx_bytes)));
        ui.label(format!("out: {}", human_bytes(last.net_tx_bytes)));
    });
}
