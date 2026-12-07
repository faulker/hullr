use crate::backend::Backend;
use crate::state::*;
use crate::theme;
use crate::widgets::{self, Col};
use eframe::egui::{self, RichText, ScrollArea, Ui};
use hullr_core::{DnsRecordKind, DnsStats, NetworkInfo};

/// Networks page (read-only): table on top, detail pane below when one is selected.
pub fn show(ui: &mut Ui, st: &mut AppState, _be: &Backend) {
    widgets::page_header(ui, "Networks", "Sandbox networks and their embedded DNS.", |_| {});
    ui.add_space(4.0);
    if st.data.networks.is_empty() {
        let (title, hint) = if let Some(e) = &st.data.error {
            ("Can't reach the engine".to_string(), e.clone())
        } else if !st.data.loaded[4] {
            ("Loading networks...".into(), String::new())
        } else {
            ("No networks yet".into(), "Networks appear when containers or compose projects use one.".into())
        };
        widgets::empty_state(ui, &title, &hint, None);
        return;
    }
    if st.selected_network_info().is_some() {
        egui::TopBottomPanel::bottom("network_detail")
            .resizable(true)
            .default_height(ui.available_height() * 0.55)
            .min_height(160.0)
            .frame(egui::Frame::new().inner_margin(egui::Margin { top: 12, ..Default::default() }))
            .show_inside(ui, |ui| detail(ui, st));
    }
    egui::CentralPanel::default().frame(egui::Frame::NONE).show_inside(ui, |ui| list(ui, st));
}

/// The networks table; a click selects (or deselects) a row.
fn list(ui: &mut Ui, st: &mut AppState) {
    let nets = st.data.networks.clone();
    let p = theme::of(ui);
    let sel = st.selected_network.clone();
    let cols = [Col("Name", 160.0, 2.0), Col("Subnet", 130.0, 1.0), Col("Gateway", 110.0, 1.0), Col("DNS", 90.0, 0.0), Col("Internal", 90.0, 0.0), Col("Members", 80.0, 0.0)];
    let is_sel = |i: usize| sel.as_deref() == Some(nets[i].name.as_str());
    let clicked = widgets::table(ui, "networks", &cols, nets.len(), Some(&is_sel), |ui, i, col| {
        let n = &nets[i];
        match col {
            0 => {
                widgets::strong_label(ui, &n.name);
            }
            1 => {
                ui.label(RichText::new(or_dash(&n.subnet)).monospace());
            }
            2 => {
                ui.label(RichText::new(or_dash(&n.gateway)).monospace());
            }
            3 => {
                widgets::badge(ui, if n.dns { "On" } else { "Off" }, if n.dns { p.success } else { p.muted_foreground });
            }
            4 => {
                if n.internal {
                    widgets::badge(ui, "Internal", p.warning);
                } else {
                    widgets::muted_label(ui, "-");
                }
            }
            _ => widgets::muted_label(ui, n.containers.len().to_string()),
        }
    });
    if let Some(i) = clicked {
        st.toggle_network(&nets[i].name);
    }
}

/// Detail pane: settings card, leases table and DNS records table.
fn detail(ui: &mut Ui, st: &AppState) {
    let Some(n) = st.selected_network_info() else { return };
    let p = theme::of(ui);
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&n.name).font(theme::medium(16.0)));
                widgets::badge(ui, if n.running { "Running" } else { "Stopped" }, if n.running { p.success } else { p.muted_foreground });
            });
            ui.add_space(6.0);
            egui::Grid::new("network_grid").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
                let row = |ui: &mut Ui, k: &str, v: String| {
                    widgets::muted_label(ui, k);
                    ui.label(v);
                    ui.end_row();
                };
                row(ui, "Gateway", or_dash(&n.gateway).to_string());
                row(ui, "DNS server", if n.dns { "Up".into() } else { "Down".into() });
                row(ui, "Upstreams", upstreams_text(&n.upstreams));
                row(ui, "Search domains", list_text(&n.search));
                row(ui, "Labels", labels_text(n));
                row(ui, "Queries", stats_text(n.stats));
            });
        });
        ui.add_space(12.0);
        widgets::strong_label(ui, "Leases");
        ui.add_space(4.0);
        let cols = [Col("Container", 150.0, 2.0), Col("IP", 110.0, 1.0), Col("Hostname", 130.0, 1.0), Col("Aliases", 140.0, 2.0), Col("DNS", 120.0, 1.0), Col("Status", 90.0, 0.0)];
        widgets::table(ui, "network_leases", &cols, n.containers.len(), None, |ui, i, col| {
            let m = &n.containers[i];
            match col {
                0 => {
                    widgets::strong_label(ui, &m.name);
                }
                1 => {
                    ui.label(RichText::new(m.ip.as_deref().unwrap_or("-")).monospace());
                }
                2 => widgets::muted_label(ui, or_dash(&m.hostname)),
                3 => widgets::muted_label(ui, list_text(&m.aliases)),
                4 => widgets::muted_label(ui, if m.dns.is_empty() { "-".to_string() } else { m.dns.join(", ") }),
                _ => {
                    widgets::badge(ui, if m.running { "Running" } else { "Stopped" }, if m.running { p.success } else { p.muted_foreground });
                }
            }
        });
        ui.add_space(12.0);
        widgets::strong_label(ui, "DNS records");
        ui.add_space(4.0);
        let cols = [Col("Name", 160.0, 2.0), Col("IP", 110.0, 1.0), Col("Container", 150.0, 2.0), Col("Kind", 90.0, 0.0)];
        widgets::table(ui, "network_records", &cols, n.records.len(), None, |ui, i, col| {
            let r = &n.records[i];
            match col {
                0 => {
                    ui.label(RichText::new(&r.name).monospace());
                }
                1 => {
                    ui.label(RichText::new(&r.ip).monospace());
                }
                2 => widgets::muted_label(ui, r.container.clone()),
                _ => {
                    widgets::badge(ui, r.kind.as_str(), record_color(r.kind, p));
                }
            }
        });
    });
}

/// Badge color for a DNS record kind.
fn record_color(kind: DnsRecordKind, p: &theme::Palette) -> eframe::egui::Color32 {
    match kind {
        DnsRecordKind::Name => p.success,
        DnsRecordKind::Alias => p.foreground,
        DnsRecordKind::Joined => p.warning,
    }
}

/// Placeholder dash for empty text.
fn or_dash(s: &str) -> &str {
    if s.is_empty() { "-" } else { s }
}

/// Comma-joined list, or a dash when empty.
fn list_text(v: &[String]) -> String {
    if v.is_empty() { "-".into() } else { v.join(", ") }
}

/// Upstream servers, or a note that the host's resolvers are used.
fn upstreams_text(v: &[String]) -> String {
    if v.is_empty() { "Host resolvers".into() } else { v.join(", ") }
}

/// `key=value` labels, comma-joined, or a dash.
fn labels_text(n: &NetworkInfo) -> String {
    if n.labels.is_empty() {
        return "-".into();
    }
    n.labels.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ")
}

/// Query counters as one line, or a dash when the server reported none.
fn stats_text(s: Option<DnsStats>) -> String {
    match s {
        Some(s) => format!("{} answered, {} forwarded, {} failed", s.answered, s.forwarded, s.failed),
        None => "-".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::sample_networks;

    #[test]
    fn upstreams_fall_back_to_host_resolvers() {
        assert_eq!(upstreams_text(&[]), "Host resolvers");
        assert_eq!(upstreams_text(&["1.1.1.1".into(), "9.9.9.9".into()]), "1.1.1.1, 9.9.9.9");
    }

    #[test]
    fn text_helpers_format_empty_and_filled() {
        assert_eq!(list_text(&[]), "-");
        assert_eq!(list_text(&["a".into(), "b".into()]), "a, b");
        assert_eq!(or_dash(""), "-");
        let nets = sample_networks();
        assert_eq!(labels_text(&nets[0]), "com.docker.compose.project=shop");
        assert_eq!(labels_text(&nets[1]), "-");
        assert_eq!(stats_text(nets[0].stats), "12 answered, 5 forwarded, 1 failed");
        assert_eq!(stats_text(None), "-");
    }
}
