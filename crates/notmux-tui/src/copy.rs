//! Keyboard copy mode (herdr's `prefix+[`): move over the screen and its
//! history with vi keys, search, select, copy. The program keeps running;
//! output stays live.

use crate::layout::PaneRef;
use crate::textfield::TextField;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Side};
use notmux_terminal::terminal::Terminal;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The screen and its history as text. `top` is the buffer line of
/// `lines[0]` (history lines are negative).
pub struct Snapshot {
    pub lines: Vec<Vec<char>>,
    pub top: i32,
    pub screen: usize,
}

impl Snapshot {
    pub fn of(term: &Terminal) -> Self {
        term.with_content(|t| {
            let grid = t.grid();
            let history = i32::try_from(grid.history_size()).unwrap_or(0);
            let screen = grid.screen_lines();
            let cols = grid.columns();
            let bottom = i32::try_from(screen).unwrap_or(0);
            let lines = (-history..bottom)
                .map(|l| {
                    let row = &grid[Line(l)];
                    (0..cols).map(|c| row[Column(c)].c).collect()
                })
                .collect();
            Snapshot {
                lines,
                top: -history,
                screen,
            }
        })
    }

    fn index(&self, line: i32) -> Option<usize> {
        usize::try_from(line - self.top).ok().filter(|i| *i < self.lines.len())
    }

    fn line(&self, line: i32) -> &[char] {
        self.index(line).map(|i| self.lines[i].as_slice()).unwrap_or(&[])
    }

    fn bottom(&self) -> i32 {
        self.top + i32::try_from(self.lines.len()).unwrap_or(0) - 1
    }

    /// The text of a line without trailing blanks.
    fn text(&self, line: i32) -> String {
        let s: String = self.line(line).iter().collect();
        s.trim_end().to_string()
    }
}

/// The whole history and screen as plain text.
pub fn all_text(term: &Terminal) -> String {
    let snap = Snapshot::of(term);
    let mut lines: Vec<String> = (snap.top..=snap.bottom()).map(|l| snap.text(l)).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Blank,
    Word,
    Punct,
}

fn class(c: char, big: bool) -> Class {
    if c.is_whitespace() || c == '\0' {
        Class::Blank
    } else if big || c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

/// What a key did.
pub enum Outcome {
    Stay,
    Exit,
    Copy(String),
}

pub struct CopyState {
    pub pane: PaneRef,
    /// Cursor: buffer line and column.
    pub line: i32,
    pub col: usize,
    /// Selection anchor and whether it selects whole lines.
    anchor: Option<(i32, usize, bool)>,
    /// A search being typed: the field and its direction.
    pub search: Option<(TextField, bool)>,
    last_search: Option<(String, bool)>,
}

impl CopyState {
    pub fn new(pane: PaneRef, term: &Terminal) -> Self {
        let (line, col) = term.with_content(|t| {
            let point = t.grid().cursor.point;
            (point.line.0, point.column.0)
        });
        Self {
            pane,
            line,
            col,
            anchor: None,
            search: None,
            last_search: None,
        }
    }

    /// The cursor's row on screen, when visible.
    pub fn visual_cursor(&self, term: &Terminal) -> Option<(u16, u16)> {
        let (offset, screen) = term.with_content(|t| (t.grid().display_offset(), t.grid().screen_lines()));
        let row = self.line + i32::try_from(offset).ok()?;
        let row = usize::try_from(row).ok().filter(|r| *r < screen)?;
        Some((u16::try_from(self.col).ok()?, u16::try_from(row).ok()?))
    }

    pub fn selecting(&self) -> bool {
        self.anchor.is_some()
    }

    /// A finished search is active (esc clears it first).
    pub fn searched(&self) -> bool {
        self.last_search.is_some()
    }

    pub fn handle(&mut self, key: &KeyEvent, term: &Terminal) -> Outcome {
        let snap = Snapshot::of(term);
        if let Some((mut field, forward)) = self.search.take() {
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let query = field.text();
                    if !query.is_empty() {
                        self.last_search = Some((query.clone(), forward));
                        self.find(&snap, &query, forward);
                    }
                }
                _ => {
                    field.handle(key);
                    self.search = Some((field, forward));
                }
            }
            self.sync(term, &snap);
            return Outcome::Stay;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = snap.screen.max(1) as i32;
        match key.code {
            KeyCode::Char('q') => return Outcome::Exit,
            KeyCode::Esc => {
                if self.anchor.take().is_some() {
                    term.clear_selection();
                } else if self.last_search.take().is_none() {
                    return Outcome::Exit;
                }
            }
            KeyCode::Char('y') | KeyCode::Enter => {
                return match term.get_selected_text().filter(|t| !t.is_empty()) {
                    Some(text) => Outcome::Copy(text),
                    None => Outcome::Exit,
                };
            }
            KeyCode::Char('v') | KeyCode::Char(' ') if !ctrl => {
                self.anchor = match self.anchor {
                    Some(_) => None,
                    None => Some((self.line, self.col, false)),
                };
                if self.anchor.is_none() {
                    term.clear_selection();
                }
            }
            KeyCode::Char('V') => {
                self.anchor = match self.anchor {
                    Some((_, _, true)) => None,
                    _ => Some((self.line, self.col, true)),
                };
                if self.anchor.is_none() {
                    term.clear_selection();
                }
            }
            KeyCode::Char('u') if ctrl => self.line -= page / 2,
            KeyCode::Char('d') if ctrl => self.line += page / 2,
            KeyCode::Char('b') if ctrl => self.line -= page,
            KeyCode::Char('f') if ctrl => self.line += page,
            KeyCode::PageUp => self.line -= page,
            KeyCode::PageDown => self.line += page,
            KeyCode::Char('h') | KeyCode::Left => self.col = self.col.saturating_sub(1),
            KeyCode::Char('l') | KeyCode::Right => self.col += 1,
            KeyCode::Char('j') | KeyCode::Down => self.line += 1,
            KeyCode::Char('k') | KeyCode::Up => self.line -= 1,
            KeyCode::Char('0') | KeyCode::Home => self.col = 0,
            KeyCode::Char('$') | KeyCode::End => {
                self.col = snap.text(self.line).chars().count().saturating_sub(1)
            }
            KeyCode::Char('^') => {
                self.col = snap.line(self.line).iter().position(|c| !c.is_whitespace() && *c != '\0').unwrap_or(0)
            }
            KeyCode::Char('g') => {
                self.line = snap.top;
                self.col = 0;
            }
            KeyCode::Char('G') => {
                self.line = snap.bottom();
                self.col = 0;
            }
            KeyCode::Char('w') => self.word_forward(&snap, false),
            KeyCode::Char('W') => self.word_forward(&snap, true),
            KeyCode::Char('b') => self.word_backward(&snap, false),
            KeyCode::Char('B') => self.word_backward(&snap, true),
            KeyCode::Char('e') => self.word_end(&snap, false),
            KeyCode::Char('E') => self.word_end(&snap, true),
            KeyCode::Char('{') => self.paragraph(&snap, false),
            KeyCode::Char('}') => self.paragraph(&snap, true),
            KeyCode::Char('/') => self.search = Some((TextField::default(), true)),
            KeyCode::Char('?') => self.search = Some((TextField::default(), false)),
            KeyCode::Char('n') | KeyCode::Char('N') => {
                if let Some((query, forward)) = self.last_search.clone() {
                    let forward = if key.code == KeyCode::Char('n') { forward } else { !forward };
                    self.find(&snap, &query, forward);
                }
            }
            _ => {}
        }
        self.sync(term, &snap);
        Outcome::Stay
    }

    /// Clamp the cursor, scroll it into view, redraw the selection.
    fn sync(&mut self, term: &Terminal, snap: &Snapshot) {
        self.line = self.line.clamp(snap.top, snap.bottom());
        let width = snap.line(self.line).len();
        self.col = self.col.min(width.saturating_sub(1));
        let screen = i32::try_from(snap.screen).unwrap_or(1);
        let mut offset = i32::try_from(term.display_offset()).unwrap_or(0);
        // Visible buffer lines: -offset ..= -offset + screen - 1.
        if self.line < -offset {
            offset = -self.line;
        } else if self.line > -offset + screen - 1 {
            offset = (screen - 1 - self.line).max(0);
        }
        term.scroll_to(usize::try_from(offset).unwrap_or(0));
        if let Some((line, col, whole)) = self.anchor {
            let visual = |l: i32| l + offset;
            term.clear_selection();
            if whole {
                term.start_line_selection(0, visual(line));
            } else {
                term.start_selection(col, visual(line), Side::Left);
            }
            term.update_selection(self.col, visual(self.line), Side::Right);
        }
    }

    fn char_at(snap: &Snapshot, line: i32, col: usize) -> char {
        snap.line(line).get(col).copied().unwrap_or(' ')
    }

    /// Step one cell forward across lines; `false` at the end.
    fn next(snap: &Snapshot, line: &mut i32, col: &mut usize) -> bool {
        if *col + 1 < snap.line(*line).len() {
            *col += 1;
            true
        } else if *line < snap.bottom() {
            *line += 1;
            *col = 0;
            true
        } else {
            false
        }
    }

    fn prev(snap: &Snapshot, line: &mut i32, col: &mut usize) -> bool {
        if *col > 0 {
            *col -= 1;
            true
        } else if *line > snap.top {
            *line -= 1;
            *col = snap.line(*line).len().saturating_sub(1);
            true
        } else {
            false
        }
    }

    fn word_forward(&mut self, snap: &Snapshot, big: bool) {
        let (mut line, mut col) = (self.line, self.col);
        let start = class(Self::char_at(snap, line, col), big);
        // Leave the current word, then skip blanks.
        while class(Self::char_at(snap, line, col), big) == start && start != Class::Blank {
            let before = line;
            if !Self::next(snap, &mut line, &mut col) || line != before {
                break;
            }
        }
        while class(Self::char_at(snap, line, col), big) == Class::Blank {
            if !Self::next(snap, &mut line, &mut col) {
                break;
            }
        }
        self.line = line;
        self.col = col;
    }

    fn word_backward(&mut self, snap: &Snapshot, big: bool) {
        let (mut line, mut col) = (self.line, self.col);
        if !Self::prev(snap, &mut line, &mut col) {
            return;
        }
        while class(Self::char_at(snap, line, col), big) == Class::Blank {
            if !Self::prev(snap, &mut line, &mut col) {
                break;
            }
        }
        let word = class(Self::char_at(snap, line, col), big);
        loop {
            let (mut l, mut c) = (line, col);
            if !Self::prev(snap, &mut l, &mut c) || l != line || class(Self::char_at(snap, l, c), big) != word {
                break;
            }
            line = l;
            col = c;
        }
        self.line = line;
        self.col = col;
    }

    fn word_end(&mut self, snap: &Snapshot, big: bool) {
        let (mut line, mut col) = (self.line, self.col);
        if !Self::next(snap, &mut line, &mut col) {
            return;
        }
        while class(Self::char_at(snap, line, col), big) == Class::Blank {
            if !Self::next(snap, &mut line, &mut col) {
                break;
            }
        }
        let word = class(Self::char_at(snap, line, col), big);
        loop {
            let (mut l, mut c) = (line, col);
            if !Self::next(snap, &mut l, &mut c) || l != line || class(Self::char_at(snap, l, c), big) != word {
                break;
            }
            line = l;
            col = c;
        }
        self.line = line;
        self.col = col;
    }

    /// To the previous / next blank line.
    fn paragraph(&mut self, snap: &Snapshot, forward: bool) {
        let step = if forward { 1 } else { -1 };
        let mut line = self.line + step;
        while line >= snap.top && line <= snap.bottom() {
            if snap.text(line).is_empty() {
                break;
            }
            line += step;
        }
        self.line = line.clamp(snap.top, snap.bottom());
        self.col = 0;
    }

    /// Literal search, case-insensitive unless the query has upper case;
    /// wraps around.
    fn find(&mut self, snap: &Snapshot, query: &str, forward: bool) {
        let smart = query.chars().any(char::is_uppercase);
        let fold = |s: &str| if smart { s.to_string() } else { s.to_lowercase() };
        let needle = fold(query);
        let total = snap.lines.len();
        let Some(start) = snap.index(self.line) else {
            return;
        };
        for step in 0..=total {
            let i = if forward {
                (start + step) % total
            } else {
                (start + total - (step % total)) % total
            };
            let line = snap.top + i32::try_from(i).unwrap_or(0);
            let text: String = snap.line(line).iter().collect();
            let hay = fold(&text);
            // Char positions of the matches.
            let positions: Vec<usize> = hay
                .match_indices(&needle)
                .map(|(byte, _)| hay[..byte].chars().count())
                .collect();
            let pick = if step == 0 {
                if forward {
                    positions.into_iter().find(|p| *p > self.col)
                } else {
                    positions.into_iter().rev().find(|p| *p < self.col)
                }
            } else if forward {
                positions.into_iter().next()
            } else {
                positions.into_iter().next_back()
            };
            if let Some(col) = pick {
                self.line = line;
                self.col = col;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(lines: &[&str]) -> Snapshot {
        let width = lines.iter().map(|l| l.len()).max().unwrap_or(0).max(1);
        Snapshot {
            lines: lines
                .iter()
                .map(|l| format!("{l:width$}").chars().collect())
                .collect(),
            top: -1,
            screen: lines.len() - 1,
        }
    }

    fn state() -> CopyState {
        CopyState {
            pane: PaneRef {
                host: "local".into(),
                id: "t".into(),
            },
            line: -1,
            col: 0,
            anchor: None,
            search: None,
            last_search: None,
        }
    }

    #[test]
    fn words_move_like_vi() {
        let s = snap(&["foo.bar baz", "qux"]);
        let mut c = state();
        c.word_forward(&s, false);
        assert_eq!((c.line, c.col), (-1, 3));
        c.word_forward(&s, false);
        assert_eq!((c.line, c.col), (-1, 4));
        c.word_forward(&s, true);
        assert_eq!((c.line, c.col), (-1, 8));
        c.word_end(&s, false);
        assert_eq!((c.line, c.col), (-1, 10));
        c.word_forward(&s, false);
        assert_eq!((c.line, c.col), (0, 0));
        c.word_backward(&s, false);
        assert_eq!((c.line, c.col), (-1, 8));
        c.word_backward(&s, true);
        assert_eq!((c.line, c.col), (-1, 0));
    }

    #[test]
    fn search_is_smart_case_and_wraps() {
        let s = snap(&["Alpha beta", "gamma ALPHA"]);
        let mut c = state();
        c.find(&s, "alpha", true);
        assert_eq!((c.line, c.col), (0, 6));
        c.find(&s, "alpha", true);
        assert_eq!((c.line, c.col), (-1, 0));
        c.find(&s, "ALPHA", true);
        assert_eq!((c.line, c.col), (0, 6));
        c.find(&s, "beta", false);
        assert_eq!((c.line, c.col), (-1, 6));
    }

    #[test]
    fn paragraphs_stop_at_blank_lines() {
        let s = snap(&["a", "b", "", "c"]);
        let mut c = state();
        c.paragraph(&s, true);
        assert_eq!(c.line, 1);
        c.paragraph(&s, true);
        assert_eq!(c.line, 2);
        c.paragraph(&s, false);
        assert_eq!(c.line, 1);
    }
}
