//! Remote machines over SSH, as `notmux tui --ssh` reaches them: the app
//! connects with `ssh <host> notmux server bridge` to the session server on
//! the host and shows the host's projects and terminals.
//!
//! - `machines`: the machine list shared with `notmux tui` (`tui-machines`).
//! - `link`: one host's connection, its terminal transport and backend.
//! - `manager`: the `RemoteHosts` entity (connect, reconnect, workspace sync).
//! - `view`: how a host's projects appear in the workspace (pure).
//! - `ops`: what an action on a remote project becomes (pure).
//! - `serve`: this app answering the requests apps on other machines send
//!   to this machine's server.

pub mod link;
pub use notmux_cli::machines;
pub mod manager;
pub mod ops;
pub mod serve;
pub mod view;

pub use manager::RemoteHosts;
