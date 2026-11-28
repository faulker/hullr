//! Small reusable drawing helpers.

use crate::theme;
use ratatui::{
    layout::{Constraint, Flex, Layout, Rect},
    text::{Line, Span},
    style::Style,
    widgets::{Block, BorderType, Clear, Padding, Paragraph, Row, Table, Wrap},
    Frame,
};

/// A rectangle centered in `area`, `w` x `h` (clamped to fit).
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    let [v] = Layout::vertical([Constraint::Length(h)]).flex(Flex::Center).areas(area);
    let [r] = Layout::horizontal([Constraint::Length(w)]).flex(Flex::Center).areas(v);
    r
}

/// A card: rounded border, bold title, one column of side padding.
pub fn panel(title: &str) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::border())
        .padding(Padding::horizontal(1))
        .title(Span::styled(format!(" {title} "), theme::title()))
}

/// Open a centered dialog: dims what is behind it, clears its area and draws
/// the frame. Returns the inner area.
pub fn dialog(f: &mut Frame, area: Rect, w: u16, h: u16, title: &str, border: Style) -> Rect {
    // Everything behind goes near-black on gray, like shadcn's overlay.
    f.buffer_mut().set_style(area, Style::default().fg(theme::BORDER).bg(theme::BACKGROUND));
    let rect = centered(area, w, h);
    f.render_widget(Clear, rect);
    let block = panel(title).border_style(border).style(theme::popover());
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    inner
}

/// Table with the shared header, selection bar and spacing.
pub fn table<'a, const N: usize>(rows: Vec<Row<'a>>, widths: [Constraint; N], header: [&'a str; N]) -> Table<'a> {
    Table::new(rows, widths)
        .header(Row::new(header).style(theme::header()))
        .column_spacing(1)
        .row_highlight_style(theme::selected())
        .highlight_symbol("\u{258e}")
}

/// A friendly message for an empty list: a headline plus a hint line.
pub fn empty_state(f: &mut Frame, area: Rect, headline: &str, hint: &str) {
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(headline.to_string(), theme::title())).centered(),
        Line::from(""),
        Line::from(Span::styled(hint.to_string(), theme::muted())).centered(),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
}

/// `key label` pairs rendered as a line of hints.
pub fn hints(pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (k, l)) in pairs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled((*k).to_string(), theme::key()));
        spans.push(Span::styled(format!(" {l}"), theme::muted()));
    }
    Line::from(spans)
}
