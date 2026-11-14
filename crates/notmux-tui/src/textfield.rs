//! A one-line text field with herdr's editing keys (Emacs style): naming
//! dialogs, filters and searches.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextField {
    chars: Vec<char>,
    /// Cursor position, in characters.
    cursor: usize,
    /// The last cut text, for Ctrl+Y (stays within this field).
    cut: String,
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
        for c in text.chars().filter(|c| !c.is_control()) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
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
