pub mod remote_connect_dialog;
pub mod remote_context_menu;

pub use remote_connect_dialog::{RemoteConnectDialog, RemoteConnectDialogEvent};
pub use remote_context_menu::{RemoteContextMenu, RemoteContextMenuEvent};

gpui::actions!(notmux_views_remote, [Cancel]);
