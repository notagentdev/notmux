//! A terminal's visible content as the session server sends it to its
//! clients (herdr's pane surfaces: `CellData`, `PaneSurfaceFrame`,
//! `PaneSurfacePatch`).
//!
//! The server owns the terminal: its emulator parses the program's output,
//! and every client shows the cells the server renders, so the app and
//! `notmux tui` see exactly the same screen and nothing has to be replayed
//! when a client attaches. A client gets one complete [`Surface`] and then
//! [`SurfacePatch`]es with the rows that changed.
//!
//! These types are the wire format, independent of the emulator behind
//! them: colors stay symbolic (the client maps them to its theme), and
//! cell attributes are our own bits, not alacritty's.

use serde::{Deserialize, Serialize};

/// A cell color, resolved by the client against its theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurfaceColor {
    /// One of the theme's named colors, numbered like alacritty's
    /// `NamedColor`: 0–15 the ANSI colors, then [`named`] for the
    /// foreground, background, cursor and the dim and bright variants.
    Named(u16),
    /// An entry of the 256-color palette.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Named colors beyond the 16 ANSI colors (alacritty's `NamedColor`).
pub mod named {
    pub const FOREGROUND: u16 = 256;
    pub const BACKGROUND: u16 = 257;
    pub const CURSOR: u16 = 258;
    pub const DIM_BLACK: u16 = 259;
    pub const DIM_WHITE: u16 = 266;
    pub const BRIGHT_FOREGROUND: u16 = 267;
    pub const DIM_FOREGROUND: u16 = 268;
}

impl SurfaceColor {
    pub const FOREGROUND: Self = Self::Named(named::FOREGROUND);
    pub const BACKGROUND: Self = Self::Named(named::BACKGROUND);
}

/// Cell attributes.
pub mod flags {
    pub const INVERSE: u16 = 1 << 0;
    pub const BOLD: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const UNDERLINE: u16 = 1 << 3;
    /// The row continues in the next one (set on the row's last cell).
    pub const WRAPLINE: u16 = 1 << 4;
    pub const WIDE_CHAR: u16 = 1 << 5;
    /// The second half of a wide character.
    pub const WIDE_CHAR_SPACER: u16 = 1 << 6;
    pub const DIM: u16 = 1 << 7;
    pub const HIDDEN: u16 = 1 << 8;
    pub const STRIKEOUT: u16 = 1 << 9;
    /// The last column of a row whose wide character moved to the next row.
    pub const LEADING_WIDE_CHAR_SPACER: u16 = 1 << 10;
    pub const DOUBLE_UNDERLINE: u16 = 1 << 11;
    pub const UNDERCURL: u16 = 1 << 12;
    pub const DOTTED_UNDERLINE: u16 = 1 << 13;
    pub const DASHED_UNDERLINE: u16 = 1 << 14;
    /// Inside the terminal's selection.
    pub const SELECTED: u16 = 1 << 15;

    pub const ANY_UNDERLINE: u16 =
        UNDERLINE | DOUBLE_UNDERLINE | UNDERCURL | DOTTED_UNDERLINE | DASHED_UNDERLINE;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceCell {
    /// The character with its combining characters; empty for a blank.
    pub text: String,
    pub fg: SurfaceColor,
    pub bg: SurfaceColor,
    /// Underline color when the program set one.
    pub underline: Option<SurfaceColor>,
    pub flags: u16,
    /// Index into [`Surface::links`] for an OSC 8 hyperlink.
    pub link: Option<u32>,
}

impl Default for SurfaceCell {
    fn default() -> Self {
        Self {
            text: String::new(),
            fg: SurfaceColor::FOREGROUND,
            bg: SurfaceColor::BACKGROUND,
            underline: None,
            flags: 0,
            link: None,
        }
    }
}

impl SurfaceCell {
    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    /// The text to draw: a blank is a space.
    pub fn symbol(&self) -> &str {
        if self.text.is_empty() { " " } else { &self.text }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
}

/// Where the cursor is, relative to the surface. Absent when it is
/// scrolled out of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceCursor {
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
    /// The program asked for a blinking cursor.
    pub blinking: bool,
    /// The program shows it (an input method still follows a hidden one).
    pub visible: bool,
}

/// How the program wants mouse input reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MouseMode {
    #[default]
    Off,
    /// Presses and releases (DECSET 1000).
    Click,
    /// Plus motion with a button held (1002).
    Drag,
    /// Plus every motion (1003).
    Motion,
}

/// Terminal modes a client needs to show and to route input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SurfaceModes {
    pub alt_screen: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub bracketed_paste: bool,
    pub mouse: MouseMode,
    pub sgr_mouse: bool,
    pub focus_events: bool,
    /// Wheel scrolling on the alternate screen sends arrow keys.
    pub alternate_scroll: bool,
}

/// The scroll position, for scrollbars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SurfaceScroll {
    /// Rows scrolled back from the bottom (0: following the output).
    pub offset: u32,
    /// Rows of history above the screen.
    pub history: u32,
}

/// Kitty graphics placed in the terminal. The images themselves are sent
/// once each (`ServerMessage::Image`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SurfaceGraphics {
    /// Absolute line (history included) of the surface's first row; the
    /// placements' lines count the same way.
    pub top: i64,
    pub placements: Vec<crate::kitty_graphics::Placement>,
    /// Ids of the images the terminal keeps; a client drops others.
    pub images: Vec<u32>,
}

/// A complete terminal surface.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Surface {
    pub cols: u16,
    pub rows: u16,
    /// `rows * cols` cells, row by row.
    pub cells: Vec<SurfaceCell>,
    pub cursor: Option<SurfaceCursor>,
    pub modes: SurfaceModes,
    pub title: Option<String>,
    pub scroll: SurfaceScroll,
    /// OSC 8 targets the cells refer to.
    pub links: Vec<String>,
    pub graphics: SurfaceGraphics,
}

/// The cells of one changed row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceRow {
    pub row: u16,
    pub cells: Vec<SurfaceCell>,
}

/// The difference between two surfaces of the same size. Everything but
/// the cells is small and sent whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfacePatch {
    pub rows: Vec<SurfaceRow>,
    pub cursor: Option<SurfaceCursor>,
    pub modes: SurfaceModes,
    pub title: Option<String>,
    pub scroll: SurfaceScroll,
    pub links: Vec<String>,
    pub graphics: SurfaceGraphics,
}

impl Surface {
    /// A blank surface of the given size.
    pub fn blank(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            cells: vec![SurfaceCell::default(); usize::from(cols) * usize::from(rows)],
            ..Self::default()
        }
    }

    pub fn row(&self, row: u16) -> &[SurfaceCell] {
        let cols = usize::from(self.cols);
        let start = usize::from(row) * cols;
        self.cells.get(start..start + cols).unwrap_or(&[])
    }

    pub fn cell(&self, row: u16, col: u16) -> Option<&SurfaceCell> {
        self.row(row).get(usize::from(col))
    }

    /// The link a cell points to.
    pub fn link(&self, cell: &SurfaceCell) -> Option<&str> {
        cell.link
            .and_then(|i| self.links.get(i as usize))
            .map(String::as_str)
    }

    /// A row's text, trailing blanks removed, wide-character spacers
    /// skipped.
    pub fn row_text(&self, row: u16) -> String {
        let mut text: String = self
            .row(row)
            .iter()
            .filter(|c| !c.has(flags::WIDE_CHAR_SPACER | flags::LEADING_WIDE_CHAR_SPACER))
            .map(SurfaceCell::symbol)
            .collect();
        text.truncate(text.trim_end().len());
        text
    }

    /// The patch that turns `self` into `next`; `None` when the sizes
    /// differ (the client needs `next` whole) or nothing changed.
    pub fn diff(&self, next: &Surface) -> Option<SurfacePatch> {
        if self.cols != next.cols || self.rows != next.rows {
            return None;
        }
        let rows: Vec<SurfaceRow> = (0..next.rows)
            .filter(|&r| self.row(r) != next.row(r))
            .map(|r| SurfaceRow {
                row: r,
                cells: next.row(r).to_vec(),
            })
            .collect();
        let unchanged = rows.is_empty()
            && self.cursor == next.cursor
            && self.modes == next.modes
            && self.title == next.title
            && self.scroll == next.scroll
            && self.links == next.links
            && self.graphics == next.graphics;
        if unchanged {
            return None;
        }
        Some(SurfacePatch {
            rows,
            cursor: next.cursor,
            modes: next.modes,
            title: next.title.clone(),
            scroll: next.scroll,
            links: next.links.clone(),
            graphics: next.graphics.clone(),
        })
    }

    /// Apply a patch made against a surface of this size. Rows outside the
    /// surface and rows of the wrong width are ignored.
    pub fn apply(&mut self, patch: SurfacePatch) {
        let cols = usize::from(self.cols);
        for row in patch.rows {
            if row.row >= self.rows || row.cells.len() != cols {
                continue;
            }
            let start = usize::from(row.row) * cols;
            if let Some(target) = self.cells.get_mut(start..start + cols) {
                target.clone_from_slice(&row.cells);
            }
        }
        self.cursor = patch.cursor;
        self.modes = patch.modes;
        self.title = patch.title;
        self.scroll = patch.scroll;
        self.links = patch.links;
        self.graphics = patch.graphics;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(text: &str) -> SurfaceCell {
        SurfaceCell {
            text: text.into(),
            ..SurfaceCell::default()
        }
    }

    fn with_text(cols: u16, rows: &[&str]) -> Surface {
        let mut surface = Surface::blank(cols, rows.len() as u16);
        for (r, line) in rows.iter().enumerate() {
            for (c, ch) in line.chars().enumerate() {
                let i = r * usize::from(cols) + c;
                if let Some(target) = surface.cells.get_mut(i) {
                    *target = cell(&ch.to_string());
                }
            }
        }
        surface
    }

    #[test]
    fn a_patch_carries_only_the_changed_rows_and_rebuilds_the_target() -> Result<(), String> {
        let before = with_text(4, &["ab", "cd", "ef"]);
        let mut after = with_text(4, &["ab", "cX", "ef"]);
        after.cursor = Some(SurfaceCursor {
            col: 2,
            row: 1,
            shape: CursorShape::Beam,
            blinking: false,
            visible: true,
        });
        after.title = Some("vim".into());
        let patch = before.diff(&after).ok_or("the surfaces differ")?;
        assert_eq!(patch.rows.len(), 1);
        assert_eq!(patch.rows.first().map(|r| r.row), Some(1));
        let mut rebuilt = before.clone();
        rebuilt.apply(patch);
        assert_eq!(rebuilt, after);
        Ok(())
    }

    #[test]
    fn equal_surfaces_and_other_sizes_give_no_patch() {
        let surface = with_text(4, &["ab"]);
        assert_eq!(surface.diff(&surface.clone()), None);
        assert_eq!(surface.diff(&with_text(5, &["ab"])), None);
    }

    #[test]
    fn a_patch_with_rows_of_the_wrong_width_leaves_them_alone() {
        let mut surface = with_text(3, &["abc"]);
        surface.apply(SurfacePatch {
            rows: vec![SurfaceRow {
                row: 0,
                cells: vec![cell("x")],
            }],
            cursor: None,
            modes: SurfaceModes::default(),
            title: None,
            scroll: SurfaceScroll::default(),
            links: Vec::new(),
            graphics: SurfaceGraphics::default(),
        });
        assert_eq!(surface.row_text(0), "abc");
    }

    #[test]
    fn row_text_skips_spacers_and_trailing_blanks() {
        let mut surface = Surface::blank(5, 1);
        let wide = SurfaceCell {
            text: "語".into(),
            flags: flags::WIDE_CHAR,
            ..SurfaceCell::default()
        };
        let spacer = SurfaceCell {
            flags: flags::WIDE_CHAR_SPACER,
            ..SurfaceCell::default()
        };
        surface.cells.splice(0..3, [wide, spacer, cell("a")]);
        assert_eq!(surface.row_text(0), "語a");
    }
}
