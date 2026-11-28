//! Design tokens and global egui style, modelled on the shadcn/ui neutral theme
//! (https://ui.shadcn.com/docs/theming). Token names match shadcn's CSS variables.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Theme, Ui,
};
use hullr_core::{ContainerInfo, ContainerState};
use std::sync::Arc;

/// Font family name for shadcn's `font-medium` (buttons, titles, headers).
const MEDIUM: &str = "medium";

/// shadcn radius scale in points: sm 6, md 8, lg 10, xl 14.
pub const RADIUS_SM: CornerRadius = CornerRadius::same(6);
pub const RADIUS_MD: CornerRadius = CornerRadius::same(8);
pub const RADIUS_LG: CornerRadius = CornerRadius::same(10);
pub const RADIUS_XL: CornerRadius = CornerRadius::same(14);

/// Height of buttons, inputs and combo boxes.
pub const CONTROL_H: f32 = 32.0;

/// One theme's colors.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub background: Color32,
    pub foreground: Color32,
    pub card: Color32,
    pub popover: Color32,
    pub primary: Color32,
    pub primary_hover: Color32,
    pub primary_foreground: Color32,
    pub muted: Color32,
    pub muted_foreground: Color32,
    pub accent: Color32,
    pub destructive: Color32,
    pub border: Color32,
    pub input: Color32,
    pub input_bg: Color32,
    pub ring: Color32,
    pub sidebar: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub info: Color32,
}

pub const LIGHT: Palette = Palette {
    background: Color32::WHITE,
    foreground: Color32::from_rgb(0x0a, 0x0a, 0x0a),
    card: Color32::WHITE,
    popover: Color32::WHITE,
    primary: Color32::from_rgb(0x17, 0x17, 0x17),
    primary_hover: Color32::from_rgb(0x35, 0x35, 0x35),
    primary_foreground: Color32::from_rgb(0xfa, 0xfa, 0xfa),
    muted: Color32::from_rgb(0xf5, 0xf5, 0xf5),
    muted_foreground: Color32::from_rgb(0x73, 0x73, 0x73),
    accent: Color32::from_rgb(0xf5, 0xf5, 0xf5),
    destructive: Color32::from_rgb(0xd4, 0x00, 0x0b),
    border: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    input: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    input_bg: Color32::WHITE,
    ring: Color32::from_rgb(0xa1, 0xa1, 0xa1),
    sidebar: Color32::from_rgb(0xfa, 0xfa, 0xfa),
    success: Color32::from_rgb(0x00, 0x7a, 0x55),
    warning: Color32::from_rgb(0xa8, 0x44, 0x00),
    info: Color32::from_rgb(0x15, 0x5d, 0xfc),
};

pub const DARK: Palette = Palette {
    background: Color32::from_rgb(0x0a, 0x0a, 0x0a),
    foreground: Color32::from_rgb(0xfa, 0xfa, 0xfa),
    card: Color32::from_rgb(0x17, 0x17, 0x17),
    popover: Color32::from_rgb(0x17, 0x17, 0x17),
    primary: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    primary_hover: Color32::from_rgb(0xcf, 0xcf, 0xcf),
    primary_foreground: Color32::from_rgb(0x17, 0x17, 0x17),
    muted: Color32::from_rgb(0x26, 0x26, 0x26),
    muted_foreground: Color32::from_rgb(0xa1, 0xa1, 0xa1),
    accent: Color32::from_rgb(0x26, 0x26, 0x26),
    destructive: Color32::from_rgb(0xff, 0x64, 0x67),
    border: Color32::from_rgba_premultiplied(26, 26, 26, 26),
    input: Color32::from_rgba_premultiplied(38, 38, 38, 38),
    input_bg: Color32::from_rgba_premultiplied(11, 11, 11, 11),
    ring: Color32::from_rgb(0x73, 0x73, 0x73),
    sidebar: Color32::from_rgb(0x17, 0x17, 0x17),
    success: Color32::from_rgb(0x00, 0xd4, 0x92),
    warning: Color32::from_rgb(0xff, 0xb9, 0x00),
    info: Color32::from_rgb(0x51, 0xa2, 0xff),
};

/// The palette for a light or dark theme.
pub fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

/// The palette matching the theme `ui` is drawn in.
pub fn of(ui: &Ui) -> &'static Palette {
    palette(ui.visuals().dark_mode)
}

/// Medium-weight font at `size`.
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

/// Status color: green running, amber transitional, red failed, gray stopped.
pub fn state_color(c: &ContainerInfo, dark: bool) -> Color32 {
    let p = palette(dark);
    match c.state {
        ContainerState::Running => p.success,
        ContainerState::Paused | ContainerState::Restarting => p.warning,
        ContainerState::Dead => p.destructive,
        ContainerState::Exited if c.exit_code.unwrap_or(0) != 0 => p.destructive,
        ContainerState::Exited | ContainerState::Created => p.muted_foreground,
    }
}

/// Frame for modal dialogs.
pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::popup(&ctx.style()).inner_margin(Margin::same(24)).corner_radius(RADIUS_XL)
}

/// Geist (shadcn's font) first, egui's bundled fonts as glyph fallback.
fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::default();
    f.font_data.insert("geist".into(), Arc::new(FontData::from_static(include_bytes!("../assets/Geist-Regular.ttf"))));
    f.font_data.insert("geist-medium".into(), Arc::new(FontData::from_static(include_bytes!("../assets/Geist-Medium.ttf"))));
    let fallback = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let with = |first: &str| std::iter::once(first.to_string()).chain(fallback.iter().cloned()).collect::<Vec<_>>();
    f.families.insert(FontFamily::Name(MEDIUM.into()), with("geist-medium"));
    f.families.insert(FontFamily::Proportional, with("geist"));
    f
}

/// Map one palette onto an egui style.
fn apply(s: &mut egui::Style, p: &Palette) {
    s.spacing.item_spacing = egui::vec2(8.0, 8.0);
    s.spacing.button_padding = egui::vec2(12.0, 6.0);
    s.spacing.icon_width = 16.0;
    s.spacing.window_margin = Margin::same(14);
    s.spacing.menu_margin = Margin::same(6);
    s.text_styles = [
        (TextStyle::Small, FontId::proportional(12.0)),
        (TextStyle::Body, FontId::proportional(14.0)),
        (TextStyle::Button, medium(14.0)),
        (TextStyle::Heading, medium(18.0)),
        (TextStyle::Monospace, FontId::monospace(12.5)),
    ]
    .into();

    let v = &mut s.visuals;
    v.panel_fill = p.background;
    v.window_fill = p.popover;
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v.window_corner_radius = RADIUS_LG;
    v.menu_corner_radius = RADIUS_MD;
    let shadow = Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(if v.dark_mode { 110 } else { 28 }) };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.extreme_bg_color = p.input_bg;
    v.faint_bg_color = p.muted;
    v.code_bg_color = p.muted;
    v.hyperlink_color = p.info;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.destructive;
    v.selection.bg_fill = if v.dark_mode { Color32::from_gray(0x40) } else { Color32::from_gray(0xd4) };
    v.selection.stroke = Stroke::new(1.0_f32, p.foreground);

    let states = [
        (&mut v.widgets.noninteractive, p.background, p.border),
        (&mut v.widgets.inactive, p.input_bg, p.input),
        (&mut v.widgets.hovered, p.accent, p.ring),
        (&mut v.widgets.active, p.accent, p.ring),
        (&mut v.widgets.open, p.accent, p.ring),
    ];
    for (w, fill, stroke) in states {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0_f32, stroke);
        w.fg_stroke = Stroke::new(1.0_f32, p.foreground);
        w.corner_radius = RADIUS_MD;
        w.expansion = 0.0;
    }
}

/// Install fonts and both themes. Light or dark follows the system unless the
/// user picks one in System.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.style_mut_of(Theme::Light, |s| apply(s, &LIGHT));
    ctx.style_mut_of(Theme::Dark, |s| apply(s, &DARK));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG contrast ratio of two opaque colors.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let lum = |c: Color32| {
            let [r, g, b, _] = egui::Rgba::from(c).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn text_colors_are_readable() {
        for p in [&LIGHT, &DARK] {
            for c in [p.foreground, p.muted_foreground, p.destructive, p.success, p.warning, p.info] {
                assert!(contrast(c, p.background) >= 4.5, "{c:?} on background");
                assert!(contrast(c, p.card) >= 4.5, "{c:?} on card");
            }
            assert!(contrast(p.primary_foreground, p.primary) >= 4.5);
            assert!(contrast(p.primary_foreground, p.primary_hover) >= 4.5);
        }
    }

    #[test]
    fn install_sets_both_themes() {
        let ctx = egui::Context::default();
        install(&ctx);
        assert_eq!(ctx.style_of(Theme::Light).visuals.panel_fill, LIGHT.background);
        assert_eq!(ctx.style_of(Theme::Dark).visuals.panel_fill, DARK.background);
    }
}
