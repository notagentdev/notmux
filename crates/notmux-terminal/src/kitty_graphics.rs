//! Kitty graphics in a terminal (herdr renders them by default): programs
//! emit the Kitty graphics protocol (`ESC _ G … ESC \`), which the emulator
//! ignores. The session server takes those commands out of the output,
//! keeps the transmitted images, anchors each displayed one at the cursor
//! cell where it appeared and moves the cursor past it as Kitty does. Its
//! clients get the images and placements with the terminal's surface and
//! draw them (`notmux tui` in its own terminal).
//!
//! Supported: direct transmission (`t=d`, also chunked with `m=1`), files
//! (`t=f`) on the server's machine, `a=t|T|p|d`, sizes in cells (`c`, `r`)
//! or from the image's pixel size. Not supported: Unicode placeholders,
//! animation, shared memory.

use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Part of a terminal's output.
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub format: Vec<(String, String)>,
    pub base64: String,
    /// Pixel size when known (raw formats carry it; PNG: from the header).
    pub pixels: Option<(u32, u32)>,
}

/// An image shown in a terminal: anchored at an absolute grid line
/// (history included) and column, `cols` × `rows` cells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub image: u32,
    pub id: u32,
    pub line: i64,
    pub col: u16,
    pub cols: u16,
    pub rows: u16,
}

/// Graphics state of one terminal.
#[derive(Default)]
pub struct Graphics {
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

/// What a command did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effect {
    /// Cursor movement after a displayed image (Kitty moves the cursor past
    /// it unless `C=1`): columns and rows.
    pub advance: Option<(u16, u16)>,
    /// An image was transmitted under this id.
    pub transmitted: Option<u32>,
    /// Placements or images changed.
    pub changed: bool,
}

impl Graphics {
    /// Apply a command issued with the cursor at `cursor` (absolute line,
    /// column). `cell` is the cell size in pixels, for images sized by
    /// their pixels; `local` allows reading `t=f` files.
    pub fn apply(
        &mut self,
        keys: Vec<(String, String)>,
        payload: Vec<u8>,
        cursor: (i64, u16),
        cell: (u32, u32),
        local: bool,
    ) -> Effect {
        // Continuation chunks carry only `m` (and maybe `q`).
        if let Some((first, mut data)) = self.chunk.take() {
            data.push_str(&String::from_utf8_lossy(&payload));
            if get(&keys, "m") == Some("1") {
                self.chunk = Some((first, data));
                return Effect::default();
            }
            return self.complete(first, data.into_bytes(), cursor, cell, local);
        }
        if get(&keys, "m") == Some("1") {
            self.chunk = Some((keys, String::from_utf8_lossy(&payload).into_owned()));
            return Effect::default();
        }
        self.complete(keys, payload, cursor, cell, local)
    }

    fn complete(
        &mut self,
        keys: Vec<(String, String)>,
        payload: Vec<u8>,
        cursor: (i64, u16),
        cell: (u32, u32),
        local: bool,
    ) -> Effect {
        let action = get(&keys, "a").unwrap_or("t");
        match action {
            "t" | "T" => {
                let Some(image) = self.transmit(&keys, payload, local) else {
                    return Effect::default();
                };
                let id = number(&keys, "i").unwrap_or_else(|| self.images.len() as u32 + 1_000_000);
                self.images.insert(id, image);
                let mut effect = if action == "T" {
                    self.place(id, &keys, cursor, cell)
                } else {
                    Effect::default()
                };
                effect.transmitted = Some(id);
                effect.changed = true;
                effect
            }
            "p" => match number(&keys, "i") {
                Some(id) if self.images.contains_key(&id) => self.place(id, &keys, cursor, cell),
                _ => Effect::default(),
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
                Effect {
                    changed: true,
                    ..Effect::default()
                }
            }
            _ => Effect::default(),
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
            transmitted: None,
            changed: true,
        }
    }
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
            c.first(),
            Some(Piece::Command(k, payload)) if get(k, "i") == Some("7") && payload == b"QUJD"
        ));
    }

    #[test]
    fn displayed_images_are_anchored_sized_and_advance_the_cursor() {
        let mut g = Graphics::default();
        let raw = base64::engine::general_purpose::STANDARD.encode([0u8; 16]);
        let e = g.apply(
            vec![
                ("a".into(), "T".into()),
                ("f".into(), "32".into()),
                ("s".into(), "20".into()),
                ("v".into(), "40".into()),
                ("i".into(), "3".into()),
            ],
            raw.into_bytes(),
            (105, 4),
            (10, 20),
            false,
        );
        assert_eq!(e.advance, Some((2, 2)));
        assert_eq!(e.transmitted, Some(3));
        assert_eq!(g.placements.len(), 1);
        assert_eq!(g.placements.first().map(|p| p.line), Some(105));
        // Delete by id.
        g.apply(
            vec![("a".into(), "d".into()), ("d".into(), "i".into()), ("i".into(), "3".into())],
            vec![],
            (0, 0),
            (10, 20),
            false,
        );
        assert!(g.placements.is_empty());
    }

    #[test]
    fn chunked_transmissions_join() {
        let mut g = Graphics::default();
        g.apply(
            vec![
                ("a".into(), "t".into()),
                ("i".into(), "1".into()),
                ("f".into(), "100".into()),
                ("m".into(), "1".into()),
            ],
            b"AAA".to_vec(),
            (0, 0),
            (8, 16),
            false,
        );
        g.apply(vec![("m".into(), "0".into())], b"BBB".to_vec(), (0, 0), (8, 16), false);
        assert_eq!(g.images.get(&1).map(|i| i.base64.as_str()), Some("AAABBB"));
    }
}
