//! The containers tab: the list on the left (or top) and the detail pane
//! (see `views::detail`) beside it.

use crate::format::*;
use crate::state::App;
use crate::theme;
use crate::widgets::{empty_state, panel, table};
use ratatui::{
    layout::{Constraint, Layout, Position, Rect},
    text::Span,
    widgets::{Cell, Row, TableState},
    Frame,
};

/// Split the tab's body into (list, detail pane): side by side when wide,
/// stacked otherwise. Shared with mouse hit testing.
pub fn split(area: Rect) -> (Rect, Rect) {
    let chunks = if area.width >= 110 {
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).split(area)
    } else {
        Layout::vertical([Constraint::Percentage(40), Constraint::Percentage(60)]).split(area)
    };
    (chunks[0], chunks[1])
}

/// The list index under `pos` in the list panel `area`, given the selected
/// row (the table scrolls just enough to keep it visible) and the row count.
pub fn row_at(area: Rect, pos: Position, selected: usize, len: usize) -> Option<usize> {
    let inner = panel("").inner(area);
    // The first inner row is the table header.
    let first = inner.y + 1;
    let rows = inner.height.saturating_sub(1) as usize;
    if !inner.contains(pos) || pos.y < first || rows == 0 {
        return None;
    }
    let offset = (selected + 1).saturating_sub(rows);
    let i = offset + (pos.y - first) as usize;
    (i < len).then_some(i)
}

pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    let (list, detail) = split(area);
    draw_list(f, list, app);
    super::detail::draw(f, detail, app);
}

fn draw_list(f: &mut Frame, area: Rect, app: &App) {
    let scope = if app.show_all { "all" } else { "running" };
    let mut title = format!("Containers ({scope})");
    if !app.filter.is_empty() || app.filter_edit {
        title.push_str(&format!(" / {}", app.filter));
        if app.filter_edit {
            title.push('_');
        }
    }
    let block = panel(&title);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let list = app.visible_containers();
    if list.is_empty() {
        let (head, hint) = if let Some(e) = &app.conn_error {
            ("Can't reach the engine".to_string(), e.clone())
        } else if !app.loaded[0] {
            ("Loading containers...".to_string(), String::new())
        } else if !app.filter.is_empty() {
            (format!("No containers match '{}'", app.filter), "Press Esc to clear the filter".into())
        } else if !app.show_all {
            ("No running containers".into(), "Press a to show stopped ones, or r to run one".into())
        } else {
            ("No containers yet".into(), "Press r to run one, or 2 then p to pull an image first".into())
        };
        empty_state(f, inner, &head, &hint);
        return;
    }

    // The id is in the detail pane too, so narrow lists give its space away.
    let with_id = inner.width >= 96;
    let rows: Vec<Row> = list
        .iter()
        .map(|c| {
            let color = ratatui::style::Style::default().fg(theme::state_color(c));
            let mut cells = vec![
                Cell::from(Span::styled("\u{25cf}", color)),
                Cell::from(truncate(&c.name, 40)),
                Cell::from(Span::styled(truncate(short_ref(&c.image), 40), theme::muted())),
                Cell::from(Span::styled(truncate(&c.status_text(app.now), 20), color)),
                Cell::from(ports_summary(&c.spec.ports)),
            ];
            if with_id {
                cells.push(Cell::from(Span::styled(c.short_id().to_string(), theme::muted())));
            }
            Row::new(cells)
        })
        .collect();
    let dot = Constraint::Length(1);
    let (name, image, status, ports) = (Constraint::Fill(2), Constraint::Fill(2), Constraint::Length(20), Constraint::Length(14));
    let widget = if with_id {
        table(rows, [dot, name, image, status, ports, Constraint::Length(12)], ["", "Name", "Image", "Status", "Ports", "ID"])
    } else {
        table(rows, [dot, name, image, status, ports], ["", "Name", "Image", "Status", "Ports"])
    };
    let mut state = TableState::default().with_selected(Some(app.sel[0]));
    f.render_stateful_widget(widget, inner, &mut state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_is_side_by_side_only_when_wide() {
        let (l, d) = split(Rect::new(0, 0, 120, 30));
        assert_eq!((l.y, d.y), (0, 0));
        assert!(d.x > 0);
        let (l, d) = split(Rect::new(0, 0, 100, 30));
        assert_eq!((l.x, d.x), (0, 0));
        assert!(d.y > 0);
    }

    #[test]
    fn row_hit_testing_follows_table_scroll() {
        // Border at y=0, header at y=1, rows from y=2; 5 visible rows.
        let area = Rect::new(0, 0, 40, 8);
        assert_eq!(row_at(area, Position::new(5, 2), 0, 10), Some(0));
        assert_eq!(row_at(area, Position::new(5, 4), 0, 10), Some(2));
        assert_eq!(row_at(area, Position::new(5, 1), 0, 10), None);
        // Selected row 7 scrolls the table by 3.
        assert_eq!(row_at(area, Position::new(5, 2), 7, 10), Some(3));
        assert_eq!(row_at(area, Position::new(5, 4), 0, 2), None);
    }
}
