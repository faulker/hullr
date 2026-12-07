//! The Networks tab: a read-only list of sandbox networks, and a fullscreen
//! detail view per network with two sub-tabs (Leases, DNS).

use crate::format::truncate;
use crate::state::{App, Modal, NetTab};
use crate::theme;
use crate::widgets::{empty_state, panel, table};
use hullr_core::NetworkInfo;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, TableState},
    Frame,
};

/// Comma-joined list, or a dash when empty.
fn join_or_dash(v: &[String]) -> String {
    if v.is_empty() {
        "-".into()
    } else {
        v.join(", ")
    }
}

/// DNS column text and style: `on` when the server is up, `stopped` when the
/// network's bridge is down, else `off`.
fn dns_state(n: &NetworkInfo) -> (&'static str, ratatui::style::Style) {
    if n.dns {
        ("on", theme::ok())
    } else if !n.running {
        ("stopped", theme::muted())
    } else {
        ("off", theme::warn())
    }
}

/// The list tab.
pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    let block = panel("Networks");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let list = app.visible_networks();
    if list.is_empty() {
        let (head, hint) = if let Some(e) = &app.conn_error {
            ("Can't reach the engine".to_string(), e.clone())
        } else if !app.loaded[4] {
            ("Loading networks...".into(), String::new())
        } else if !app.filter.is_empty() {
            (format!("No networks match '{}'", app.filter), "Press Esc to clear the filter".into())
        } else {
            ("No networks yet".into(), "Containers on a sandbox network show up here".into())
        };
        empty_state(f, inner, &head, &hint);
        return;
    }
    let rows: Vec<Row> = list
        .iter()
        .map(|n| {
            let (dns, style) = dns_state(n);
            let running = n.containers.iter().filter(|m| m.running).count();
            Row::new(vec![
                Cell::from(truncate(&n.name, 40)),
                Cell::from(n.subnet.clone()),
                Cell::from(n.gateway.clone()),
                Cell::from(Span::styled(dns, style)),
                Cell::from(if n.internal { "internal" } else { "" }),
                Cell::from(n.containers.len().to_string()),
                Cell::from(running.to_string()),
            ])
        })
        .collect();
    let widths = [
        Constraint::Min(14),
        Constraint::Length(15),
        Constraint::Length(12),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Length(7),
        Constraint::Length(7),
    ];
    let widget = table(rows, widths, ["Name", "Subnet", "Gateway", "DNS", "Internal", "Members", "Running"]);
    let mut st = TableState::default().with_selected(Some(app.sel[4]));
    f.render_stateful_widget(widget, inner, &mut st);
}

/// Split the detail pane into (sub-tab strip, summary, content).
fn layout(area: Rect) -> (Rect, Rect, Rect) {
    let inner = panel("").inner(area);
    let [tabs, summary, content] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    (tabs, summary, content)
}

/// The resolver status block of the DNS sub-tab.
fn dns_status_lines(n: &NetworkInfo) -> Vec<Line<'static>> {
    let kv = |k: &str, v: String| Line::from(vec![Span::styled(format!("{k:<10}"), theme::muted()), Span::raw(v)]);
    let (state, style) = dns_state(n);
    let upstreams = if n.upstreams.is_empty() { "host resolvers".to_string() } else { n.upstreams.join(", ") };
    let queries = match &n.stats {
        Some(s) => format!("{} answered, {} forwarded, {} failed", s.answered, s.forwarded, s.failed),
        None => "no counters yet".into(),
    };
    let mut out = vec![
        Line::from(vec![
            Span::styled(format!("{:<10}", "Resolver"), theme::muted()),
            Span::raw(if n.gateway.is_empty() { "-".to_string() } else { format!("{}:53  ", n.gateway) }),
            Span::styled(state, style),
        ]),
        kv("Internal", if n.internal { "yes (no outbound, no forwarding)".into() } else { "no".into() }),
        kv("Upstreams", upstreams),
        kv("Search", join_or_dash(&n.search)),
        kv("Queries", queries),
    ];
    if !n.labels.is_empty() {
        let labels: Vec<String> = n.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
        out.push(kv("Labels", labels.join(", ")));
    }
    out
}

/// Areas for the DNS sub-tab: the status block, then the records table.
fn dns_areas(content: Rect, n: &NetworkInfo) -> (Rect, Rect) {
    let h = dns_status_lines(n).len() as u16 + 1;
    let [status, records] = Layout::vertical([Constraint::Length(h), Constraint::Min(0)]).areas(content);
    (status, records)
}

/// Rows the table can show: its area minus the header line.
fn visible_rows(table_area: Rect) -> usize {
    (table_area.height as usize).saturating_sub(1)
}

/// How far the active sub-tab's table can scroll before its last row is at
/// the bottom of the pane. Zero when no network is selected.
pub fn max_scroll(app: &App) -> usize {
    let Some(n) = app.selected_network() else { return 0 };
    let screen = Rect::new(0, 0, app.size.0, app.size.1);
    let (_, _, content) = layout(crate::ui::body_area(screen));
    match app.net_tab {
        NetTab::Leases => n.containers.len().saturating_sub(visible_rows(content)),
        NetTab::Dns => n.records.len().saturating_sub(visible_rows(dns_areas(content, n).1)),
    }
}

/// The fullscreen detail view of the selected network.
pub fn draw_detail(f: &mut Frame, area: Rect, app: &App) {
    debug_assert!(matches!(app.modal, Modal::NetDetail));
    let Some(n) = app.selected_network() else {
        let block = panel("Network");
        let inner = block.inner(area);
        f.render_widget(block, area);
        empty_state(f, inner, "Network gone", "Press Esc to go back");
        return;
    };
    f.render_widget(panel(&n.name), area);
    let (tabs, summary, content) = layout(area);

    let pills: Vec<Span> = NetTab::ALL
        .iter()
        .map(|t| {
            let style = if *t == app.net_tab { theme::primary() } else { theme::muted() };
            Span::styled(format!(" {} ", t.title()), style)
        })
        .collect();
    f.render_widget(Paragraph::new(Line::from(pills)), tabs);

    let running = n.containers.iter().filter(|m| m.running).count();
    let (dns, style) = dns_state(n);
    let mut sum = vec![
        Span::raw(if n.subnet.is_empty() { "no subnet".to_string() } else { n.subnet.clone() }),
        Span::styled(format!("   gateway {}   DNS ", if n.gateway.is_empty() { "-" } else { &n.gateway }), theme::muted()),
        Span::styled(dns, style),
        Span::styled(format!("   {} members, {running} running", n.containers.len()), theme::muted()),
    ];
    if n.internal {
        sum.push(Span::styled("   internal", theme::warn()));
    }
    f.render_widget(Paragraph::new(Line::from(sum)), summary);

    match app.net_tab {
        NetTab::Leases => draw_leases(f, content, app, n),
        NetTab::Dns => draw_dns(f, content, app, n),
    }
}

/// The Leases sub-tab: one row per attached container.
fn draw_leases(f: &mut Frame, area: Rect, app: &App, n: &NetworkInfo) {
    if n.containers.is_empty() {
        empty_state(f, area, "No leases", "No container is attached to this network");
        return;
    }
    let rows: Vec<Row> = n
        .containers
        .iter()
        .skip(app.net_scroll)
        .map(|m| {
            let (status, style) = if m.running { ("running", theme::ok()) } else { ("stopped", theme::muted()) };
            Row::new(vec![
                Cell::from(truncate(&m.name, 30)),
                Cell::from(m.ip.clone().unwrap_or_else(|| "-".into())),
                Cell::from(if m.hostname.is_empty() { "-".to_string() } else { m.hostname.clone() }),
                Cell::from(join_or_dash(&m.aliases)),
                Cell::from(join_or_dash(&m.dns)),
                Cell::from(Span::styled(status, style)),
            ])
        })
        .collect();
    let widths = [
        Constraint::Min(14),
        Constraint::Length(15),
        Constraint::Min(14),
        Constraint::Min(14),
        Constraint::Length(16),
        Constraint::Length(8),
    ];
    f.render_widget(table(rows, widths, ["Container", "IP", "Hostname", "Aliases", "DNS overrides", "Status"]), area);
}

/// The DNS sub-tab: resolver status, then the records it answers.
fn draw_dns(f: &mut Frame, area: Rect, app: &App, n: &NetworkInfo) {
    let (status, records) = dns_areas(area, n);
    f.render_widget(Paragraph::new(dns_status_lines(n)), status);
    if n.records.is_empty() {
        empty_state(f, records, "No records", "Names appear once containers join the network");
        return;
    }
    let rows: Vec<Row> = n
        .records
        .iter()
        .skip(app.net_scroll)
        .map(|r| {
            Row::new(vec![
                Cell::from(truncate(&r.name, 40)),
                Cell::from(r.ip.clone()),
                Cell::from(truncate(&r.container, 30)),
                Cell::from(r.kind.as_str()),
            ])
        })
        .collect();
    let widths = [Constraint::Min(16), Constraint::Length(15), Constraint::Min(14), Constraint::Length(8)];
    f.render_widget(table(rows, widths, ["Name", "IP", "Container", "Kind"]), records);
}
