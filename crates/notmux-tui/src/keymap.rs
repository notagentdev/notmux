//! Key bindings: herdr's default keymap (prefix `ctrl+b`), binding strings
//! such as `prefix+shift+n` or `ctrl+alt+h`, and matching key events.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeMap;

/// Everything a binding can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    Help,
    Settings,
    NewWorkspace,
    NewWorktree,
    RenameWorkspace,
    CloseWorkspace,
    WorkspacePicker,
    Goto,
    Detach,
    ReloadConfig,
    OpenNotificationTarget,
    PreviousWorkspace,
    NextWorkspace,
    PreviousAgent,
    NextAgent,
    FocusAgent(u8),
    NewTab,
    RenameTab,
    PreviousTab,
    NextTab,
    MoveTabPrevious,
    MoveTabNext,
    SwitchTab(u8),
    SwitchWorkspace(u8),
    CloseTab,
    RenamePane,
    EditScrollback,
    ClearPane,
    CopyMode,
    FocusPaneLeft,
    FocusPaneDown,
    FocusPaneUp,
    FocusPaneRight,
    SwapPaneLeft,
    SwapPaneDown,
    SwapPaneUp,
    SwapPaneRight,
    CyclePaneNext,
    CyclePanePrevious,
    LastPane,
    SplitVertical,
    SplitHorizontal,
    ClosePane,
    Zoom,
    ResizeMode,
    ResizePaneLeft,
    ResizePaneDown,
    ResizePaneUp,
    ResizePaneRight,
    ToggleSidebar,
    OpenBoard,
    ToggleGitPanel,
    /// A `[[keys.command]]` entry, by index.
    Command(usize),
}

/// Config field names, defaults and help text, in help-panel order.
/// Indexed actions use `1..9` in their binding.
const ACTIONS: &[(&str, &str, &str)] = &[
    ("help", "prefix+?", "show key bindings"),
    ("settings", "prefix+s", "settings"),
    ("new_workspace", "prefix+shift+n", "new workspace"),
    ("new_worktree", "prefix+shift+g", "new git worktree workspace"),
    ("rename_workspace", "prefix+shift+w", "rename workspace"),
    ("close_workspace", "prefix+shift+d", "close workspace"),
    ("workspace_picker", "prefix+w", "workspace navigation"),
    ("goto", "prefix+g", "go to agent or terminal"),
    ("detach", "prefix+q", "detach (everything keeps running)"),
    ("reload_config", "prefix+shift+r", "reload config"),
    ("open_notification_target", "prefix+o", "go to the latest notification"),
    ("previous_workspace", "", "previous workspace"),
    ("next_workspace", "", "next workspace"),
    ("previous_agent", "", "previous agent"),
    ("next_agent", "", "next agent"),
    ("focus_agent", "", "focus agent 1-9"),
    ("new_tab", "prefix+c", "new tab"),
    ("rename_tab", "prefix+shift+t", "rename tab"),
    ("previous_tab", "prefix+p", "previous tab"),
    ("next_tab", "prefix+n", "next tab"),
    ("move_tab_previous", "", "move tab left"),
    ("move_tab_next", "", "move tab right"),
    ("switch_tab", "prefix+1..9", "go to tab 1-9"),
    ("switch_workspace", "", "go to workspace 1-9"),
    ("close_tab", "prefix+shift+x", "close tab"),
    ("rename_pane", "prefix+shift+p", "rename pane"),
    ("edit_scrollback", "prefix+e", "open scrollback in $EDITOR"),
    ("clear_pane", "", "clear pane"),
    ("copy_mode", "prefix+[", "copy mode"),
    ("focus_pane_left", "prefix+h", "focus pane left"),
    ("focus_pane_down", "prefix+j", "focus pane down"),
    ("focus_pane_up", "prefix+k", "focus pane up"),
    ("focus_pane_right", "prefix+l", "focus pane right"),
    ("swap_pane_left", "prefix+shift+h", "swap pane left"),
    ("swap_pane_down", "prefix+shift+j", "swap pane down"),
    ("swap_pane_up", "prefix+shift+k", "swap pane up"),
    ("swap_pane_right", "prefix+shift+l", "swap pane right"),
    ("cycle_pane_next", "prefix+tab", "next pane"),
    ("cycle_pane_previous", "prefix+shift+tab", "previous pane"),
    ("last_pane", "", "last pane"),
    ("split_vertical", "prefix+v", "split right"),
    ("split_horizontal", "prefix+minus", "split down"),
    ("close_pane", "prefix+x", "close pane"),
    ("zoom", "prefix+z", "zoom pane"),
    ("resize_mode", "prefix+r", "resize mode"),
    ("resize_pane_left", "", "resize pane left"),
    ("resize_pane_down", "", "resize pane down"),
    ("resize_pane_up", "", "resize pane up"),
    ("resize_pane_right", "", "resize pane right"),
    ("toggle_sidebar", "prefix+b", "toggle sidebar"),
    ("open_board", "prefix+shift+b", "show the project's kanban board"),
    // notherdr: unbound by default, in the menu as "Git changes".
    ("toggle_git_panel", "", "toggle Git changes"),
];

fn action_for(name: &str, index: u8) -> Option<Action> {
    Some(match name {
        "help" => Action::Help,
        "settings" => Action::Settings,
        "new_workspace" => Action::NewWorkspace,
        "new_worktree" => Action::NewWorktree,
        "rename_workspace" => Action::RenameWorkspace,
        "close_workspace" => Action::CloseWorkspace,
        "workspace_picker" => Action::WorkspacePicker,
        "goto" => Action::Goto,
        "detach" => Action::Detach,
        "reload_config" => Action::ReloadConfig,
        "open_notification_target" => Action::OpenNotificationTarget,
        "previous_workspace" => Action::PreviousWorkspace,
        "next_workspace" => Action::NextWorkspace,
        "previous_agent" => Action::PreviousAgent,
        "next_agent" => Action::NextAgent,
        "focus_agent" => Action::FocusAgent(index),
        "new_tab" => Action::NewTab,
        "rename_tab" => Action::RenameTab,
        "previous_tab" => Action::PreviousTab,
        "next_tab" => Action::NextTab,
        "move_tab_previous" => Action::MoveTabPrevious,
        "move_tab_next" => Action::MoveTabNext,
        "switch_tab" => Action::SwitchTab(index),
        "switch_workspace" => Action::SwitchWorkspace(index),
        "close_tab" => Action::CloseTab,
        "rename_pane" => Action::RenamePane,
        "edit_scrollback" => Action::EditScrollback,
        "clear_pane" => Action::ClearPane,
        "copy_mode" => Action::CopyMode,
        "focus_pane_left" => Action::FocusPaneLeft,
        "focus_pane_down" => Action::FocusPaneDown,
        "focus_pane_up" => Action::FocusPaneUp,
        "focus_pane_right" => Action::FocusPaneRight,
        "swap_pane_left" => Action::SwapPaneLeft,
        "swap_pane_down" => Action::SwapPaneDown,
        "swap_pane_up" => Action::SwapPaneUp,
        "swap_pane_right" => Action::SwapPaneRight,
        "cycle_pane_next" => Action::CyclePaneNext,
        "cycle_pane_previous" => Action::CyclePanePrevious,
        "last_pane" => Action::LastPane,
        "split_vertical" => Action::SplitVertical,
        "split_horizontal" => Action::SplitHorizontal,
        "close_pane" => Action::ClosePane,
        "zoom" => Action::Zoom,
        "resize_mode" => Action::ResizeMode,
        "resize_pane_left" => Action::ResizePaneLeft,
        "resize_pane_down" => Action::ResizePaneDown,
        "resize_pane_up" => Action::ResizePaneUp,
        "resize_pane_right" => Action::ResizePaneRight,
        "toggle_sidebar" => Action::ToggleSidebar,
        "open_board" => Action::OpenBoard,
        "toggle_git_panel" => Action::ToggleGitPanel,
        _ => return None,
    })
}

/// One key with modifiers. Letters are stored lower case with `shift`;
/// other characters ignore shift (it is part of the character).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub code: KeyCode,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub sup: bool,
}

impl Chord {
    pub fn from_event(key: &KeyEvent) -> Self {
        let m = key.modifiers;
        let mut chord = Chord {
            code: key.code,
            ctrl: m.contains(KeyModifiers::CONTROL),
            alt: m.contains(KeyModifiers::ALT),
            shift: m.contains(KeyModifiers::SHIFT),
            sup: m.contains(KeyModifiers::SUPER),
        };
        match key.code {
            KeyCode::Char(c) if c.is_ascii_uppercase() => {
                chord.code = KeyCode::Char(c.to_ascii_lowercase());
                chord.shift = true;
            }
            KeyCode::Char(c) if !c.is_ascii_alphabetic() => chord.shift = false,
            KeyCode::BackTab => {
                chord.code = KeyCode::Tab;
                chord.shift = true;
            }
            _ => {}
        }
        chord
    }

    /// Parse `ctrl+alt+h`, `shift+tab`, `minus`, `?`, … (without `prefix+`).
    pub fn parse(text: &str) -> Option<Self> {
        let mut chord = Chord {
            code: KeyCode::Null,
            ctrl: false,
            alt: false,
            shift: false,
            sup: false,
        };
        let lower = text.trim().to_ascii_lowercase();
        // "+" as the key itself: "ctrl++".
        let (mods, key) = match lower.strip_suffix("++") {
            Some(rest) => (rest, "+"),
            None => match lower.rsplit_once('+') {
                Some((mods, key)) => (mods, key),
                None => ("", lower.as_str()),
            },
        };
        for part in mods.split('+').filter(|p| !p.is_empty()) {
            match part {
                "ctrl" | "control" => chord.ctrl = true,
                "alt" | "meta" | "option" => chord.alt = true,
                "shift" => chord.shift = true,
                "cmd" | "super" | "command" => chord.sup = true,
                _ => return None,
            }
        }
        chord.code = named_key(key)?;
        if let KeyCode::Char(c) = chord.code
            && !c.is_ascii_alphabetic()
        {
            chord.shift = false;
        }
        Some(chord)
    }

    pub fn label(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("ctrl+");
        }
        if self.alt {
            out.push_str("alt+");
        }
        if self.sup {
            out.push_str("cmd+");
        }
        if self.shift {
            out.push_str("shift+");
        }
        out.push_str(&match self.code {
            KeyCode::Char(' ') => "space".to_string(),
            KeyCode::Char('-') => "minus".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "enter".into(),
            KeyCode::Tab => "tab".into(),
            KeyCode::Esc => "esc".into(),
            KeyCode::Backspace => "backspace".into(),
            KeyCode::Left => "left".into(),
            KeyCode::Right => "right".into(),
            KeyCode::Up => "up".into(),
            KeyCode::Down => "down".into(),
            KeyCode::PageUp => "pageup".into(),
            KeyCode::PageDown => "pagedown".into(),
            KeyCode::Home => "home".into(),
            KeyCode::End => "end".into(),
            KeyCode::Delete => "delete".into(),
            KeyCode::F(n) => format!("f{n}"),
            other => format!("{other:?}").to_ascii_lowercase(),
        });
        out
    }
}

fn named_key(key: &str) -> Option<KeyCode> {
    Some(match key {
        "enter" | "return" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "esc" | "escape" => KeyCode::Esc,
        "space" => KeyCode::Char(' '),
        "backspace" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "minus" => KeyCode::Char('-'),
        "plus" => KeyCode::Char('+'),
        "comma" => KeyCode::Char(','),
        "period" | "dot" => KeyCode::Char('.'),
        "ampersand" => KeyCode::Char('&'),
        "backtick" => KeyCode::Char('`'),
        "slash" => KeyCode::Char('/'),
        "backslash" => KeyCode::Char('\\'),
        "semicolon" => KeyCode::Char(';'),
        "equals" | "equal" => KeyCode::Char('='),
        "pipe" => KeyCode::Char('|'),
        "quote" => KeyCode::Char('\''),
        "doublequote" => KeyCode::Char('"'),
        "percent" => KeyCode::Char('%'),
        "lbracket" => KeyCode::Char('['),
        "rbracket" => KeyCode::Char(']'),
        _ => {
            if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
                && (1..=24).contains(&n)
            {
                return Some(KeyCode::F(n));
            }
            let mut chars = key.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Char(c)
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Binding {
    /// After the prefix key.
    Prefix(Chord),
    /// Directly, in terminal mode.
    Direct(Chord),
}

impl Binding {
    pub fn label(&self) -> String {
        match self {
            Binding::Prefix(c) => format!("prefix+{}", c.label()),
            Binding::Direct(c) => c.label(),
        }
    }
}

/// Bindings parsed from one binding string; `1..9` expands to nine.
fn parse_binding(text: &str) -> Option<Vec<(Binding, u8)>> {
    let text = text.trim();
    if text.is_empty() {
        return Some(Vec::new());
    }
    let (prefixed, rest) = match text.to_ascii_lowercase().strip_prefix("prefix+") {
        Some(rest) => (true, rest.to_string()),
        None => (false, text.to_string()),
    };
    let make = |chord: Chord| {
        if prefixed {
            Binding::Prefix(chord)
        } else {
            Binding::Direct(chord)
        }
    };
    if let Some(mods) = rest.strip_suffix("1..9") {
        let mut out = Vec::new();
        for n in 1..=9u8 {
            let chord = Chord::parse(&format!("{mods}{n}"))?;
            out.push((make(chord), n));
        }
        return Some(out);
    }
    Some(vec![(make(Chord::parse(&rest)?), 0)])
}

/// The active bindings.
#[derive(Clone, Debug)]
pub struct Keymap {
    pub prefixes: Vec<Chord>,
    bindings: Vec<(Binding, Action)>,
}

/// Binding overrides: config field name to binding strings (empty: unset).
pub type Overrides = BTreeMap<String, Vec<String>>;

impl Default for Keymap {
    fn default() -> Self {
        Self::with_overrides(&Overrides::new(), &[]).0
    }
}

impl Keymap {
    /// herdr's defaults with `overrides` applied, plus custom command keys.
    /// Returns the problems found (unknown fields, bad key strings).
    pub fn with_overrides(overrides: &Overrides, commands: &[String]) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        let prefixes: Vec<Chord> = match overrides.get("prefix") {
            Some(list) => list
                .iter()
                .filter_map(|text| {
                    let chord = Chord::parse(text);
                    if chord.is_none() {
                        problems.push(format!("keys.prefix: cannot read {text:?}"));
                    }
                    chord
                })
                .collect(),
            None => Chord::parse("ctrl+b").into_iter().collect(),
        };
        for name in overrides.keys() {
            if name != "prefix" && !ACTIONS.iter().any(|(n, _, _)| n == name) {
                problems.push(format!("keys.{name}: unknown action"));
            }
        }
        let mut bindings = Vec::new();
        for (name, default, _) in ACTIONS {
            let texts: Vec<String> = match overrides.get(*name) {
                Some(list) => list.clone(),
                None => vec![(*default).to_string()],
            };
            for text in texts {
                match parse_binding(&text) {
                    Some(parsed) => {
                        for (binding, index) in parsed {
                            if let Some(action) = action_for(name, index) {
                                bindings.push((binding, action));
                            }
                        }
                    }
                    None => problems.push(format!("keys.{name}: cannot read {text:?}")),
                }
            }
        }
        for (index, text) in commands.iter().enumerate() {
            match parse_binding(text) {
                Some(parsed) => {
                    for (binding, _) in parsed {
                        bindings.push((binding, Action::Command(index)));
                    }
                }
                None => problems.push(format!("keys.command: cannot read {text:?}")),
            }
        }
        (Self { prefixes, bindings }, problems)
    }

    pub fn is_prefix(&self, key: &KeyEvent) -> bool {
        let chord = Chord::from_event(key);
        self.prefixes.contains(&chord)
    }

    /// The action a key pressed after the prefix triggers. Custom commands
    /// are checked first, so they can take over a default key.
    pub fn after_prefix(&self, key: &KeyEvent) -> Option<Action> {
        self.find(Binding::Prefix(Chord::from_event(key)))
    }

    /// The action a key pressed in terminal mode triggers, if any.
    pub fn direct(&self, key: &KeyEvent) -> Option<Action> {
        self.find(Binding::Direct(Chord::from_event(key)))
    }

    fn find(&self, binding: Binding) -> Option<Action> {
        let mut found = None;
        for (b, action) in &self.bindings {
            if *b == binding {
                if matches!(action, Action::Command(_)) {
                    return Some(*action);
                }
                found.get_or_insert(*action);
            }
        }
        found
    }

    /// The labels of the keys bound to an action.
    pub fn keys_for(&self, action: Action) -> Vec<String> {
        self.bindings
            .iter()
            .filter(|(_, a)| *a == action)
            .map(|(b, _)| b.label())
            .collect()
    }

    /// The key after the prefix bound to an action (herdr's
    /// `prefix_rhs_label`); "unset" without one.
    pub fn prefix_rhs(&self, action: Action) -> String {
        self.bindings
            .iter()
            .find_map(|(b, a)| match b {
                Binding::Prefix(c) if *a == action => Some(c.label()),
                _ => None,
            })
            .unwrap_or_else(|| "unset".into())
    }

    pub fn prefix_label(&self) -> String {
        self.prefixes
            .first()
            .map(Chord::label)
            .unwrap_or_else(|| "prefix".into())
    }

    /// Help rows: keys and description, in herdr's order; indexed actions
    /// collapse into one row.
    pub fn help_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        let prefixes: Vec<String> = self.prefixes.iter().map(Chord::label).collect();
        rows.push((prefixes.join(", "), "prefix".to_string()));
        for (name, _, description) in ACTIONS {
            let keys: Vec<String> = if let Some(first) = action_for(name, 1)
                && action_for(name, 2) != Some(first)
            {
                // Indexed: show the 1 binding as "…1..9".
                self.keys_for(first)
                    .into_iter()
                    .map(|k| format!("{}..9", k))
                    .collect()
            } else {
                action_for(name, 0)
                    .map(|a| self.keys_for(a))
                    .unwrap_or_default()
            };
            if !keys.is_empty() {
                rows.push((keys.join(", "), (*description).to_string()));
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn herdr_defaults_are_bound() {
        let map = Keymap::default();
        assert!(map.is_prefix(&key(KeyCode::Char('b'), KeyModifiers::CONTROL)));
        let after = |code, m| map.after_prefix(&key(code, m));
        assert_eq!(after(KeyCode::Char('v'), KeyModifiers::NONE), Some(Action::SplitVertical));
        assert_eq!(after(KeyCode::Char('-'), KeyModifiers::NONE), Some(Action::SplitHorizontal));
        assert_eq!(after(KeyCode::Char('N'), KeyModifiers::SHIFT), Some(Action::NewWorkspace));
        // Some terminals report shifted letters without the shift flag.
        assert_eq!(after(KeyCode::Char('X'), KeyModifiers::NONE), Some(Action::CloseTab));
        assert_eq!(after(KeyCode::Char('?'), KeyModifiers::SHIFT), Some(Action::Help));
        assert_eq!(after(KeyCode::Char('['), KeyModifiers::NONE), Some(Action::CopyMode));
        assert_eq!(after(KeyCode::BackTab, KeyModifiers::SHIFT), Some(Action::CyclePanePrevious));
        assert_eq!(after(KeyCode::Char('3'), KeyModifiers::NONE), Some(Action::SwitchTab(3)));
        assert_eq!(after(KeyCode::Char('y'), KeyModifiers::NONE), None);
        assert_eq!(map.direct(&key(KeyCode::Char('v'), KeyModifiers::NONE)), None);
    }

    #[test]
    fn overrides_replace_defaults_and_add_direct_chords() {
        let mut overrides = Overrides::new();
        overrides.insert("prefix".into(), vec!["ctrl+a".into(), "ctrl+space".into()]);
        overrides.insert(
            "focus_pane_left".into(),
            vec!["prefix+h".into(), "ctrl+alt+h".into()],
        );
        overrides.insert("zoom".into(), vec![]);
        overrides.insert("bogus".into(), vec!["x".into()]);
        let (map, problems) = Keymap::with_overrides(&overrides, &["prefix+alt+g".into()]);
        assert_eq!(problems, vec!["keys.bogus: unknown action".to_string()]);
        assert!(map.is_prefix(&key(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        assert!(!map.is_prefix(&key(KeyCode::Char('b'), KeyModifiers::CONTROL)));
        assert_eq!(
            map.direct(&key(KeyCode::Char('h'), KeyModifiers::CONTROL | KeyModifiers::ALT)),
            Some(Action::FocusPaneLeft)
        );
        assert_eq!(map.after_prefix(&key(KeyCode::Char('z'), KeyModifiers::NONE)), None);
        assert_eq!(
            map.after_prefix(&key(KeyCode::Char('g'), KeyModifiers::ALT)),
            Some(Action::Command(0))
        );
    }

    #[test]
    fn binding_strings_parse_and_print() {
        let parse = |t: &str| Chord::parse(t).map(|c| c.label());
        assert_eq!(parse("ctrl+alt+shift+d").as_deref(), Some("ctrl+alt+shift+d"));
        assert_eq!(parse("minus").as_deref(), Some("minus"));
        assert_eq!(parse("shift+?").as_deref(), Some("?"));
        assert_eq!(parse("ctrl++").as_deref(), Some("ctrl++"));
        assert_eq!(parse("f12").as_deref(), Some("f12"));
        assert_eq!(parse("hyper+x"), None);
        assert_eq!(parse("ctrl+nope"), None);
        let rows = Keymap::default().help_rows();
        assert!(rows.iter().any(|(k, d)| k == "prefix+1..9" && d == "go to tab 1-9"));
    }
}
