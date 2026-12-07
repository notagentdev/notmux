//! NotMux session server: a long-lived process that owns the PTYs, so
//! terminals and the agents in them keep running while no window is open.
//!
//! - `protocol`: framing and messages, shared by both sides.
//! - `transport`: Unix socket, or loopback TCP with a token (Windows).
//! - `host`: the server (`notmux server run`).
//! - `pty`: the server's PTYs (raw descriptors on Unix, ConPTY on Windows).
//! - `state`: what is saved to restore terminals after a restart.
//! - `handoff`: passing running terminals to an upgraded server (Unix).
//! - `client`: connecting, reconnecting, starting the server, SSH bridge.
//!
//! The app uses it through `PtyManager` with `SessionBackend::Server`.

pub mod client;
#[cfg(unix)]
pub mod fds;
#[cfg(unix)]
pub mod handoff;
pub mod host;
pub mod lifecycle;
pub mod protocol;
pub mod pty;
pub mod shown;
pub mod state;
pub mod transport;

pub use client::{ClientEvent, LocalServer, ServerClient, ServerIdentity, SshLink, socket_in};
pub use shown::ShownTerminal;
pub use protocol::{SpawnSpec, TermSize, TerminalInfo};
