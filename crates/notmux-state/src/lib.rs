//! notmux-state — Pure data types for workspace state.
//!
//! Holds the serializable data structures that describe a workspace:
//! projects, folders, layouts (re-exported from `notmux-layout`), worktree
//! metadata, hook terminals, and lifecycle hooks configuration. No GPUI,
//! no behavior beyond a few pure helpers.

mod hooks_config;
pub mod registry;
mod toast;
mod transient;
mod workspace_data;

pub use hooks_config::{HooksConfig, ProjectHooks, TerminalHooks, WorktreeHooks};
pub use toast::{Toast, ToastLevel};
pub use transient::{DropZone, FocusedTerminalState, PendingWorktreeClose};
pub use notmux_layout::{LayoutNode, PinnedNode, SplitDirection};
pub use workspace_data::{
    FolderData, HookTerminalEntry, HookTerminalStatus, ProjectData, WorkspaceData,
    WorktreeMetadata, is_bash_prompt_title,
};
