mod colors;
mod types;

pub use colors::{DARK_THEME, LIGHT_THEME, ThemeColors};
pub use types::FolderColor;

/// The default theme name used on first launch (no prior settings) and as
/// fallback when a persisted theme fails to load — same as notagent.
pub const DEFAULT_THEME_NAME: &str = "dark";
