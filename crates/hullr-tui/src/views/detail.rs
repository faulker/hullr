//! The container detail pane: a tab strip (Logs, Stats, Config, Env,
//! Network, Top), a one-line summary, then the active tab. The same drawing
//! serves the side pane and the fullscreen view.

use crate::detail::{log_rows, match_ranges, widest_log, DetailTab};
use crate::format::*;
use crate::state::{App, Modal};
use crate::theme;
use crate::widgets::{empty_state, panel};
use hullr_core::container::human_bytes;
use hullr_core::{ContainerInfo, ContainerState, Health, MountKind, NetworkMode, Protocol, RestartPolicy};
use ratatui::{
    layout::{Constraint, Layout, Position, Rect},
    text::{Line, Span},
    widgets::{Paragraph, Sparkline},
    Frame,
};

/// Split the pane into (tab strip, summary, content), inside its border.
fn layout(area: Rect) -> (Rect, Rect, Rect) {
    let inner = panel("").inner(area);
    let [tabs, summary, content] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    (tabs, summary, content)
}

/// Width of a tab label in the strip, including its padding.
fn tab_width(t: DetailTab) -> u16 {
    t.title().len() as u16 + 2
}

/// The detail tab whose label is at `pos`, for mouse clicks.
pub fn tab_at(area: Rect, pos: Position) -> Option<DetailTab> {
    let (tabs, _, _) = layout(area);
    if pos.y != tabs.y || pos.x < tabs.x {
        return None;
    }
    let mut x = tabs.x;
    for t in DetailTab::ALL {
        let w = tab_width(t);
        if pos.x < x + w {
            return Some(t);
        }
        x += w;
    }
    None
}

/// The detail pane's area on the current screen, from the app's terminal size.
fn pane_area(app: &App) -> Rect {
    let screen = Rect::new(0, 0, app.size.0, app.size.1);
    let body = crate::ui::body_area(screen);
    if matches!(app.modal, Modal::Detail) {
        body
    } else {
        super::containers::split(body).1
    }
}

/// How far the active text tab can scroll down before its end is at the
/// bottom of the pane. Zero for Logs and Stats, which scroll differently.
pub fn max_scroll(app: &App) -> usize {
    let Some(c) = app.selected_container() else { return 0 };
    let (_, _, content) = layout(pane_area(app));
    let lines = text_lines(app, c).map(|l| l.len()).unwrap_or(0);
    lines.saturating_sub(content.height as usize)
}

/// How far the logs can pan right before the longest line's end reaches the
/// right edge of the pane. Zero while wrapping.
pub fn max_hscroll(app: &App) -> usize {
    if app.log_prefs.wrap {
        return 0;
    }
    let (_, _, content) = layout(pane_area(app));
    widest_log(&app.detail.logs, &app.log_prefs).saturating_sub(content.width as usize)
}

pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    let Some(c) = app.selected_container() else {
        let block = panel("Details");
        let inner = block.inner(area);
        f.render_widget(block, area);
        empty_state(f, inner, "Nothing selected", "Select a container to see its logs, stats and config");
        return;
    };
    f.render_widget(panel(&c.name), area);
    let (tabs, summary, content) = layout(area);
    draw_tabs(f, tabs, app);
    f.render_widget(Paragraph::new(summary_line(c, app.now)), summary);
    match app.detail_tab {
        DetailTab::Logs => draw_logs(f, content, app),
        DetailTab::Stats => draw_stats(f, content, app, c),
        _ => {
            let lines = text_lines(app, c).unwrap_or_default();
            let skip = app.detail.scroll.min(lines.len().saturating_sub(content.height as usize));
            if lines.is_empty() {
                let (head, hint) = empty_text(app, c);
                empty_state(f, content, head, &hint);
            } else {
                f.render_widget(Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()), content);
            }
        }
    }
}

/// Tab pills on the left, log view state on the right.
fn draw_tabs(f: &mut Frame, area: Rect, app: &App) {
    let spans: Vec<Span> = DetailTab::ALL
        .iter()
        .map(|t| {
            let style = if *t == app.detail_tab { theme::primary() } else { theme::muted() };
            Span::styled(format!(" {} ", t.title()), style)
        })
        .collect();
    f.render_widget(Paragraph::new(Line::from(spans)), area);

    if app.detail_tab != DetailTab::Logs {
        return;
    }
    let p = &app.log_prefs;
    let mut flags = vec![if app.detail.log_scroll == 0 { "following".to_string() } else { format!("+{}", app.detail.log_scroll) }];
    if p.wrap {
        flags.push("wrap".into());
    } else if app.detail.log_hscroll > 0 {
        flags.push(format!("\u{2192}{}", app.detail.log_hscroll));
    }
    if p.timestamps {
        flags.push("time".into());
    }
    if p.search_edit {
        flags.push(format!("/{}_", p.search));
    } else if !p.search.is_empty() {
        flags.push(format!("/{}", p.search));
    }
    let used: u16 = DetailTab::ALL.iter().map(|t| tab_width(*t)).sum();
    let text = flags.join(" ");
    if area.width > used + text.chars().count() as u16 + 1 {
        f.render_widget(Paragraph::new(Span::styled(text, theme::muted())).right_aligned(), area);
    }
}

/// `● Up 5 minutes   nginx:latest   8080->80`
fn summary_line(c: &ContainerInfo, now: i64) -> Line<'static> {
    let dot = ratatui::style::Style::default().fg(theme::state_color(c));
    let mut spans = vec![
        Span::styled(format!("\u{25cf} {}", c.status_text(now)), dot),
        Span::styled(format!("   {}", short_ref(&c.image)), theme::muted()),
    ];
    let ports = ports_summary(&c.spec.ports);
    if !ports.is_empty() {
        spans.push(Span::styled(format!("   {ports}"), theme::muted()));
    }
    Line::from(spans)
}

fn draw_logs(f: &mut Frame, area: Rect, app: &App) {
    let d = &app.detail;
    if d.logs.is_empty() {
        f.render_widget(Paragraph::new(Span::styled("No output yet.", theme::muted())), area);
        return;
    }
    let term = &app.log_prefs.search;
    let lines: Vec<Line> = log_rows(&d.logs, &app.log_prefs, d.log_scroll, d.log_hscroll, area.height as usize, area.width as usize)
        .into_iter()
        .map(|(e, text)| {
            let base = if e.stderr { theme::err() } else { theme::base() };
            highlight(text, term, base)
        })
        .collect();
    f.render_widget(Paragraph::new(lines), area);
}

/// A line with every match of `term` in the highlight style.
fn highlight(text: String, term: &str, base: ratatui::style::Style) -> Line<'static> {
    let ranges = match_ranges(&text, term);
    if ranges.is_empty() {
        return Line::from(Span::styled(text, base));
    }
    let mut spans = Vec::new();
    let mut at = 0;
    for (s, e) in ranges {
        if s > at {
            spans.push(Span::styled(text[at..s].to_string(), base));
        }
        spans.push(Span::styled(text[s..e].to_string(), theme::highlight()));
        at = e;
    }
    if at < text.len() {
        spans.push(Span::styled(text[at..].to_string(), base));
    }
    Line::from(spans)
}

fn draw_stats(f: &mut Frame, area: Rect, app: &App, c: &ContainerInfo) {
    let d = &app.detail;
    if c.state != ContainerState::Running {
        empty_state(f, area, "Not running", "Stats are collected while the container runs. Press s to start it");
        return;
    }
    let Some(s) = &d.stats else {
        f.render_widget(Paragraph::new(Span::styled("Waiting for the first sample...", theme::muted())), area);
        return;
    };
    // Two graphs share what is left after the text rows.
    let graph_h = area.height.saturating_sub(6) / 2;
    let [cpu_t, cpu_g, mem_t, mem_g, _, pids, net] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(graph_h),
        Constraint::Length(1),
        Constraint::Length(graph_h),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let cpu_h: Vec<u64> = d.cpu_hist.iter().copied().collect();
    let mem_h: Vec<u64> = d.mem_hist.iter().copied().collect();
    f.render_widget(Paragraph::new(format!("CPU  {:>6.1}%", s.cpu_percent)), cpu_t);
    f.render_widget(Sparkline::default().data(&cpu_h).style(theme::ok()), cpu_g);
    let mem = match s.memory_limit {
        Some(l) if l > 0 => format!(
            "MEM  {} / {} ({:.1}%)",
            human_bytes(s.memory_bytes),
            human_bytes(l),
            s.memory_bytes as f64 * 100.0 / l as f64
        ),
        _ => format!("MEM  {}", human_bytes(s.memory_bytes)),
    };
    f.render_widget(Paragraph::new(mem), mem_t);
    f.render_widget(Sparkline::default().data(&mem_h).style(theme::info()), mem_g);
    f.render_widget(Paragraph::new(format!("PIDS {}", s.pids)), pids);
    f.render_widget(
        Paragraph::new(format!("NET  rx {}  tx {}", human_bytes(s.net_rx_bytes), human_bytes(s.net_tx_bytes))),
        net,
    );
}

/// What a text tab shows when it has no lines.
fn empty_text(app: &App, c: &ContainerInfo) -> (&'static str, String) {
    match app.detail_tab {
        DetailTab::Env => ("No environment variables", "This container sets none of its own".into()),
        DetailTab::Top if c.state != ContainerState::Running => {
            ("Not running", "Processes are listed while the container runs".into())
        }
        DetailTab::Top => match &app.detail.top {
            None => ("Loading processes...", String::new()),
            Some(Err(e)) => ("Could not list processes", e.clone()),
            Some(Ok(_)) => ("No processes", String::new()),
        },
        _ => ("Nothing to show", String::new()),
    }
}

/// The lines of a scrollable text tab, or `None` for Logs and Stats.
pub fn text_lines(app: &App, c: &ContainerInfo) -> Option<Vec<Line<'static>>> {
    match app.detail_tab {
        DetailTab::Logs | DetailTab::Stats => None,
        DetailTab::Config => Some(config_lines(c, app.now)),
        DetailTab::Env => Some(env_lines(c)),
        DetailTab::Network => Some(network_lines(app, c)),
        DetailTab::Top => Some(top_lines(app, c)),
    }
}

fn section(title: &str) -> Line<'static> {
    Line::from(Span::styled(title.to_string(), theme::title()))
}

fn kv(label: &str, value: impl Into<String>) -> Line<'static> {
    Line::from(vec![Span::styled(format!("  {label:<14}"), theme::muted()), Span::raw(value.into())])
}

fn or_none(v: &[String]) -> String {
    if v.is_empty() {
        "none".into()
    } else {
        v.join(", ")
    }
}

fn restart_text(r: &RestartPolicy) -> String {
    match r {
        RestartPolicy::No => "no".into(),
        RestartPolicy::Always => "always".into(),
        RestartPolicy::UnlessStopped => "unless-stopped".into(),
        RestartPolicy::OnFailure(0) => "on-failure".into(),
        RestartPolicy::OnFailure(n) => format!("on-failure:{n}"),
    }
}

fn when(now: i64, ts: Option<i64>) -> String {
    match ts {
        Some(t) if t > 0 => format!("{} ({})", fmt_datetime(t), ago(now, t)),
        _ => "-".into(),
    }
}

pub fn config_lines(c: &ContainerInfo, now: i64) -> Vec<Line<'static>> {
    let s = &c.spec;
    let native = if c.platform.is_native() { "native" } else { "emulated" };
    let health = match c.health {
        Some(Health::Healthy) => "healthy",
        Some(Health::Unhealthy) => "unhealthy",
        Some(Health::Starting) => "starting",
        None => "no healthcheck",
    };
    let argv = |v: &Option<Vec<String>>| v.as_ref().map(|v| v.join(" ")).unwrap_or_else(|| "(image default)".into());
    let mut out = vec![
        section("Container"),
        kv("ID", c.id.clone()),
        kv("Name", c.name.clone()),
        kv("State", c.status_text(now)),
        kv("Health", health),
        kv("Exit code", c.exit_code.map(|e| e.to_string()).unwrap_or_else(|| "-".into())),
        kv("PID", c.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into())),
        kv("Created", when(now, Some(c.created))),
        kv("Started", when(now, c.started_at)),
        kv("Finished", when(now, c.finished_at)),
        Line::from(""),
        section("Image"),
        kv("Image", c.image.clone()),
        kv("Image ID", c.image_id.clone()),
        kv("Platform", format!("{} ({native})", c.platform)),
        Line::from(""),
        section("Process"),
        kv("Command", c.command.join(" ")),
        kv("Entrypoint", argv(&s.entrypoint)),
        kv("Cmd", argv(&s.cmd)),
        kv("Working dir", s.working_dir.clone().unwrap_or_else(|| "(image default)".into())),
        kv("User", s.user.clone().unwrap_or_else(|| "(image default)".into())),
        kv("Hostname", s.hostname.clone().unwrap_or_else(|| c.short_id().to_string())),
        kv("TTY", format!("{} (interactive: {})", s.tty, s.interactive)),
        Line::from(""),
        section("Policy and limits"),
        kv("Restart", restart_text(&s.restart)),
        kv("Auto remove", s.auto_remove.to_string()),
        kv("Memory limit", s.memory_limit.map(human_bytes).unwrap_or_else(|| "unlimited".into())),
        kv("CPUs", s.cpus.map(|c| format!("{c}")).unwrap_or_else(|| "unlimited".into())),
        kv("/dev/shm", human_bytes(s.shm_size.unwrap_or(64 * 1024 * 1024))),
        Line::from(""),
        section("Security"),
        kv("Cap add", or_none(&s.cap_add)),
        kv("Cap drop", or_none(&s.cap_drop)),
        kv("Security opt", or_none(&s.security_opt)),
        kv("Group add", or_none(&s.group_add)),
        kv("Devices", or_none(&s.devices.iter().map(|d| format!("{}:{}", d.host, d.container)).collect::<Vec<_>>())),
        Line::from(""),
        section("Mounts"),
    ];
    if s.mounts.is_empty() {
        out.push(kv("", "none"));
    }
    for m in &s.mounts {
        let kind = match m.kind {
            MountKind::Bind => "bind",
            MountKind::Volume => "volume",
            MountKind::Tmpfs => "tmpfs",
        };
        let ro = if m.read_only { " (read-only)" } else { "" };
        let src = if m.source.is_empty() { "(anonymous)" } else { &m.source };
        out.push(kv(kind, format!("{src} -> {}{ro}", m.target)));
    }
    out.push(Line::from(""));
    out.push(section("Labels"));
    if s.labels.is_empty() {
        out.push(kv("", "none"));
    }
    for (k, v) in &s.labels {
        out.push(Line::from(vec![Span::styled(format!("  {k}"), theme::muted()), Span::raw(format!("={v}"))]));
    }
    out
}

pub fn env_lines(c: &ContainerInfo) -> Vec<Line<'static>> {
    let mut env = c.spec.env.clone();
    env.sort();
    env.iter()
        .map(|e| {
            let (k, v) = e.split_once('=').unwrap_or((e, ""));
            Line::from(vec![Span::styled(k.to_string(), theme::key()), Span::styled("=", theme::muted()), Span::raw(v.to_string())])
        })
        .collect()
}

pub fn network_lines(app: &App, c: &ContainerInfo) -> Vec<Line<'static>> {
    let s = &c.spec;
    let mode = match &s.network {
        NetworkMode::Private => "private (own namespace, outbound access)".to_string(),
        NetworkMode::Host => "host (shares the host network)".to_string(),
        NetworkMode::None => "none (loopback only)".to_string(),
        NetworkMode::Sandbox(n) => format!("sandbox network '{n}'"),
        NetworkMode::Container(n) => format!("shares the network of container '{n}'"),
    };
    let mut out = vec![section("Mode"), kv("Network", mode), Line::from(""), section("Networks")];
    let nets = s.sandbox_networks();
    if nets.is_empty() {
        out.push(kv("", "none"));
    }
    for (name, ip) in nets {
        let mut text = match ip {
            Some(ip) => format!("ip {ip}"),
            None => "no fixed address".into(),
        };
        let subnet = app.networks.iter().find(|n| n.name == name).map(|n| n.subnet.as_str()).unwrap_or("");
        if !subnet.is_empty() {
            text.push_str(&format!("   subnet {subnet}"));
        }
        let lease = app.networks.iter().find(|n| n.name == name).and_then(|n| n.containers.iter().find(|m| m.id == c.id));
        if let Some(m) = lease.filter(|m| !m.aliases.is_empty()) {
            text.push_str(&format!("   aliases {}", m.aliases.join(", ")));
        }
        out.push(kv(&name, text));
    }
    out.push(Line::from(""));
    out.push(section("Ports"));
    if s.ports.is_empty() {
        out.push(kv("", "none published"));
    }
    for p in &s.ports {
        let proto = if p.protocol == Protocol::Udp { "udp" } else { "tcp" };
        let host = p.host_ip.clone().unwrap_or_else(|| "0.0.0.0".into());
        let url = if p.protocol == Protocol::Tcp { format!("   http://localhost:{}", p.host_port) } else { String::new() };
        out.push(Line::from(vec![
            Span::raw(format!("  {host}:{} -> {}/{proto}", p.host_port, p.container_port)),
            Span::styled(url, theme::info()),
        ]));
    }
    out.push(Line::from(""));
    out.push(section("Names"));
    out.push(kv("Hostname", s.hostname.clone().unwrap_or_else(|| c.short_id().to_string())));
    out.push(kv("Aliases", or_none(&s.aliases)));
    let hosts: Vec<String> = s.extra_hosts.iter().map(|(h, ip)| format!("{h}:{ip}")).collect();
    out.push(kv("Extra hosts", or_none(&hosts)));
    out.push(Line::from(""));
    out.push(section("DNS"));
    out.push(kv("Servers", if s.dns.is_empty() { "network default".to_string() } else { s.dns.join(", ") }));
    out.push(kv("Search", or_none(&s.dns_search)));
    out.push(kv("Options", or_none(&s.dns_options)));
    if let Some(st) = &app.detail.stats {
        out.push(Line::from(""));
        out.push(section("Traffic"));
        out.push(kv("Received", human_bytes(st.net_rx_bytes)));
        out.push(kv("Sent", human_bytes(st.net_tx_bytes)));
    }
    out
}

fn top_lines(app: &App, c: &ContainerInfo) -> Vec<Line<'static>> {
    if c.state != ContainerState::Running {
        return vec![];
    }
    let Some(Ok(rows)) = &app.detail.top else { return vec![] };
    rows.iter()
        .enumerate()
        .map(|(i, r)| if i == 0 { Line::from(Span::styled(r.clone(), theme::header())) } else { Line::from(r.clone()) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_hit_testing() {
        let area = Rect::new(10, 5, 60, 20);
        // Border plus one column of padding: labels start at x=12 on y=6.
        assert_eq!(tab_at(area, Position::new(12, 6)), Some(DetailTab::Logs));
        assert_eq!(tab_at(area, Position::new(12 + 6, 6)), Some(DetailTab::Stats));
        assert_eq!(tab_at(area, Position::new(12, 7)), None);
        assert_eq!(tab_at(area, Position::new(69, 6)), None);
    }

    #[test]
    fn highlight_splits_matches() {
        let l = highlight("an Error here".into(), "error", theme::base());
        assert_eq!(l.spans.len(), 3);
        assert_eq!(l.spans[1].content, "Error");
        assert_eq!(l.spans[1].style, theme::highlight());
    }
}
