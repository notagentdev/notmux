//! The NotMux app's colors for the TUI: the app's notagent theme (the one
//! selected in the app's settings), turned into the same values the app's
//! GPUI bridge computes (`notmux-theme/src/bridge.rs`): the page background,
//! elevation surfaces blended from it toward the text color, rows on
//! `surface_3`, the theme's text, muted, accent and status colors, and the
//! app's terminal palette (dark or light, by the page background; only to
//! tell light from dark). As in herdr, the sidebar keeps the terminal's
//! background and terminals show in the outer terminal's colors.

use crate::theme::Palette;
use notagent_theme::{ColorMode, Theme, ThemeColor};
use notmux_core::theme::{DARK_THEME, LIGHT_THEME, ThemeColors};
use ratatui::style::Color;

type Rgb = (u8, u8, u8);

/// `ESC[38;2;R;G;Bm` → RGB (truecolor only, as the app resolves themes).
fn ansi_rgb(ansi: &str) -> Option<Rgb> {
    let body = ansi.trim().trim_start_matches("\x1b[").trim_end_matches('m');
    let parts: Vec<&str> = body.split(';').collect();
    if parts.len() >= 5 && parts[1] == "2" {
        return Some((parts[2].parse().ok()?, parts[3].parse().ok()?, parts[4].parse().ok()?));
    }
    None
}

fn hex_rgb(hex: &str) -> Option<Rgb> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    Some((p(0)?, p(2)?, p(4)?))
}

/// The app's `blend(base, over, alpha)`.
fn blend(base: Rgb, over: Rgb, alpha: f32) -> Rgb {
    let mix = |a: u8, b: u8| (f32::from(a) * (1.0 - alpha) + f32::from(b) * alpha).round() as u8;
    (mix(base.0, over.0), mix(base.1, over.1), mix(base.2, over.2))
}

fn color(rgb: Rgb) -> Color {
    Color::Rgb(rgb.0, rgb.1, rgb.2)
}

fn from_u32(value: u32) -> Color {
    Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// Relative lightness as the app decides light vs dark (HSL lightness).
fn lightness(rgb: Rgb) -> f32 {
    let max = rgb.0.max(rgb.1).max(rgb.2);
    let min = rgb.0.min(rgb.1).min(rgb.2);
    (f32::from(max) + f32::from(min)) / 2.0 / 255.0
}

/// The terminal palette the app's terminal view uses.
fn terminal_palette(base: &ThemeColors) -> [Color; 16] {
    [
        base.term_black,
        base.term_red,
        base.term_green,
        base.term_yellow,
        base.term_blue,
        base.term_magenta,
        base.term_cyan,
        base.term_white,
        base.term_bright_black,
        base.term_bright_red,
        base.term_bright_green,
        base.term_bright_yellow,
        base.term_bright_blue,
        base.term_bright_magenta,
        base.term_bright_cyan,
        base.term_bright_white,
    ]
    .map(from_u32)
}

/// The palette for the app theme `name`; `None` when it cannot be loaded.
pub fn palette(name: &str) -> Option<Palette> {
    let json = notagent_theme::load_theme_json(name).ok()?;
    let theme = Theme::from_json(json, ColorMode::TrueColor, Some(name.to_string())).ok()?;
    let fg = |c: ThemeColor| ansi_rgb(&theme.get_fg_ansi(c));
    let text = fg(ThemeColor::Text).unwrap_or((230, 230, 230));
    let muted = fg(ThemeColor::Muted).unwrap_or((140, 140, 150));
    let accent = fg(ThemeColor::Accent).unwrap_or((120, 160, 250));
    let success = fg(ThemeColor::Success).unwrap_or((120, 200, 120));
    let warning = fg(ThemeColor::Warning).unwrap_or((220, 180, 80));
    let error = fg(ThemeColor::Error).unwrap_or((220, 90, 90));
    let export = notagent_theme::get_theme_export_colors(Some(name));
    let page = export.page_bg.as_deref().and_then(hex_rgb).unwrap_or((18, 18, 24));
    let base = if lightness(page) > 0.5 { LIGHT_THEME } else { DARK_THEME };
    let surface_1 = blend(page, text, 0.05);
    let surface_3 = blend(page, text, 0.14);
    let outline = blend(page, text, 0.12);
    Some(Palette {
        accent: color(accent),
        panel_bg: color(surface_1),
        // As every herdr theme: the sidebar keeps the terminal's background.
        sidebar_bg: Color::Reset,
        active_row_bg: color(surface_3),
        selection_bg: color(surface_3),
        surface0: color(surface_1),
        surface1: color(outline),
        surface_dim: color(surface_1),
        overlay0: color(muted),
        overlay1: color(muted),
        text: color(text),
        subtext0: color(muted),
        mauve: color(muted),
        green: color(success),
        yellow: color(warning),
        red: color(error),
        blue: color(accent),
        teal: color(success),
        peach: color(warning),
        status: Some(crate::theme::StatusColors {
            working: color(text),
            blocked: from_u32(base.border_bell),
            done: color(success),
            idle: color(muted),
            unknown: color(muted),
        }),
        terminal: Some(crate::theme::TerminalColors {
            ansi: terminal_palette(&base),
            foreground: color(text),
            background: color(page),
        }),
        app_style: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_match_the_app_bridge() {
        assert_eq!(ansi_rgb("\x1b[38;2;1;2;3m"), Some((1, 2, 3)));
        assert_eq!(ansi_rgb("\x1b[31m"), None);
        assert_eq!(hex_rgb("#12ab34"), Some((0x12, 0xab, 0x34)));
        assert_eq!(blend((0, 0, 0), (200, 100, 0), 0.5), (100, 50, 0));
        assert!(lightness((250, 250, 250)) > 0.5);
    }

    #[test]
    fn the_default_app_theme_loads() {
        let palette = palette("dark");
        assert!(palette.is_some_and(|p| p.app_style && p.terminal.is_some()));
        assert!(palette_for_missing().is_none());
    }

    fn palette_for_missing() -> Option<Palette> {
        palette("no-such-theme-anywhere")
    }
}
