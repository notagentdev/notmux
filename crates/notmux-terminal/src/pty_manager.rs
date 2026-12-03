#[cfg(not(windows))]
use crate::session_backend::get_extended_path;
use crate::session_backend::{ResolvedBackend, SessionBackend};
use crate::shell_config::ShellType;
use anyhow::Result;
use async_channel::{Receiver, Sender};
use parking_lot::Mutex;
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
const CLAUDE_WRAPPER: &str = include_str!("../../../resources/bin/notmux-claude-wrapper");
const CODEX_WRAPPER: &str = include_str!("../../../resources/bin/notmux-codex-wrapper");

// Generated zsh ZDOTDIR init files (see `agent_hook_zsh_dir`). `__SHELL__` /
// `__SHIM__` are replaced with the absolute notmux shell-init / shim dirs.
#[cfg(not(windows))]
const ZSHENV_TEMPLATE: &str = r#"# notmux: generated — do not edit.
# Guard against NOTMUX_REAL_ZDOTDIR pointing at this generated dir (nested
# notmux / stale env) — sourcing ourselves would recurse forever.
if [ "$NOTMUX_REAL_ZDOTDIR" = "__SHELL__" ]; then unset NOTMUX_REAL_ZDOTDIR; fi
[ -n "$NOTMUX_REAL_ZDOTDIR" ] && [ -f "$NOTMUX_REAL_ZDOTDIR/.zshenv" ] && source "$NOTMUX_REAL_ZDOTDIR/.zshenv"
if [ -n "${ZDOTDIR:-}" ] && [ "$ZDOTDIR" != "__SHELL__" ]; then export NOTMUX_REAL_ZDOTDIR="$ZDOTDIR"; fi
if [ -z "${NOTMUX_REAL_ZDOTDIR:-}" ]; then export NOTMUX_REAL_ZDOTDIR="$HOME"; fi
if [ -z "${HISTFILE:-}" ]; then export HISTFILE="$NOTMUX_REAL_ZDOTDIR/.zsh_history"; fi
export ZDOTDIR="__SHELL__"
"#;
#[cfg(not(windows))]
const ZPROFILE_TEMPLATE: &str = r#"# notmux: generated — do not edit.
[ "$NOTMUX_REAL_ZDOTDIR" != "__SHELL__" ] && [ -f "$NOTMUX_REAL_ZDOTDIR/.zprofile" ] && source "$NOTMUX_REAL_ZDOTDIR/.zprofile"
"#;
#[cfg(not(windows))]
const ZSHRC_TEMPLATE: &str = r#"# notmux: generated — do not edit.
[ "$NOTMUX_REAL_ZDOTDIR" != "__SHELL__" ] && [ -f "$NOTMUX_REAL_ZDOTDIR/.zshrc" ] && source "$NOTMUX_REAL_ZDOTDIR/.zshrc"
# Ensure the agent shim dir wins even after the user's rc reordered PATH.
case "$PATH" in
  "__SHIM__:"*|"__SHIM__") ;;
  *) export PATH="__SHIM__:$PATH" ;;
esac
rehash 2>/dev/null || hash -r 2>/dev/null || true
"#;
#[cfg(not(windows))]
const ZLOGIN_TEMPLATE: &str = r#"# notmux: generated — do not edit.
[ "$NOTMUX_REAL_ZDOTDIR" != "__SHELL__" ] && [ -f "$NOTMUX_REAL_ZDOTDIR/.zlogin" ] && source "$NOTMUX_REAL_ZDOTDIR/.zlogin"
"#;

/// Base config dir used for the agent hook shim + shell-init files.
/// `NOTMUX_CONFIG_DIR` overrides; otherwise `$HOME/.config/notmux`.
fn agent_hook_base_dir() -> Option<std::path::PathBuf> {
    if let Ok(config) = std::env::var("NOTMUX_CONFIG_DIR")
        && !config.is_empty()
    {
        return Some(std::path::PathBuf::from(config));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| std::path::PathBuf::from(home).join(".config").join("notmux"))
}

fn write_if_changed(path: &std::path::Path, content: &str, _mode: u32) {
    let needs_write = match std::fs::read_to_string(path) {
        Ok(existing) => existing != content,
        Err(_) => true,
    };
    if needs_write {
        let _ = std::fs::write(path, content);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(_mode));
        }
    }
}

/// Install the per-terminal `claude`/`codex` wrapper shims and return their dir.
fn agent_hook_shim_dir() -> Option<std::path::PathBuf> {
    let dir = agent_hook_base_dir()?.join("shims");
    let _ = std::fs::create_dir_all(&dir);
    write_if_changed(&dir.join("claude"), CLAUDE_WRAPPER, 0o755);
    // codex keeps its persistent, pre-trusted hooks (notmux-hooks
    // `install_codex`); this shim injects no hooks, it only adds
    // `--no-daemon` so they run in this pane's environment instead of the
    // shared daemon's (which records every session under one pane).
    write_if_changed(&dir.join("codex"), CODEX_WRAPPER, 0o755);
    Some(dir)
}

/// Install a zsh ZDOTDIR whose `.zshrc` sources the user's rc and *then*
/// re-prepends the agent shim dir to PATH, and return that dir.
///
/// Setting PATH at spawn time is not enough: an interactive zsh re-sources the
/// user's `.zshrc`/`.zprofile`, which usually re-prepend Homebrew/asdf/... ahead
/// of our shim dir, so `claude`/`codex` resolve to the real binary and the
/// wrapper never runs. Pointing ZDOTDIR at our own dir lets us run *after* the
/// user's rc.
#[cfg(not(windows))]
fn agent_hook_zsh_dir(shim_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let shell_dir = agent_hook_base_dir()?.join("shell");
    let _ = std::fs::create_dir_all(&shell_dir);
    let shim = shim_dir.display().to_string();
    let shell = shell_dir.display().to_string();
    write_if_changed(
        &shell_dir.join(".zshenv"),
        &ZSHENV_TEMPLATE.replace("__SHELL__", &shell),
        0o644,
    );
    write_if_changed(&shell_dir.join(".zprofile"), ZPROFILE_TEMPLATE, 0o644);
    write_if_changed(
        &shell_dir.join(".zshrc"),
        &ZSHRC_TEMPLATE.replace("__SHIM__", &shim),
        0o644,
    );
    write_if_changed(&shell_dir.join(".zlogin"), ZLOGIN_TEMPLATE, 0o644);
    Some(shell_dir)
}

/// Trait for broadcasting PTY output to external consumers (e.g. remote WebSocket clients).
/// Implementations must be thread-safe as this is called from PTY reader threads.
pub trait PtyOutputSink: Send + Sync {
    /// Borrowed data: implementations copy only when someone is listening,
    /// so the hot PTY reader path doesn't clone every chunk unconditionally.
    fn publish(&self, terminal_id: &str, data: &[u8]);
    fn publish_resize(&self, _terminal_id: String, _cols: u16, _rows: u16) {}
}

/// Events from PTY processes
#[derive(Debug)]
pub enum PtyEvent {
    /// Data received from PTY
    Data { terminal_id: String, data: Vec<u8> },
    /// Output history the session server replays on re-attach. Feed it to
    /// the emulator with `Terminal::process_replayed_output`, which keeps
    /// it from answering terminal queries contained in it.
    Replay { terminal_id: String, data: Vec<u8> },
    /// PTY process exited
    Exit {
        terminal_id: String,
        exit_code: Option<u32>,
    },
    /// An event of the session server's agent orchestration (JSON), or
    /// `None` after a reconnect: the app should ask for the current state.
    Orchestration { body: Option<String> },
}

/// Shared shutdown coordination between reader/writer threads
struct PtyShutdownState {
    broken: AtomicBool,
    terminal_id: String,
    /// Managed terminals only: the exit code the waiter thread observed
    /// through `Child::wait` (`Some(None)` for a signal death).
    exit_status: Mutex<Option<Option<u32>>>,
    /// Managed terminals only: whether `PtyEvent::Exit` was already sent,
    /// by the reader (after EOF) or by the waiter (when the PTY stays open).
    exit_reported: AtomicBool,
}

impl PtyShutdownState {
    fn new(terminal_id: String) -> Self {
        Self {
            broken: AtomicBool::new(false),
            terminal_id,
            exit_status: Mutex::new(None),
            exit_reported: AtomicBool::new(false),
        }
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    fn mark_broken(&self) {
        self.broken.store(true, Ordering::Relaxed);
    }

    /// Managed terminals: claim the right to send the single exit event.
    fn claim_exit_report(&self) -> bool {
        !self.exit_reported.swap(true, Ordering::SeqCst)
    }

    /// Managed terminals: block up to `limit` for the waiter's exit status.
    fn wait_exit_status(&self, limit: std::time::Duration) -> Option<Option<u32>> {
        let start = std::time::Instant::now();
        loop {
            if let Some(status) = *self.exit_status.lock() {
                return Some(status);
            }
            if start.elapsed() >= limit {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// The process behind a handle. Shells keep the child itself; managed
/// launches hand the child to a waiter thread and keep only a killer.
enum ChildSlot {
    Owned(Box<dyn Child + Send + Sync>),
    Waited(Box<dyn ChildKiller + Send + Sync>),
}

impl ChildSlot {
    fn kill(&mut self) -> std::io::Result<()> {
        match self {
            ChildSlot::Owned(child) => child.kill(),
            ChildSlot::Waited(killer) => killer.kill(),
        }
    }
}

/// Reserved orchestration variables. A managed launch sets them; every
/// other terminal has them cleared so a shell opened from a worker pane
/// cannot impersonate the worker.
pub const MANAGED_ENV: [&str; 5] = notmux_core::orchestration::RESERVED_ENV;

/// Session variables Claude Code exports into its subprocesses. Inherited
/// by a nested NotMux, they would make a managed Claude worker believe it
/// is a child session of whatever launched NotMux.
const INHERITED_AGENT_SESSION_ENV: [&str; 8] = [
    "CLAUDECODE",
    "CLAUDE_CODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_PARENT_SESSION_ID",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_SSE_PORT",
];

/// How long the reader waits after EOF for the waiter's exit status
/// before it reports the exit without a code.
const MANAGED_EOF_STATUS_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
/// How long the waiter gives the reader to drain output and report the
/// exit before it reports itself (a grandchild may keep the PTY open).
const MANAGED_EXIT_DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Extract a human-readable message from a panic payload
fn format_panic(payload: &dyn std::any::Any) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Handle to a single PTY process
struct PtyHandle {
    master: Box<dyn MasterPty + Send>,
    child: ChildSlot,
    /// The spawned process ID, captured at spawn time.
    pid: Option<u32>,
    /// Managed launches run an executable directly: no shell, no session
    /// backend, exit observed through `Child::wait`.
    managed: bool,
    /// Channel to send input to the writer thread
    input_tx: mpsc::Sender<Vec<u8>>,
    reader_handle: Option<JoinHandle<()>>,
    writer_handle: Option<JoinHandle<()>>,
    /// Managed launches only: the thread blocked in `Child::wait`.
    waiter_handle: Option<JoinHandle<()>>,
    shutdown: Arc<PtyShutdownState>,
    /// WSL distro name if this terminal runs inside WSL (Windows only)
    #[cfg(windows)]
    wsl_distro: Option<String>,
    /// Resolved session backend for WSL terminals (Windows only)
    #[cfg(windows)]
    wsl_backend: Option<ResolvedBackend>,
}

/// Manages all PTY processes
pub struct PtyManager {
    terminals: Arc<Mutex<HashMap<String, PtyHandle>>>,
    event_tx: Sender<PtyEvent>,
    /// Session backend for persistence (tmux/screen/none)
    session_backend: ResolvedBackend,
    /// Raw user preference (needed for WSL per-terminal resolution)
    #[cfg(windows)]
    session_backend_preference: SessionBackend,
    /// Optional sink for streaming PTY output to external consumers (e.g. remote clients).
    /// Publishing happens directly from reader threads to avoid UI event loop latency.
    output_sink: Arc<Mutex<Option<Arc<dyn PtyOutputSink>>>>,
    /// Session server mode: the PTYs live in `notmux server`; this manager
    /// only forwards to it. `None` when running PTYs in-process.
    server: Option<Arc<crate::pty_server::ServerClient>>,
    /// Terminals this manager runs on the session server.
    server_terminals: Mutex<HashMap<String, ServerTerminal>>,
    /// The connected server runs another NotMux version (it still had
    /// terminals, so it was kept).
    server_version_mismatch: bool,
}

/// A terminal hosted by the session server, as seen by this manager.
#[derive(Debug, Clone, Copy)]
struct ServerTerminal {
    pid: Option<u32>,
    managed: bool,
    /// Re-attached to an already running process; the server replays its
    /// recent output.
    reattached: bool,
    /// Started again from the server's restorable state (after a server
    /// restart or stop): the server resumes its agent itself.
    restored: bool,
}

/// What the session server knows about a terminal id.
enum ServerAttach {
    /// Running: attached.
    Live,
    /// Restorable after a server restart or stop; start it again under its id.
    Restorable,
    /// Unknown, or ended (and forgotten).
    Absent,
}

impl PtyManager {
    /// Create a new PTY manager with the specified session backend
    pub fn new(backend: SessionBackend) -> (Self, Receiver<PtyEvent>) {
        let (tx, rx) = async_channel::bounded(4096);
        let session_backend = backend.resolve();

        if session_backend.supports_persistence() {
            log::info!("Session persistence enabled with {:?}", session_backend);
        }

        // Clean up stale dtach sockets from previous crashes
        #[cfg(unix)]
        if matches!(session_backend, ResolvedBackend::Dtach) {
            std::thread::Builder::new()
                .name("dtach-socket-gc".into())
                .spawn(|| {
                    crate::session_backend::cleanup_stale_dtach_sockets();
                })
                .ok();
        }

        (
            Self {
                terminals: Arc::new(Mutex::new(HashMap::new())),
                event_tx: tx,
                session_backend,
                #[cfg(windows)]
                session_backend_preference: backend,
                output_sink: Arc::new(Mutex::new(None)),
                server: None,
                server_terminals: Mutex::new(HashMap::new()),
                server_version_mismatch: false,
            },
            rx,
        )
    }

    /// Create a manager whose PTYs live in the session server, starting the
    /// server when none runs. When the server cannot be reached the manager
    /// runs PTYs in-process instead (logged), so the app always starts.
    pub fn new_with_server(server: &crate::pty_server::LocalServer) -> (Self, Receiver<PtyEvent>) {
        use crate::pty_server::ClientEvent;

        let (mut manager, rx) = Self::new(SessionBackend::None);
        let tx = manager.event_tx.clone();
        let sink = manager.output_sink.clone();
        let on_event = move |event: ClientEvent| match event {
            ClientEvent::Data {
                terminal_id,
                bytes,
                replay: true,
            } => {
                let _ = tx.send_blocking(PtyEvent::Replay {
                    terminal_id,
                    data: bytes,
                });
            }
            ClientEvent::Data {
                terminal_id,
                bytes,
                replay: false,
            } => {
                if let Some(sink) = sink.lock().clone() {
                    sink.publish(&terminal_id, &bytes);
                }
                let _ = tx.send_blocking(PtyEvent::Data {
                    terminal_id,
                    data: bytes,
                });
            }
            ClientEvent::Exited {
                terminal_id,
                exit_code,
            } => {
                let _ = tx.send_blocking(PtyEvent::Exit {
                    terminal_id,
                    exit_code,
                });
            }
            ClientEvent::Resized { terminal_id, size } => {
                if let Some(sink) = sink.lock().clone() {
                    sink.publish_resize(terminal_id, size.cols, size.rows);
                }
            }
            // The app attaches with the raw output; it never subscribes.
            ClientEvent::Surface(_) | ClientEvent::Image { .. } => {}
            // The client re-attached every terminal and continues their
            // output where it stopped (e.g. after a server upgrade).
            ClientEvent::Reconnected => {
                log::info!("reconnected to the notmux session server");
                let _ = tx.send_blocking(PtyEvent::Orchestration { body: None });
            }
            ClientEvent::Disconnected => {
                log::warn!("disconnected from the notmux session server");
            }
            ClientEvent::Extension { body } => {
                let _ = tx.send_blocking(PtyEvent::Orchestration { body: Some(body) });
            }
        };
        match server.connect_or_start("notmux-app", on_event) {
            Ok((client, mismatch)) => {
                log::info!(
                    "terminals run in notmux server {} (pid {})",
                    client.identity().version,
                    client.identity().pid
                );
                manager.session_backend = ResolvedBackend::Server;
                manager.server = Some(client);
                manager.server_version_mismatch = mismatch;
            }
            Err(e) => {
                log::error!("notmux session server unavailable, terminals run in-process: {e:#}");
            }
        }
        (manager, rx)
    }

    /// The connected session server, if this manager forwards to one.
    pub fn server(&self) -> Option<&Arc<crate::pty_server::ServerClient>> {
        self.server.as_ref()
    }

    /// See `TerminalBackend::reattach_existing`.
    pub fn reattach_existing(&self, terminal_id: &str) -> bool {
        let Some(server) = self.live_server() else {
            return false;
        };
        if self.server_terminals.lock().contains_key(terminal_id) {
            return true;
        }
        matches!(
            self.reattach_on_server(&server, terminal_id, false),
            Ok(ServerAttach::Live)
        )
    }

    /// See `TerminalBackend::server_resumes_agents`.
    pub fn server_resumes_agents(&self, terminal_id: &str) -> bool {
        self.server_terminals
            .lock()
            .get(terminal_id)
            .is_some_and(|t| t.restored)
    }

    /// See `TerminalBackend::replays_history_on_reattach`.
    pub fn replays_history_on_reattach(&self, terminal_id: &str) -> bool {
        self.server_terminals
            .lock()
            .get(terminal_id)
            .is_some_and(|t| t.reattached)
    }

    /// The session server runs another NotMux version than this app.
    pub fn server_version_mismatch(&self) -> bool {
        self.server_version_mismatch
    }

    /// The server to forward to, when connected. A lost server makes new
    /// terminals fall back to in-process PTYs instead of failing.
    fn live_server(&self) -> Option<Arc<crate::pty_server::ServerClient>> {
        let server = self.server.as_ref()?;
        if server.is_connected() {
            Some(server.clone())
        } else {
            log::warn!("notmux session server is gone; starting the terminal in-process");
            None
        }
    }

    fn spawn_on_server(
        &self,
        server: &crate::pty_server::ServerClient,
        terminal_id: &str,
        command: CommandBuilder,
        managed: bool,
    ) -> Result<()> {
        use crate::pty_server::{SpawnSpec, TermSize};
        let info = server.spawn(
            terminal_id,
            SpawnSpec::Exact {
                command: crate::pty_server::protocol::ExactCommand::from_builder(&command),
            },
            managed,
            TermSize::default(),
        )?;
        self.server_terminals.lock().insert(
            terminal_id.to_string(),
            ServerTerminal {
                pid: info.pid,
                managed,
                reattached: false,
                restored: false,
            },
        );
        Ok(())
    }

    /// Re-attach to a terminal the server still runs. `Absent`: it is
    /// unknown or has exited, and the caller starts a new one. A terminal
    /// the server restored after a restart or a stop is kept when
    /// `keep_restorable` is set (`Restorable`): the caller starts it again
    /// under its id, so the server continues its history and resumes its
    /// agent. Otherwise it is forgotten.
    fn reattach_on_server(
        &self,
        server: &crate::pty_server::ServerClient,
        terminal_id: &str,
        keep_restorable: bool,
    ) -> Result<ServerAttach> {
        match server.attach(terminal_id)? {
            Some(info) if !info.exited => {
                self.server_terminals.lock().insert(
                    terminal_id.to_string(),
                    ServerTerminal {
                        pid: info.pid,
                        managed: info.managed,
                        reattached: true,
                        restored: false,
                    },
                );
                Ok(ServerAttach::Live)
            }
            Some(info) if info.dormant && keep_restorable => Ok(ServerAttach::Restorable),
            Some(_) => {
                server.forget(terminal_id);
                Ok(ServerAttach::Absent)
            }
            None => Ok(ServerAttach::Absent),
        }
    }

    /// Set the output sink for streaming PTY output to external consumers.
    /// Must be called after construction, before spawning terminals.
    pub fn set_output_sink(&self, sink: Arc<dyn PtyOutputSink>) {
        *self.output_sink.lock() = Some(sink);
    }

    /// Create a new terminal with a PTY process (uses system default shell)
    #[allow(dead_code)] // Kept for API compatibility, prefer create_terminal_with_shell
    pub fn create_terminal(&self, cwd: &str) -> Result<String> {
        self.create_terminal_with_shell(cwd, None)
    }

    /// Create a new terminal with a specific shell type
    pub fn create_terminal_with_shell(
        &self,
        cwd: &str,
        shell: Option<&ShellType>,
    ) -> Result<String> {
        self.create_terminal_with_shell_and_env(cwd, shell, &HashMap::new())
    }

    /// Create a new terminal with a specific shell type and environment.
    pub fn create_terminal_with_shell_and_env(
        &self,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> Result<String> {
        let terminal_id = uuid::Uuid::new_v4().to_string();
        self.create_terminal_with_id(&terminal_id, cwd, shell, env)?;
        Ok(terminal_id)
    }


    /// Create or reconnect to a terminal with a specific shell type
    pub fn create_or_reconnect_terminal_with_shell(
        &self,
        terminal_id: Option<&str>,
        cwd: &str,
        shell: Option<&ShellType>,
    ) -> Result<String> {
        self.create_or_reconnect_terminal_with_shell_and_env(terminal_id, cwd, shell, &HashMap::new())
    }

    /// Create or reconnect to a terminal with a specific shell type and environment.
    pub fn create_or_reconnect_terminal_with_shell_and_env(
        &self,
        terminal_id: Option<&str>,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> Result<String> {
        match terminal_id {
            Some(id) => {
                // Check if we already have this terminal running
                if self.terminals.lock().contains_key(id) {
                    return Ok(id.to_string());
                }
                let mut restoring = false;
                if let Some(server) = self.live_server() {
                    if self.server_terminals.lock().contains_key(id) {
                        return Ok(id.to_string());
                    }
                    match self.reattach_on_server(&server, id, true)? {
                        ServerAttach::Live => return Ok(id.to_string()),
                        ServerAttach::Restorable => restoring = true,
                        ServerAttach::Absent => {}
                    }
                }
                // Try to reconnect or create with this ID
                self.create_terminal_with_id(id, cwd, shell, env)?;
                if restoring
                    && let Some(terminal) = self.server_terminals.lock().get_mut(id)
                {
                    terminal.restored = true;
                }
                Ok(id.to_string())
            }
            None => self.create_terminal_with_shell_and_env(cwd, shell, env),
        }
    }

    /// Internal: create a terminal with a specific ID
    fn create_terminal_with_id(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> Result<()> {
        // Build command based on session backend and shell config
        #[cfg(unix)]
        let cmd = self.build_terminal_command(terminal_id, cwd, shell, env);
        #[cfg(windows)]
        let (cmd, wsl_distro, wsl_backend) =
            self.build_terminal_command(terminal_id, cwd, shell, env);

        if let Some(server) = self.live_server() {
            return self.spawn_on_server(&server, terminal_id, cmd, false);
        }

        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        self.spawn_shell(
            terminal_id,
            cmd,
            size,
            #[cfg(windows)]
            wsl_distro,
            #[cfg(windows)]
            wsl_backend,
        )
    }

    /// Start a prepared shell command in a new in-process PTY.
    fn spawn_shell(
        &self,
        terminal_id: &str,
        cmd: CommandBuilder,
        size: PtySize,
        #[cfg(windows)] wsl_distro: Option<String>,
        #[cfg(windows)] wsl_backend: Option<ResolvedBackend>,
    ) -> Result<()> {
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(size)?;

        // Spawn the process
        let child = pair.slave.spawn_command(cmd)?;

        // Get reader and writer
        let reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let shutdown = Arc::new(PtyShutdownState::new(terminal_id.to_string()));
        let child_pid = child.process_id();

        // Spawn reader thread with panic guard
        let tx = self.event_tx.clone();
        let id = terminal_id.to_string();
        let reader_shutdown = Arc::clone(&shutdown);
        let output_sink = self.output_sink.lock().clone();
        let reader_handle = std::thread::Builder::new()
            .name(format!(
                "pty-reader-{}",
                &terminal_id[..8.min(terminal_id.len())]
            ))
            .spawn(move || {
                let tx_panic = tx.clone();
                let shutdown_panic = Arc::clone(&reader_shutdown);
                let id_panic = id.clone();
                if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    Self::read_loop(id, reader, tx, reader_shutdown, child_pid, output_sink, false);
                })) {
                    log::error!("PTY reader thread panicked: {}", format_panic(&*panic));
                    shutdown_panic.mark_broken();
                    let _ = tx_panic.send_blocking(PtyEvent::Exit {
                        terminal_id: id_panic,
                        exit_code: None,
                    });
                }
            })?;

        // Create input channel and spawn writer thread with panic guard
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
        let writer_shutdown = Arc::clone(&shutdown);
        let writer_event_tx = self.event_tx.clone();
        let writer_id = terminal_id.to_string();
        let writer_handle = std::thread::Builder::new()
            .name(format!(
                "pty-writer-{}",
                &terminal_id[..8.min(terminal_id.len())]
            ))
            .spawn(move || {
                let tx_panic = writer_event_tx.clone();
                let shutdown_panic = Arc::clone(&writer_shutdown);
                let id_panic = writer_id.clone();
                if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    Self::write_loop(
                        writer,
                        input_rx,
                        writer_shutdown,
                        writer_event_tx,
                        writer_id,
                    );
                })) {
                    log::error!("PTY writer thread panicked: {}", format_panic(&*panic));
                    shutdown_panic.mark_broken();
                    let _ = tx_panic.send_blocking(PtyEvent::Exit {
                        terminal_id: id_panic,
                        exit_code: None,
                    });
                }
            })?;

        // Store the handle
        self.terminals.lock().insert(
            terminal_id.to_string(),
            PtyHandle {
                master: pair.master,
                pid: child_pid,
                child: ChildSlot::Owned(child),
                managed: false,
                input_tx,
                reader_handle: Some(reader_handle),
                writer_handle: Some(writer_handle),
                waiter_handle: None,
                shutdown,
                #[cfg(windows)]
                wsl_distro,
                #[cfg(windows)]
                wsl_backend,
            },
        );

        Ok(())
    }

    /// Start an executable directly in a new PTY: no shell, no session
    /// backend, argv passed as given. The terminal is registered before any
    /// thread can emit, so an immediately exiting process still produces a
    /// `PtyEvent::Exit` for a known terminal. The exit code comes from
    /// `Child::wait` on a dedicated thread; the reader reports it after
    /// EOF, or the waiter does when a grandchild keeps the PTY open.
    pub fn create_managed_terminal(
        &self,
        terminal_id: &str,
        executable: &std::path::Path,
        args: &[String],
        cwd: &str,
        env: &HashMap<String, String>,
        reserved_env: &[(String, String)],
    ) -> Result<()> {
        if self.terminals.lock().contains_key(terminal_id) {
            anyhow::bail!("terminal {terminal_id} already exists");
        }
        let cmd = Self::managed_command(terminal_id, executable, args, cwd, env, reserved_env)?;

        if let Some(server) = self.live_server() {
            if self.server_terminals.lock().contains_key(terminal_id) {
                anyhow::bail!("terminal {terminal_id} already exists");
            }
            return self.spawn_on_server(&server, terminal_id, cmd, true);
        }

        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        self.spawn_managed(terminal_id, cmd, size)
    }

    /// Start a prepared managed command in a new in-process PTY; see
    /// `create_managed_terminal`.
    fn spawn_managed(&self, terminal_id: &str, cmd: CommandBuilder, size: PtySize) -> Result<()> {
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(size)?;

        let mut child = pair.slave.spawn_command(cmd)?;
        let reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let shutdown = Arc::new(PtyShutdownState::new(terminal_id.to_string()));
        let child_pid = child.process_id();
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();

        // Register first: nothing below may run before the map knows the id.
        self.terminals.lock().insert(
            terminal_id.to_string(),
            PtyHandle {
                master: pair.master,
                pid: child_pid,
                child: ChildSlot::Waited(child.clone_killer()),
                managed: true,
                input_tx,
                reader_handle: None,
                writer_handle: None,
                waiter_handle: None,
                shutdown: Arc::clone(&shutdown),
                #[cfg(windows)]
                wsl_distro: None,
                #[cfg(windows)]
                wsl_backend: None,
            },
        );

        let short = terminal_id[..8.min(terminal_id.len())].to_string();
        let spawn_all = || -> Result<(JoinHandle<()>, JoinHandle<()>, JoinHandle<()>)> {
            let tx = self.event_tx.clone();
            let id = terminal_id.to_string();
            let waiter_shutdown = Arc::clone(&shutdown);
            let waiter_handle = std::thread::Builder::new()
                .name(format!("pty-waiter-{short}"))
                .spawn(move || {
                    let status = match child.wait() {
                        Ok(status) if status.signal().is_some() => None,
                        Ok(status) => Some(status.exit_code()),
                        Err(e) => {
                            log::warn!("PTY {} wait failed: {e}", id);
                            None
                        }
                    };
                    *waiter_shutdown.exit_status.lock() = Some(status);
                    // Give the reader time to drain and report; otherwise
                    // report here so a lingering PTY cannot hide the exit.
                    let start = std::time::Instant::now();
                    while start.elapsed() < MANAGED_EXIT_DRAIN_GRACE {
                        if waiter_shutdown.exit_reported.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    if waiter_shutdown.claim_exit_report() {
                        let _ = tx.send_blocking(PtyEvent::Exit {
                            terminal_id: id,
                            exit_code: status,
                        });
                    }
                })?;

            let tx = self.event_tx.clone();
            let id = terminal_id.to_string();
            let reader_shutdown = Arc::clone(&shutdown);
            let output_sink = self.output_sink.lock().clone();
            let reader_handle = std::thread::Builder::new()
                .name(format!("pty-reader-{short}"))
                .spawn(move || {
                    let tx_panic = tx.clone();
                    let shutdown_panic = Arc::clone(&reader_shutdown);
                    let id_panic = id.clone();
                    if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        Self::read_loop(id, reader, tx, reader_shutdown, child_pid, output_sink, true);
                    })) {
                        log::error!("PTY reader thread panicked: {}", format_panic(&*panic));
                        shutdown_panic.mark_broken();
                        if shutdown_panic.claim_exit_report() {
                            let _ = tx_panic.send_blocking(PtyEvent::Exit {
                                terminal_id: id_panic,
                                exit_code: None,
                            });
                        }
                    }
                })?;

            let writer_shutdown = Arc::clone(&shutdown);
            let writer_event_tx = self.event_tx.clone();
            let writer_id = terminal_id.to_string();
            let writer_handle = std::thread::Builder::new()
                .name(format!("pty-writer-{short}"))
                .spawn(move || {
                    let shutdown_panic = Arc::clone(&writer_shutdown);
                    if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        Self::write_loop(writer, input_rx, writer_shutdown, writer_event_tx, writer_id);
                    })) {
                        log::error!("PTY writer thread panicked: {}", format_panic(&*panic));
                        shutdown_panic.mark_broken();
                    }
                })?;
            Ok((waiter_handle, reader_handle, writer_handle))
        };

        match spawn_all() {
            Ok((waiter_handle, reader_handle, writer_handle)) => {
                // The process may already have exited and been cleaned up;
                // then the threads simply finish on their own.
                if let Some(handle) = self.terminals.lock().get_mut(terminal_id) {
                    handle.waiter_handle = Some(waiter_handle);
                    handle.reader_handle = Some(reader_handle);
                    handle.writer_handle = Some(writer_handle);
                }
                Ok(())
            }
            Err(e) => {
                // Roll back: the process must not outlive a failed setup.
                if let Some(handle) = self.terminals.lock().remove(terminal_id) {
                    Self::shutdown_handle(handle);
                }
                Err(e)
            }
        }
    }

    /// Whether a terminal was started through `create_managed_terminal`.
    pub fn is_managed(&self, terminal_id: &str) -> bool {
        if let Some(t) = self.server_terminals.lock().get(terminal_id) {
            return t.managed;
        }
        self.terminals
            .lock()
            .get(terminal_id)
            .is_some_and(|h| h.managed)
    }

    /// Build the command to run in the terminal.
    /// On Unix, returns just the CommandBuilder.
    /// On Windows, also returns WSL distro/backend info for session persistence.
    #[cfg(unix)]
    fn build_terminal_command(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> CommandBuilder {
        // Extract custom command from ShellType::Custom{path:<shell>, args:["-c"/"-ic", cmd]}
        // so it can be passed to the session backend
        let custom_command = match shell {
            Some(ShellType::Custom { args, .. })
                if args.len() == 2 && (args[0] == "-c" || args[0] == "-ic") =>
            {
                Some(args[1].as_str())
            }
            _ => None,
        };

        let mut cmd = if let Some((program, args)) = self.session_backend.build_command(
            &self.session_backend.session_name(terminal_id),
            cwd,
            custom_command,
        ) {
            let mut cmd = CommandBuilder::new(program);
            for arg in args {
                cmd.arg(arg);
            }
            // For screen, we need to set cwd separately as it doesn't have -c flag
            if matches!(self.session_backend, ResolvedBackend::Screen) {
                cmd.cwd(cwd);
            }
            cmd
        } else {
            // No session backend - use shell config or default
            match shell {
                Some(shell_type) => shell_type.build_command(cwd),
                None => {
                    let mut cmd = CommandBuilder::new_default_prog();
                    cmd.cwd(cwd);
                    cmd
                }
            }
        };

        Self::set_terminal_env(&mut cmd, terminal_id, env);
        cmd
    }

    /// Build the command to run in the terminal (Windows version).
    /// Returns (cmd, wsl_distro, wsl_backend) for WSL session tracking.
    #[cfg(windows)]
    fn build_terminal_command(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> (CommandBuilder, Option<String>, Option<ResolvedBackend>) {
        use crate::session_backend::resolve_for_wsl;
        use crate::shell_config::windows_path_to_wsl;

        // Extract custom command from ShellType::Custom{path:<shell>, args:["-c"/"-ic", cmd]}
        let custom_command = match shell {
            Some(ShellType::Custom { args, .. })
                if args.len() == 2 && (args[0] == "-c" || args[0] == "-ic") =>
            {
                Some(args[1].as_str())
            }
            _ => None,
        };

        let (mut cmd, wsl_distro, wsl_backend) = match shell {
            Some(ShellType::Wsl { distro }) => {
                let wsl_backend =
                    resolve_for_wsl(distro.as_deref(), self.session_backend_preference);
                let session_name = wsl_backend.session_name(terminal_id);
                let wsl_cwd = windows_path_to_wsl(cwd);

                if let Some((program, args)) = wsl_backend.build_wsl_session_command(
                    distro.as_deref(),
                    &session_name,
                    &wsl_cwd,
                    custom_command,
                ) {
                    let mut cmd = CommandBuilder::new(program);
                    for arg in args {
                        cmd.arg(arg);
                    }
                    (cmd, distro.clone(), Some(wsl_backend))
                } else {
                    (
                        ShellType::Wsl {
                            distro: distro.clone(),
                        }
                        .build_command(cwd),
                        distro.clone(),
                        None,
                    )
                }
            }
            Some(shell_type) => (shell_type.build_command(cwd), None, None),
            None => {
                let mut cmd = CommandBuilder::new_default_prog();
                cmd.cwd(cwd);
                (cmd, None, None)
            }
        };

        Self::set_terminal_env(&mut cmd, terminal_id, env);
        (cmd, wsl_distro, wsl_backend)
    }

    /// Set common terminal environment variables on a command.
    /// The command of a managed launch (an executable started directly, no
    /// shell): checked working directory and executable, the terminal
    /// environment, no inherited agent session, the run's reserved
    /// variables. Shared by the app and the session server.
    pub fn managed_command(
        terminal_id: &str,
        executable: &std::path::Path,
        args: &[String],
        cwd: &str,
        env: &HashMap<String, String>,
        reserved_env: &[(String, String)],
    ) -> Result<CommandBuilder> {
        if !std::path::Path::new(cwd).is_dir() {
            anyhow::bail!("working directory {cwd} does not exist");
        }
        if !executable.is_file() {
            anyhow::bail!("executable {} does not exist", executable.display());
        }
        for (key, _) in reserved_env {
            if !MANAGED_ENV.contains(&key.as_str()) {
                anyhow::bail!("{key} is not a reserved orchestration variable");
            }
        }
        let mut cmd = CommandBuilder::new(executable);
        for arg in args {
            cmd.arg(arg);
        }
        cmd.cwd(cwd);
        Self::set_terminal_env(&mut cmd, terminal_id, env);
        for key in INHERITED_AGENT_SESSION_ENV {
            cmd.env_remove(key);
        }
        for (key, value) in reserved_env {
            cmd.env(key, value);
        }
        Ok(cmd)
    }

    /// The command of a plain shell pane (no session backend): `shell` in
    /// `cwd` with the terminal environment. Used by the session server for
    /// panes it opens itself (`notmux pane split`).
    pub fn shell_command(
        terminal_id: &str,
        shell: &crate::shell_config::ShellType,
        cwd: &str,
        env: &HashMap<String, String>,
    ) -> Result<CommandBuilder> {
        if !std::path::Path::new(cwd).is_dir() {
            anyhow::bail!("working directory {cwd} does not exist");
        }
        let mut cmd = shell.build_command(cwd);
        Self::set_terminal_env(&mut cmd, terminal_id, env);
        for key in INHERITED_AGENT_SESSION_ENV {
            cmd.env_remove(key);
        }
        Ok(cmd)
    }

    fn set_terminal_env(
        cmd: &mut CommandBuilder,
        terminal_id: &str,
        user_env: &HashMap<String, String>,
    ) {
        // Never inherit another run's identity from the NotMux process env.
        for key in MANAGED_ENV {
            cmd.env_remove(key);
        }
        for (key, value) in build_terminal_env(terminal_id, user_env) {
            cmd.env(key, value);
        }
    }
}

pub fn build_terminal_env(
    terminal_id: &str,
    user_env: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut env = HashMap::new();
    for (key, value) in user_env {
        if matches!(key.as_str(), "NOTMUX_TERMINAL_ID" | "TERM" | "COLORTERM" | "LANG") {
            continue;
        }
        if MANAGED_ENV.contains(&key.as_str()) {
            continue;
        }
        if key == "PATH" {
            continue;
        }
        env.insert(key.clone(), value.clone());
    }

    let path_value = user_env.get("PATH").map(|value| {
        #[cfg(not(windows))]
        {
            value.replace("$PATH", &get_extended_path())
        }
        #[cfg(windows)]
        {
            value.clone()
        }
    });

    #[cfg(not(windows))]
    {
        env.insert("PATH".to_string(), path_value.unwrap_or_else(get_extended_path));
    }

    #[cfg(windows)]
    if let Some(path_value) = path_value {
        env.insert("PATH".to_string(), path_value);
    }

    // Allow processes inside the terminal to identify which NotMux terminal they run in.
    env.insert("NOTMUX_TERMINAL_ID".to_string(), terminal_id.to_string());
    env.insert("NOTMUX_SURFACE_ID".to_string(), terminal_id.to_string());
    // NOTMUX_SLOT_ID is the pane's *layout slot* — unlike the terminal id it
    // survives restarts, so agent-session records key on it. The pane spawn
    // path provides it via `user_env`; mask it with an empty value otherwise
    // so a nested notmux never leaks the outer instance's slot into panes
    // that didn't set one.
    env.entry("NOTMUX_SLOT_ID".to_string()).or_default();
    // The CLI, not the app: hooks and agents call `$NOTMUX_BINARY_PATH <command>`.
    env.insert(
        "NOTMUX_BINARY_PATH".to_string(),
        notmux_core::process::notmux_binary().to_string_lossy().to_string(),
    );
    if let Some(shim_dir) = agent_hook_shim_dir() {
        let current_path = env.get("PATH").cloned().unwrap_or_default();
        env.insert(
            "PATH".to_string(),
            format!("{}:{}", shim_dir.display(), current_path),
        );
        // Spawn-time PATH is not enough: an interactive zsh re-sources the
        // user's rc, which usually re-prepends Homebrew/asdf/... ahead of our
        // shim dir. Point ZDOTDIR at a notmux-owned dir whose .zshrc sources the
        // user's rc and *then* re-prepends the shim dir, so `claude`/`codex`
        // resolve to the wrapper. Only zsh honors ZDOTDIR; other shells ignore
        // it harmlessly.
        // `user_env` is the curated per-terminal env (often just settings'
        // `terminal_env`, which is empty), so fall back to the notmux process
        // env for the user's real ZDOTDIR / HOME.
        #[cfg(not(windows))]
        if let Some(zsh_dir) = agent_hook_zsh_dir(&shim_dir) {
            // Nested notmux (app launched from inside a notmux terminal)
            // inherits ZDOTDIR pointing at OUR generated shell dir. Taking
            // that as the "real" zdotdir makes .zshenv source itself forever
            // ("job table full or recursion limit exceeded"), so prefer the
            // propagated NOTMUX_REAL_ZDOTDIR and never accept the generated
            // dir itself as a candidate.
            let zsh_dir_str = zsh_dir.display().to_string();
            let real_zdotdir = [
                user_env.get("NOTMUX_REAL_ZDOTDIR").cloned(),
                std::env::var("NOTMUX_REAL_ZDOTDIR").ok(),
                user_env.get("ZDOTDIR").cloned(),
                std::env::var("ZDOTDIR").ok(),
                user_env.get("HOME").cloned(),
                std::env::var("HOME").ok(),
            ]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty() && *s != zsh_dir_str);
            if let Some(real_zdotdir) = real_zdotdir {
                env.insert("NOTMUX_REAL_ZDOTDIR".to_string(), real_zdotdir);
                env.insert("ZDOTDIR".to_string(), zsh_dir.display().to_string());
            }
        }
    }
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());

    // Ensure UTF-8 locale for child processes when the parent environment lacks it.
    #[cfg(not(windows))]
    if std::env::var("LANG").is_err() {
        env.insert("LANG".to_string(), "en_US.UTF-8".to_string());
    }

    env
}

impl PtyManager {
    /// Read loop for PTY output
    fn read_loop(
        terminal_id: String,
        mut reader: Box<dyn Read + Send>,
        tx: Sender<PtyEvent>,
        shutdown: Arc<PtyShutdownState>,
        child_pid: Option<u32>,
        output_sink: Option<Arc<dyn PtyOutputSink>>,
        managed: bool,
    ) {
        // Managed terminals: the waiter thread owns the exit status. After
        // EOF, wait briefly for it and send the single exit event.
        let report_exit = |tx: &Sender<PtyEvent>, terminal_id: String| {
            if managed {
                let exit_code = shutdown.wait_exit_status(MANAGED_EOF_STATUS_GRACE).flatten();
                if shutdown.claim_exit_report() {
                    let _ = tx.send_blocking(PtyEvent::Exit {
                        terminal_id,
                        exit_code,
                    });
                }
            } else {
                let exit_code = child_pid.and_then(wait_for_exit_code);
                let _ = tx.send_blocking(PtyEvent::Exit {
                    terminal_id,
                    exit_code,
                });
            }
        };
        // Use larger buffer like alacritty (they use 1MB, we use 64KB)
        let mut buf = [0u8; 65536];
        loop {
            if shutdown.is_broken() {
                log::debug!("PTY reader {} stopping: shutdown signaled", terminal_id);
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => {
                    // EOF - process exited, try to get exit code
                    report_exit(&tx, terminal_id);
                    break;
                }
                Ok(n) => {
                    if shutdown.is_broken() {
                        break;
                    }
                    log::debug!(
                        "PTY {} received {} bytes: {:?}",
                        terminal_id,
                        n,
                        String::from_utf8_lossy(&buf[..n.min(100)])
                    );
                    // Broadcast to external consumers immediately (bypasses UI
                    // event loop). Borrowed — the sink copies only if there
                    // are subscribers.
                    if let Some(ref sink) = output_sink {
                        sink.publish(&terminal_id, &buf[..n]);
                    }
                    let data = buf[..n].to_vec();
                    // send_blocking will block when channel is full (backpressure)
                    if tx
                        .send_blocking(PtyEvent::Data {
                            terminal_id: terminal_id.clone(),
                            data,
                        })
                        .is_err()
                    {
                        // Receiver dropped - app is shutting down
                        break;
                    }
                }
                Err(e) => {
                    if !shutdown.is_broken() {
                        log::error!("PTY read error: {}", e);
                    }
                    report_exit(&tx, terminal_id);
                    break;
                }
            }
        }
    }

    /// Write loop for PTY input - batches writes for better performance
    fn write_loop(
        mut writer: Box<dyn Write + Send>,
        rx: mpsc::Receiver<Vec<u8>>,
        shutdown: Arc<PtyShutdownState>,
        event_tx: Sender<PtyEvent>,
        terminal_id: String,
    ) {
        while let Ok(first) = rx.recv() {
            // Collect any additional pending messages (non-blocking)
            let mut batch = first;
            while let Ok(data) = rx.try_recv() {
                batch.extend(data);
            }

            // Write the batched data
            if let Err(e) = writer.write_all(&batch) {
                log::error!("Failed to write to PTY {}: {}", terminal_id, e);
                shutdown.mark_broken();
                let _ = event_tx.send_blocking(PtyEvent::Exit {
                    terminal_id,
                    exit_code: None,
                });
                break;
            }
        }
    }

    /// Send input to a terminal
    /// Input is sent through a channel to a dedicated writer thread,
    /// which batches writes for better performance.
    pub fn send_input(&self, terminal_id: &str, data: &[u8]) {
        if let Some(server) = &self.server
            && self.server_terminals.lock().contains_key(terminal_id)
        {
            server.send_input(terminal_id, data);
            return;
        }
        if let Some(handle) = self.terminals.lock().get(terminal_id) {
            let _ = handle.input_tx.send(data.to_vec());
        }
    }

    /// Resize a terminal
    pub fn resize(&self, terminal_id: &str, cols: u16, rows: u16) {
        if let Some(server) = &self.server
            && self.server_terminals.lock().contains_key(terminal_id)
        {
            server.resize(terminal_id, crate::pty_server::TermSize { cols, rows });
        }
        if let Some(handle) = self.terminals.lock().get(terminal_id)
            && let Err(e) = handle.master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
        {
            log::error!("Failed to resize PTY: {}", e);
        }
        // Notify remote clients about the resize so they can update their grids
        if let Some(sink) = self.output_sink.lock().as_ref() {
            sink.publish_resize(terminal_id.to_string(), cols, rows);
        }
    }

    /// Kill a terminal
    /// Also kills the underlying tmux/screen session if applicable
    pub fn kill(&self, terminal_id: &str) {
        if let Some(server) = &self.server
            && self.server_terminals.lock().remove(terminal_id).is_some()
        {
            server.kill(terminal_id);
            return;
        }
        // Remove handle from map immediately (fast, non-blocking)
        let handle = self.terminals.lock().remove(terminal_id);
        let session_backend = self.session_backend;
        let session_name = session_backend.session_name(terminal_id);
        let short_id = terminal_id[..8.min(terminal_id.len())].to_string();
        // Managed launches never had a session; tmux/screen/dtach must not
        // be asked to kill one.
        let managed = handle.as_ref().is_some_and(|h| h.managed);

        // Read WSL info before moving the handle
        #[cfg(windows)]
        let wsl_distro = handle.as_ref().and_then(|h| h.wsl_distro.clone());
        #[cfg(windows)]
        let wsl_backend = handle.as_ref().and_then(|h| h.wsl_backend);

        // Move blocking cleanup (thread joins, subprocess calls) to a background thread
        if let Err(e) = std::thread::Builder::new()
            .name(format!("pty-shutdown-{}", short_id))
            .spawn(move || {
                if let Some(handle) = handle {
                    Self::shutdown_handle(handle);
                }
                if managed {
                    return;
                }
                // On Windows, if this was a WSL terminal with a session backend,
                // kill the session inside WSL instead of on the host
                #[cfg(windows)]
                {
                    if let Some(backend) = wsl_backend {
                        crate::session_backend::kill_wsl_session(
                            backend,
                            wsl_distro.as_deref(),
                            &session_name,
                        );
                        return;
                    }
                }
                session_backend.kill_session(&session_name);
            })
        {
            log::error!("Failed to spawn shutdown thread: {}", e);
        }
    }

    /// Perform coordinated shutdown of a single PTY handle
    fn shutdown_handle(mut handle: PtyHandle) {
        let id = &handle.shutdown.terminal_id;

        // 1. Signal shutdown to threads
        handle.shutdown.mark_broken();

        // 2. Kill child process - closes PTY slave, reader gets EOF
        if let Err(e) = handle.child.kill() {
            log::warn!("Failed to kill PTY process {}: {}", id, e);
        }

        // 3. Drop input_tx - writer gets Err from rx.recv()
        drop(handle.input_tx);

        // 4. Drop master - safety net to unblock reader if still stuck
        drop(handle.master);

        // 5. Join writer thread (should exit quickly after input_tx drop)
        if let Some(h) = handle.writer_handle.take()
            && let Err(e) = h.join()
        {
            log::warn!("PTY writer thread panicked on join: {}", format_panic(&*e));
        }

        // 6. Join reader thread (should exit after child kill + master drop)
        if let Some(h) = handle.reader_handle.take()
            && let Err(e) = h.join()
        {
            log::warn!("PTY reader thread panicked on join: {}", format_panic(&*e));
        }

        // 7. Managed launches: the waiter returns once the killed child is
        // reaped.
        if let Some(h) = handle.waiter_handle.take()
            && let Err(e) = h.join()
        {
            log::warn!("PTY waiter thread panicked on join: {}", format_panic(&*e));
        }
    }

    /// Detach from all terminals without killing sessions
    /// Sessions will persist and can be reconnected on next app start
    pub fn detach_all(&self) {
        // Server terminals keep running in the server; only stop receiving.
        if let Some(server) = &self.server {
            let ids: Vec<String> = self.server_terminals.lock().drain().map(|(id, _)| id).collect();
            for id in ids {
                server.detach(&id);
            }
        }
        // Drain all handles while holding the lock, then release lock before joining
        let handles: Vec<PtyHandle> = self.terminals.lock().drain().map(|(_, h)| h).collect();
        for handle in handles {
            Self::shutdown_handle(handle);
        }
    }

    /// Get the shell process PID for a terminal
    pub fn get_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        if let Some(t) = self.server_terminals.lock().get(terminal_id) {
            return t.pid;
        }
        self.terminals.lock().get(terminal_id).and_then(|h| h.pid)
    }


    /// Get the real foreground shell pid for this terminal, resolving through
    /// session-backend proxies (dtach / tmux). For plain PTYs this is the same
    /// as `get_shell_pid`. For dtach, walks from the daemon to its direct child
    /// (the actual shell). For tmux, the pane pid returned by `list-panes` IS
    /// the shell pid. Callers get a pid they can pgrep / `/proc`-inspect for
    /// running children.
    pub fn get_foreground_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        if self.is_managed(terminal_id) {
            return self.get_shell_pid(terminal_id);
        }
        #[cfg(unix)]
        {
            match self.session_backend {
                ResolvedBackend::Dtach => {
                    if let Some(daemon) =
                        self.get_dtach_service_pids(terminal_id).into_iter().next()
                    {
                        return first_proc_child(daemon).or(Some(daemon));
                    }
                }
                ResolvedBackend::Tmux => {
                    if let Some(pane) = self.get_tmux_service_pids(terminal_id).into_iter().next() {
                        return Some(pane);
                    }
                }
                _ => {}
            }
        }
        self.get_shell_pid(terminal_id)
    }

    /// Get root PIDs for port detection.
    /// With session backends (dtach/tmux), the PTY child is the attach process,
    /// not the actual service. This method finds the real service root PID.
    pub fn get_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        if self.is_managed(terminal_id) {
            return self.get_shell_pid(terminal_id).into_iter().collect();
        }
        #[cfg(unix)]
        {
            match self.session_backend {
                ResolvedBackend::Dtach => {
                    return self.get_dtach_service_pids(terminal_id);
                }
                ResolvedBackend::Tmux => {
                    return self.get_tmux_service_pids(terminal_id);
                }
                _ => {}
            }
        }
        self.get_shell_pid(terminal_id).into_iter().collect()
    }

    /// Find the dtach daemon PID via `lsof -t <socket>`, excluding the attach PID.
    #[cfg(unix)]
    fn get_dtach_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        let session_name = self.session_backend.session_name(terminal_id);
        let socket_path = match self.session_backend.socket_path(&session_name) {
            Some(p) if p.exists() => p,
            _ => return self.get_shell_pid(terminal_id).into_iter().collect(),
        };

        let output = match crate::process::safe_output(
            crate::process::command("lsof").arg("-t").arg(&socket_path),
        ) {
            Ok(o) if o.status.success() => o,
            _ => return self.get_shell_pid(terminal_id).into_iter().collect(),
        };

        let attach_pid = self.get_shell_pid(terminal_id);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let pids: Vec<u32> = stdout
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .filter(|pid| Some(*pid) != attach_pid)
            .collect();

        if pids.is_empty() {
            self.get_shell_pid(terminal_id).into_iter().collect()
        } else {
            pids
        }
    }

    /// Find the shell PID inside a tmux session pane.
    #[cfg(unix)]
    fn get_tmux_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        let session_name = self.session_backend.session_name(terminal_id);
        let output = match crate::process::safe_output(crate::process::command("tmux").args([
            "list-panes",
            "-t",
            &session_name,
            "-F",
            "#{pane_pid}",
        ])) {
            Ok(o) if o.status.success() => o,
            _ => return self.get_shell_pid(terminal_id).into_iter().collect(),
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let pids: Vec<u32> = stdout
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .collect();

        if pids.is_empty() {
            self.get_shell_pid(terminal_id).into_iter().collect()
        } else {
            pids
        }
    }

    /// Batch version of `get_service_pids` for multiple terminals at once.
    /// On Linux with dtach, reads `/proc` once instead of spawning `lsof` per terminal.
    pub fn get_batch_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        #[cfg(unix)]
        {
            if self.session_backend == ResolvedBackend::Dtach {
                return self.get_batch_dtach_service_pids(terminal_ids);
            }
        }
        // Fallback: call per-terminal method
        terminal_ids
            .iter()
            .map(|tid| (tid.to_string(), self.get_service_pids(tid)))
            .collect()
    }

    /// Batch dtach PID lookup. On Linux, reads `/proc/net/unix` + `/proc/*/fd/`
    /// once for all sockets. On other Unix, falls back to lsof per terminal.
    #[cfg(unix)]
    fn get_batch_dtach_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        // Collect socket paths for all terminals
        let mut socket_to_terminal: HashMap<std::path::PathBuf, &str> = HashMap::new();
        let mut attach_pids: HashMap<&str, Option<u32>> = HashMap::new();

        for &tid in terminal_ids {
            let session_name = self.session_backend.session_name(tid);
            if let Some(p) = self.session_backend.socket_path(&session_name)
                && p.exists()
            {
                socket_to_terminal.insert(p, tid);
                attach_pids.insert(tid, self.get_shell_pid(tid));
            }
        }

        // Resolve PIDs for all sockets at once
        let socket_pids =
            find_pids_for_unix_sockets(&socket_to_terminal.keys().cloned().collect::<Vec<_>>());

        // Build result map
        let mut result: HashMap<String, Vec<u32>> = HashMap::new();
        for &tid in attach_pids.keys() {
            let session_name = self.session_backend.session_name(tid);
            let socket_path = match self.session_backend.socket_path(&session_name) {
                Some(p) => p,
                None => {
                    result.insert(
                        tid.to_string(),
                        self.get_shell_pid(tid).into_iter().collect(),
                    );
                    continue;
                }
            };

            let attach_pid = attach_pids.get(tid).copied().flatten();
            let pids: Vec<u32> = socket_pids
                .get(&socket_path)
                .map(|pids| {
                    pids.iter()
                        .copied()
                        .filter(|pid| Some(*pid) != attach_pid)
                        .collect()
                })
                .unwrap_or_default();

            if pids.is_empty() {
                result.insert(
                    tid.to_string(),
                    self.get_shell_pid(tid).into_iter().collect(),
                );
            } else {
                result.insert(tid.to_string(), pids);
            }
        }

        // Terminals without a valid socket path
        for &tid in terminal_ids {
            result
                .entry(tid.to_string())
                .or_insert_with(|| self.get_shell_pid(tid).into_iter().collect());
        }

        result
    }

    /// Check if the session backend handles mouse events (tmux with mouse on)
    pub fn uses_mouse_backend(&self) -> bool {
        matches!(self.session_backend, ResolvedBackend::Tmux)
    }

    /// Capture the terminal buffer to a file (only works with tmux backend)
    /// Returns the path to the captured file, or None if not using tmux
    pub fn capture_buffer(&self, terminal_id: &str) -> Option<std::path::PathBuf> {
        if self.is_managed(terminal_id) {
            return None;
        }
        // Check for WSL tmux first (Windows only)
        #[cfg(windows)]
        {
            let terminals = self.terminals.lock();
            if let Some(handle) = terminals.get(terminal_id) {
                if matches!(handle.wsl_backend, Some(ResolvedBackend::Tmux)) {
                    let session_name = ResolvedBackend::Tmux.session_name(terminal_id);
                    let output_path = std::env::temp_dir().join(format!(
                        "terminal-{}.txt",
                        &terminal_id[..8.min(terminal_id.len())]
                    ));
                    let distro = handle.wsl_distro.clone();
                    drop(terminals); // Release lock before subprocess call

                    let mut cmd = crate::process::command("wsl.exe");
                    if let Some(d) = &distro {
                        cmd.args(["-d", d]);
                    }
                    cmd.args([
                        "--",
                        "tmux",
                        "capture-pane",
                        "-t",
                        &session_name,
                        "-p",
                        "-S",
                        "-",
                    ]);
                    return match crate::process::safe_output(&mut cmd) {
                        Ok(output) if output.status.success() => {
                            match std::fs::write(&output_path, &output.stdout) {
                                Ok(_) => {
                                    log::info!("Captured WSL terminal buffer to {:?}", output_path);
                                    Some(output_path)
                                }
                                Err(e) => {
                                    log::error!("Failed to write capture file: {}", e);
                                    None
                                }
                            }
                        }
                        Ok(output) => {
                            log::error!(
                                "WSL tmux capture-pane failed: {}",
                                String::from_utf8_lossy(&output.stderr)
                            );
                            None
                        }
                        Err(e) => {
                            log::error!("Failed to run WSL tmux capture-pane: {}", e);
                            None
                        }
                    };
                }
            }
        }

        if !matches!(self.session_backend, ResolvedBackend::Tmux) {
            log::warn!("Buffer capture only supported with tmux backend");
            return None;
        }

        let session_name = self.session_backend.session_name(terminal_id);
        let output_path = std::env::temp_dir().join(format!(
            "terminal-{}.txt",
            &terminal_id[..8.min(terminal_id.len())]
        ));

        // Use tmux capture-pane to get the entire scrollback buffer
        let result = std::process::Command::new("tmux")
            .args([
                "capture-pane",
                "-t",
                &session_name,
                "-p", // output to stdout
                "-S",
                "-", // start from beginning of scrollback
            ])
            .output();

        match result {
            Ok(output) if output.status.success() => {
                match std::fs::write(&output_path, &output.stdout) {
                    Ok(_) => {
                        log::info!("Captured terminal buffer to {:?}", output_path);
                        Some(output_path)
                    }
                    Err(e) => {
                        log::error!("Failed to write capture file: {}", e);
                        None
                    }
                }
            }
            Ok(output) => {
                log::error!(
                    "tmux capture-pane failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                None
            }
            Err(e) => {
                log::error!("Failed to run tmux capture-pane: {}", e);
                None
            }
        }
    }

    /// Check if buffer capture is supported (tmux backend)
    pub fn supports_buffer_capture(&self) -> bool {
        matches!(self.session_backend, ResolvedBackend::Tmux)
    }

    /// Clean up a PtyHandle after the process exited naturally (reader got EOF).
    /// Removes the handle from the internal map and joins threads in the background.
    pub fn cleanup_exited(&self, terminal_id: &str) {
        if let Some(server) = &self.server
            && self.server_terminals.lock().remove(terminal_id).is_some()
        {
            server.forget(terminal_id);
            return;
        }
        let handle = self.terminals.lock().remove(terminal_id);
        if let Some(handle) = handle {
            let short_id = terminal_id[..8.min(terminal_id.len())].to_string();
            if let Err(e) = std::thread::Builder::new()
                .name(format!("pty-cleanup-{}", short_id))
                .spawn(move || {
                    Self::shutdown_handle(handle);
                })
            {
                log::error!("Failed to spawn cleanup thread: {}", e);
            }
        }
    }
}

impl crate::terminal::TerminalTransport for PtyManager {
    fn send_input(&self, terminal_id: &str, data: &[u8]) {
        self.send_input(terminal_id, data)
    }

    fn resize(&self, terminal_id: &str, cols: u16, rows: u16) {
        self.resize(terminal_id, cols, rows)
    }

    fn mark_active(&self, terminal_id: &str, cols: u16, rows: u16) {
        if let Some(server) = &self.server
            && self.server_terminals.lock().contains_key(terminal_id)
        {
            server.resize_active(terminal_id, crate::pty_server::TermSize { cols, rows });
        }
    }

    fn uses_mouse_backend(&self) -> bool {
        self.uses_mouse_backend()
    }
}

impl Drop for PtyManager {
    fn drop(&mut self) {
        // On drop, just detach - don't kill sessions
        // This allows sessions to persist across app restarts
        self.detach_all();
    }
}

/// Try to retrieve the exit code for a process that has exited.
/// Uses `waitpid` on Unix to get the actual exit status.
fn wait_for_exit_code(pid: u32) -> Option<u32> {
    #[cfg(unix)]
    {
        // The process should have exited by now (reader got EOF).
        // Try a few times with small delays in case it hasn't fully terminated yet.
        for _ in 0..10 {
            let mut status: libc::c_int = 0;
            let result = unsafe { libc::waitpid(pid as i32, &mut status, libc::WNOHANG) };
            if result > 0 {
                if libc::WIFEXITED(status) {
                    return Some(libc::WEXITSTATUS(status) as u32);
                }
                // Killed by signal — no exit code
                return None;
            }
            if result < 0 {
                // ECHILD — already reaped by someone else
                return None;
            }
            // result == 0: not exited yet, wait briefly
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Find which PIDs have the given Unix sockets open.
///
/// On Linux, reads `/proc/net/unix` to map socket paths to inode numbers,
/// then scans `/proc/*/fd/` to find PIDs holding those inodes.
/// On other Unix systems, falls back to a single `lsof` invocation.
#[cfg(unix)]
fn find_pids_for_unix_sockets(
    socket_paths: &[std::path::PathBuf],
) -> HashMap<std::path::PathBuf, Vec<u32>> {
    if socket_paths.is_empty() {
        return HashMap::new();
    }

    #[cfg(target_os = "linux")]
    {
        find_pids_for_unix_sockets_linux(socket_paths)
    }

    #[cfg(not(target_os = "linux"))]
    {
        find_pids_for_unix_sockets_lsof(socket_paths)
    }
}

/// Linux implementation: read `/proc/net/unix` and `/proc/*/fd/` — no subprocess spawning.
#[cfg(target_os = "linux")]
fn find_pids_for_unix_sockets_linux(
    socket_paths: &[std::path::PathBuf],
) -> HashMap<std::path::PathBuf, Vec<u32>> {
    // Step 1: Read /proc/net/unix to find inodes for our socket paths.
    // Format: "Num RefCount Protocol Flags Type St Inode Path"
    let proc_net = match std::fs::read_to_string("/proc/net/unix") {
        Ok(s) => s,
        Err(_) => return HashMap::new(),
    };

    // Build a set of canonical socket paths for fast lookup
    let canonical_paths: HashMap<std::path::PathBuf, &std::path::PathBuf> = socket_paths
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok().map(|c| (c, p)))
        .collect();

    // Map inode -> original socket path
    let mut inode_to_path: HashMap<u64, &std::path::PathBuf> = HashMap::new();
    for line in proc_net.lines().skip(1) {
        // Fields are space-separated; path is the last field (may be absent)
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 {
            continue;
        }
        let inode: u64 = match fields[6].parse() {
            Ok(i) => i,
            Err(_) => continue,
        };
        let path_str = fields[7];
        let path = std::path::Path::new(path_str);

        // Check against canonical paths
        if let Some(&orig) = canonical_paths.get(path) {
            inode_to_path.insert(inode, orig);
        } else if let Ok(canon) = std::fs::canonicalize(path) {
            if let Some(&orig) = canonical_paths.get(&canon) {
                inode_to_path.insert(inode, orig);
            }
        }
    }

    if inode_to_path.is_empty() {
        return HashMap::new();
    }

    // Step 2: Scan /proc/*/fd/ to find PIDs that hold these inodes.
    let mut result: HashMap<std::path::PathBuf, Vec<u32>> = HashMap::new();

    let proc_dir = match std::fs::read_dir("/proc") {
        Ok(d) => d,
        Err(_) => return HashMap::new(),
    };

    for entry in proc_dir.flatten() {
        let pid: u32 = match entry.file_name().to_str().and_then(|s| s.parse().ok()) {
            Some(p) => p,
            None => continue,
        };

        let fd_dir = entry.path().join("fd");
        let fd_entries = match std::fs::read_dir(&fd_dir) {
            Ok(d) => d,
            Err(_) => continue, // permission denied or process gone
        };

        for fd_entry in fd_entries.flatten() {
            // readlink on /proc/<pid>/fd/<n> gives "socket:[<inode>]"
            let link = match std::fs::read_link(fd_entry.path()) {
                Ok(l) => l,
                Err(_) => continue,
            };
            let link_str = match link.to_str() {
                Some(s) => s,
                None => continue,
            };
            // Parse "socket:[12345]"
            if let Some(inode_str) = link_str
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
            {
                if let Ok(inode) = inode_str.parse::<u64>() {
                    if let Some(&socket_path) = inode_to_path.get(&inode) {
                        result.entry(socket_path.clone()).or_default().push(pid);
                    }
                    // Early exit if we found all inodes
                    // (not worth the bookkeeping for a small set)
                }
            }
        }
    }

    result
}

/// Fallback for non-Linux Unix: single `lsof` call for all sockets.
#[cfg(all(unix, not(target_os = "linux")))]
fn find_pids_for_unix_sockets_lsof(
    socket_paths: &[std::path::PathBuf],
) -> HashMap<std::path::PathBuf, Vec<u32>> {
    // lsof can take multiple file arguments at once
    let mut cmd = crate::process::command("lsof");
    cmd.arg("-t");
    for path in socket_paths {
        cmd.arg(path);
    }

    let output = match crate::process::safe_output(&mut cmd) {
        Ok(o) if o.status.success() => o,
        _ => return HashMap::new(),
    };

    // lsof -t with multiple files just lists PIDs (no file association).
    // We need per-file results, so use full output instead.
    drop(output);

    let mut cmd = crate::process::command("lsof");
    cmd.arg("-F").arg("pn"); // machine-readable: p=PID, n=name fields
    for path in socket_paths {
        cmd.arg(path);
    }

    let output = match crate::process::safe_output(&mut cmd) {
        Ok(o) if o.status.success() => o,
        _ => return HashMap::new(),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut result: HashMap<std::path::PathBuf, Vec<u32>> = HashMap::new();
    let mut current_pid: Option<u32> = None;

    // lsof -F output: lines starting with 'p' = PID, 'n' = name (path)
    for line in stdout.lines() {
        if let Some(pid_str) = line.strip_prefix('p') {
            current_pid = pid_str.parse().ok();
        } else if let Some(name) = line.strip_prefix('n')
            && let Some(pid) = current_pid
        {
            let path = std::path::PathBuf::from(name);
            if socket_paths.contains(&path) {
                result.entry(path).or_default().push(pid);
            }
        }
    }

    result
}

/// Return the first direct child pid of `pid` via `/proc/<pid>/task/<pid>/children`.
/// Used to walk from a dtach daemon down to the actual shell process.
#[cfg(target_os = "linux")]
fn first_proc_child(pid: u32) -> Option<u32> {
    let path = format!("/proc/{}/task/{}/children", pid, pid);
    let contents = std::fs::read_to_string(path).ok()?;
    contents
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn first_proc_child(pid: u32) -> Option<u32> {
    let output = std::process::Command::new("pgrep")
        .args(["-P", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .and_then(|s| s.trim().parse().ok())
}

#[cfg(not(unix))]
fn first_proc_child(_pid: u32) -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::build_terminal_env;
    use std::collections::HashMap;

    #[test]
    fn terminal_env_preserves_required_values() {
        let mut user = HashMap::new();
        user.insert("TERM".to_string(), "dumb".to_string());
        user.insert("COLORTERM".to_string(), "false".to_string());
        user.insert("NOTMUX_TERMINAL_ID".to_string(), "wrong".to_string());
        user.insert("CUSTOM".to_string(), "ok".to_string());

        let env = build_terminal_env("terminal-1", &user);

        assert_eq!(env.get("TERM").map(String::as_str), Some("xterm-256color"));
        assert_eq!(env.get("COLORTERM").map(String::as_str), Some("truecolor"));
        assert_eq!(
            env.get("NOTMUX_TERMINAL_ID").map(String::as_str),
            Some("terminal-1")
        );
        assert_eq!(env.get("CUSTOM").map(String::as_str), Some("ok"));
    }

    #[cfg(not(windows))]
    #[test]
    fn terminal_env_expands_path_placeholder() {
        // The shim dir derives from NOTMUX_CONFIG_DIR, which store tests
        // mutate — serialize against them.
        let _guard = crate::test_env_lock();
        let mut user = HashMap::new();
        user.insert("PATH".to_string(), "/custom/bin:$PATH".to_string());

        let env = build_terminal_env("terminal-1", &user);
        let path = env.get("PATH").expect("PATH should be set");

        // The agent-hook shim dir is prepended ahead of the user's PATH when
        // installable (it almost always is), so the user's entry follows it.
        let expected_prefix = super::agent_hook_shim_dir()
            .map(|d| format!("{}:/custom/bin:", d.display()))
            .unwrap_or_else(|| "/custom/bin:".to_string());
        assert!(
            path.starts_with(&expected_prefix),
            "PATH {path:?} should start with {expected_prefix:?}"
        );
        assert!(!path.contains("$PATH"));
    }

    #[test]
    fn terminal_env_drops_reserved_orchestration_keys() {
        let mut user = HashMap::new();
        user.insert("NOTMUX_RUN_ID".to_string(), "leak".to_string());
        user.insert("NOTMUX_AGENT_ROLE".to_string(), "worker".to_string());
        user.insert("KEEP".to_string(), "1".to_string());
        let env = build_terminal_env("t", &user);
        assert!(!env.contains_key("NOTMUX_RUN_ID"));
        assert!(!env.contains_key("NOTMUX_AGENT_ROLE"));
        assert_eq!(env.get("KEEP").map(String::as_str), Some("1"));
    }

    #[cfg(unix)]
    mod managed {
        use super::super::{PtyEvent, PtyManager};
        use crate::session_backend::SessionBackend;
        use std::collections::HashMap;
        use std::time::{Duration, Instant};

        /// Collect output and the exit event of one terminal.
        fn drain(rx: &async_channel::Receiver<PtyEvent>, id: &str) -> (String, Option<u32>) {
            let mut out = Vec::new();
            let start = Instant::now();
            let mut exit = None;
            while start.elapsed() < Duration::from_secs(15) {
                match rx.recv_blocking() {
                    Ok(PtyEvent::Data { terminal_id, data }) if terminal_id == id => out.extend(data),
                    Ok(PtyEvent::Exit { terminal_id, exit_code }) if terminal_id == id => {
                        exit = Some(exit_code);
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            let exit = exit.expect("exit event arrives");
            (String::from_utf8_lossy(&out).replace("\r\n", "\n"), exit)
        }

        #[test]
        fn argv_boundaries_survive_verbatim() {
            let _guard = crate::test_env_lock();
            let (manager, rx) = PtyManager::new(SessionBackend::None);
            let args: Vec<String> = ["-c", "printf '%s\\n' \"$@\"", "sh", "with space", "\"quoted\"", "it's", "ünïcödé ✓", "--flag=x y"]
                .iter()
                .map(|s| s.to_string())
                .collect();
            let reserved = vec![("NOTMUX_RUN_ID".to_string(), "run-1".to_string())];
            manager
                .create_managed_terminal("managed-argv", std::path::Path::new("/bin/sh"), &args, "/", &HashMap::new(), &reserved)
                .unwrap();
            assert!(manager.is_managed("managed-argv"));
            assert!(manager.get_shell_pid("managed-argv").is_some());
            let (out, code) = drain(&rx, "managed-argv");
            assert_eq!(out, "with space\n\"quoted\"\nit's\nünïcödé ✓\n--flag=x y\n");
            assert_eq!(code, Some(0));
            manager.cleanup_exited("managed-argv");
        }

        #[test]
        fn reserved_env_reaches_the_process_and_exit_code_is_reported() {
            let _guard = crate::test_env_lock();
            let (manager, rx) = PtyManager::new(SessionBackend::None);
            let args: Vec<String> = ["-c", "echo \"$NOTMUX_RUN_ID/$NOTMUX_AGENT_ROLE/$NOTMUX_TERMINAL_ID\"; exit 7"]
                .iter()
                .map(|s| s.to_string())
                .collect();
            let reserved = vec![
                ("NOTMUX_RUN_ID".to_string(), "run-2".to_string()),
                ("NOTMUX_AGENT_ROLE".to_string(), "worker".to_string()),
            ];
            manager
                .create_managed_terminal("managed-env", std::path::Path::new("/bin/sh"), &args, "/", &HashMap::new(), &reserved)
                .unwrap();
            let (out, code) = drain(&rx, "managed-env");
            assert_eq!(out.trim(), "run-2/worker/managed-env");
            assert_eq!(code, Some(7));
            manager.cleanup_exited("managed-env");
        }

        #[test]
        fn immediately_exiting_process_is_not_lost() {
            let _guard = crate::test_env_lock();
            let (manager, rx) = PtyManager::new(SessionBackend::None);
            let args: Vec<String> = vec!["-c".into(), "exit 3".into()];
            manager
                .create_managed_terminal("managed-fast", std::path::Path::new("/bin/sh"), &args, "/", &HashMap::new(), &[])
                .unwrap();
            let (_, code) = drain(&rx, "managed-fast");
            assert_eq!(code, Some(3));
            manager.cleanup_exited("managed-fast");
        }

        #[test]
        fn lingering_grandchild_does_not_hide_the_exit() {
            let _guard = crate::test_env_lock();
            let (manager, rx) = PtyManager::new(SessionBackend::None);
            // The shell exits while a background sleep keeps the PTY open.
            let args: Vec<String> = vec!["-c".into(), "sleep 30 & exit 5".into()];
            let started = Instant::now();
            manager
                .create_managed_terminal("managed-linger", std::path::Path::new("/bin/sh"), &args, "/", &HashMap::new(), &[])
                .unwrap();
            let (_, code) = drain(&rx, "managed-linger");
            assert_eq!(code, Some(5));
            assert!(started.elapsed() < Duration::from_secs(10), "exit reported without waiting for the grandchild");
            manager.kill("managed-linger");
        }

        #[test]
        fn setup_errors_leave_no_terminal_behind() {
            let _guard = crate::test_env_lock();
            let (manager, _rx) = PtyManager::new(SessionBackend::None);
            let none: Vec<String> = vec![];
            let e = manager
                .create_managed_terminal("m-missing", std::path::Path::new("/nonexistent/agent"), &none, "/", &HashMap::new(), &[])
                .unwrap_err();
            assert!(e.to_string().contains("does not exist"), "{e}");
            let e = manager
                .create_managed_terminal("m-cwd", std::path::Path::new("/bin/sh"), &none, "/nonexistent/dir", &HashMap::new(), &[])
                .unwrap_err();
            assert!(e.to_string().contains("working directory"), "{e}");
            let bad = vec![("PATH".to_string(), "x".to_string())];
            let e = manager
                .create_managed_terminal("m-env", std::path::Path::new("/bin/sh"), &none, "/", &HashMap::new(), &bad)
                .unwrap_err();
            assert!(e.to_string().contains("not a reserved"), "{e}");
            assert!(!manager.is_managed("m-missing"));
            assert!(manager.get_shell_pid("m-cwd").is_none());
            assert!(manager.get_shell_pid("m-env").is_none());
        }

        #[test]
        fn kill_stops_a_running_managed_process() {
            let _guard = crate::test_env_lock();
            let (manager, rx) = PtyManager::new(SessionBackend::None);
            let args: Vec<String> = vec!["-c".into(), "sleep 60".into()];
            manager
                .create_managed_terminal("managed-kill", std::path::Path::new("/bin/sh"), &args, "/", &HashMap::new(), &[])
                .unwrap();
            let pid = manager.get_shell_pid("managed-kill").unwrap();
            manager.kill("managed-kill");
            let (_, code) = drain(&rx, "managed-kill");
            assert_eq!(code, None, "killed by signal: no exit code");
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                if unsafe { libc::kill(pid as i32, 0) } != 0 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("process {pid} still alive after kill");
        }
    }
}
