//! `tui.toml` in the NotMux config directory, in herdr's config shape:
//!
//! ```toml
//! [keys]
//! prefix = "ctrl+b"                       # or ["ctrl+a", "ctrl+space"]
//! split_vertical = ["prefix+v", "ctrl+alt+d"]
//! zoom = ""                               # unbind
//!
//! [[keys.command]]
//! key = "prefix+alt+g"
//! type = "popup"                          # popup | pane | shell
//! command = "lazygit"
//! description = "run lazygit"
//! width = "80%"
//! height = "80%"
//!
//! [theme]
//! name = "catppuccin"                     # catppuccin-latte | terminal
//! [theme.custom]
//! accent = "#89b4fa"
//!
//! [ui]
//! sidebar = true
//! bell = false                            # ring on agent notifications
//!
//! [worktrees]
//! directory = "~/.notmux/worktrees"
//! ```

use crate::keymap::{Keymap, Overrides};
use crate::theme::Palette;
use ratatui::style::Color;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Value};

pub const FILE_NAME: &str = "tui.toml";

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub key: String,
    /// `popup`, `pane` or `shell`.
    pub kind: String,
    pub command: String,
    pub description: Option<String>,
    pub width: Option<String>,
    pub height: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    pub custom: Vec<(String, Color)>,
}

impl Default for Theme {
    fn default() -> Self {
        // Follow the NotMux app's theme.
        Self {
            name: "notmux".into(),
            custom: Vec::new(),
        }
    }
}

/// How notifications (an agent finished or needs input) pop up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// A toast in the client.
    Herdr,
    /// An outer-terminal notification (OSC 9 / 777; works over SSH).
    Terminal,
    /// The local OS notification service.
    System,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub delivery: Delivery,
    pub delay_seconds: u64,
    pub position: Corner,
}

impl Default for Toast {
    fn default() -> Self {
        // herdr's defaults: no popups, a second of delay, bottom right.
        Self {
            delivery: Delivery::Off,
            delay_seconds: 1,
            position: Corner::BottomRight,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub enabled: bool,
    pub path: Option<PathBuf>,
    pub done_path: Option<PathBuf>,
    pub request_path: Option<PathBuf>,
    /// Per agent kind: `on`, `off` or `default`.
    pub agents: std::collections::BTreeMap<String, String>,
}

impl Default for Sound {
    fn default() -> Self {
        let mut agents = std::collections::BTreeMap::new();
        // herdr mutes droid by default.
        agents.insert("droid".to_string(), "off".to_string());
        Self {
            enabled: true,
            path: None,
            done_path: None,
            request_path: None,
            agents,
        }
    }
}

impl Sound {
    /// Whether an agent of `kind` plays sounds.
    pub fn plays_for(&self, kind: &str) -> bool {
        self.enabled && self.agents.get(kind).map(String::as_str) != Some("off")
    }
}

/// A condition of a sidebar token rule.
#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    Equals(String),
    Contains(String),
    StartsWith(String),
    Gt(f64),
    Lt(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub condition: Condition,
    pub ignore_case: bool,
    pub fg: Option<Color>,
    pub bold: Option<bool>,
    pub dim: Option<bool>,
    pub hide: bool,
}

impl Rule {
    pub fn matches(&self, value: &str) -> bool {
        let fold = |s: &str| if self.ignore_case { s.to_ascii_lowercase() } else { s.to_string() };
        match &self.condition {
            Condition::Equals(s) => fold(value) == fold(s),
            Condition::Contains(s) => fold(value).contains(&fold(s)),
            Condition::StartsWith(s) => fold(value).starts_with(&fold(s)),
            Condition::Gt(n) => value.parse::<f64>().is_ok_and(|v| v.is_finite() && v > *n),
            Condition::Lt(n) => value.parse::<f64>().is_ok_and(|v| v.is_finite() && v < *n),
        }
    }
}

/// One token of a sidebar row, optionally styled.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenSpec {
    pub token: String,
    pub fg: Option<Color>,
    pub bold: Option<bool>,
    pub dim: Option<bool>,
    pub rules: Vec<Rule>,
}

impl TokenSpec {
    pub fn plain(token: &str) -> Self {
        Self {
            token: token.to_string(),
            fg: None,
            bold: None,
            dim: None,
            rules: Vec::new(),
        }
    }
}

pub type Rows = Vec<Vec<TokenSpec>>;

/// Row layout of one sidebar panel.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelRows {
    pub rows: Rows,
    pub row_gap: u16,
    /// Agents panel only: the complete layout for an agent kind.
    pub rows_by_agent: std::collections::BTreeMap<String, Rows>,
}

fn rows_of(spec: &[&[&str]]) -> Rows {
    spec.iter()
        .map(|row| row.iter().map(|t| TokenSpec::plain(t)).collect())
        .collect()
}

impl PanelRows {
    /// herdr's default Agent rows.
    pub fn agents() -> Self {
        Self {
            rows: rows_of(&[&["state_icon", "machine", "workspace", "tab"], &["agent"]]),
            row_gap: 0,
            rows_by_agent: Default::default(),
        }
    }

    /// herdr's default Space rows.
    pub fn spaces() -> Self {
        Self {
            rows: rows_of(&[&["state_icon", "workspace"], &["branch", "git_status"]]),
            row_gap: 0,
            rows_by_agent: Default::default(),
        }
    }
}

pub const AGENT_TOKENS: &[&str] = &[
    "state_icon",
    "state_text",
    "machine",
    "workspace",
    "tab",
    "pane",
    "agent",
    "terminal_title",
    "terminal_title_stripped",
];
pub const SPACE_TOKENS: &[&str] = &["state_icon", "state_text", "workspace", "branch", "git_status"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneBorders {
    /// Frames when a tab is split.
    Auto,
    Always,
    Never,
}

/// herdr's `[ui]` options, same names and defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct Ui {
    pub sidebar_width: u16,
    /// Bounds for dragging the sidebar edge (herdr: 18 and 36).
    pub sidebar_min_width: u16,
    pub sidebar_max_width: u16,
    pub sidebar_start_collapsed: bool,
    pub mouse_capture: bool,
    pub copy_on_select: bool,
    pub mouse_scroll_lines: u16,
    pub confirm_close: bool,
    pub prompt_new_tab_name: bool,
    pub prompt_new_workspace_name: bool,
    pub pane_borders: PaneBorders,
    pub pane_scrollbars: bool,
    pub hide_tab_bar_when_single_tab: bool,
    pub tab_bar_bottom: bool,
    /// `symbols` instead of `dots`.
    pub symbol_indicators: bool,
    pub show_agent_labels_on_pane_borders: bool,
    /// Frame the focused pane in the accent colour (the app's
    /// `show_focused_border`, off by default).
    pub show_focused_border: bool,
    /// Blink a pane's frame when its agent finished or needs input (on by
    /// default, as in the app).
    pub flash_panes: bool,
    /// Ring the outer terminal's bell on notifications (NotMux extra).
    pub bell: bool,
    pub toast: Toast,
    pub sound: Sound,
    pub sidebar_agents: PanelRows,
    pub sidebar_spaces: PanelRows,
}

pub const SIDEBAR_MIN_WIDTH: u16 = 18;
pub const SIDEBAR_MAX_WIDTH: u16 = 36;

impl Default for Ui {
    fn default() -> Self {
        Self {
            sidebar_width: 26,
            sidebar_min_width: SIDEBAR_MIN_WIDTH,
            sidebar_max_width: SIDEBAR_MAX_WIDTH,
            sidebar_start_collapsed: false,
            mouse_capture: true,
            copy_on_select: true,
            mouse_scroll_lines: 3,
            confirm_close: true,
            prompt_new_tab_name: true,
            prompt_new_workspace_name: false,
            pane_borders: PaneBorders::Auto,
            pane_scrollbars: true,
            hide_tab_bar_when_single_tab: false,
            tab_bar_bottom: false,
            symbol_indicators: false,
            show_agent_labels_on_pane_borders: false,
            show_focused_border: false,
            flash_panes: true,
            bell: false,
            toast: Toast::default(),
            sound: Sound::default(),
            sidebar_agents: PanelRows::agents(),
            sidebar_spaces: PanelRows::spaces(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Experimental {
    /// Show the hardware cursor at the cursor of agents that hide it, so
    /// IME candidate windows follow the pane (macOS).
    pub reveal_hidden_cursor_for_cjk_ime: bool,
    pub cjk_ime_agents: Vec<String>,
    /// Switch to an ASCII input source while prefix commands run.
    pub switch_ascii_input_source_in_prefix: bool,
}

impl Default for Experimental {
    fn default() -> Self {
        Self {
            reveal_hidden_cursor_for_cjk_ime: false,
            cjk_ime_agents: vec!["claude".into(), "pi".into(), "codex".into()],
            switch_ascii_input_source_in_prefix: false,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dir: PathBuf::new(),
            keys: Overrides::new(),
            commands: Vec::new(),
            theme: Theme::default(),
            ui: Ui::default(),
            worktree_directory: None,
            experimental: Experimental::default(),
            kitty_graphics: true,
            app_theme: "dark".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// The directory `tui.toml` lives in.
    pub dir: PathBuf,
    pub keys: Overrides,
    pub commands: Vec<Command>,
    pub theme: Theme,
    pub ui: Ui,
    pub worktree_directory: Option<String>,
    pub experimental: Experimental,
    /// `[terminal] kitty_graphics` (default on).
    pub kitty_graphics: bool,
    /// The theme selected in the NotMux app (`theme.name = "notmux"`).
    pub app_theme: String,
}

fn style_fields(
    table: &dyn toml_edit::TableLike,
    at: &str,
    problems: &mut Vec<String>,
) -> (Option<Color>, Option<bool>, Option<bool>) {
    let fg = table.get("fg").and_then(Item::as_str).and_then(|s| {
        let color = parse_color(s);
        if color.is_none() {
            problems.push(format!("{at}.fg: expected #RGB or #RRGGBB"));
        }
        color
    });
    let flag = |k: &str| table.get(k).and_then(Item::as_bool);
    (fg, flag("bold"), flag("dim"))
}

fn parse_rule(table: &dyn toml_edit::TableLike, at: &str, problems: &mut Vec<String>) -> Option<Rule> {
    let text = |k: &str| table.get(k).and_then(Item::as_str).map(str::to_string);
    let number = |k: &str| {
        table.get(k).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
    };
    let mut conditions = Vec::new();
    if let Some(s) = text("equals") {
        conditions.push(Condition::Equals(s));
    }
    if let Some(s) = text("contains") {
        conditions.push(Condition::Contains(s));
    }
    if let Some(s) = text("starts_with") {
        conditions.push(Condition::StartsWith(s));
    }
    if let Some(n) = number("gt") {
        conditions.push(Condition::Gt(n));
    }
    if let Some(n) = number("lt") {
        conditions.push(Condition::Lt(n));
    }
    if conditions.len() != 1 {
        problems.push(format!("{at}: a rule needs exactly one of equals, contains, starts_with, gt, lt"));
        return None;
    }
    let condition = conditions.remove(0);
    let ignore_case = table.get("ignore_case").and_then(Item::as_bool).unwrap_or(false);
    if ignore_case && matches!(condition, Condition::Gt(_) | Condition::Lt(_)) {
        problems.push(format!("{at}: ignore_case is not accepted on numeric rules"));
        return None;
    }
    let (fg, bold, dim) = style_fields(table, at, problems);
    Some(Rule {
        condition,
        ignore_case,
        fg,
        bold,
        dim,
        hide: table.get("hide").and_then(Item::as_bool).unwrap_or(false),
    })
}

/// One row entry: a token name or a table with `token` and styles.
fn parse_token(value: &Value, known: &[&str], at: &str, problems: &mut Vec<String>) -> Option<TokenSpec> {
    let check = |name: &str, problems: &mut Vec<String>| {
        if name.starts_with('$') || known.contains(&name) {
            true
        } else {
            problems.push(format!("{at}: unknown token {name:?}"));
            false
        }
    };
    if let Some(name) = value.as_str() {
        return check(name, problems).then(|| TokenSpec::plain(name));
    }
    let table = value.as_inline_table()?;
    let Some(name) = table.get("token").and_then(Value::as_str) else {
        problems.push(format!("{at}: a styled token needs `token`"));
        return None;
    };
    if !check(name, problems) {
        return None;
    }
    let (fg, bold, dim) = style_fields(table, at, problems);
    let mut rules = Vec::new();
    if let Some(list) = table.get("rules").and_then(Value::as_array) {
        for (i, rule) in list.iter().enumerate().take(16) {
            if let Some(t) = rule.as_inline_table()
                && let Some(rule) = parse_rule(t, &format!("{at}.rules[{i}]"), problems)
            {
                rules.push(rule);
            }
        }
    }
    Some(TokenSpec {
        token: name.to_string(),
        fg,
        bold,
        dim,
        rules,
    })
}

fn parse_rows(item: &Item, known: &[&str], at: &str, problems: &mut Vec<String>) -> Option<Rows> {
    let Some(array) = item.as_array() else {
        problems.push(format!("{at}: expected a list of rows"));
        return None;
    };
    let mut rows = Vec::new();
    for (r, row) in array.iter().enumerate().take(16) {
        let Some(row) = row.as_array() else {
            problems.push(format!("{at}[{r}]: expected a list of tokens"));
            continue;
        };
        rows.push(
            row.iter()
                .take(16)
                .filter_map(|v| parse_token(v, known, &format!("{at}[{r}]"), problems))
                .collect(),
        );
    }
    Some(rows)
}

fn parse_panel(
    table: &dyn toml_edit::TableLike,
    panel: &mut PanelRows,
    known: &[&str],
    at: &str,
    problems: &mut Vec<String>,
) {
    if let Some(rows) = table.get("rows").and_then(|i| parse_rows(i, known, &format!("{at}.rows"), problems)) {
        panel.rows = rows;
    }
    if let Some(gap) = table.get("row_gap").and_then(Item::as_integer) {
        panel.row_gap = u16::try_from(gap.clamp(0, 8)).unwrap_or(0);
    }
    if let Some(by_agent) = table.get("rows_by_agent").and_then(Item::as_table_like) {
        for (kind, rows) in by_agent.iter() {
            if let Some(rows) = parse_rows(rows, known, &format!("{at}.rows_by_agent.{kind}"), problems) {
                panel.rows_by_agent.insert(kind.to_string(), rows);
            }
        }
    }
}

fn strings(item: &Item) -> Option<Vec<String>> {
    if let Some(s) = item.as_str() {
        return Some(vec![s.to_string()]);
    }
    let array = item.as_array()?;
    Some(array.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

/// herdr's color values: `reset` (also `default`, `none`, `transparent`:
/// the terminal's own color), `#RGB`, `#RRGGBB`, `rgb(r, g, b)` and the
/// ANSI color names.
pub fn parse_color(text: &str) -> Option<Color> {
    let text = text.trim().to_lowercase();
    if let Some(hex) = text.strip_prefix('#') {
        let digit = |i: usize, len: usize| u8::from_str_radix(hex.get(i..i + len)?, 16).ok();
        return match hex.len() {
            3 => {
                let (r, g, b) = (digit(0, 1)?, digit(1, 1)?, digit(2, 1)?);
                Some(Color::Rgb(r * 17, g * 17, b * 17))
            }
            6 => Some(Color::Rgb(digit(0, 2)?, digit(2, 2)?, digit(4, 2)?)),
            _ => None,
        };
    }
    if let Some(inner) = text.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<u8> = inner.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        return match parts[..] {
            [r, g, b] => Some(Color::Rgb(r, g, b)),
            _ => None,
        };
    }
    Some(match text.as_str() {
        "reset" | "default" | "none" | "transparent" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" | "purple" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::White,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        _ => return None,
    })
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

impl Config {
    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE_NAME)
    }

    /// Read the config in `dir`; a missing file is the defaults. Problems
    /// are reported, never fatal.
    pub fn load(dir: &Path) -> (Self, Vec<String>) {
        let mut config = Config {
            dir: dir.to_path_buf(),
            ..Config::default()
        };
        let text = match std::fs::read_to_string(config.path()) {
            Ok(text) => text,
            Err(_) => return (config, Vec::new()),
        };
        let problems = config.apply(&text);
        (config, problems)
    }

    /// Apply a TOML document over the defaults.
    pub fn apply(&mut self, text: &str) -> Vec<String> {
        let mut problems = Vec::new();
        let doc = match text.parse::<DocumentMut>() {
            Ok(doc) => doc,
            Err(e) => return vec![format!("{FILE_NAME}: {e}")],
        };
        if let Some(keys) = doc.get("keys").and_then(Item::as_table_like) {
            for (name, item) in keys.iter() {
                if name == "command" {
                    continue;
                }
                match strings(item) {
                    Some(list) => {
                        self.keys.insert(name.to_string(), list);
                    }
                    None => problems.push(format!("keys.{name}: expected a string or a list of strings")),
                }
            }
            if let Some(commands) = keys.get("command").and_then(Item::as_array_of_tables) {
                for table in commands.iter() {
                    let get = |k: &str| table.get(k).and_then(Item::as_str).map(str::to_string);
                    let (Some(key), Some(command)) = (get("key"), get("command")) else {
                        problems.push("keys.command: needs key and command".into());
                        continue;
                    };
                    let kind = get("type").unwrap_or_else(|| "popup".into());
                    if !matches!(kind.as_str(), "popup" | "pane" | "shell" | "plugin_action" | "plugin_pane") {
                        problems.push(format!("keys.command: unknown type {kind:?}"));
                        continue;
                    }
                    let size = |k: &str| {
                        table.get(k).and_then(|v| {
                            v.as_str()
                                .map(str::to_string)
                                .or_else(|| v.as_integer().map(|n| n.to_string()))
                        })
                    };
                    self.commands.push(Command {
                        key,
                        kind,
                        command,
                        description: get("description"),
                        width: size("width"),
                        height: size("height"),
                    });
                }
            }
        }
        if let Some(theme) = doc.get("theme").and_then(Item::as_table_like) {
            if let Some(name) = theme.get("name").and_then(Item::as_str) {
                if name == "notmux" || Palette::named(name).is_some() {
                    self.theme.name = name.to_string();
                } else {
                    problems.push(format!(
                        "theme.name: unknown theme {name:?} (built in: {})",
                        Palette::NAMES.join(", ")
                    ));
                }
            }
            if let Some(custom) = theme.get("custom").and_then(Item::as_table_like) {
                for (key, value) in custom.iter() {
                    match value.as_str().and_then(parse_color) {
                        Some(color) => self.theme.custom.push((key.to_string(), color)),
                        None => problems.push(format!("theme.custom.{key}: expected #RGB or #RRGGBB")),
                    }
                }
            }
        }
        if let Some(ui) = doc.get("ui").and_then(Item::as_table_like) {
            let flag = |k: &str| ui.get(k).and_then(Item::as_bool);
            let u = &mut self.ui;
            for (key, slot) in [
                ("sidebar_start_collapsed", &mut u.sidebar_start_collapsed),
                ("mouse_capture", &mut u.mouse_capture),
                ("copy_on_select", &mut u.copy_on_select),
                ("confirm_close", &mut u.confirm_close),
                ("prompt_new_tab_name", &mut u.prompt_new_tab_name),
                ("prompt_new_workspace_name", &mut u.prompt_new_workspace_name),
                ("pane_scrollbars", &mut u.pane_scrollbars),
                ("hide_tab_bar_when_single_tab", &mut u.hide_tab_bar_when_single_tab),
                ("show_agent_labels_on_pane_borders", &mut u.show_agent_labels_on_pane_borders),
                ("show_focused_border", &mut u.show_focused_border),
                ("flash_panes", &mut u.flash_panes),
                ("bell", &mut u.bell),
            ] {
                if let Some(v) = flag(key) {
                    *slot = v;
                }
            }
            if let Some(w) = ui.get("sidebar_width").and_then(Item::as_integer) {
                u.sidebar_width = u16::try_from(w)
                    .unwrap_or(26)
                    .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
            }
            // herdr's `validated_sidebar_bounds`: an inverted pair is ignored.
            let bound = |key: &str| {
                ui.get(key)
                    .and_then(Item::as_integer)
                    .and_then(|w| u16::try_from(w).ok())
            };
            let min = bound("sidebar_min_width").unwrap_or(u.sidebar_min_width);
            let max = bound("sidebar_max_width").unwrap_or(u.sidebar_max_width);
            if min <= max {
                u.sidebar_min_width = min;
                u.sidebar_max_width = max;
            }
            if let Some(n) = ui.get("mouse_scroll_lines").and_then(Item::as_integer) {
                u.mouse_scroll_lines = u16::try_from(n).unwrap_or(3).clamp(1, 100);
            }
            match ui.get("pane_borders").and_then(Item::as_str) {
                Some("auto") => u.pane_borders = PaneBorders::Auto,
                Some("always") => u.pane_borders = PaneBorders::Always,
                Some("never") => u.pane_borders = PaneBorders::Never,
                Some(other) => problems.push(format!("ui.pane_borders: unknown {other:?} (auto, always, never)")),
                None => {}
            }
            match ui.get("tab_bar_position").and_then(Item::as_str) {
                Some("top") => u.tab_bar_bottom = false,
                Some("bottom") => u.tab_bar_bottom = true,
                Some(other) => problems.push(format!("ui.tab_bar_position: unknown {other:?} (top, bottom)")),
                None => {}
            }
            match ui.get("status_indicators").and_then(Item::as_str) {
                Some("dots") => u.symbol_indicators = false,
                Some("symbols") => u.symbol_indicators = true,
                Some(other) => problems.push(format!("ui.status_indicators: unknown {other:?} (dots, symbols)")),
                None => {}
            }
            if let Some(toast) = ui.get("toast").and_then(Item::as_table_like) {
                match toast.get("delivery").and_then(Item::as_str) {
                    Some("herdr") => self.ui.toast.delivery = Delivery::Herdr,
                    Some("terminal") => self.ui.toast.delivery = Delivery::Terminal,
                    Some("system") => self.ui.toast.delivery = Delivery::System,
                    Some("off") => self.ui.toast.delivery = Delivery::Off,
                    Some(other) => problems.push(format!(
                        "ui.toast.delivery: unknown {other:?} (herdr, terminal, system, off)"
                    )),
                    None => {}
                }
                if let Some(d) = toast.get("delay_seconds").and_then(Item::as_integer) {
                    self.ui.toast.delay_seconds = u64::try_from(d).unwrap_or(0);
                }
                match toast.get("herdr").and_then(|h| h.get("position")).and_then(Item::as_str) {
                    Some("top-left") => self.ui.toast.position = Corner::TopLeft,
                    Some("top-right") => self.ui.toast.position = Corner::TopRight,
                    Some("bottom-left") => self.ui.toast.position = Corner::BottomLeft,
                    Some("bottom-right") => self.ui.toast.position = Corner::BottomRight,
                    Some(other) => problems.push(format!("ui.toast.herdr.position: unknown {other:?}")),
                    None => {}
                }
            }
            if let Some(sound) = ui.get("sound").and_then(Item::as_table_like) {
                if let Some(v) = sound.get("enabled").and_then(Item::as_bool) {
                    self.ui.sound.enabled = v;
                }
                let path = |k: &str| {
                    sound.get(k).and_then(Item::as_str).map(|p| {
                        let p = expand_home(p);
                        if p.is_relative() { self.dir.join(p) } else { p }
                    })
                };
                self.ui.sound.path = path("path");
                self.ui.sound.done_path = path("done_path");
                self.ui.sound.request_path = path("request_path");
                if let Some(agents) = sound.get("agents").and_then(Item::as_table_like) {
                    for (kind, value) in agents.iter() {
                        match value.as_str() {
                            Some(v @ ("on" | "off" | "default")) => {
                                self.ui.sound.agents.insert(kind.to_string(), v.to_string());
                            }
                            _ => problems.push(format!("ui.sound.agents.{kind}: expected on, off or default")),
                        }
                    }
                }
            }
            if let Some(sidebar) = ui.get("sidebar").and_then(Item::as_table_like) {
                if let Some(agents) = sidebar.get("agents").and_then(Item::as_table_like) {
                    parse_panel(agents, &mut self.ui.sidebar_agents, AGENT_TOKENS, "ui.sidebar.agents", &mut problems);
                }
                if let Some(spaces) = sidebar.get("spaces").and_then(Item::as_table_like) {
                    parse_panel(spaces, &mut self.ui.sidebar_spaces, SPACE_TOKENS, "ui.sidebar.spaces", &mut problems);
                }
            }
        }
        if let Some(experimental) = doc.get("experimental").and_then(Item::as_table_like) {
            if let Some(v) = experimental.get("reveal_hidden_cursor_for_cjk_ime").and_then(Item::as_bool) {
                self.experimental.reveal_hidden_cursor_for_cjk_ime = v;
            }
            if let Some(list) = experimental.get("cjk_ime_agents").and_then(strings) {
                self.experimental.cjk_ime_agents = list;
            }
            if let Some(v) = experimental.get("switch_ascii_input_source_in_prefix").and_then(Item::as_bool) {
                self.experimental.switch_ascii_input_source_in_prefix = v;
            }
            if let Some(v) = experimental.get("kitty_graphics").and_then(Item::as_bool) {
                self.kitty_graphics = v;
            }
        }
        if let Some(v) = doc
            .get("terminal")
            .and_then(|t| t.get("kitty_graphics"))
            .and_then(Item::as_bool)
        {
            self.kitty_graphics = v;
        }
        if let Some(dir) = doc
            .get("worktrees")
            .and_then(|w| w.get("directory"))
            .and_then(Item::as_str)
        {
            self.worktree_directory = Some(dir.to_string());
        }
        problems
    }

    pub fn keymap(&self) -> (Keymap, Vec<String>) {
        let keys: Vec<String> = self.commands.iter().map(|c| c.key.clone()).collect();
        Keymap::with_overrides(&self.keys, &keys)
    }

    pub fn palette(&self) -> Palette {
        let mut palette = if self.theme.name == "notmux" {
            crate::apptheme::palette(&self.app_theme).unwrap_or_default()
        } else {
            Palette::named(&self.theme.name).unwrap_or_default()
        };
        for (key, color) in &self.theme.custom {
            let slot = match key.as_str() {
                "accent" => &mut palette.accent,
                "panel_bg" => &mut palette.panel_bg,
                "sidebar_bg" => &mut palette.sidebar_bg,
                "active_row_bg" => &mut palette.active_row_bg,
                "selection_bg" => &mut palette.selection_bg,
                "surface0" => &mut palette.surface0,
                "surface1" => &mut palette.surface1,
                "surface_dim" => &mut palette.surface_dim,
                "overlay0" => &mut palette.overlay0,
                "overlay1" => &mut palette.overlay1,
                "text" => &mut palette.text,
                "subtext0" => &mut palette.subtext0,
                "mauve" => &mut palette.mauve,
                "green" => &mut palette.green,
                "yellow" => &mut palette.yellow,
                "red" => &mut palette.red,
                "blue" => &mut palette.blue,
                "teal" => &mut palette.teal,
                "peach" => &mut palette.peach,
                _ => continue,
            };
            *slot = *color;
        }
        palette
    }

    pub fn worktree_dir(&self) -> PathBuf {
        match &self.worktree_directory {
            Some(dir) => expand_home(dir),
            None => self.dir.join("worktrees"),
        }
    }

    /// Store `theme.name`, keeping the rest of the file as it is.
    pub fn save_theme(&self, name: &str) -> std::io::Result<()> {
        self.save_setting(&["theme", "name"], Value::from(name))
    }

    /// Store one setting at `path` (tables, then the key: `ui.sound.enabled`
    /// is `["ui", "sound", "enabled"]`), keeping the rest of the file as it
    /// is (herdr's `config::write_edit`).
    pub fn save_setting(&self, path: &[&str], value: Value) -> std::io::Result<()> {
        let invalid = |message: String| std::io::Error::new(std::io::ErrorKind::InvalidData, message);
        let file = self.path();
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut doc = text.parse::<DocumentMut>().map_err(|e| invalid(e.to_string()))?;
        let Some((key, tables)) = path.split_last() else {
            return Err(invalid("no setting named".into()));
        };
        let mut table: &mut dyn toml_edit::TableLike = doc.as_table_mut();
        for name in tables {
            if !table.contains_key(name) {
                let mut new = toml_edit::Table::new();
                new.set_implicit(true);
                table.insert(name, Item::Table(new));
            }
            table = table
                .get_mut(name)
                .and_then(Item::as_table_like_mut)
                .ok_or_else(|| invalid(format!("{} is not a table", path.join("."))))?;
        }
        match table.get_mut(key) {
            // A comment beside the old value stays.
            Some(Item::Value(old)) => {
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            Some(item) => *item = Item::Value(value),
            None => {
                table.insert(key, Item::Value(value));
            }
        }
        std::fs::create_dir_all(&self.dir)?;
        let tmp = file.with_extension("toml.tmp");
        std::fs::write(&tmp, doc.to_string())?;
        std::fs::rename(&tmp, &file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    const SAMPLE: &str = r##"
[keys]
prefix = ["ctrl+a"]
split_vertical = ["prefix+v", "ctrl+alt+d"]
zoom = ""

[[keys.command]]
key = "prefix+alt+g"
type = "popup"
command = "lazygit"
description = "run lazygit"
width = "80%"
height = 20

[[keys.command]]
key = "prefix+t"
type = "teleport"
command = "x"

[theme]
name = "terminal"

[theme.custom]
accent = "#f00"
red = "nope"

[ui]
bell = true

[worktrees]
directory = "/tmp/wt"
"##;

    #[test]
    fn a_herdr_style_config_applies() {
        let mut config = Config::default();
        let problems = config.apply(SAMPLE);
        assert_eq!(
            problems,
            vec![
                "keys.command: unknown type \"teleport\"".to_string(),
                "theme.custom.red: expected #RGB or #RRGGBB".to_string(),
            ]
        );
        assert_eq!(config.commands.len(), 1);
        assert_eq!(config.commands[0].height.as_deref(), Some("20"));
        assert!(config.ui.bell);
        assert_eq!(config.worktree_dir(), PathBuf::from("/tmp/wt"));
        let palette = config.palette();
        assert_eq!(palette.accent, Color::Rgb(255, 0, 0));
        assert_eq!(palette.red, Palette::terminal().red);
        let (keymap, key_problems) = config.keymap();
        assert!(key_problems.is_empty(), "{key_problems:?}");
        assert!(keymap.is_prefix(&KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)));
        assert_eq!(
            keymap.after_prefix(&KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)),
            Some(crate::keymap::Action::Command(0))
        );
        assert_eq!(keymap.after_prefix(&KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)), None);
    }

    #[test]
    fn broken_toml_is_reported_not_fatal() {
        let mut config = Config::default();
        let problems = config.apply("[keys\nprefix=");
        assert_eq!(problems.len(), 1);
        assert_eq!(config, Config::default());
    }

    #[test]
    fn colors_parse() {
        assert_eq!(parse_color("#89b4fa"), Some(Color::Rgb(137, 180, 250)));
        assert_eq!(parse_color("#fff"), Some(Color::Rgb(255, 255, 255)));
        assert_eq!(parse_color("89b4fa"), None);
        assert_eq!(parse_color("#12345"), None);
    }

    #[test]
    fn saving_the_theme_keeps_the_rest() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("nmx-tui-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(FILE_NAME), "# mine\n[ui]\nbell = true\n")?;
        let (config, _) = Config::load(&dir);
        config.save_theme("catppuccin-latte")?;
        let text = std::fs::read_to_string(dir.join(FILE_NAME))?;
        assert!(text.contains("# mine"));
        let (again, problems) = Config::load(&dir);
        assert!(problems.is_empty());
        assert_eq!(again.theme.name, "catppuccin-latte");
        assert!(again.ui.bell);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn settings_are_saved_into_their_tables_keeping_comments() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("nmx-tui-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join(FILE_NAME),
            "[ui]\nstatus_indicators = \"dots\" # mine\nsound = { enabled = true }\n",
        )?;
        let (config, _) = Config::load(&dir);
        config.save_setting(&["ui", "status_indicators"], Value::from("symbols"))?;
        config.save_setting(&["ui", "sound", "enabled"], Value::from(false))?;
        config.save_setting(&["ui", "toast", "delivery"], Value::from("system"))?;
        let text = std::fs::read_to_string(dir.join(FILE_NAME))?;
        assert!(text.contains("# mine"), "{text}");
        let (again, problems) = Config::load(&dir);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(again.ui.symbol_indicators);
        assert!(!again.ui.sound.enabled);
        assert_eq!(again.ui.toast.delivery, Delivery::System);
        // A key where a table should be: refused, the file kept.
        std::fs::write(dir.join(FILE_NAME), "ui = 5\n")?;
        assert!(config.save_setting(&["ui", "bell"], Value::from(true)).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(FILE_NAME))?, "ui = 5\n");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
