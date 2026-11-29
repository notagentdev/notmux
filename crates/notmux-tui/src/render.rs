//! Drawing an emulated terminal into a ratatui buffer. The emulator runs in
//! this client; the server only moves bytes.

use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color as TermColor, CursorShape, NamedColor};
use notmux_terminal::terminal::Terminal;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use crate::theme::TerminalColors;

/// Map an emulator color to the outer terminal's palette, so the user's
/// own theme applies.
pub fn map_color(color: TermColor) -> Color {
    match color {
        TermColor::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        TermColor::Indexed(i) => Color::Indexed(i),
        TermColor::Named(named) => match named {
            NamedColor::Black | NamedColor::DimBlack => Color::Black,
            NamedColor::Red | NamedColor::DimRed => Color::Red,
            NamedColor::Green | NamedColor::DimGreen => Color::Green,
            NamedColor::Yellow | NamedColor::DimYellow => Color::Yellow,
            NamedColor::Blue | NamedColor::DimBlue => Color::Blue,
            NamedColor::Magenta | NamedColor::DimMagenta => Color::Magenta,
            NamedColor::Cyan | NamedColor::DimCyan => Color::Cyan,
            NamedColor::White | NamedColor::DimWhite => Color::Gray,
            NamedColor::BrightBlack => Color::DarkGray,
            NamedColor::BrightRed => Color::LightRed,
            NamedColor::BrightGreen => Color::LightGreen,
            NamedColor::BrightYellow => Color::LightYellow,
            NamedColor::BrightBlue => Color::LightBlue,
            NamedColor::BrightMagenta => Color::LightMagenta,
            NamedColor::BrightCyan => Color::LightCyan,
            NamedColor::BrightWhite => Color::White,
            // Foreground, background, cursor and their variants: the outer
            // terminal's defaults.
            _ => Color::Reset,
        },
    }
}

/// Map an emulator color through the app's terminal palette (the TUI with
/// the NotMux theme), else to the outer terminal's palette.
pub fn map_color_with(color: TermColor, colors: Option<&TerminalColors>, background: bool) -> Color {
    let Some(colors) = colors else {
        return map_color(color);
    };
    let TermColor::Named(named) = color else {
        return map_color(color);
    };
    let index = match named {
        NamedColor::Black | NamedColor::DimBlack => 0,
        NamedColor::Red | NamedColor::DimRed => 1,
        NamedColor::Green | NamedColor::DimGreen => 2,
        NamedColor::Yellow | NamedColor::DimYellow => 3,
        NamedColor::Blue | NamedColor::DimBlue => 4,
        NamedColor::Magenta | NamedColor::DimMagenta => 5,
        NamedColor::Cyan | NamedColor::DimCyan => 6,
        NamedColor::White | NamedColor::DimWhite => 7,
        NamedColor::BrightBlack => 8,
        NamedColor::BrightRed => 9,
        NamedColor::BrightGreen => 10,
        NamedColor::BrightYellow => 11,
        NamedColor::BrightBlue => 12,
        NamedColor::BrightMagenta => 13,
        NamedColor::BrightCyan => 14,
        NamedColor::BrightWhite => 15,
        NamedColor::Background => return colors.background,
        NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
            return colors.foreground;
        }
        _ => return if background { colors.background } else { colors.foreground },
    };
    colors.ansi[index]
}

fn cell_style(fg: TermColor, bg: TermColor, flags: Flags, colors: Option<&TerminalColors>) -> Style {
    let mut style = Style::default()
        .fg(map_color_with(fg, colors, false))
        .bg(map_color_with(bg, colors, true));
    let mut modifiers = Modifier::empty();
    if flags.contains(Flags::BOLD) {
        modifiers |= Modifier::BOLD;
    }
    if flags.contains(Flags::DIM) {
        modifiers |= Modifier::DIM;
    }
    if flags.contains(Flags::ITALIC) {
        modifiers |= Modifier::ITALIC;
    }
    if flags.intersects(Flags::ALL_UNDERLINES) {
        modifiers |= Modifier::UNDERLINED;
    }
    if flags.contains(Flags::INVERSE) {
        modifiers |= Modifier::REVERSED;
    }
    if flags.contains(Flags::STRIKEOUT) {
        modifiers |= Modifier::CROSSED_OUT;
    }
    style = style.add_modifier(modifiers);
    style
}

/// Draw the terminal's visible screen into `area`; selected cells get
/// `selection` as background. Returns the cursor position when the cursor
/// is visible and the view is not scrolled back.
pub fn draw_terminal(
    terminal: &Terminal,
    area: Rect,
    buf: &mut Buffer,
    selection: Color,
    colors: Option<&TerminalColors>,
) -> Option<Position> {
    terminal.with_content(|term| {
        let content = term.renderable_content();
        let offset = i32::try_from(content.display_offset).unwrap_or(i32::MAX);
        let selected = content.selection;
        for indexed in content.display_iter {
            let cell = indexed.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let row = indexed.point.line.0.saturating_add(offset);
            let col = indexed.point.column.0;
            let (Ok(row), Ok(col)) = (u16::try_from(row), u16::try_from(col)) else {
                continue;
            };
            if row >= area.height || col >= area.width {
                continue;
            }
            let ch = if cell.flags.contains(Flags::HIDDEN) {
                ' '
            } else {
                cell.c
            };
            if let Some(target) = buf.cell_mut((area.x + col, area.y + row)) {
                target.set_char(ch);
                let mut style = cell_style(cell.fg, cell.bg, cell.flags, colors);
                if selected.is_some_and(|range| range.contains(indexed.point)) {
                    style = style.bg(selection);
                }
                target.set_style(style);
            }
        }
        if content.cursor.shape == CursorShape::Hidden || content.display_offset != 0 {
            return None;
        }
        let row = u16::try_from(content.cursor.point.line.0).ok()?;
        let col = u16::try_from(content.cursor.point.column.0).ok()?;
        (row < area.height && col < area.width).then(|| Position::new(area.x + col, area.y + row))
    })
}

/// Where the terminal's cursor is, even when the program hides it; `None`
/// when scrolled back or outside `area`.
pub fn cursor_cell(terminal: &Terminal, area: Rect) -> Option<Position> {
    terminal.with_content(|term| {
        let content = term.renderable_content();
        if content.display_offset != 0 {
            return None;
        }
        let row = u16::try_from(content.cursor.point.line.0).ok()?;
        let col = u16::try_from(content.cursor.point.column.0).ok()?;
        (row < area.height && col < area.width).then(|| Position::new(area.x + col, area.y + row))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::Rgb;

    #[test]
    fn colors_map_to_the_outer_palette() {
        assert_eq!(map_color(TermColor::Named(NamedColor::Red)), Color::Red);
        assert_eq!(map_color(TermColor::Named(NamedColor::BrightBlack)), Color::DarkGray);
        assert_eq!(map_color(TermColor::Named(NamedColor::Foreground)), Color::Reset);
        assert_eq!(map_color(TermColor::Indexed(208)), Color::Indexed(208));
        assert_eq!(
            map_color(TermColor::Spec(Rgb { r: 1, g: 2, b: 3 })),
            Color::Rgb(1, 2, 3)
        );
    }

    #[test]
    fn cell_flags_become_modifiers() {
        let style = cell_style(
            TermColor::Named(NamedColor::Foreground),
            TermColor::Named(NamedColor::Background),
            Flags::BOLD | Flags::INVERSE | Flags::UNDERLINE,
            None,
        );
        assert!(style.add_modifier.contains(Modifier::BOLD));
        assert!(style.add_modifier.contains(Modifier::REVERSED));
        // With the app's palette, named colors come from it.
        let colors = TerminalColors {
            ansi: [Color::Rgb(1, 1, 1); 16],
            foreground: Color::Rgb(2, 2, 2),
            background: Color::Rgb(3, 3, 3),
        };
        let themed = cell_style(
            TermColor::Named(NamedColor::Red),
            TermColor::Named(NamedColor::Background),
            Flags::empty(),
            Some(&colors),
        );
        assert_eq!(themed.fg, Some(Color::Rgb(1, 1, 1)));
        assert_eq!(themed.bg, Some(Color::Rgb(3, 3, 3)));
        assert!(style.add_modifier.contains(Modifier::UNDERLINED));
    }
}
