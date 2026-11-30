//! Drawing a terminal's surface into a ratatui buffer. The terminal and its
//! emulator live in the session server; this client draws the cells the
//! server sends.

use notmux_terminal::pty_server::ShownTerminal;
use notmux_terminal::surface::{SurfaceCell, SurfaceColor, flags, named};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use crate::theme::TerminalColors;

/// The ANSI color (0–15) a named color stands for; dim variants count as
/// their color.
fn ansi_index(index: u16) -> Option<usize> {
    match index {
        0..=15 => Some(usize::from(index)),
        named::DIM_BLACK..=named::DIM_WHITE => Some(usize::from(index - named::DIM_BLACK)),
        _ => None,
    }
}

/// Map a surface color to the outer terminal's palette, so the user's own
/// theme applies.
pub fn map_color(color: SurfaceColor) -> Color {
    const ANSI: [Color; 16] = [
        Color::Black,
        Color::Red,
        Color::Green,
        Color::Yellow,
        Color::Blue,
        Color::Magenta,
        Color::Cyan,
        Color::Gray,
        Color::DarkGray,
        Color::LightRed,
        Color::LightGreen,
        Color::LightYellow,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightCyan,
        Color::White,
    ];
    match color {
        SurfaceColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
        SurfaceColor::Indexed(i) => Color::Indexed(i),
        // Foreground, background, cursor and their variants: the outer
        // terminal's defaults.
        SurfaceColor::Named(index) => ansi_index(index).map_or(Color::Reset, |i| ANSI[i]),
    }
}

/// Map a surface color through the app's terminal palette (the TUI with
/// the NotMux theme), else to the outer terminal's palette.
pub fn map_color_with(color: SurfaceColor, colors: Option<&TerminalColors>, background: bool) -> Color {
    let Some(colors) = colors else {
        return map_color(color);
    };
    let SurfaceColor::Named(index) = color else {
        return map_color(color);
    };
    if let Some(i) = ansi_index(index) {
        return colors.ansi[i];
    }
    match index {
        named::BACKGROUND => colors.background,
        named::FOREGROUND | named::BRIGHT_FOREGROUND | named::DIM_FOREGROUND => colors.foreground,
        _ if background => colors.background,
        _ => colors.foreground,
    }
}

fn cell_style(cell: &SurfaceCell, colors: Option<&TerminalColors>) -> Style {
    let style = Style::default()
        .fg(map_color_with(cell.fg, colors, false))
        .bg(map_color_with(cell.bg, colors, true));
    let mut modifiers = Modifier::empty();
    for (flag, modifier) in [
        (flags::BOLD, Modifier::BOLD),
        (flags::DIM, Modifier::DIM),
        (flags::ITALIC, Modifier::ITALIC),
        (flags::ANY_UNDERLINE, Modifier::UNDERLINED),
        (flags::INVERSE, Modifier::REVERSED),
        (flags::STRIKEOUT, Modifier::CROSSED_OUT),
    ] {
        if cell.has(flag) {
            modifiers |= modifier;
        }
    }
    style.add_modifier(modifiers)
}

/// Draw the terminal's surface into `area`; selected cells get `selection`
/// as background. Returns the cursor position when the cursor is visible
/// and the view is not scrolled back.
pub fn draw_terminal(
    terminal: &ShownTerminal,
    area: Rect,
    buf: &mut Buffer,
    selection: Color,
    colors: Option<&TerminalColors>,
) -> Option<Position> {
    terminal.with_surface(|surface| {
        for row in 0..surface.rows.min(area.height) {
            for (col, cell) in surface.row(row).iter().enumerate() {
                let Ok(col) = u16::try_from(col) else {
                    break;
                };
                if col >= area.width {
                    break;
                }
                if cell.has(flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let Some(target) = buf.cell_mut((area.x + col, area.y + row)) else {
                    continue;
                };
                if cell.has(flags::HIDDEN) {
                    target.set_char(' ');
                } else {
                    target.set_symbol(cell.symbol());
                }
                let mut style = cell_style(cell, colors);
                if cell.has(flags::SELECTED) {
                    style = style.bg(selection);
                }
                target.set_style(style);
            }
        }
        let cursor = surface.cursor.filter(|c| c.visible)?;
        if surface.scroll.offset != 0 {
            return None;
        }
        (cursor.row < area.height && cursor.col < area.width)
            .then(|| Position::new(area.x + cursor.col, area.y + cursor.row))
    })
}

/// Where the terminal's cursor is, even when the program hides it; `None`
/// when scrolled back or outside `area`.
pub fn cursor_cell(terminal: &ShownTerminal, area: Rect) -> Option<Position> {
    terminal.with_surface(|surface| {
        let cursor = surface.cursor?;
        if surface.scroll.offset != 0 {
            return None;
        }
        (cursor.row < area.height && cursor.col < area.width)
            .then(|| Position::new(area.x + cursor.col, area.y + cursor.row))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_map_to_the_outer_palette() {
        assert_eq!(map_color(SurfaceColor::Named(1)), Color::Red);
        assert_eq!(map_color(SurfaceColor::Named(8)), Color::DarkGray);
        assert_eq!(map_color(SurfaceColor::Named(named::DIM_BLACK + 1)), Color::Red);
        assert_eq!(map_color(SurfaceColor::FOREGROUND), Color::Reset);
        assert_eq!(map_color(SurfaceColor::Indexed(208)), Color::Indexed(208));
        assert_eq!(map_color(SurfaceColor::Rgb(1, 2, 3)), Color::Rgb(1, 2, 3));
    }

    #[test]
    fn cell_flags_become_modifiers() {
        let cell = SurfaceCell {
            flags: flags::BOLD | flags::INVERSE | flags::UNDERLINE,
            ..SurfaceCell::default()
        };
        let style = cell_style(&cell, None);
        assert!(style.add_modifier.contains(Modifier::BOLD));
        assert!(style.add_modifier.contains(Modifier::REVERSED));
        assert!(style.add_modifier.contains(Modifier::UNDERLINED));
        // With the app's palette, named colors come from it.
        let colors = TerminalColors {
            ansi: [Color::Rgb(1, 1, 1); 16],
            foreground: Color::Rgb(2, 2, 2),
            background: Color::Rgb(3, 3, 3),
        };
        let red = SurfaceCell {
            fg: SurfaceColor::Named(1),
            ..SurfaceCell::default()
        };
        let themed = cell_style(&red, Some(&colors));
        assert_eq!(themed.fg, Some(Color::Rgb(1, 1, 1)));
        assert_eq!(themed.bg, Some(Color::Rgb(3, 3, 3)));
    }
}
