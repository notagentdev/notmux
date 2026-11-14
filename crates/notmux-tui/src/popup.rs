//! Popups (herdr's `type = "popup"` commands, `prefix+e`): a terminal on
//! the server, shown floating over the layout. It receives all input,
//! Escape included, until its command exits; the layout does not change.

use crate::layout::PaneRef;
use ratatui::layout::Rect;

/// A popup to open.
#[derive(Clone, Debug, PartialEq)]
pub struct Popup {
    pub command: String,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    /// Cells (`"40"`) or a share of the screen (`"80%"`); default half.
    pub width: Option<String>,
    pub height: Option<String>,
    /// Run on this machine even when the focused terminal is remote
    /// (a local file is being edited).
    pub local: bool,
    /// An argv to run instead of `command` through the shell (plugins).
    pub argv: Option<Vec<String>>,
}

/// An open popup.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenPopup {
    pub pane: PaneRef,
    pub width: Option<String>,
    pub height: Option<String>,
}

const MIN_WIDTH: u16 = 20;
const MIN_HEIGHT: u16 = 5;

fn dimension(spec: Option<&str>, total: u16, minimum: u16) -> u16 {
    let wanted = match spec.map(str::trim) {
        Some(s) if s.ends_with('%') => s
            .trim_end_matches('%')
            .parse::<u16>()
            .ok()
            .map(|p| (u32::from(total) * u32::from(p.min(100)) / 100) as u16),
        Some(s) => s.parse::<u16>().ok(),
        None => None,
    }
    .unwrap_or(total / 2);
    wanted.clamp(minimum.min(total), total)
}

/// The popup's frame (border included), centred in `area`.
pub fn rect(area: Rect, width: Option<&str>, height: Option<&str>) -> Rect {
    let w = dimension(width, area.width, MIN_WIDTH);
    let h = dimension(height, area.height, MIN_HEIGHT);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

pub fn shell_program() -> String {
    if cfg!(windows) {
        "cmd.exe".into()
    } else {
        "sh".into()
    }
}

/// The argv that runs `command` through the shell.
pub fn shell_argv(command: &str) -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd.exe".into(), "/d".into(), "/c".into(), command.into()]
    } else {
        vec!["sh".into(), "-c".into(), command.into()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_accept_cells_percentages_and_clamp() {
        let area = Rect::new(0, 0, 100, 40);
        assert_eq!(rect(area, None, None), Rect::new(25, 10, 50, 20));
        assert_eq!(rect(area, Some("80%"), Some("80%")), Rect::new(10, 4, 80, 32));
        assert_eq!(rect(area, Some("30"), Some("300")), Rect::new(35, 0, 30, 40));
        assert_eq!(rect(area, Some("2"), Some("1")).width, MIN_WIDTH);
        assert_eq!(rect(Rect::new(0, 0, 10, 3), Some("50"), None), Rect::new(0, 0, 10, 3));
    }
}
