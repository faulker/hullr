//! Colors and styles in one place: shadcn/ui's neutral dark theme mapped to the
//! nearest xterm-256 indexes, so it also works without truecolor.

use hullr_core::{ContainerInfo, ContainerState};
use ratatui::style::{Color, Modifier, Style};

pub const BACKGROUND: Color = Color::Indexed(232);
pub const FOREGROUND: Color = Color::Indexed(255);
pub const CARD: Color = Color::Indexed(234);
pub const ACCENT: Color = Color::Indexed(236);
pub const PRIMARY: Color = Color::Indexed(254);
pub const BORDER: Color = Color::Indexed(238);
pub const MUTED: Color = Color::Indexed(247);
pub const SUCCESS: Color = Color::Indexed(42);
pub const WARNING: Color = Color::Indexed(214);
pub const DESTRUCTIVE: Color = Color::Indexed(203);
pub const INFO: Color = Color::Indexed(75);

/// Page background and text.
pub fn base() -> Style {
    Style::default().fg(FOREGROUND).bg(BACKGROUND)
}

/// Modal background and text.
pub fn popover() -> Style {
    Style::default().fg(FOREGROUND).bg(CARD)
}

pub fn title() -> Style {
    Style::default().fg(FOREGROUND).add_modifier(Modifier::BOLD)
}

pub fn muted() -> Style {
    Style::default().fg(MUTED)
}

pub fn border() -> Style {
    Style::default().fg(BORDER)
}

/// Selected table row: background only, so status colors survive.
pub fn selected() -> Style {
    Style::default().bg(ACCENT).add_modifier(Modifier::BOLD)
}

/// Active tab and primary pill.
pub fn primary() -> Style {
    Style::default().fg(BACKGROUND).bg(PRIMARY).add_modifier(Modifier::BOLD)
}

pub fn header() -> Style {
    muted()
}

pub fn key() -> Style {
    Style::default().fg(FOREGROUND).add_modifier(Modifier::BOLD)
}

pub fn ok() -> Style {
    Style::default().fg(SUCCESS)
}

pub fn warn() -> Style {
    Style::default().fg(WARNING)
}

pub fn err() -> Style {
    Style::default().fg(DESTRUCTIVE)
}

pub fn info() -> Style {
    Style::default().fg(INFO)
}

/// Search matches in logs.
pub fn highlight() -> Style {
    Style::default().fg(BACKGROUND).bg(WARNING).add_modifier(Modifier::BOLD)
}

/// Dot color for a container: green running, amber transitional, red failed,
/// gray stopped.
pub fn state_color(c: &ContainerInfo) -> Color {
    match c.state {
        ContainerState::Running => SUCCESS,
        ContainerState::Paused | ContainerState::Restarting => WARNING,
        ContainerState::Dead => DESTRUCTIVE,
        ContainerState::Exited if c.exit_code.unwrap_or(0) != 0 => DESTRUCTIVE,
        ContainerState::Exited | ContainerState::Created => MUTED,
    }
}
