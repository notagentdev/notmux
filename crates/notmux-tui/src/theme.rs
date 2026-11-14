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
        }
    }

    /// A built-in theme by name.
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "catppuccin" | "catppuccin-mocha" => Some(Self::catppuccin()),
            "catppuccin-latte" => Some(Self::catppuccin_latte()),
            "terminal" => Some(Self::terminal()),
            _ => None,
        }
    }

    pub const NAMES: [&'static str; 3] = ["catppuccin", "catppuccin-latte", "terminal"];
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
