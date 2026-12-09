use crate::format::{bar, truncate};
use crate::state::{App, Level, Modal, ProgressView};
use crate::theme;
use crate::widgets::{dialog, hints};
use hullr_core::container::human_bytes;
use ratatui::{
    layout::Rect,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

/// Every key binding, grouped. Also the source for the help overlay test.
pub const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Everywhere",
        &[
            ("1-6, Tab, arrows", "switch tab (Containers, Images, Volumes, Compose, Networks, System)"),
            ("j / k, Up / Down", "move selection"),
            ("g / G, Home / End", "jump to first / last"),
            ("/", "filter the list (Enter keeps it, Esc clears it)"),
            ("F5, ctrl-r", "refresh now (it also refreshes every 2s)"),
            ("P", "prune stopped containers and unused images"),
            ("m", "mouse on / off (off lets you select text)"),
            ("A", "deep prune: all unused images and volumes"),
            ("?", "this help"),
            ("q, ctrl-c", "quit"),
        ],
    ),
    (
        "Containers",
        &[
            ("r", "run a new container"),
            ("s / x / R", "start / stop / restart"),
            ("d, Delete", "remove (asks first)"),
            ("e", "open a shell inside: bash if it has one, else sh"),
            ("o", "open the first published port in the browser"),
            ("a", "toggle all / running only"),
        ],
    ),
    (
        "Detail pane",
        &[
            ("[ / ]", "previous / next tab (Logs, Stats, Config, Env, Network, Top)"),
            ("PgUp / PgDn", "scroll (ctrl-u / ctrl-d and the mouse wheel too)"),
            ("w / t", "wrap long log lines / show timestamps"),
            ("< / >", "pan long log lines left / right (shift+wheel too)"),
            ("l, Enter", "fullscreen"),
        ],
    ),
    (
        "Images",
        &[("p", "pull an image"), ("r, Enter", "run the selected image"), ("d, Delete", "remove (asks first)")],
    ),
    ("Volumes", &[("n", "new volume"), ("d, Delete", "remove (asks first)")]),
    ("Compose", &[("u", "up: bring up a folder with compose.yaml"), ("x, d", "down the selected project (asks first)")]),
    (
        "Networks",
        &[
            ("l, Enter", "open leases and DNS for the selected network (read-only)"),
            ("[ / ]", "Leases / DNS sub-tab (Left / Right too)"),
            ("j / k, PgUp / PgDn", "scroll the rows; Esc goes back"),
        ],
    ),
    ("System", &[("u", "update hullr when a newer release is out (asks first), else check again")]),
    (
        "Fullscreen",
        &[
            ("j / k", "scroll one line"),
            ("g / G", "oldest / follow (top / bottom)"),
            ("/", "search the logs (Enter keeps it, Esc clears it)"),
            ("n / N", "older / newer match"),
            ("Esc, q", "back"),
        ],
    ),
];

pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    match &app.modal {
        Modal::None | Modal::Detail | Modal::NetDetail => {}
        Modal::Help => draw_help(f, area),
        Modal::Confirm { prompt, .. } => draw_confirm(f, area, prompt),
        Modal::Input { title, hint, buf, .. } => draw_input(f, area, title, hint, buf),
        Modal::Progress(v) => draw_progress(f, area, v),
    }
}

fn draw_help(f: &mut Frame, area: Rect) {
    let mut lines: Vec<Line> = Vec::new();
    for (group, keys) in HELP {
        lines.push(Line::from(Span::styled(*group, theme::title())));
        for (k, d) in *keys {
            lines.push(Line::from(vec![Span::styled(format!("  {k:<20}"), theme::key()), Span::raw(*d)]));
        }
        lines.push(Line::from(""));
    }
    lines.push(Line::from(Span::styled("Press any key to close", theme::muted())));
    let inner = dialog(f, area, 82, lines.len() as u16 + 2, "Help", theme::border());
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_confirm(f: &mut Frame, area: Rect, prompt: &str) {
    let inner = dialog(f, area, 64, 7, "Are you sure?", theme::warn());
    let lines = vec![
        Line::from(prompt.to_string()),
        Line::from(""),
        hints(&[("y", "yes, do it"), ("n / Esc", "cancel")]),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn draw_input(f: &mut Frame, area: Rect, title: &str, hint: &str, buf: &str) {
    let inner = dialog(f, area, 78, 7, title, theme::border());
    let width = inner.width.saturating_sub(3) as usize;
    let shown: String = {
        let n = buf.chars().count();
        buf.chars().skip(n.saturating_sub(width)).collect()
    };
    let lines = vec![
        Line::from(Span::styled(hint.to_string(), theme::muted())),
        Line::from(""),
        Line::from(vec![Span::styled("> ", theme::key()), Span::raw(shown), Span::styled("_", theme::key())]),
        Line::from(""),
        hints(&[("Enter", "go"), ("Esc", "cancel"), ("ctrl-u", "clear")]),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn draw_progress(f: &mut Frame, area: Rect, v: &ProgressView) {
    let h = (area.height.saturating_sub(4)).clamp(8, 22);
    let border = match &v.done {
        Some(Err(_)) => theme::err(),
        Some(Ok(_)) => theme::ok(),
        None => theme::border(),
    };
    let inner = dialog(f, area, 84, h, &v.title, border);

    let mut lines: Vec<Line> = Vec::new();
    if let Some((cur, total)) = v.overall() {
        let pct = cur * 100 / total.max(1);
        lines.push(Line::from(vec![
            Span::styled(bar(cur, total, 30), theme::key()),
            Span::raw(format!(" {pct}%  {} / {}", human_bytes(cur), human_bytes(total))),
        ]));
        lines.push(Line::from(""));
    }
    let footer = 2;
    let budget = (inner.height as usize).saturating_sub(lines.len() + footer);
    let layer_rows = v.layers.len().min(budget.min(8));
    let skip = v.layers.len().saturating_sub(layer_rows);
    for l in v.layers.iter().skip(skip) {
        let id: String = l.id.trim_start_matches("sha256:").chars().take(12).collect();
        let mark = if l.done { "done" } else { "" };
        lines.push(Line::from(format!(
            "{id:<12} {} {:>9} {mark}",
            bar(if l.done { l.total.max(1) } else { l.current }, l.total, 20),
            if l.total > 0 { human_bytes(l.total) } else { "?".into() }
        )));
    }
    let text_budget = budget.saturating_sub(layer_rows);
    let skip = v.lines.len().saturating_sub(text_budget);
    for l in v.lines.iter().skip(skip) {
        lines.push(Line::from(truncate(l, inner.width as usize)));
    }
    if v.layers.is_empty() && v.lines.is_empty() && v.done.is_none() {
        lines.push(Line::from(Span::styled("Working...", theme::muted())));
    }
    // Pin the footer to the bottom.
    while lines.len() + footer < inner.height as usize {
        lines.push(Line::from(""));
    }
    match &v.done {
        None => lines.push(hints(&[("Esc", "hide (keeps running)")])),
        Some(Ok(m)) => {
            lines.push(Line::from(Span::styled(format!("Done: {m}"), theme::ok())));
            lines.push(hints(&[("Esc / Enter", "close")]));
        }
        Some(Err(e)) => {
            lines.push(Line::from(Span::styled(truncate(&format!("Failed: {e}"), inner.width as usize), theme::err())));
            lines.push(hints(&[("Esc / Enter", "close")]));
        }
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// The bottom status bar: a message if there is one, else context hints.
pub fn status_line(app: &App) -> Line<'static> {
    if matches!(app.modal, Modal::Detail) && app.log_prefs.search_edit {
        return hints(&[("Enter", "find"), ("Esc", "clear search")]);
    }
    if app.filter_edit {
        return hints(&[("Enter", "keep filter"), ("Esc", "clear filter")]);
    }
    if let Some(s) = &app.status {
        let style = match s.level {
            Level::Info => theme::muted(),
            Level::Success => theme::ok(),
            Level::Error => theme::err(),
        };
        return Line::from(Span::styled(format!(" {}", s.text), style));
    }
    use crate::detail::DetailTab;
    use crate::state::Tab;
    if matches!(app.modal, Modal::NetDetail) {
        return hints(&[("j/k", "scroll"), ("g/G", "top/bottom"), ("[ ]", "Leases/DNS"), ("Esc", "back")]);
    }
    if matches!(app.modal, Modal::Detail) {
        let mut pairs = vec![("j/k", "scroll"), ("g/G", "top/bottom"), ("[ ]", "tab")];
        if app.detail_tab == DetailTab::Logs {
            pairs.extend([("/", "search"), ("n/N", "next/prev"), ("< >", "pan"), ("w", "wrap"), ("t", "time")]);
        }
        pairs.push(("Esc", "back"));
        return hints(&pairs);
    }
    let mut pairs: Vec<(&str, &str)> = match app.tab {
        Tab::Containers => vec![
            ("r", "run"),
            ("s", "start"),
            ("x", "stop"),
            ("R", "restart"),
            ("d", "remove"),
            ("e", "shell"),
            ("o", "open"),
            ("[ ]", "tabs"),
            ("l", "fullscreen"),
        ],
        Tab::Images => vec![("p", "pull"), ("r", "run"), ("d", "remove")],
        Tab::Volumes => vec![("n", "new"), ("d", "remove")],
        Tab::Compose => vec![("u", "up"), ("x", "down")],
        Tab::Networks => vec![("Enter", "leases and DNS")],
        Tab::System => vec![("P", "prune"), ("u", "update")],
    };
    pairs.extend([("/", "filter"), ("?", "help"), ("q", "quit")]);
    hints(&pairs)
}
