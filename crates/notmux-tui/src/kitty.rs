//! Kitty graphics (herdr renders them by default): the session server keeps
//! the images programs transmit and where they placed them
//! (`notmux_terminal::kitty_graphics`); this client places the visible ones
//! in the outer terminal after every frame — cropped where scrolled out,
//! under every cell with a background so dialogs, menus and popups cover
//! them, removed when their pane is not shown.

use notmux_terminal::kitty_graphics::{Image, Placement};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// One image placement in the outer terminal.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Shown {
    /// The outer terminal's image id.
    pub image: u32,
    pub placement: u32,
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
    /// Rows cut off at the top (scrolled out).
    pub skip_rows: u16,
}

/// The outer terminal's view: which images were sent, what is placed.
#[derive(Default)]
pub struct Outer {
    /// (pane key, pane image id) → outer image id.
    ids: BTreeMap<(String, u32), u32>,
    sent: std::collections::HashSet<u32>,
    shown: Vec<Shown>,
    next: u32,
}

/// Below every cell with a non-default background.
const Z_UNDER_BACKGROUNDS: i64 = -1_073_741_825;

impl Outer {
    pub fn outer_id(&mut self, pane: &str, image: u32) -> u32 {
        if let Some(id) = self.ids.get(&(pane.to_string(), image)) {
            return *id;
        }
        self.next += 1;
        // Stay clear of ids programs might use directly.
        let id = 0x4e4d_0000 + self.next;
        self.ids.insert((pane.to_string(), image), id);
        id
    }

    /// The escape sequences that turn the current placements into `want`:
    /// send new images, delete what disappeared, place the rest.
    pub fn update(&mut self, want: Vec<(Shown, Option<&Image>)>, cell: (u32, u32)) -> String {
        let mut out = String::new();
        let wanted: Vec<Shown> = want.iter().map(|(s, _)| s.clone()).collect();
        for old in &self.shown {
            if !wanted.iter().any(|w| w.image == old.image && w.placement == old.placement) {
                let _ = write!(out, "\x1b_Ga=d,d=i,i={},p={},q=2\x1b\\", old.image, old.placement);
            }
        }
        for (shown, image) in &want {
            if !self.sent.contains(&shown.image) {
                let Some(image) = image else { continue };
                let format: String = image.format.iter().map(|(k, v)| format!(",{k}={v}")).collect();
                let chunks: Vec<&[u8]> = image.base64.as_bytes().chunks(4096).collect();
                for (n, chunk) in chunks.iter().enumerate() {
                    let more = if n + 1 < chunks.len() { 1 } else { 0 };
                    let chunk = String::from_utf8_lossy(chunk);
                    if n == 0 {
                        let _ = write!(out, "\x1b_Ga=t,q=2,i={}{format},m={more};{chunk}\x1b\\", shown.image);
                    } else {
                        let _ = write!(out, "\x1b_Gm={more};{chunk}\x1b\\");
                    }
                }
                self.sent.insert(shown.image);
            }
            if self.shown.contains(shown) {
                continue;
            }
            let crop = if shown.skip_rows > 0 {
                format!(",y={}", u32::from(shown.skip_rows) * cell.1)
            } else {
                String::new()
            };
            let _ = write!(
                out,
                "\x1b[{};{}H\x1b_Ga=p,q=2,i={},p={},c={},r={},C=1,z={Z_UNDER_BACKGROUNDS}{crop}\x1b\\",
                shown.y + 1,
                shown.x + 1,
                shown.image,
                shown.placement,
                shown.cols,
                shown.rows,
            );
        }
        self.shown = wanted;
        if out.is_empty() {
            out
        } else {
            // Keep the cursor where the frame left it.
            format!("\x1b7{out}\x1b8")
        }
    }

    /// Remove everything this client placed (on exit).
    pub fn clear(&mut self) -> String {
        let mut out = String::new();
        for id in &self.sent {
            let _ = write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
        }
        self.sent.clear();
        self.shown.clear();
        out
    }
}

/// The placements of a pane visible in `content` (a pane area of `rows`
/// rows whose top shows absolute line `top`), cropped at the edges.
pub fn visible(placements: &[Placement], top: i64, content: ratatui::layout::Rect) -> Vec<(usize, u16, u16, u16, u16, u16)> {
    let mut out = Vec::new();
    for (index, p) in placements.iter().enumerate() {
        let first = p.line - top;
        let last = first + i64::from(p.rows);
        if last <= 0 || first >= i64::from(content.height) || p.col >= content.width {
            continue;
        }
        let skip = u16::try_from((-first).max(0)).unwrap_or(0);
        let y = u16::try_from(first.max(0)).unwrap_or(0);
        let rows = (p.rows - skip).min(content.height - y);
        let cols = p.cols.min(content.width - p.col);
        out.push((index, content.x + p.col, content.y + y, cols, rows, skip));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_crops_scrolled_out_rows() {
        let p = vec![Placement { image: 1, id: 1, line: 10, col: 2, cols: 5, rows: 4 }];
        let area = ratatui::layout::Rect::new(30, 5, 20, 10);
        // Top shows line 12: two rows scrolled out.
        assert_eq!(visible(&p, 12, area), vec![(0, 32, 5, 5, 2, 2)]);
        assert!(visible(&p, 20, area).is_empty());
    }

    #[test]
    fn outer_updates_send_once_place_and_delete() {
        let mut outer = Outer::default();
        let image = Image { format: vec![("f".into(), "100".into())], base64: "QUJD".into(), pixels: None };
        let shown = Shown { image: 5, placement: 1, x: 3, y: 4, cols: 2, rows: 2, skip_rows: 0 };
        let first = outer.update(vec![(shown.clone(), Some(&image))], (8, 16));
        assert!(first.contains("a=t,q=2,i=5,f=100,m=0;QUJD"));
        assert!(first.contains("\x1b[5;4H\x1b_Ga=p,q=2,i=5,p=1"));
        assert_eq!(outer.update(vec![(shown, Some(&image))], (8, 16)), "");
        let gone = outer.update(Vec::new(), (8, 16));
        assert!(gone.contains("a=d,d=i,i=5,p=1"));
    }
}
