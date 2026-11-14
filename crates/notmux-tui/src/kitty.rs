//! Kitty graphics (herdr renders them by default): programs in a pane emit
//! the Kitty graphics protocol (`ESC _ G … ESC \`); the emulator ignores it,
//! so the client takes those commands out of the output, anchors each
//! displayed image at the cursor cell where it appeared, moves the cursor
//! past it as Kitty does, and after every frame places the visible images
//! in the outer terminal — cropped where scrolled out, under every cell
//! with a background so dialogs, menus and popups cover them, removed
//! when their pane is not shown.
//!
//! Supported: direct transmission (`t=d`, also chunked with `m=1`), files
//! (`t=f`) from this machine, `a=t|T|p|d`, sizes in cells (`c`, `r`) or from
//! the image's pixel size. Not supported: Unicode placeholders, animation,
//! shared memory.

use base64::Engine;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

/// Part of a pane's output.
#[derive(Debug, PartialEq)]
pub enum Piece {
    Bytes(Vec<u8>),
    /// A complete graphics command: control keys and the payload.
    Command(Vec<(String, String)>, Vec<u8>),
}

/// Splits graphics commands out of an output stream; keeps state across
/// chunks, as a command can be split anywhere.
#[derive(Default)]
pub struct Splitter {
    /// Inside `ESC _ G`: what came so far.
    inside: Option<Vec<u8>>,
    /// A trailing `ESC` or `ESC _` of the last chunk.
    held: Vec<u8>,
}

impl Splitter {
    pub fn split(&mut self, input: &[u8]) -> Vec<Piece> {
        let mut data = std::mem::take(&mut self.held);
        data.extend_from_slice(input);
        let mut pieces = Vec::new();
        let mut plain = Vec::new();
        let mut i = 0;
        while i < data.len() {
            if let Some(buffer) = &mut self.inside {
                // Look for the terminator ESC \ (or BEL).
                match data[i..].iter().position(|b| *b == 0x1b || *b == 0x07) {
                    Some(at) => {
                        buffer.extend_from_slice(&data[i..i + at]);
                        let end = i + at;
                        if data[end] == 0x07 {
                            i = end + 1;
                        } else if end + 1 < data.len() {
                            i = end + if data[end + 1] == b'\\' { 2 } else { 1 };
                        } else {
                            self.held = vec![0x1b];
                            i = data.len();
                            continue;
                        }
                        let raw = self.inside.take().unwrap_or_default();
                        pieces.push(parse_command(&raw));
                    }
                    None => {
                        buffer.extend_from_slice(&data[i..]);
                        i = data.len();
                    }
                }
                continue;
            }
            if data[i] == 0x1b {
                match (data.get(i + 1), data.get(i + 2)) {
                    (Some(b'_'), Some(b'G')) => {
                        if !plain.is_empty() {
                            pieces.push(Piece::Bytes(std::mem::take(&mut plain)));
                        }
                        self.inside = Some(Vec::new());
                        i += 3;
                        continue;
                    }
                    (None, _) | (Some(b'_'), None) => {
                        self.held = data[i..].to_vec();
                        break;
                    }
                    _ => {}
                }
            }
            plain.push(data[i]);
            i += 1;
        }
        if !plain.is_empty() {
            pieces.push(Piece::Bytes(plain));
        }
        pieces
    }
}

fn parse_command(raw: &[u8]) -> Piece {
    let (control, payload) = match raw.iter().position(|b| *b == b';') {
        Some(at) => (&raw[..at], raw[at + 1..].to_vec()),
        None => (raw, Vec::new()),
    };
    let keys = String::from_utf8_lossy(control)
        .split(',')
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    Piece::Command(keys, payload)
}

fn get<'a>(keys: &'a [(String, String)], key: &str) -> Option<&'a str> {
    keys.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn number(keys: &[(String, String)], key: &str) -> Option<u32> {
    get(keys, key).and_then(|v| v.parse().ok())
}

/// A transmitted image, ready to send on: format keys and base64 data.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub format: Vec<(String, String)>,
    pub base64: String,
    /// Pixel size when known (raw formats carry it; PNG: from the header).
    pub pixels: Option<(u32, u32)>,
}

/// An image shown in a pane: anchored at an absolute grid line (history
/// included) and column, `cols` × `rows` cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub image: u32,
    pub id: u32,
    pub line: i64,
    pub col: u16,
    pub cols: u16,
    pub rows: u16,
}

/// Graphics state of one pane.
#[derive(Default)]
pub struct PaneGraphics {
    pub splitter: Splitter,
    pub images: HashMap<u32, Image>,
    pub placements: Vec<Placement>,
    /// A chunked transmission in progress: keys of the first chunk and data.
    chunk: Option<(Vec<(String, String)>, String)>,
    next_placement: u32,
}

/// The width and height of a PNG from its header.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 24 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    Some((w, h))
}

/// What a command means for the pane's emulator: cursor movement after a
/// displayed image (Kitty moves the cursor past it unless `C=1`).
pub struct Effect {
    pub advance: Option<(u16, u16)>,
}

impl PaneGraphics {
    /// Apply a command issued with the cursor at `cursor` (absolute line,
    /// column). `cell` is the outer terminal's cell size in pixels;
    /// `local` allows reading `t=f` files.
    pub fn apply(
        &mut self,
        keys: Vec<(String, String)>,
        payload: Vec<u8>,
        cursor: (i64, u16),
        cell: (u32, u32),
        local: bool,
    ) -> Effect {
        let mut effect = Effect { advance: None };
        // Continuation chunks carry only `m` (and maybe `q`).
        if let Some((first, mut data)) = self.chunk.take() {
            data.push_str(&String::from_utf8_lossy(&payload));
            if get(&keys, "m") == Some("1") {
                self.chunk = Some((first, data));
                return effect;
            }
            return self.complete(first, data.into_bytes(), cursor, cell, local);
        }
        if get(&keys, "m") == Some("1") {
            self.chunk = Some((keys, String::from_utf8_lossy(&payload).into_owned()));
            return effect;
        }
        effect = self.complete(keys, payload, cursor, cell, local);
        effect
    }

    fn complete(
        &mut self,
        keys: Vec<(String, String)>,
        payload: Vec<u8>,
        cursor: (i64, u16),
        cell: (u32, u32),
        local: bool,
    ) -> Effect {
        let none = Effect { advance: None };
        let action = get(&keys, "a").unwrap_or("t");
        match action {
            "t" | "T" => {
                let Some(image) = self.transmit(&keys, payload, local) else {
                    return none;
                };
                let id = number(&keys, "i").unwrap_or_else(|| self.images.len() as u32 + 1_000_000);
                self.images.insert(id, image);
                if action == "T" {
                    return self.place(id, &keys, cursor, cell);
                }
                none
            }
            "p" => match number(&keys, "i") {
                Some(id) if self.images.contains_key(&id) => self.place(id, &keys, cursor, cell),
                _ => none,
            },
            "d" => {
                match get(&keys, "d").unwrap_or("a") {
                    "a" | "A" => self.placements.clear(),
                    "i" | "I" => {
                        if let Some(id) = number(&keys, "i") {
                            match number(&keys, "p") {
                                Some(p) => self.placements.retain(|pl| !(pl.image == id && pl.id == p)),
                                None => self.placements.retain(|pl| pl.image != id),
                            }
                            if get(&keys, "d") == Some("I") {
                                self.images.remove(&id);
                            }
                        }
                    }
                    _ => {}
                }
                none
            }
            _ => none,
        }
    }

    fn transmit(&self, keys: &[(String, String)], payload: Vec<u8>, local: bool) -> Option<Image> {
        let medium = get(keys, "t").unwrap_or("d");
        let base64 = match medium {
            "d" => String::from_utf8_lossy(&payload).into_owned(),
            "f" if local => {
                let path = base64::engine::general_purpose::STANDARD.decode(&payload).ok()?;
                let path = String::from_utf8(path).ok()?;
                let data = std::fs::read(path).ok()?;
                base64::engine::general_purpose::STANDARD.encode(data)
            }
            _ => return None,
        };
        let format: Vec<(String, String)> = keys
            .iter()
            .filter(|(k, _)| matches!(k.as_str(), "f" | "s" | "v" | "o"))
            .cloned()
            .collect();
        let pixels = match (number(keys, "s"), number(keys, "v")) {
            (Some(w), Some(h)) => Some((w, h)),
            _ if get(keys, "o").is_none() => base64::engine::general_purpose::STANDARD
                .decode(base64.as_bytes())
                .ok()
                .and_then(|data| png_size(&data)),
            _ => None,
        };
        Some(Image { format, base64, pixels })
    }

    fn place(&mut self, image: u32, keys: &[(String, String)], cursor: (i64, u16), cell: (u32, u32)) -> Effect {
        let pixels = self.images.get(&image).and_then(|i| i.pixels);
        let (cw, ch) = (cell.0.max(1), cell.1.max(1));
        let cols = number(keys, "c")
            .or_else(|| pixels.map(|(w, _)| w.div_ceil(cw)))
            .unwrap_or(1)
            .clamp(1, 1000) as u16;
        let rows = number(keys, "r")
            .or_else(|| pixels.map(|(_, h)| h.div_ceil(ch)))
            .unwrap_or(1)
            .clamp(1, 1000) as u16;
        let id = number(keys, "p").unwrap_or_else(|| {
            self.next_placement += 1;
            self.next_placement
        });
        self.placements.retain(|p| !(p.image == image && p.id == id));
        self.placements.push(Placement {
            image,
            id,
            line: cursor.0,
            col: cursor.1,
            cols,
            rows,
        });
        let moves = get(keys, "C") != Some("1");
        Effect {
            advance: moves.then_some((cols, rows)),
        }
    }
}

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

    fn keys(pieces: &[Piece]) -> Vec<Vec<(String, String)>> {
        pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Command(k, _) => Some(k.clone()),
                Piece::Bytes(_) => None,
            })
            .collect()
    }

    #[test]
    fn commands_are_split_out_across_chunks() {
        let mut s = Splitter::default();
        let a = s.split(b"hello \x1b_Ga=T,f=100,i=7;QUJD");
        let b = s.split(b"\x1b");
        let c = s.split(b"\\ world\x1b[1m");
        assert_eq!(a, vec![Piece::Bytes(b"hello ".to_vec())]);
        assert!(b.is_empty());
        assert_eq!(keys(&c).len(), 1);
        assert_eq!(c.last(), Some(&Piece::Bytes(b" world\x1b[1m".to_vec())));
        assert!(matches!(
            &c[0],
            Piece::Command(k, payload) if get(k, "i") == Some("7") && payload == b"QUJD"
        ));
    }

    #[test]
    fn displayed_images_are_anchored_sized_and_advance_the_cursor() {
        let mut g = PaneGraphics::default();
        let raw = base64::engine::general_purpose::STANDARD.encode([0u8; 16]);
        let e = g.apply(
            vec![("a".into(), "T".into()), ("f".into(), "32".into()), ("s".into(), "20".into()), ("v".into(), "40".into()), ("i".into(), "3".into())],
            raw.into_bytes(),
            (105, 4),
            (10, 20),
            false,
        );
        assert_eq!(e.advance, Some((2, 2)));
        assert_eq!(g.placements.len(), 1);
        assert_eq!(g.placements[0].line, 105);
        // Delete by id.
        g.apply(vec![("a".into(), "d".into()), ("d".into(), "i".into()), ("i".into(), "3".into())], vec![], (0, 0), (10, 20), false);
        assert!(g.placements.is_empty());
    }

    #[test]
    fn chunked_transmissions_join() {
        let mut g = PaneGraphics::default();
        g.apply(vec![("a".into(), "t".into()), ("i".into(), "1".into()), ("f".into(), "100".into()), ("m".into(), "1".into())], b"AAA".to_vec(), (0, 0), (8, 16), false);
        g.apply(vec![("m".into(), "0".into())], b"BBB".to_vec(), (0, 0), (8, 16), false);
        assert_eq!(g.images.get(&1).map(|i| i.base64.as_str()), Some("AAABBB"));
    }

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
