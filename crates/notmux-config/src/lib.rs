//! Settings (`settings.json`), workspace persistence (`workspace.json`) and
//! named sessions. No GPUI: the `notmux` CLI and session server use them too.
//! `notmux-workspace` re-exports these modules for the app.

pub mod persistence;
pub mod sessions;
pub mod settings;

/// The data types these modules persist, under the path they had in
/// `notmux-workspace` (`crate::state::*`).
pub mod state {
    pub use notmux_layout::{LayoutNode, PinnedNode, SplitDirection};
    pub use notmux_state::{
        FolderData, HookTerminalEntry, HookTerminalStatus, ProjectData, WorkspaceData,
        WorktreeMetadata,
    };
}
