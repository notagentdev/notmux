//! UI colors. The default is Catppuccin Mocha; `terminal` follows the outer
//! terminal's ANSI palette. Values as in herdr's built-in themes.

use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// Primary accent (highlight, active borders).
    pub accent: Color,
    /// Tab bar, floating panels, overlays.
    pub panel_bg: Color,
    pub sidebar_bg: Color,
    /// The active workspace and focused agent rows.
    pub active_row_bg: Color,
    /// The navigate-mode cursor row.
    pub selection_bg: Color,
    pub surface0: Color,
    pub surface1: Color,
    /// Separators.
    pub surface_dim: Color,
    /// Muted text.
    pub overlay0: Color,
    pub overlay1: Color,
    pub text: Color,
    /// Subdued text.
    pub subtext0: Color,
    /// Branch names.
    pub mauve: Color,
    /// Idle.
    pub green: Color,
    /// Working.
    pub yellow: Color,
    /// Blocked.
    pub red: Color,
    pub blue: Color,
    /// Done (unseen).
    pub teal: Color,
    /// Warnings.
    pub peach: Color,
    /// Agent state colors when they differ from the defaults (app theme).
    pub status: Option<StatusColors>,
    /// The terminal palette to draw panes with; `None`: the outer terminal's.
    pub terminal: Option<TerminalColors>,
    /// Indicators as the NotMux app draws them (spinner while working,
    /// nothing when idle).
    pub app_style: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusColors {
    pub working: Color,
    pub blocked: Color,
    pub done: Color,
    pub idle: Color,
    pub unknown: Color,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerminalColors {
    /// Black, red, green, yellow, blue, magenta, cyan, white, then bright.
    pub ansi: [Color; 16],
    pub foreground: Color,
    pub background: Color,
}

/// The spinner the app shows for a working agent, as text frames.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn spinner_frame() -> &'static str {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    SPINNER[(millis / 100) as usize % SPINNER.len()]
}

impl Palette {
    pub fn catppuccin() -> Self {
        Self {
            accent: Color::Rgb(137, 180, 250),
            panel_bg: Color::Rgb(24, 24, 37),
            sidebar_bg: Color::Reset,
            active_row_bg: Color::Rgb(30, 30, 46),
            selection_bg: Color::Rgb(49, 50, 68),
            surface0: Color::Rgb(49, 50, 68),
            surface1: Color::Rgb(69, 71, 90),
            surface_dim: Color::Rgb(30, 30, 46),
            overlay0: Color::Rgb(108, 112, 134),
            overlay1: Color::Rgb(127, 132, 156),
            text: Color::Rgb(205, 214, 244),
            subtext0: Color::Rgb(166, 173, 200),
            mauve: Color::Rgb(203, 166, 247),
            green: Color::Rgb(166, 227, 161),
            yellow: Color::Rgb(249, 226, 175),
            red: Color::Rgb(243, 139, 168),
            blue: Color::Rgb(137, 180, 250),
            teal: Color::Rgb(148, 226, 213),
            peach: Color::Rgb(250, 179, 135),
            status: None,
            terminal: None,
            app_style: false,
        }
    }

    pub fn catppuccin_latte() -> Self {
        Self {
            accent: Color::Rgb(30, 102, 245),
            panel_bg: Color::Rgb(239, 241, 245),
            sidebar_bg: Color::Reset,
            active_row_bg: Color::Rgb(230, 233, 239),
            selection_bg: Color::Rgb(189, 208, 245),
            surface0: Color::Rgb(204, 208, 218),
            surface1: Color::Rgb(188, 192, 204),
            surface_dim: Color::Rgb(230, 233, 239),
            overlay0: Color::Rgb(156, 160, 176),
            overlay1: Color::Rgb(140, 143, 161),
            text: Color::Rgb(76, 79, 105),
            subtext0: Color::Rgb(108, 111, 133),
            mauve: Color::Rgb(136, 57, 239),
            green: Color::Rgb(64, 160, 43),
            yellow: Color::Rgb(223, 142, 29),
            red: Color::Rgb(210, 15, 57),
            blue: Color::Rgb(30, 102, 245),
            teal: Color::Rgb(23, 146, 153),
            peach: Color::Rgb(254, 100, 11),
            status: None,
            terminal: None,
            app_style: false,
        }
    }

    pub fn terminal() -> Self {
        Self {
            accent: Color::Blue,
            panel_bg: Color::Reset,
            sidebar_bg: Color::Reset,
            active_row_bg: Color::DarkGray,
            selection_bg: Color::Reset,
            surface0: Color::Reset,
            surface1: Color::DarkGray,
            surface_dim: Color::DarkGray,
            overlay0: Color::Gray,
            overlay1: Color::White,
            text: Color::Reset,
            subtext0: Color::Gray,
            mauve: Color::Gray,
            green: Color::Green,
            yellow: Color::Yellow,
            red: Color::LightRed,
            blue: Color::Blue,
            teal: Color::Cyan,
            peach: Color::Yellow,
            status: None,
            terminal: None,
            app_style: false,
        }
    }

    /// A herdr built-in (`app/state.rs`) from its colors in field order:
    /// accent, panel_bg, active_row_bg, selection_bg, surface0, surface1,
    /// surface_dim, overlay0, overlay1, text, subtext0, mauve, green, yellow,
    /// red, blue, teal, peach. The sidebar keeps the terminal's background.
    fn herdr(c: [(u8, u8, u8); 18]) -> Self {
        let rgb = |i: usize| Color::Rgb(c[i].0, c[i].1, c[i].2);
        Self {
            accent: rgb(0),
            panel_bg: rgb(1),
            sidebar_bg: Color::Reset,
            active_row_bg: rgb(2),
            selection_bg: rgb(3),
            surface0: rgb(4),
            surface1: rgb(5),
            surface_dim: rgb(6),
            overlay0: rgb(7),
            overlay1: rgb(8),
            text: rgb(9),
            subtext0: rgb(10),
            mauve: rgb(11),
            green: rgb(12),
            yellow: rgb(13),
            red: rgb(14),
            blue: rgb(15),
            teal: rgb(16),
            peach: rgb(17),
            status: None,
            terminal: None,
            app_style: false,
        }
    }

    /// A built-in theme by name, with herdr's aliases
    /// (`canonical_theme_name`); `notmux` is the app's theme (resolved by
    /// the config with the app's selected theme).
    pub fn named(name: &str) -> Option<Self> {
        Some(match name.to_lowercase().replace([' ', '_'], "-").as_str() {
            "catppuccin" | "catppuccin-mocha" => Self::catppuccin(),
            "catppuccin-latte" | "latte" | "light" => Self::catppuccin_latte(),
            "terminal" => Self::terminal(),
            "tokyo-night" | "tokyonight" => Self::herdr([
                (122, 162, 247), (26, 27, 38), (35, 38, 54), (45, 54, 80), (36, 40, 59), (65, 72, 104),
                (26, 27, 38), (86, 95, 137), (105, 113, 150), (192, 202, 245), (169, 177, 214), (187, 154, 247),
                (158, 206, 106), (224, 175, 104), (247, 118, 142), (122, 162, 247), (125, 207, 255), (255, 158, 100),
            ]),
            "tokyo-night-day" | "tokyo-day" | "tokyonight-day" => Self::herdr([
                (46, 125, 233), (225, 226, 231), (210, 211, 218), (182, 202, 231), (196, 200, 218), (168, 174, 203),
                (210, 211, 218), (137, 144, 179), (104, 112, 154), (55, 96, 191), (97, 114, 176), (120, 71, 189),
                (88, 117, 57), (140, 108, 62), (245, 42, 101), (46, 125, 233), (17, 140, 116), (177, 92, 0),
            ]),
            "dracula" => Self::herdr([
                (189, 147, 249), (40, 42, 54), (55, 60, 82), (70, 63, 93), (68, 71, 90), (98, 114, 164),
                (40, 42, 54), (98, 114, 164), (130, 140, 180), (248, 248, 242), (210, 210, 220), (255, 121, 198),
                (80, 250, 123), (241, 250, 140), (255, 85, 85), (139, 233, 253), (139, 233, 253), (255, 184, 108),
            ]),
            "nord" => Self::herdr([
                (136, 192, 208), (46, 52, 64), (67, 76, 94), (64, 80, 93), (59, 66, 82), (67, 76, 94),
                (46, 52, 64), (76, 86, 106), (100, 110, 130), (236, 239, 244), (216, 222, 233), (180, 142, 173),
                (163, 190, 140), (235, 203, 139), (191, 97, 106), (129, 161, 193), (143, 188, 187), (208, 135, 112),
            ]),
            "gruvbox" | "gruvbox-dark" => Self::herdr([
                (215, 153, 33), (40, 40, 40), (50, 49, 48), (75, 63, 39), (60, 56, 54), (80, 73, 69),
                (40, 40, 40), (146, 131, 116), (168, 153, 132), (235, 219, 178), (213, 196, 161), (211, 134, 155),
                (184, 187, 38), (250, 189, 47), (251, 73, 52), (131, 165, 152), (142, 192, 124), (254, 128, 25),
            ]),
            "gruvbox-light" => Self::herdr([
                (7, 102, 120), (251, 241, 199), (242, 229, 188), (235, 219, 178), (235, 219, 178), (213, 196, 161),
                (242, 229, 188), (146, 131, 116), (124, 111, 100), (60, 56, 54), (80, 73, 69), (143, 63, 113),
                (121, 116, 14), (181, 118, 20), (157, 0, 6), (7, 102, 120), (66, 123, 88), (175, 58, 3),
            ]),
            "one-dark" | "onedark" => Self::herdr([
                (97, 175, 239), (40, 44, 52), (49, 54, 64), (51, 70, 89), (44, 49, 58), (62, 68, 81),
                (40, 44, 52), (92, 99, 112), (115, 122, 135), (171, 178, 191), (150, 156, 168), (198, 120, 221),
                (152, 195, 121), (229, 192, 123), (224, 108, 117), (97, 175, 239), (86, 182, 194), (209, 154, 102),
            ]),
            "one-light" | "onelight" => Self::herdr([
                (64, 120, 242), (250, 250, 250), (216, 219, 226), (205, 219, 248), (240, 240, 241), (229, 229, 230),
                (245, 245, 246), (160, 161, 167), (104, 107, 119), (56, 58, 66), (104, 107, 119), (166, 38, 164),
                (80, 161, 79), (193, 132, 1), (228, 86, 73), (64, 120, 242), (1, 132, 188), (152, 104, 1),
            ]),
            "solarized" | "solarized-dark" => Self::herdr([
                (38, 139, 210), (0, 43, 54), (22, 75, 87), (8, 62, 85), (7, 54, 66), (88, 110, 117),
                (0, 43, 54), (88, 110, 117), (101, 123, 131), (147, 161, 161), (131, 148, 150), (211, 54, 130),
                (133, 153, 0), (181, 137, 0), (220, 50, 47), (38, 139, 210), (42, 161, 152), (203, 75, 22),
            ]),
            "solarized-light" => Self::herdr([
                (38, 139, 210), (253, 246, 227), (238, 232, 213), (201, 220, 223), (238, 232, 213), (147, 161, 161),
                (238, 232, 213), (147, 161, 161), (88, 110, 117), (101, 123, 131), (131, 148, 150), (211, 54, 130),
                (133, 153, 0), (181, 137, 0), (220, 50, 47), (38, 139, 210), (42, 161, 152), (203, 75, 22),
            ]),
            "kanagawa" => Self::herdr([
                (126, 156, 216), (31, 31, 40), (54, 54, 70), (50, 56, 75), (42, 42, 55), (54, 54, 70),
                (31, 31, 40), (114, 113, 105), (135, 134, 125), (220, 215, 186), (200, 195, 170), (149, 127, 184),
                (118, 148, 106), (192, 163, 110), (195, 64, 67), (126, 156, 216), (127, 180, 202), (255, 160, 102),
            ]),
            "kanagawa-lotus" | "lotus" => Self::herdr([
                (77, 105, 155), (242, 236, 188), (213, 206, 163), (220, 213, 172), (220, 213, 172), (201, 203, 209),
                (213, 206, 163), (160, 156, 172), (138, 137, 128), (84, 84, 100), (67, 67, 108), (98, 76, 131),
                (111, 137, 78), (119, 113, 63), (200, 64, 83), (77, 105, 155), (78, 140, 162), (204, 109, 0),
            ]),
            "rose-pine" | "rosepine" => Self::herdr([
                (196, 167, 231), (25, 23, 36), (38, 35, 58), (59, 52, 75), (31, 29, 46), (38, 35, 58),
                (38, 35, 58), (110, 106, 134), (144, 140, 170), (224, 222, 244), (200, 197, 220), (196, 167, 231),
                (49, 116, 143), (246, 193, 119), (235, 111, 146), (49, 116, 143), (156, 207, 216), (234, 154, 151),
            ]),
            "rose-pine-dawn" | "rosepine-dawn" | "dawn" => Self::herdr([
                (144, 122, 169), (250, 244, 237), (227, 217, 207), (242, 233, 225), (242, 233, 225), (255, 250, 243),
                (242, 233, 225), (152, 147, 165), (121, 117, 147), (70, 66, 97), (121, 117, 147), (144, 122, 169),
                (40, 105, 131), (234, 157, 52), (180, 99, 122), (40, 105, 131), (86, 148, 159), (215, 130, 126),
            ]),
            "vesper" => Self::herdr([
                (255, 199, 153), (26, 26, 26), (16, 16, 16), (35, 35, 35), (35, 35, 35), (40, 40, 40),
                (16, 16, 16), (92, 92, 92), (126, 126, 126), (255, 255, 255), (160, 160, 160), (255, 209, 168),
                (153, 255, 228), (255, 199, 153), (255, 128, 128), (176, 176, 176), (102, 221, 204), (255, 199, 153),
            ]),
            _ => return None,
        })
    }

    /// The names the settings offer: `notmux` follows the app, then
    /// herdr's built-ins in its order (`THEME_NAMES`).
    pub const NAMES: [&'static str; 19] = [
        "notmux",
        "catppuccin",
        "catppuccin-latte",
        "terminal",
        "tokyo-night",
        "tokyo-night-day",
        "dracula",
        "nord",
        "gruvbox",
        "gruvbox-light",
        "one-dark",
        "one-light",
        "solarized",
        "solarized-light",
        "kanagawa",
        "kanagawa-lotus",
        "rose-pine",
        "rose-pine-dawn",
        "vesper",
    ];
}

impl Default for Palette {
    fn default() -> Self {
        Self::catppuccin()
    }
}

/// An agent's semantic state, as the sidebar shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentStatus {
    Unknown,
    Idle,
    Working,
    /// Finished while nobody looked.
    Done,
    Blocked,
}

impl AgentStatus {
    pub fn from_state(state: &str) -> Self {
        match state {
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "idle" => Self::Idle,
            _ => Self::Unknown,
        }
    }

    /// The indicator for this state: the app's (spinner while working,
    /// nothing when idle) with the app theme, else herdr's `dots` or
    /// `symbols`.
    pub fn indicator(self, palette: &Palette, symbols: bool) -> &'static str {
        if palette.app_style {
            return match self {
                Self::Working => spinner_frame(),
                Self::Idle => "",
                Self::Blocked | Self::Done | Self::Unknown => "●",
            };
        }
        self.icon(symbols)
    }

    /// herdr's indicators: `dots` (default) or `symbols`.
    pub fn icon(self, symbols: bool) -> &'static str {
        match (symbols, self) {
            (false, Self::Working | Self::Blocked | Self::Done) => "●",
            (false, Self::Idle) | (true, Self::Idle) => "○",
            (_, Self::Unknown) => "·",
            (true, Self::Blocked) => "×",
            (true, Self::Working) => "◐",
            (true, Self::Done) => "✓",
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
        }
    }

    pub fn color(self, palette: &Palette) -> Color {
        if let Some(s) = palette.status {
            return match self {
                Self::Working => s.working,
                Self::Blocked => s.blocked,
                Self::Done => s.done,
                Self::Idle => s.idle,
                Self::Unknown => s.unknown,
            };
        }
        match self {
            Self::Working => palette.yellow,
            Self::Blocked => palette.red,
            Self::Done => palette.teal,
            Self::Idle => palette.green,
            Self::Unknown => palette.overlay0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_rank_by_urgency() {
        let mut states = vec![
            AgentStatus::Idle,
            AgentStatus::Blocked,
            AgentStatus::Unknown,
            AgentStatus::Done,
            AgentStatus::Working,
        ];
        states.sort();
        assert_eq!(states.last(), Some(&AgentStatus::Blocked));
        assert_eq!(states.first(), Some(&AgentStatus::Unknown));
        assert_eq!(AgentStatus::from_state("working"), AgentStatus::Working);
        assert_eq!(AgentStatus::from_state("?"), AgentStatus::Unknown);
    }
}
