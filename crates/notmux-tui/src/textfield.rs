//! A text field with herdr's editing keys (Emacs style): naming dialogs,
//! filters and searches on one line, and the Git panel's commit message on
//! several (notherdr's multiline `TextEditor`: Enter breaks the line, Up and
//! Down move between lines, Home and End stay on the line).

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextField {
    chars: Vec<char>,
    /// Cursor position, in characters.
    cursor: usize,
    /// The last cut text, for Ctrl+Y (stays within this field).
    cut: String,
    /// Line breaks are part of the text.
    multiline: bool,
}

/// What a key did to the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Changed,
    Moved,
    /// Not an editing key (Enter, Esc, …): the caller decides.
    Ignored,
}

impl TextField {
    pub fn with_text(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        Self {
            cursor: chars.len(),
            chars,
            cut: String::new(),
            multiline: false,
        }
    }

    /// An empty field that keeps line breaks.
    pub fn multiline() -> Self {
        Self {
            multiline: true,
            ..Self::default()
        }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    #[cfg(test)]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
    }

    pub fn insert_str(&mut self, text: &str) {
        let multiline = self.multiline;
        // A pasted CRLF is one break; a single-line field drops breaks.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        for c in text.chars().filter(|c| !c.is_control() || (multiline && *c == '\n')) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    /// The start of the cursor's line.
    fn line_start(&self, at: usize) -> usize {
        self.chars[..at].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1)
    }

    /// The end of the line at `at` (its break, or the text's end).
    fn line_end(&self, at: usize) -> usize {
        self.chars[at..].iter().position(|c| *c == '\n').map_or(self.chars.len(), |i| at + i)
    }

    /// Up or down a line, keeping the column where the line is long enough
    /// (herdr's `move_line`).
    fn move_line(&mut self, up: bool) {
        let start = self.line_start(self.cursor);
        let column = self.cursor - start;
        let target = if up {
            if start == 0 {
                return;
            }
            self.line_start(start - 1)
        } else {
            let end = self.line_end(self.cursor);
            if end >= self.chars.len() {
                return;
            }
            end + 1
        };
        self.cursor = (target + column).min(self.line_end(target));
    }

    fn word_left(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && !self.chars[i - 1].is_alphanumeric() {
            i -= 1;
        }
        while i > 0 && self.chars[i - 1].is_alphanumeric() {
            i -= 1;
        }
        i
    }

    fn word_right(&self) -> usize {
        let mut i = self.cursor;
        let n = self.chars.len();
        while i < n && !self.chars[i].is_alphanumeric() {
            i += 1;
        }
        while i < n && self.chars[i].is_alphanumeric() {
            i += 1;
        }
        i
    }

    fn cut_range(&mut self, from: usize, to: usize) -> Edit {
        if from >= to {
            return Edit::Moved;
        }
        self.cut = self.chars.drain(from..to).collect();
        self.cursor = from;
        Edit::Changed
    }

    pub fn handle(&mut self, key: &KeyEvent) -> Edit {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let n = self.chars.len();
        if self.multiline && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Enter => {
                    self.chars.insert(self.cursor, '\n');
                    self.cursor += 1;
                    return Edit::Changed;
                }
                KeyCode::Up | KeyCode::Down => {
                    self.move_line(key.code == KeyCode::Up);
                    return Edit::Moved;
                }
                KeyCode::Home => {
                    self.cursor = self.line_start(self.cursor);
                    return Edit::Moved;
                }
                KeyCode::End => {
                    self.cursor = self.line_end(self.cursor);
                    return Edit::Moved;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                Edit::Moved
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(n);
                Edit::Moved
            }
            KeyCode::Home => {
                self.cursor = 0;
                Edit::Moved
            }
            KeyCode::End => {
                self.cursor = n;
                Edit::Moved
            }
            KeyCode::Backspace if ctrl || alt => self.cut_range(self.word_left(), self.cursor),
            KeyCode::Backspace => {
                if self.cursor == 0 {
                    return Edit::Moved;
                }
                self.cursor -= 1;
                self.chars.remove(self.cursor);
                Edit::Changed
            }
            KeyCode::Delete => {
                if self.cursor >= n {
                    return Edit::Moved;
                }
                self.chars.remove(self.cursor);
                Edit::Changed
            }
            KeyCode::Char(c) if ctrl => match c {
                'b' => {
                    self.cursor = self.cursor.saturating_sub(1);
                    Edit::Moved
                }
                'f' => {
                    self.cursor = (self.cursor + 1).min(n);
                    Edit::Moved
                }
                'a' => {
                    self.cursor = 0;
                    Edit::Moved
                }
                'e' => {
                    self.cursor = n;
                    Edit::Moved
                }
                'h' => self.handle(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
                'd' => self.handle(&KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)),
                'u' => self.cut_range(0, self.cursor),
                'k' => self.cut_range(self.cursor, n),
                'w' => self.cut_range(self.word_left(), self.cursor),
                'y' => {
                    let cut = self.cut.clone();
                    self.insert_str(&cut);
                    Edit::Changed
                }
                _ => Edit::Ignored,
            },
            KeyCode::Char(c) if alt => match c {
                'b' => {
                    self.cursor = self.word_left();
                    Edit::Moved
                }
                'f' => {
                    self.cursor = self.word_right();
                    Edit::Moved
                }
                'd' => self.cut_range(self.cursor, self.word_right()),
                _ => Edit::Ignored,
            },
            KeyCode::Char(c) => {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
                Edit::Changed
            }
            _ => Edit::Ignored,
        }
    }

    /// The visible part for `width` cells, scrolled so the cursor shows,
    /// and the cursor's column in it.
    pub fn view(&self, width: usize) -> (String, usize) {
        if width == 0 {
            return (String::new(), 0);
        }
        let start = self.cursor.saturating_sub(width.saturating_sub(1));
        let text: String = self.chars.iter().skip(start).take(width).collect();
        (text, self.cursor - start)
    }

    /// The visible lines for `width` × `height` cells and the cursor's
    /// (column, row) in them: the rows end at the cursor's line, which
    /// scrolls sideways to the cursor; the others start at their beginning
    /// (herdr's `render_multiline`).
    pub fn lines_view(&self, width: usize, height: usize) -> (Vec<String>, (usize, usize)) {
        if width == 0 || height == 0 {
            return (Vec::new(), (0, 0));
        }
        let text: String = self.chars.iter().collect();
        let line = self.chars[..self.cursor].iter().filter(|c| **c == '\n').count();
        let first = line.saturating_sub(height - 1);
        let column = self.cursor - self.line_start(self.cursor);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (index, row) in text.split('\n').enumerate().skip(first).take(height) {
            if index == line {
                let start = column.saturating_sub(width.saturating_sub(1));
                rows.push(row.chars().skip(start).take(width).collect());
                cursor = (column - start, index - first);
            } else {
                rows.push(row.chars().take(width).collect());
            }
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(field: &mut TextField, code: KeyCode, m: KeyModifiers) -> Edit {
        field.handle(&KeyEvent::new(code, m))
    }

    #[test]
    fn typing_moving_and_deleting() {
        let mut f = TextField::default();
        for c in "hello world".chars() {
            press(&mut f, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(&mut f, KeyCode::Char('a'), KeyModifiers::CONTROL);
        press(&mut f, KeyCode::Char('f'), KeyModifiers::ALT);
        assert_eq!(f.cursor(), 5);
        press(&mut f, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(f.text(), "hello");
        press(&mut f, KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert_eq!(f.text(), "hello world");
        press(&mut f, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(f.text(), "hello ");
        press(&mut f, KeyCode::Backspace, KeyModifiers::NONE);
        press(&mut f, KeyCode::Home, KeyModifiers::NONE);
        press(&mut f, KeyCode::Delete, KeyModifiers::NONE);
        assert_eq!(f.text(), "ello");
        assert_eq!(press(&mut f, KeyCode::Enter, KeyModifiers::NONE), Edit::Ignored);
        press(&mut f, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(f.text(), "ello");
        press(&mut f, KeyCode::End, KeyModifiers::NONE);
        press(&mut f, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert!(f.is_empty());
    }

    /// herdr's multiline editor: Enter breaks, Up/Down keep the column,
    /// Home/End stay on the line, the view ends at the cursor's line.
    #[test]
    fn multiline_breaks_and_moves_by_lines() {
        let mut f = TextField::multiline();
        f.insert_str("first line\r\nsecond");
        assert_eq!(f.text(), "first line\nsecond");
        press(&mut f, KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(f.cursor(), 11);
        press(&mut f, KeyCode::Right, KeyModifiers::NONE);
        press(&mut f, KeyCode::Right, KeyModifiers::NONE);
        press(&mut f, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(f.cursor(), 2, "column 2 of the first line");
        press(&mut f, KeyCode::End, KeyModifiers::NONE);
        assert_eq!(f.cursor(), 10);
        press(&mut f, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(f.cursor(), 17, "the second line is shorter: its end");
        press(&mut f, KeyCode::Enter, KeyModifiers::NONE);
        f.insert_str("third");
        assert_eq!(f.text(), "first line\nsecond\nthird");
        let (rows, cursor) = f.lines_view(20, 2);
        assert_eq!(rows, vec!["second".to_string(), "third".to_string()]);
        assert_eq!(cursor, (5, 1));
        let mut one = TextField::default();
        one.insert_str("a\nb");
        assert_eq!(one.text(), "ab", "a single-line field drops breaks");
    }

    #[test]
    fn long_values_scroll_to_the_cursor() {
        let f = TextField::with_text("abcdefghij");
        // The cursor after the last character needs a cell of its own.
        assert_eq!(f.view(4), ("hij".to_string(), 3));
        let mut g = f.clone();
        press(&mut g, KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(g.view(4), ("abcd".to_string(), 0));
    }
}
