//! `notmux server run`: the long-lived process that owns the PTYs.
//!
//! The server holds no policy. Local clients send the exact command (argv,
//! cwd, full environment) for every pane, so nothing about a pane depends on
//! the environment the server happened to be started from. It keeps a
//! bounded replay buffer per terminal so a client that attaches later sees
//! the recent output, runs its own emulator per terminal (screen text and
//! agent state for every client, over SSH too), saves what is needed to
//! restore terminals after a restart or a stop (and resumes their agents
//! when it restores them), hands its terminals to a newer server
//! on upgrade without stopping them, and exits on its own once it has
//! neither terminals nor clients.

#[cfg(unix)]
use super::handoff::{self, HandoffHeader, HandoffTerminal};
use super::protocol::{
    ClientMessage, Frame, MAX_FRAME_LEN, PROTOCOL_VERSION, Reply, ServerMessage, SpawnSpec,
    TermSize, TerminalInfo, decode_control, encode_control, encode_data, read_frame,
};
use super::pty::{Freeze, HostPty, PtyEvent};
use super::state::{SavedState, SavedTerminal, StateFiles};
use super::transport::{Listener, Stream, tokens_match};
use crate::agent_detect::{self, ScreenSnapshot};
use crate::terminal::{Terminal, TerminalSize, TerminalTransport};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use portable_pty::{CommandBuilder, PtySize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{self, Write};
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};

/// Output kept per terminal for clients that attach later.
const REPLAY_LIMIT: usize = 2 * 1024 * 1024;
/// Frames queued per client before it counts as stuck and is disconnected;
/// a slow client must never stall the PTYs or the other clients.
const CLIENT_QUEUE_FRAMES: usize = 4096;
/// How long a full client queue may block before the client is dropped.
/// It can reconnect and gets the replay buffer.
const SLOW_CLIENT_GRACE: Duration = Duration::from_secs(3);
/// Exited terminals remembered for clients that attach after the exit.
const EXITED_LIMIT: usize = 256;
/// Time a new connection has to send its `Hello`.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the manifest is written when something changed.
const PERSIST_INTERVAL: Duration = Duration::from_secs(3);
/// How often changed replay buffers are written.
const REPLAY_PERSIST_INTERVAL: Duration = Duration::from_secs(30);
/// Deadline for every step of a handoff.
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(10);
/// Limits for client layouts.
const MAX_LAYOUTS: usize = 64;
const MAX_LAYOUT_BYTES: usize = 256 * 1024;

pub struct HostOptions {
    pub socket: PathBuf,
    /// The NotMux version this server runs, reported to clients.
    pub version: String,
    /// Exit after this long without terminals and without clients.
    pub idle_exit: Duration,
    /// Take over the terminals of an upgrading server through this socket.
    pub adopt: Option<PathBuf>,
    /// Called once the server listens, then with the terminal listing every
    /// second (plugin startup and event hooks run from here).
    pub observer: Option<Observer>,
    /// Serves `Extension` requests (agent orchestration) inside the server.
    pub extension: Option<Arc<dyn ServerExtension>>,
    /// Resume the recorded agent session when a restorable terminal is
    /// started again (notherdr's `session.resume_agents_on_restore`).
    pub resume_agents: bool,
}

/// Policy the server itself does not hold, plugged in by the binary: agent
/// orchestration. Each request runs on its own thread, so a long poll does
/// not hold up other clients.
pub trait ServerExtension: Send + Sync {
    /// The server listens; `context` stays valid for the server's lifetime.
    fn started(&self, context: ServerContext);
    /// Answer one request (JSON in, JSON out).
    fn handle(&self, body: &str) -> String;
    /// A terminal's process ended (`exit_code` `None`: killed or unknown).
    fn terminal_exited(&self, terminal_id: &str, exit_code: Option<u32>);
}

/// What an extension may do with the server's terminals.
#[derive(Clone)]
pub struct ServerContext {
    host: std::sync::Weak<Host>,
}

impl ServerContext {
    /// A context without a server: every call does nothing (for tests of
    /// extensions).
    pub fn detached() -> Self {
        Self {
            host: std::sync::Weak::new(),
        }
    }

    fn host(&self) -> Result<Arc<Host>> {
        self.host.upgrade().context("the server is gone")
    }

    /// Start a terminal running exactly `command`, with no client attached.
    pub fn spawn(
        &self,
        terminal_id: &str,
        command: super::protocol::ExactCommand,
        managed: bool,
        size: TermSize,
    ) -> Result<TerminalInfo> {
        let host = self.host()?;
        spawn(&host, None, terminal_id, SpawnSpec::Exact { command }, managed, size)
    }

    /// Kill a terminal and drop it, telling its clients it exited.
    pub fn kill(&self, terminal_id: &str) {
        if let Ok(host) = self.host() {
            kill(&host, terminal_id, None);
        }
    }

    pub fn list(&self) -> Vec<TerminalInfo> {
        self.host().map(|host| list_terminals(&host)).unwrap_or_default()
    }

    /// The visible screen as text; `None` for an unknown terminal.
    pub fn screen(&self, terminal_id: &str) -> Option<Vec<String>> {
        let host = self.host().ok()?;
        let state = host.state.lock();
        state.terminals.get(terminal_id).map(Entry::screen_lines)
    }

    /// The last `rows` rendered rows with scrollback, each with whether it
    /// wraps into the next; `None` for an unknown terminal.
    pub fn recent_lines(&self, terminal_id: &str, rows: usize) -> Option<Vec<(String, bool)>> {
        let host = self.host().ok()?;
        let state = host.state.lock();
        state.terminals.get(terminal_id).map(|e| e.screen.recent_text_lines(rows))
    }

    /// Whether the terminal's program enabled bracketed paste.
    pub fn bracketed_paste(&self, terminal_id: &str) -> bool {
        self.host().is_ok_and(|host| {
            host.state
                .lock()
                .terminals
                .get(terminal_id)
                .is_some_and(|e| e.screen.bracketed_paste())
        })
    }

    /// The terminal's window title, as its program set it.
    pub fn title(&self, terminal_id: &str) -> Option<String> {
        let host = self.host().ok()?;
        let state = host.state.lock();
        state.terminals.get(terminal_id).and_then(|e| e.screen.title())
    }

    /// Write bytes to a terminal as if typed.
    pub fn send_input(&self, terminal_id: &str, bytes: &[u8]) -> Result<()> {
        let host = self.host()?;
        let state = host.state.lock();
        let pty = state
            .terminals
            .get(terminal_id)
            .and_then(|e| e.pty.as_ref())
            .with_context(|| format!("terminal {terminal_id} is not running"))?;
        pty.write(bytes);
        Ok(())
    }

    /// Send an event to every connected client.
    pub fn broadcast(&self, body: String) {
        if let Ok(host) = self.host() {
            host.state.lock().send_to_all(&ServerMessage::Event { body });
        }
    }
}

/// Watches a running server from inside it, without being a client (so
/// the server still exits when idle).
pub trait ServerObserver: Send {
    fn started(&mut self) {}
    fn listing(&mut self, terminals: &[TerminalInfo]);
}

pub type Observer = Box<dyn ServerObserver>;

/// Bounded byte history of one terminal, addressed by absolute byte
/// offsets so a reconnecting client asks only for what it is missing.
struct Replay {
    bytes: VecDeque<u8>,
    /// Offset of `bytes[0]`.
    start: u64,
    trimmed: bool,
}

impl Replay {
    fn new() -> Self {
        Self::restore(0, Vec::new())
    }

    fn restore(start: u64, bytes: Vec<u8>) -> Self {
        let mut replay = Self {
            bytes: bytes.into(),
            start,
            trimmed: start > 0,
        };
        replay.trim();
        replay
    }

    fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    fn trim(&mut self) {
        if self.bytes.len() > REPLAY_LIMIT {
            let excess = self.bytes.len() - REPLAY_LIMIT;
            self.bytes.drain(..excess);
            self.start += excess as u64;
            self.trimmed = true;
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        self.trim();
    }

    /// Everything buffered, with its start offset (for handoff and disk).
    fn raw(&self) -> (u64, Vec<u8>) {
        (self.start, self.bytes.iter().copied().collect())
    }

    /// What a client attaching with `from` needs, and the offset it starts
    /// at. A client that already has a still-buffered prefix gets exactly
    /// the rest; otherwise it gets the whole buffer, which after trimming
    /// starts at a line break so it does not begin inside an escape
    /// sequence.
    fn snapshot_from(&self, from: Option<u64>) -> (u64, Vec<u8>) {
        let end = self.end();
        if let Some(from) = from
            && from >= self.start
        {
            let from = from.min(end);
            let skip = (from - self.start) as usize;
            return (from, self.bytes.iter().skip(skip).copied().collect());
        }
        let bytes: Vec<u8> = self.bytes.iter().copied().collect();
        if !self.trimmed {
            return (self.start, bytes);
        }
        match bytes.iter().position(|&b| b == b'\n') {
            Some(pos) => (self.start + pos as u64 + 1, bytes[pos + 1..].to_vec()),
            None => (self.start, bytes),
        }
    }
}

/// The server's emulator never answers queries; the clients' emulators do.
struct SilentTransport;

impl TerminalTransport for SilentTransport {
    fn send_input(&self, _terminal_id: &str, _data: &[u8]) {}
    fn resize(&self, _terminal_id: &str, _cols: u16, _rows: u16) {}
    fn uses_mouse_backend(&self) -> bool {
        false
    }
}

struct Entry {
    /// The PTY while the program runs.
    pty: Option<HostPty>,
    pid: Option<u32>,
    managed: bool,
    exited: bool,
    exit_code: Option<u32>,
    /// Restored from disk after a restart: not running, restorable.
    dormant: bool,
    size: TermSize,
    command: String,
    cwd: Option<String>,
    argv: Vec<String>,
    replay: Replay,
    /// The server's own view of the screen.
    screen: Terminal,
    subscribers: HashSet<u64>,
    /// Clients that attached and have not sent a size yet. Their first
    /// resize always reaches the program, so full-screen programs redraw
    /// for the new client even when the size did not change.
    needs_redraw: HashSet<u64>,
    /// Start order; listings are sorted by it.
    seq: u64,
    /// Replay end offset last written to disk.
    persisted_offset: u64,
    /// Values reported with `SetMetadata`.
    metadata: std::collections::BTreeMap<String, String>,
}

impl Entry {
    fn new(terminal_id: &str, size: TermSize, seq: u64) -> Self {
        let screen = Terminal::new(
            terminal_id.to_string(),
            TerminalSize {
                cols: size.cols.max(1),
                rows: size.rows.max(1),
                ..TerminalSize::default()
            },
            Arc::new(SilentTransport),
            String::new(),
        );
        Self {
            pty: None,
            pid: None,
            managed: false,
            exited: false,
            exit_code: None,
            dormant: false,
            size,
            command: String::new(),
            cwd: None,
            argv: Vec::new(),
            replay: Replay::new(),
            screen,
            subscribers: HashSet::new(),
            needs_redraw: HashSet::new(),
            seq,
            persisted_offset: 0,
            metadata: std::collections::BTreeMap::new(),
        }
    }

    fn info(&self, terminal_id: &str) -> TerminalInfo {
        TerminalInfo {
            terminal_id: terminal_id.to_string(),
            pid: self.pid,
            managed: self.managed,
            exited: self.exited,
            exit_code: self.exit_code,
            size: self.size,
            clients: u32::try_from(self.subscribers.len()).unwrap_or(u32::MAX),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            foreground: None,
            foreground_pid: None,
            argv: self.argv.clone(),
            dormant: self.dormant,
            agent_kind: None,
            agent_state: None,
            offset: self.replay.end(),
            metadata: self.metadata.clone(),
        }
    }

    fn is_live(&self) -> bool {
        self.pty.is_some()
    }

    fn screen_lines(&self) -> Vec<String> {
        let mut lines = self.screen.screen_text_lines();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines
    }
}

struct ClientHandle {
    tx: SyncSender<Vec<u8>>,
}

#[derive(Default)]
struct HostState {
    terminals: HashMap<String, Entry>,
    exited_order: VecDeque<String>,
    clients: HashMap<u64, ClientHandle>,
    next_seq: u64,
    layouts: BTreeMap<String, String>,
    /// The manifest on disk is out of date.
    dirty: bool,
}

impl HostState {
    /// Queue frames for one client. A client whose queue stays full is
    /// dropped; dropping its sender ends its writer thread, which closes
    /// the socket.
    fn send(&mut self, client: u64, frames: Vec<Vec<u8>>) {
        let Some(handle) = self.clients.get(&client) else {
            return;
        };
        for frame in frames {
            let mut frame = frame;
            let deadline = Instant::now() + SLOW_CLIENT_GRACE;
            loop {
                match handle.tx.try_send(frame) {
                    Ok(()) => break,
                    // A busy client gets a moment to catch up (this applies
                    // backpressure to the PTYs, as an in-process PTY would).
                    Err(TrySendError::Full(back)) if Instant::now() < deadline => {
                        frame = back;
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(TrySendError::Full(_)) => {
                        log::warn!("server: client {client} is not reading, disconnecting it");
                        self.drop_client(client);
                        return;
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        self.drop_client(client);
                        return;
                    }
                }
            }
        }
    }

    fn send_message(&mut self, client: u64, message: &ServerMessage) {
        match encode_control(message) {
            Ok(frame) => self.send(client, vec![frame]),
            Err(e) => log::error!("server: cannot encode message: {e}"),
        }
    }

    fn send_to_all(&mut self, message: &ServerMessage) {
        let clients: Vec<u64> = self.clients.keys().copied().collect();
        for client in clients {
            self.send_message(client, message);
        }
    }

    fn broadcast(&mut self, terminal_id: &str, frames: &[Vec<u8>], except: Option<u64>) {
        let Some(entry) = self.terminals.get(terminal_id) else {
            return;
        };
        let targets: Vec<u64> = entry
            .subscribers
            .iter()
            .copied()
            .filter(|c| Some(*c) != except)
            .collect();
        for client in targets {
            self.send(client, frames.to_vec());
        }
    }

    fn drop_client(&mut self, client: u64) {
        self.clients.remove(&client);
        for entry in self.terminals.values_mut() {
            entry.subscribers.remove(&client);
            entry.needs_redraw.remove(&client);
        }
    }

    fn remember_exited(&mut self, terminal_id: &str) {
        self.exited_order.push_back(terminal_id.to_string());
        while self.exited_order.len() > EXITED_LIMIT {
            if let Some(old) = self.exited_order.pop_front()
                && self.terminals.get(&old).is_some_and(|e| e.exited && !e.dormant)
            {
                self.terminals.remove(&old);
            }
        }
    }

    fn has_live_terminals(&self) -> bool {
        self.terminals.values().any(Entry::is_live)
    }

    fn take_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    /// Running and restorable terminals, plus the layouts.
    fn saved_state(&self) -> SavedState {
        let mut terminals: Vec<SavedTerminal> = self
            .terminals
            .iter()
            .filter(|(_, e)| e.is_live() || e.dormant)
            .map(|(id, e)| SavedTerminal {
                terminal_id: id.clone(),
                seq: e.seq,
                cwd: e.cwd.clone(),
                argv: e.argv.clone(),
                command: e.command.clone(),
                cols: e.size.cols,
                rows: e.size.rows,
                offset: e.replay.end(),
            })
            .collect();
        terminals.sort_by_key(|t| t.seq);
        SavedState {
            version: 0,
            layouts: self.layouts.clone(),
            terminals,
        }
    }
}

struct Host {
    state: Mutex<HostState>,
    events: mpsc::Sender<PtyEvent>,
    freeze: Arc<Freeze>,
    version: String,
    socket: PathBuf,
    files: StateFiles,
    next_client: AtomicU64,
    upgrading: AtomicBool,
    /// Stopped on purpose: the saved state is final, terminals that end now
    /// stay restorable.
    stopping: AtomicBool,
    extension: Option<Arc<dyn ServerExtension>>,
    resume_agents: bool,
    /// Unix seconds this server started; agent sessions recorded since then
    /// ran during this server's lifetime.
    started_at: u64,
}

impl Host {
    /// Tell the extension a terminal ended, off the caller's thread (which
    /// may hold the state lock).
    fn report_exit(&self, terminal_id: &str, exit_code: Option<u32>) {
        let Some(extension) = self.extension.clone() else {
            return;
        };
        let terminal_id = terminal_id.to_string();
        let _ = std::thread::Builder::new()
            .name("server-extension-exit".into())
            .spawn(move || extension.terminal_exited(&terminal_id, exit_code));
    }
}

/// Run the server in the current process until it is stopped, idle, or
/// has handed its terminals to a newer server.
pub fn run(options: HostOptions) -> Result<()> {
    let dir = options
        .socket
        .parent()
        .context("socket path has no parent directory")?
        .to_path_buf();
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }

    // Adopting: take the terminals first; the old server releases the lock
    // only once it has our acknowledgement.
    #[cfg(unix)]
    let adopted = match &options.adopt {
        Some(path) => Some(receive_handoff(path)?),
        None => None,
    };
    #[cfg(not(unix))]
    if options.adopt.is_some() {
        anyhow::bail!("taking over terminals from another server is not supported on this platform");
    }
    #[cfg(unix)]
    let adopting = adopted.is_some();
    #[cfg(not(unix))]
    let adopting = false;

    // The lock decides who owns the endpoint; a stale socket or endpoint
    // file from a crashed server is replaced only by the lock holder.
    let lock_path = options.socket.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    let lock_deadline = Instant::now() + if adopting { HANDOFF_TIMEOUT } else { Duration::ZERO };
    while lock.try_lock().is_err() {
        if Instant::now() >= lock_deadline {
            anyhow::bail!("another notmux server already owns {}", options.socket.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(&options.socket);
    let listener = Listener::bind(&options.socket)
        .with_context(|| format!("bind {}", options.socket.display()))?;

    let host = start_host(
        options.socket.clone(),
        options.version.clone(),
        options.extension.clone(),
        options.resume_agents,
    )?;
    #[cfg(unix)]
    if let Some((header, replays, fds)) = adopted {
        adopt_terminals(&host, header, replays, fds);
    }
    // After adoption: the extension sees the terminals that kept running.
    if let Some(extension) = &options.extension {
        extension.started(ServerContext {
            host: Arc::downgrade(&host),
        });
    }
    log::info!(
        "notmux server {} (protocol {PROTOCOL_VERSION}) listening on {}",
        options.version,
        options.socket.display()
    );
    {
        let host = host.clone();
        std::thread::Builder::new()
            .name("server-persist".into())
            .spawn(move || persist_loop(host))?;
    }
    {
        let host = host.clone();
        let idle_exit = options.idle_exit;
        std::thread::Builder::new()
            .name("server-idle".into())
            .spawn(move || watch_idle(host, idle_exit))?;
    }
    if let Some(mut observer) = options.observer {
        let host = host.clone();
        std::thread::Builder::new()
            .name("server-observer".into())
            .spawn(move || {
                observer.started();
                loop {
                    let terminals = list_terminals(&host);
                    observer.listing(&terminals);
                    std::thread::sleep(Duration::from_secs(1));
                }
            })?;
    }
    accept_loop(host, listener);
    drop(lock);
    Ok(())
}

/// Create the host, restore saved terminals as dormant, and start
/// processing PTY events.
fn start_host(
    socket: PathBuf,
    version: String,
    extension: Option<Arc<dyn ServerExtension>>,
    resume_agents: bool,
) -> Result<Arc<Host>> {
    let files = StateFiles::beside(&socket);
    let saved = files.load();
    let mut state = HostState {
        layouts: saved.layouts,
        ..HostState::default()
    };
    for t in saved.terminals {
        let size = TermSize {
            cols: t.cols.max(1),
            rows: t.rows.max(1),
        };
        let mut entry = Entry::new(&t.terminal_id, size, t.seq);
        let bytes = files.load_replay(&t.terminal_id);
        entry.screen.process_replayed_output(&bytes);
        entry.replay = Replay::restore(t.offset.saturating_sub(bytes.len() as u64), bytes);
        entry.persisted_offset = t.offset;
        entry.exited = true;
        entry.dormant = true;
        entry.command = t.command;
        entry.cwd = t.cwd;
        entry.argv = t.argv;
        state.next_seq = state.next_seq.max(t.seq + 1);
        state.terminals.insert(t.terminal_id, entry);
    }
    if !state.terminals.is_empty() {
        log::info!("server: {} restorable terminals from disk", state.terminals.len());
    }

    let (events, events_rx) = mpsc::channel();
    let host = Arc::new(Host {
        state: Mutex::new(state),
        events,
        freeze: Arc::new(Freeze::default()),
        version,
        socket,
        files,
        next_client: AtomicU64::new(1),
        upgrading: AtomicBool::new(false),
        stopping: AtomicBool::new(false),
        extension,
        resume_agents,
        started_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    });
    let pump_host = host.clone();
    std::thread::Builder::new()
        .name("server-pty-events".into())
        .spawn(move || pump_pty_events(pump_host, events_rx))?;
    Ok(host)
}

fn accept_loop(host: Arc<Host>, listener: Listener) {
    #[cfg(unix)]
    let own_uid = current_uid();
    let token = listener.token().map(str::to_string);
    loop {
        let stream = match listener.accept() {
            Ok(stream) => stream,
            Err(e) => {
                log::warn!("server: accept failed: {e}");
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        // Unix sockets: only the same user. TCP: the token, checked first
        // thing in `serve_client`.
        #[cfg(unix)]
        if let Some(unix) = stream.as_unix() {
            match peer_uid(unix) {
                Ok(uid) if uid == own_uid => {}
                Ok(uid) => {
                    log::warn!("server: refusing connection from uid {uid}");
                    continue;
                }
                Err(e) => {
                    log::warn!("server: cannot identify peer: {e}");
                    continue;
                }
            }
        }
        let host = host.clone();
        let token = token.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("server-client".into())
            .spawn(move || serve_client(host, stream, token))
        {
            log::error!("server: cannot start client thread: {e}");
        }
    }
}

fn pump_pty_events(host: Arc<Host>, events: Receiver<PtyEvent>) {
    while let Ok(event) = events.recv() {
        match event {
            PtyEvent::Output { terminal_id, bytes } => {
                let mut state = host.state.lock();
                let Some(entry) = state.terminals.get_mut(&terminal_id) else {
                    continue;
                };
                entry.replay.push(&bytes);
                entry.screen.process_output(&bytes);
                if entry.subscribers.is_empty() {
                    continue;
                }
                match encode_data(&terminal_id, &bytes) {
                    Ok(frames) => state.broadcast(&terminal_id, &frames, None),
                    Err(e) => log::error!("server: cannot encode output: {e}"),
                }
            }
            PtyEvent::Exited {
                terminal_id,
                exit_code,
            } => {
                let mut state = host.state.lock();
                let Some(entry) = state.terminals.get_mut(&terminal_id) else {
                    continue;
                };
                if entry.exited {
                    continue;
                }
                entry.pty = None;
                entry.exited = true;
                entry.exit_code = exit_code;
                if host.stopping.load(Ordering::SeqCst) {
                    // Ended while stopping (killed PTYs report nothing; this
                    // is a program ending on its own meanwhile): saved
                    // already and restored on the next start, so clients do
                    // not hear an exit (they see
                    // the server go, as after a crash) and nothing is
                    // removed from disk. Dormant keeps it in any manifest
                    // still written.
                    entry.dormant = true;
                    drop(state);
                    host.report_exit(&terminal_id, exit_code);
                    continue;
                }
                let message = ServerMessage::Exited {
                    terminal_id: terminal_id.clone(),
                    exit_code,
                };
                if let Ok(frame) = encode_control(&message) {
                    state.broadcast(&terminal_id, &[frame], None);
                }
                state.remember_exited(&terminal_id);
                // A program that ended is not restored after a restart.
                state.dirty = true;
                host.files.remove_replay(&terminal_id);
                drop(state);
                host.report_exit(&terminal_id, exit_code);
            }
            PtyEvent::Barrier(done) => {
                let _ = done.send(());
            }
        }
    }
}

/// Write the manifest when it changed and changed replay buffers now and
/// then, so a crash or a reboot loses at most a few seconds of layout and
/// half a minute of output history.
fn persist_loop(host: Arc<Host>) {
    let mut last_replays = Instant::now();
    loop {
        std::thread::sleep(PERSIST_INTERVAL);
        if host.upgrading.load(Ordering::SeqCst) || host.stopping.load(Ordering::SeqCst) {
            continue;
        }
        let replays_due = last_replays.elapsed() >= REPLAY_PERSIST_INTERVAL;
        if replays_due {
            last_replays = Instant::now();
        }
        persist(&host, replays_due);
    }
}

fn persist(host: &Host, with_replays: bool) {
    let (manifest, replays) = {
        let mut state = host.state.lock();
        let manifest = state.dirty.then(|| state.saved_state());
        state.dirty = false;
        let mut replays = Vec::new();
        if with_replays {
            for (id, entry) in state.terminals.iter_mut() {
                if entry.is_live() && entry.replay.end() != entry.persisted_offset {
                    entry.persisted_offset = entry.replay.end();
                    replays.push((id.clone(), entry.replay.raw().1));
                }
            }
        }
        // Offsets in the manifest must match the replay files.
        let manifest = if replays.is_empty() {
            manifest
        } else {
            Some(state.saved_state())
        };
        (manifest, replays)
    };
    for (id, bytes) in replays {
        if let Err(e) = host.files.save_replay(&id, &bytes) {
            log::warn!("server: cannot save output of {id}: {e}");
        }
    }
    if let Some(manifest) = manifest
        && let Err(e) = host.files.save(&manifest)
    {
        log::warn!("server: cannot save state: {e}");
        host.state.lock().dirty = true;
    }
}

fn watch_idle(host: Arc<Host>, idle_exit: Duration) {
    let mut idle_since: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if host.upgrading.load(Ordering::SeqCst) {
            idle_since = None;
            continue;
        }
        let idle = {
            let state = host.state.lock();
            state.clients.is_empty() && !state.has_live_terminals()
        };
        if !idle {
            idle_since = None;
            continue;
        }
        let since = *idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= idle_exit {
            log::info!("server: no terminals and no clients, exiting");
            persist(&host, true);
            let _ = std::fs::remove_file(&host.socket);
            std::process::exit(0);
        }
    }
}

fn serve_client(host: Arc<Host>, stream: Stream, token: Option<String>) {
    let client = host.next_client.fetch_add(1, Ordering::Relaxed);
    let mut reader = stream;
    let writer = match reader.try_clone() {
        Ok(writer) => writer,
        Err(e) => {
            log::warn!("server: cannot clone client socket: {e}");
            return;
        }
    };

    // Handshake before the client is registered.
    let _ = reader.set_read_timeout(Some(HELLO_TIMEOUT));
    let mut next_message = || match read_frame(&mut reader) {
        Ok(Some(Frame::Control(payload))) => decode_control::<ClientMessage>(&payload).ok(),
        _ => None,
    };
    // A TCP connection proves itself with the endpoint file's token first.
    if let Some(expected) = &token {
        match next_message() {
            Some(ClientMessage::Auth { token }) if tokens_match(&token, expected) => {}
            _ => {
                log::warn!("server: refusing a connection without the right token");
                return;
            }
        }
    }
    let hello = next_message();
    let _ = reader.set_read_timeout(None);
    let name = match hello {
        Some(ClientMessage::Hello {
            protocol,
            version,
            client: name,
        }) => {
            if protocol != PROTOCOL_VERSION {
                let refusal = ServerMessage::Refused {
                    protocol: PROTOCOL_VERSION,
                    version: host.version.clone(),
                    reason: format!(
                        "client speaks protocol {protocol} ({version}), server speaks {PROTOCOL_VERSION} ({})",
                        host.version
                    ),
                };
                if let Ok(frame) = encode_control(&refusal) {
                    let mut w = writer;
                    let _ = w.write_all(&frame);
                }
                return;
            }
            format!("{name} {version}")
        }
        // Liveness probes connect and close without a hello.
        _ => return,
    };

    let (tx, rx) = sync_channel::<Vec<u8>>(CLIENT_QUEUE_FRAMES);
    {
        let mut state = host.state.lock();
        state.clients.insert(client, ClientHandle { tx });
        state.send_message(
            client,
            &ServerMessage::Welcome {
                protocol: PROTOCOL_VERSION,
                version: host.version.clone(),
                pid: std::process::id(),
            },
        );
    }
    log::info!("server: client {client} connected ({name})");
    if let Err(e) = std::thread::Builder::new()
        .name("server-client-writer".into())
        .spawn(move || write_client(writer, rx))
    {
        log::error!("server: cannot start writer thread: {e}");
        host.state.lock().drop_client(client);
        return;
    }

    loop {
        match read_frame(&mut reader) {
            Ok(Some(Frame::Control(payload))) => match decode_control::<ClientMessage>(&payload) {
                Ok(message) => handle_message(&host, client, message),
                Err(e) => {
                    log::warn!("server: client {client} sent invalid message: {e}");
                    break;
                }
            },
            Ok(Some(Frame::Data { terminal_id, bytes })) => {
                let state = host.state.lock();
                if let Some(pty) = state.terminals.get(&terminal_id).and_then(|e| e.pty.as_ref()) {
                    pty.write(&bytes);
                }
            }
            Ok(None) => break,
            Err(e) => {
                if e.kind() != io::ErrorKind::ConnectionReset {
                    log::debug!("server: client {client} read error: {e}");
                }
                break;
            }
        }
    }
    host.state.lock().drop_client(client);
    reader.shutdown();
    log::info!("server: client {client} disconnected");
}

fn write_client(mut stream: Stream, rx: Receiver<Vec<u8>>) {
    while let Ok(frame) = rx.recv() {
        if frame.len() > MAX_FRAME_LEN + 5 || stream.write_all(&frame).is_err() {
            break;
        }
    }
    stream.shutdown();
}

fn reply(host: &Host, client: u64, request: u64, reply: Reply) {
    host.state
        .lock()
        .send_message(client, &ServerMessage::Reply { request, reply });
}

fn handle_message(host: &Arc<Host>, client: u64, message: ClientMessage) {
    match message {
        ClientMessage::Hello { .. } | ClientMessage::Auth { .. } => {}
        ClientMessage::Spawn {
            request,
            terminal_id,
            spec,
            managed,
            size,
        } => {
            // On success `spawn` queues the reply itself, under the state
            // lock, so it precedes the first output frame.
            if let Err(e) = spawn(host, Some((client, request)), &terminal_id, spec, managed, size) {
                reply(
                    host,
                    client,
                    request,
                    Reply::Failed {
                        message: format!("{e:#}"),
                    },
                );
            }
        }
        ClientMessage::Attach {
            request,
            terminal_id,
            from_offset,
        } => {
            let mut state = host.state.lock();
            let Some(entry) = state.terminals.get_mut(&terminal_id) else {
                state.send_message(
                    client,
                    &ServerMessage::Reply {
                        request,
                        reply: Reply::NotFound,
                    },
                );
                return;
            };
            if entry.is_live() {
                entry.subscribers.insert(client);
                entry.needs_redraw.insert(client);
            }
            let info = entry.info(&terminal_id);
            let (replay_from, replay) = entry.replay.snapshot_from(from_offset);
            state.send_message(
                client,
                &ServerMessage::Reply {
                    request,
                    reply: Reply::Attached { info, replay_from },
                },
            );
            if !replay.is_empty()
                && let Ok(frames) = encode_data(&terminal_id, &replay)
            {
                state.send(client, frames);
            }
            state.send_message(
                client,
                &ServerMessage::ReplayEnd {
                    terminal_id: terminal_id.clone(),
                },
            );
        }
        ClientMessage::Detach { terminal_id } => {
            if let Some(entry) = host.state.lock().terminals.get_mut(&terminal_id) {
                entry.subscribers.remove(&client);
                entry.needs_redraw.remove(&client);
            }
        }
        ClientMessage::Resize { terminal_id, size } => {
            let mut state = host.state.lock();
            let Some(entry) = state.terminals.get_mut(&terminal_id) else {
                return;
            };
            let Some(pty) = entry.pty.as_ref() else {
                return;
            };
            let first_after_attach = entry.needs_redraw.remove(&client);
            if entry.size == size {
                if first_after_attach && size.rows > 1 {
                    // Same size: a resize to the same value raises no
                    // SIGWINCH, so step one row down and back.
                    pty.resize(size.cols, size.rows - 1);
                    pty.resize(size.cols, size.rows);
                }
                return;
            }
            pty.resize(size.cols, size.rows);
            entry.screen.resize_grid_only(size.cols, size.rows);
            entry.size = size;
            state.dirty = true;
            let message = ServerMessage::Resized {
                terminal_id: terminal_id.clone(),
                size,
            };
            if let Ok(frame) = encode_control(&message) {
                state.broadcast(&terminal_id, &[frame], Some(client));
            }
        }
        ClientMessage::Kill { terminal_id } => kill(host, &terminal_id, Some(client)),
        ClientMessage::Extension { request, body } => {
            let Some(extension) = host.extension.clone() else {
                reply(
                    host,
                    client,
                    request,
                    Reply::Failed {
                        message: "this server has no agent orchestration".into(),
                    },
                );
                return;
            };
            let host = host.clone();
            let spawned = std::thread::Builder::new()
                .name("server-extension".into())
                .spawn(move || {
                    let body = extension.handle(&body);
                    reply(&host, client, request, Reply::Extension { body });
                });
            if let Err(e) = spawned {
                log::error!("server: cannot start extension thread: {e}");
            }
        }
        ClientMessage::Forget { terminal_id } => {
            let mut state = host.state.lock();
            if state
                .terminals
                .get(&terminal_id)
                .is_some_and(|e| e.exited || e.dormant)
            {
                state.terminals.remove(&terminal_id);
                state.dirty = true;
                host.files.remove_replay(&terminal_id);
            }
        }
        ClientMessage::List { request } => {
            let terminals = list_terminals(host);
            reply(host, client, request, Reply::Terminals { terminals });
        }
        ClientMessage::Screen {
            request,
            terminal_id,
        } => {
            let answer = match host.state.lock().terminals.get(&terminal_id) {
                Some(entry) => Reply::Screen {
                    lines: entry.screen_lines(),
                },
                None => Reply::NotFound,
            };
            reply(host, client, request, answer);
        }
        ClientMessage::SetLayout { key, value } => {
            let mut state = host.state.lock();
            if value.len() > MAX_LAYOUT_BYTES
                || (state.layouts.len() >= MAX_LAYOUTS && !state.layouts.contains_key(&key))
            {
                log::warn!("server: layout {key:?} refused (too large or too many)");
                return;
            }
            state.layouts.insert(key, value);
            state.dirty = true;
        }
        ClientMessage::GetLayout { request, key } => {
            let value = host.state.lock().layouts.get(&key).cloned();
            reply(host, client, request, Reply::Layout { value });
        }
        ClientMessage::Resources { request } => {
            let usage = crate::resources::cached_usage();
            reply(host, client, request, Reply::Resources { usage });
        }
        ClientMessage::SetMetadata {
            request,
            terminal_id,
            values,
        } => {
            let answer = set_metadata(host, &terminal_id, values);
            reply(host, client, request, answer);
        }
        ClientMessage::Upgrade {
            request,
            executable,
        } => {
            if !Path::new(&executable).is_file() {
                reply(
                    host,
                    client,
                    request,
                    Reply::Failed {
                        message: format!("{executable} is not a file"),
                    },
                );
                return;
            }
            // A pseudo console cannot move to another process: no handoff
            // without Unix PTYs (the same holds for herdr).
            #[cfg(not(unix))]
            {
                reply(
                    host,
                    client,
                    request,
                    Reply::Failed {
                        message: "upgrading without stopping terminals needs Unix PTYs; \
                                  the server is replaced once its terminals are gone"
                            .into(),
                    },
                );
            }
            #[cfg(unix)]
            {
                if host.upgrading.swap(true, Ordering::SeqCst) {
                    reply(
                        host,
                        client,
                        request,
                        Reply::Failed {
                            message: "an upgrade is already running".into(),
                        },
                    );
                    return;
                }
                reply(host, client, request, Reply::Upgrading);
                let host = host.clone();
                let _ = std::thread::Builder::new()
                    .name("server-handoff".into())
                    .spawn(move || {
                        if let Err(e) = hand_off(&host, Path::new(&executable)) {
                            log::error!("server: upgrade failed, keeping the terminals here: {e:#}");
                            host.freeze.thaw();
                            host.upgrading.store(false, Ordering::SeqCst);
                            host.state.lock().send_to_all(&ServerMessage::UpgradeFailed {
                                message: format!("{e:#}"),
                            });
                        }
                    });
            }
        }
        ClientMessage::Stop { request } => {
            reply(host, client, request, Reply::Stopping);
            log::info!("server: stop requested by client {client}");
            stop_saving_state(host);
            let socket = host.socket.clone();
            let _ = std::thread::Builder::new()
                .name("server-stop".into())
                .spawn(move || {
                    // Let the writer threads flush the reply first.
                    std::thread::sleep(Duration::from_millis(200));
                    let _ = std::fs::remove_file(&socket);
                    std::process::exit(0);
                });
        }
    }
}

/// End every terminal for a stop, keeping them restorable: as notherdr saves
/// its session on shutdown, the manifest and every replay buffer are written
/// first, and the next start restores the terminals as after a crash. Agents
/// the user exited while this server ran are marked first, while the running
/// ones are still alive, so only those stay closed.
fn stop_saving_state(host: &Host) {
    host.stopping.store(true, Ordering::SeqCst);
    host.state.lock().dirty = true;
    persist(host, true);
    if let Err(e) = crate::agent_sessions::mark_quit_states(host.started_at) {
        log::warn!("server: cannot mark exited agent sessions: {e}");
    }
    let state = host.state.lock();
    for pty in state.terminals.values().filter_map(|e| e.pty.as_ref()) {
        pty.kill();
    }
}

/// Kill a terminal and drop it; its clients (except `by`, who asked) hear
/// that it exited, and so does the extension.
fn kill(host: &Host, terminal_id: &str, by: Option<u64>) {
    let mut state = host.state.lock();
    let was_live = state.terminals.get(terminal_id).is_some_and(Entry::is_live);
    if let Some(pty) = state.terminals.get(terminal_id).and_then(|e| e.pty.as_ref()) {
        pty.kill();
    }
    let message = ServerMessage::Exited {
        terminal_id: terminal_id.to_string(),
        exit_code: None,
    };
    if let Ok(frame) = encode_control(&message) {
        state.broadcast(terminal_id, &[frame], by);
    }
    state.terminals.remove(terminal_id);
    state.dirty = true;
    host.files.remove_replay(terminal_id);
    drop(state);
    // The PTY's own exit event finds no entry any more: report it here.
    if was_live {
        host.report_exit(terminal_id, None);
    }
}

/// The listing with foreground programs and agent states.
fn list_terminals(host: &Host) -> Vec<TerminalInfo> {
    let (mut terminals, leaders): (Vec<TerminalInfo>, Vec<(usize, u32)>) = {
        let state = host.state.lock();
        let mut entries: Vec<(&String, &Entry)> = state.terminals.iter().collect();
        entries.sort_by_key(|(_, e)| e.seq);
        let mut leaders = Vec::new();
        let infos = entries
            .iter()
            .enumerate()
            .map(|(i, (id, e))| {
                if let Some(pid) = e.pty.as_ref().and_then(HostPty::foreground_pid) {
                    leaders.push((i, pid));
                }
                e.info(id)
            })
            .collect();
        (infos, leaders)
    };
    // Outside the lock: reading command lines runs `ps`.
    let commands = command_lines(leaders.iter().map(|(_, pid)| *pid));
    let mut moved: Vec<(String, String)> = Vec::new();
    for (index, pid) in leaders {
        terminals[index].foreground = commands.get(&pid).cloned();
        terminals[index].foreground_pid = Some(pid);
        // Where the program in front is now (after `cd`), not where the
        // terminal started.
        if let Some(cwd) = process_cwd(pid)
            && terminals[index].cwd.as_deref() != Some(cwd.as_str())
        {
            terminals[index].cwd = Some(cwd.clone());
            moved.push((terminals[index].terminal_id.clone(), cwd));
        }
    }
    let mut state = host.state.lock();
    for (id, cwd) in moved {
        if let Some(entry) = state.terminals.get_mut(&id) {
            entry.cwd = Some(cwd);
            state.dirty = true;
        }
    }
    for info in &mut terminals {
        if info.exited {
            continue;
        }
        // The program in front; where that cannot be read (Windows), the
        // program the terminal was started with.
        let started = info.argv.join(" ");
        let Some(kind) = info
            .foreground
            .as_deref()
            .and_then(agent_detect::kind_from_command_line)
            .or_else(|| {
                info.foreground
                    .is_none()
                    .then(|| agent_detect::kind_from_command_line(&started))
                    .flatten()
            })
        else {
            continue;
        };
        let Some(entry) = state.terminals.get(&info.terminal_id) else {
            continue;
        };
        let lines = entry.screen.screen_text_lines();
        let title = entry.screen.title();
        let state = agent_detect::detect(
            kind,
            ScreenSnapshot {
                lines: &lines,
                title: title.as_deref(),
            },
        )
        .map(|d| d.state.as_str().to_string());
        info.agent_kind = Some(kind.to_string());
        info.agent_state = state;
    }
    terminals
}

/// Start a terminal. `by`: the client that asked and its request; it is
/// subscribed and gets the reply before the first output. Without one (the
/// extension) nobody is subscribed yet.
fn spawn(
    host: &Arc<Host>,
    by: Option<(u64, u64)>,
    terminal_id: &str,
    spec: SpawnSpec,
    managed: bool,
    size: TermSize,
) -> Result<TerminalInfo> {
    if terminal_id.is_empty()
        || terminal_id.len() > u8::MAX as usize
        || !terminal_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        anyhow::bail!("invalid terminal id");
    }
    if host.upgrading.load(Ordering::SeqCst) {
        anyhow::bail!("the server is upgrading; try again in a moment");
    }
    let command = match spec {
        SpawnSpec::Exact { command } => command.into_builder(),
        SpawnSpec::Shell { cwd, argv, env } => build_shell_command(cwd, argv, env),
    };
    let argv: Vec<String> = command
        .get_argv()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let label = argv
        .first()
        .cloned()
        .unwrap_or_else(|| "login shell".to_string());
    let cwd = command.get_cwd().map(|c| c.to_string_lossy().into_owned());
    let slot = session_slot(&command, terminal_id);
    let size = TermSize {
        cols: size.cols.max(1),
        rows: size.rows.max(1),
    };

    // Hold the lock across the spawn: the entry exists before the reader
    // thread can emit, and the reply is queued before the first output.
    let mut state = host.state.lock();
    let previous = state.terminals.remove(terminal_id);
    let restoring = previous.as_ref().is_some_and(|e| e.dormant && !e.is_live());
    let mut entry = match previous {
        Some(existing) if existing.is_live() => {
            state.terminals.insert(terminal_id.to_string(), existing);
            anyhow::bail!("terminal {terminal_id} is already running");
        }
        // A restorable terminal continues its history.
        Some(existing) if existing.dormant => existing,
        _ => {
            let seq = state.take_seq();
            Entry::new(terminal_id, size, seq)
        }
    };
    let pty = HostPty::spawn(
        terminal_id,
        command,
        PtySize {
            rows: size.rows,
            cols: size.cols,
            pixel_width: 0,
            pixel_height: 0,
        },
        managed,
        host.events.clone(),
        host.freeze.clone(),
    )?;
    if entry.size != size {
        entry.screen.resize_grid_only(size.cols, size.rows);
    }
    entry.pid = pty.pid();
    entry.pty = Some(pty);
    entry.managed = managed;
    entry.exited = false;
    entry.exit_code = None;
    entry.dormant = false;
    entry.size = size;
    entry.command = label;
    entry.cwd = cwd;
    entry.argv = argv;
    if let Some((client, _)) = by {
        entry.subscribers.insert(client);
    }
    let info = entry.info(terminal_id);
    state.terminals.insert(terminal_id.to_string(), entry);
    state.dirty = true;
    if let Some((client, request)) = by {
        state.send_message(
            client,
            &ServerMessage::Reply {
                request,
                reply: Reply::Spawned { info: info.clone() },
            },
        );
    }
    drop(state);
    if restoring && !managed && host.resume_agents {
        resume_agent(host, terminal_id, &slot);
    }
    Ok(info)
}

/// The key the agent hooks record a terminal's sessions under: its layout
/// slot, as `notmux agent-session` resolves it from the pane's environment,
/// else the terminal id.
fn session_slot(command: &CommandBuilder, terminal_id: &str) -> String {
    ["NOTMUX_SLOT_ID", "NOTMUX_SURFACE_ID", "NOTMUX_TERMINAL_ID"]
        .iter()
        .filter_map(|key| command.get_env(key))
        .map(|value| value.to_string_lossy().into_owned())
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| terminal_id.to_string())
}

/// Type the recorded agent's resume command into a restored terminal's new
/// shell, as notherdr's server does when it restores a pane. The evidence
/// model decides (`agent_sessions::take_resume_input`): only a session with
/// a completed turn whose agent was not exited on purpose, once per slot for
/// this server's lifetime, and never into a still-running agent. Clients do
/// not resume terminals of the server, so nothing is typed twice.
fn resume_agent(host: &Host, terminal_id: &str, slot: &str) {
    let Some(input) = crate::agent_sessions::take_resume_input(slot) else {
        return;
    };
    let state = host.state.lock();
    if let Some(pty) = state.terminals.get(terminal_id).and_then(|e| e.pty.as_ref()) {
        log::info!("server: resuming the agent session of {terminal_id}");
        pty.write(input.as_bytes());
    }
}

/// The current working directory of a process.
#[cfg(target_os = "macos")]
fn process_cwd(pid: u32) -> Option<String> {
    // SAFETY: a plain C struct of integers and byte arrays; all zeros is a
    // valid value.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = i32::try_from(std::mem::size_of::<libc::proc_vnodepathinfo>()).ok()?;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let written = unsafe {
        libc::proc_pidinfo(
            i32::try_from(pid).ok()?,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    let bytes: Vec<u8> = info
        .pvi_cdir
        .vip_path
        .iter()
        .flatten()
        .map(|c| *c as u8)
        .take_while(|b| *b != 0)
        .collect();
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(target_os = "linux")]
fn process_cwd(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_cwd(_pid: u32) -> Option<String> {
    None
}

/// Apply reported metadata values (all or nothing).
fn set_metadata(host: &Arc<Host>, terminal_id: &str, values: Vec<(String, Option<String>)>) -> Reply {
    use super::protocol::{METADATA_MAX_KEYS, METADATA_MAX_VALUE, valid_metadata_key};
    for (key, value) in &values {
        if !valid_metadata_key(key) {
            return Reply::Failed {
                message: format!("invalid metadata key {key:?} (letters, digits, _ and -)"),
            };
        }
        if value.as_ref().is_some_and(|v| v.chars().count() > METADATA_MAX_VALUE) {
            return Reply::Failed {
                message: format!("metadata value of {key:?} is longer than {METADATA_MAX_VALUE} characters"),
            };
        }
    }
    let mut state = host.state.lock();
    let Some(entry) = state.terminals.get_mut(terminal_id) else {
        return Reply::NotFound;
    };
    let mut next = entry.metadata.clone();
    for (key, value) in values {
        match value {
            Some(value) => {
                next.insert(key, value);
            }
            None => {
                next.remove(&key);
            }
        }
    }
    if next.len() > METADATA_MAX_KEYS {
        return Reply::Failed {
            message: format!("a terminal holds at most {METADATA_MAX_KEYS} metadata values"),
        };
    }
    entry.metadata = next;
    Reply::Done
}

/// Old server: start the new one, give it every running terminal, exit.
#[cfg(unix)]
fn hand_off(host: &Arc<Host>, executable: &Path) -> Result<()> {
    let path = host
        .socket
        .with_extension(format!("handoff-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("bind {}", path.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let cleanup = scopeguard_remove(path.clone());

    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(host.socket.with_extension("log"))?;
    let mut command = std::process::Command::new(executable);
    command
        .arg("server")
        .arg("run")
        .arg("--socket")
        .arg(&host.socket)
        .arg("--adopt")
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log.try_clone()?))
        .stderr(std::process::Stdio::from(log))
        .current_dir(std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into()));
    // SAFETY: setsid is async-signal-safe and only detaches the child.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("start {}", executable.display()))?;

    // Wait for the new server to connect.
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + HANDOFF_TIMEOUT;
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                if let Ok(Some(status)) = child.try_wait() {
                    anyhow::bail!("the new server exited early ({status})");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(anyhow::Error::new(e).context("the new server did not connect"));
            }
        }
    };
    stream.set_nonblocking(false)?;
    if peer_uid(&stream)? != current_uid() {
        let _ = child.kill();
        anyhow::bail!("handoff peer is another user");
    }

    // Stop reading at a byte boundary and drain what was already read.
    host.freeze.freeze();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let parked = host
            .state
            .lock()
            .terminals
            .values()
            .filter_map(|e| e.pty.as_ref())
            .all(HostPty::is_parked);
        if parked {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            anyhow::bail!("PTY readers did not pause");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let (done_tx, done_rx) = mpsc::channel();
    host.events
        .send(PtyEvent::Barrier(done_tx))
        .map_err(|_| anyhow::anyhow!("event loop gone"))?;
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| anyhow::anyhow!("event loop did not drain"))?;

    let (header, replays, fds) = {
        let state = host.state.lock();
        let mut live: Vec<(&String, &Entry)> = state
            .terminals
            .iter()
            .filter(|(_, e)| e.is_live())
            .collect();
        live.sort_by_key(|(_, e)| e.seq);
        let mut terminals = Vec::new();
        let mut replays = Vec::new();
        let mut fds: Vec<OwnedFd> = Vec::new();
        for (id, entry) in live {
            let Some(pty) = entry.pty.as_ref() else {
                continue;
            };
            let (start, bytes) = entry.replay.raw();
            terminals.push(HandoffTerminal {
                terminal_id: id.clone(),
                pid: entry.pid,
                managed: entry.managed,
                cols: entry.size.cols,
                rows: entry.size.rows,
                seq: entry.seq,
                command: entry.command.clone(),
                cwd: entry.cwd.clone(),
                argv: entry.argv.clone(),
                replay_start: start,
                replay_len: bytes.len(),
                metadata: entry.metadata.clone(),
            });
            replays.push(bytes);
            fds.push(pty.dup_master()?);
        }
        // Layouts and restorable terminals go through the manifest.
        if let Err(e) = host.files.save(&state.saved_state()) {
            log::warn!("server: cannot save state before handoff: {e}");
        }
        (
            HandoffHeader::new(host.version.clone(), state.next_seq, terminals),
            replays,
            fds,
        )
    };
    stream.set_write_timeout(Some(HANDOFF_TIMEOUT))?;
    stream.set_read_timeout(Some(HANDOFF_TIMEOUT))?;
    handoff::send(&mut stream, &header, &replays, &fds)?;
    let mut ack = [0u8; 1];
    stream.read_exact(&mut ack)?;
    if ack != *b"A" {
        let _ = child.kill();
        anyhow::bail!("the new server did not acknowledge");
    }
    drop(cleanup);
    log::info!(
        "server: handed {} terminals to the new server (pid {}), exiting",
        header.terminals.len(),
        child.id()
    );
    // No destructors: nothing may signal or close the terminals' programs.
    // The new server holds its own copies of the PTY descriptors.
    std::process::exit(0);
}

/// Removes a file when dropped (the handoff socket).
#[cfg(unix)]
struct RemoveOnDrop(PathBuf);

#[cfg(unix)]
impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
fn scopeguard_remove(path: PathBuf) -> RemoveOnDrop {
    RemoveOnDrop(path)
}

/// New server: take the old server's terminals.
#[cfg(unix)]
fn receive_handoff(path: &Path) -> Result<(HandoffHeader, Vec<Vec<u8>>, Vec<OwnedFd>)> {
    let mut stream = UnixStream::connect(path)
        .with_context(|| format!("connect to the upgrading server at {}", path.display()))?;
    stream.set_read_timeout(Some(HANDOFF_TIMEOUT))?;
    let received = handoff::receive(&mut stream).context("receive terminals")?;
    stream.write_all(b"A")?;
    log::info!(
        "server: adopted {} terminals from notmux server {}",
        received.0.terminals.len(),
        received.0.from_version
    );
    Ok(received)
}

#[cfg(unix)]
fn adopt_terminals(
    host: &Arc<Host>,
    header: HandoffHeader,
    replays: Vec<Vec<u8>>,
    fds: Vec<OwnedFd>,
) {
    let mut state = host.state.lock();
    state.next_seq = state.next_seq.max(header.next_seq);
    for ((t, bytes), fd) in header.terminals.into_iter().zip(replays).zip(fds) {
        let pty = match HostPty::adopt(
            &t.terminal_id,
            fd,
            t.pid,
            host.events.clone(),
            host.freeze.clone(),
        ) {
            Ok(pty) => pty,
            Err(e) => {
                log::error!("server: cannot adopt terminal {}: {e:#}", t.terminal_id);
                continue;
            }
        };
        let size = TermSize {
            cols: t.cols.max(1),
            rows: t.rows.max(1),
        };
        let mut entry = Entry::new(&t.terminal_id, size, t.seq);
        entry.screen.process_replayed_output(&bytes);
        entry.replay = Replay::restore(t.replay_start, bytes);
        entry.pid = t.pid;
        entry.pty = Some(pty);
        entry.managed = t.managed;
        entry.command = t.command;
        entry.cwd = t.cwd;
        entry.argv = t.argv;
        entry.metadata = t.metadata;
        state.terminals.insert(t.terminal_id, entry);
    }
    state.dirty = true;
}

/// Variables that describe the terminal or app a process was started from.
/// A pane the server builds itself must not inherit them from the server's
/// own environment — the mistake that made a long-lived multiplexer server
/// hand its panes a stale `PATH`, `ZDOTDIR` and NotMux binary path.
const CLIENT_SCOPED_EXACT: [&str; 9] = [
    "TMUX",
    "TMUX_PANE",
    "STY",
    "WINDOWID",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "COLORTERM",
    "LC_TERMINAL",
];
const CLIENT_SCOPED_PREFIXES: [&str; 10] = [
    "NOTMUX_",
    "HERDR_",
    "ZELLIJ",
    "WEZTERM_",
    "KITTY_",
    "ITERM_",
    "VSCODE_",
    "ALACRITTY_",
    "GHOSTTY_",
    "CLAUDE_CODE",
];

fn is_client_scoped(key: &str) -> bool {
    CLIENT_SCOPED_EXACT.contains(&key)
        || CLIENT_SCOPED_PREFIXES.iter().any(|p| key.starts_with(p))
        || key == "CLAUDECODE"
}

/// Remove NotMux shim directories from a `PATH` value.
fn strip_shim_dirs(path: &str) -> String {
    path.split(':')
        .filter(|dir| {
            let dir = dir.trim_end_matches('/');
            !(dir.ends_with("/notmux/shims") || dir.ends_with("/.notmux/shims"))
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// Clean an inherited environment for a pane the server builds itself.
pub fn scrub_environment(env: &[(String, String)]) -> Vec<(String, String)> {
    let real_zdotdir = env
        .iter()
        .find(|(k, _)| k == "NOTMUX_REAL_ZDOTDIR")
        .map(|(_, v)| v.clone());
    let mut out = Vec::with_capacity(env.len());
    for (key, value) in env {
        if is_client_scoped(key) {
            continue;
        }
        match key.as_str() {
            "PATH" => out.push((key.clone(), strip_shim_dirs(value))),
            // NotMux points ZDOTDIR at its generated init dir and keeps the
            // user's value in NOTMUX_REAL_ZDOTDIR; restore the user's.
            "ZDOTDIR" => {
                if let Some(real) = &real_zdotdir {
                    if std::env::var_os("HOME").is_none_or(|home| home != real.as_str()) {
                        out.push((key.clone(), real.clone()));
                    }
                } else {
                    out.push((key.clone(), value.clone()));
                }
            }
            _ => out.push((key.clone(), value.clone())),
        }
    }
    out
}

fn build_shell_command(
    cwd: Option<String>,
    argv: Vec<String>,
    extra_env: Vec<(String, String)>,
) -> CommandBuilder {
    let mut command = if argv.is_empty() {
        CommandBuilder::new_default_prog()
    } else {
        CommandBuilder::from_argv(argv.into_iter().map(OsString::from).collect())
    };
    let inherited: Vec<(String, String)> = command
        .iter_full_env_as_str()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    command.env_clear();
    for (key, value) in scrub_environment(&inherited) {
        command.env(key, value);
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let dir = cwd
        .filter(|c| Path::new(c).is_dir())
        .or_else(|| std::env::var("HOME").ok())
        .unwrap_or_else(|| "/".to_string());
    command.cwd(dir);
    command
}

/// Command lines of the given processes, with one `ps` call. Without `ps`
/// (Windows) nothing is found, and listings fall back to the started argv.
#[cfg(not(unix))]
fn command_lines(_pids: impl Iterator<Item = u32>) -> HashMap<u32, String> {
    HashMap::new()
}

/// Command lines of the given processes, with one `ps` call.
#[cfg(unix)]
fn command_lines(pids: impl Iterator<Item = u32>) -> HashMap<u32, String> {
    let list: Vec<String> = pids.map(|p| p.to_string()).collect();
    if list.is_empty() {
        return HashMap::new();
    }
    let output = std::process::Command::new("ps")
        .args(["-o", "pid=,command=", "-p", &list.join(",")])
        .output();
    let Ok(output) = output else {
        return HashMap::new();
    };
    parse_ps_command_lines(&String::from_utf8_lossy(&output.stdout))
}

#[cfg_attr(not(unix), allow(dead_code))]
fn parse_ps_command_lines(text: &str) -> HashMap<u32, String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, command) = line.split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, command.trim().to_string()))
        })
        .collect()
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: valid socket fd and out-pointers to live locals.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: valid socket fd; `cred`/`len` describe a live, correctly sized buffer.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.uid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty_server::protocol::ExactCommand;
    use crate::pty_server::{ClientEvent, LocalServer};

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn scrub_drops_terminal_and_notmux_variables() {
        let out = scrub_environment(&env(&[
            ("NOTMUX_BINARY_PATH", "/old/notmux"),
            ("NOTMUX_TERMINAL_ID", "abc"),
            ("HERDR_SOCKET_PATH", "/tmp/h.sock"),
            ("TMUX", "/tmp/tmux"),
            ("TERM_PROGRAM", "NotMux"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SSE_PORT", "1234"),
            ("EDITOR", "vim"),
        ]));
        assert_eq!(out, env(&[("EDITOR", "vim")]));
    }

    #[test]
    fn scrub_removes_shim_dirs_from_path() {
        let out = scrub_environment(&env(&[(
            "PATH",
            "/Users/u/.config/notmux/shims:/usr/bin:/Users/u/.notmux/shims/:/bin",
        )]));
        assert_eq!(get(&out, "PATH"), Some("/usr/bin:/bin"));
    }

    #[test]
    fn scrub_restores_the_users_zdotdir() {
        let out = scrub_environment(&env(&[
            ("ZDOTDIR", "/Users/u/.config/notmux/agent-hooks/shell"),
            ("NOTMUX_REAL_ZDOTDIR", "/Users/u/.zsh"),
        ]));
        assert_eq!(get(&out, "ZDOTDIR"), Some("/Users/u/.zsh"));
    }

    #[test]
    fn scrub_keeps_a_plain_zdotdir() {
        let out = scrub_environment(&env(&[("ZDOTDIR", "/Users/u/.zsh")]));
        assert_eq!(get(&out, "ZDOTDIR"), Some("/Users/u/.zsh"));
    }

    #[test]
    fn replay_trims_to_the_limit_and_starts_at_a_line() {
        let mut replay = Replay::new();
        replay.push(&vec![b'a'; REPLAY_LIMIT - 4]);
        replay.push(b"xx\nnext line");
        let (from, snapshot) = replay.snapshot_from(None);
        assert_eq!(snapshot, b"next line");
        assert_eq!(from + snapshot.len() as u64, replay.end());
    }

    #[test]
    fn replay_untrimmed_is_returned_whole() {
        let mut replay = Replay::new();
        replay.push(b"\x1b[31mred");
        assert_eq!(replay.snapshot_from(None), (0, b"\x1b[31mred".to_vec()));
    }

    #[test]
    fn replay_from_an_offset_returns_only_the_missing_bytes() {
        let mut replay = Replay::new();
        replay.push(b"hello world");
        assert_eq!(replay.snapshot_from(Some(6)), (6, b"world".to_vec()));
        assert_eq!(replay.snapshot_from(Some(11)), (11, Vec::new()));
        // Ahead of the buffer (cannot happen, but must not panic).
        assert_eq!(replay.snapshot_from(Some(99)), (11, Vec::new()));
    }

    #[test]
    fn replay_from_a_trimmed_offset_falls_back_to_the_whole_buffer() {
        let mut replay = Replay::restore(1000, b"old\nkept".to_vec());
        assert_eq!(replay.snapshot_from(Some(10)), (1004, b"kept".to_vec()));
        replay.push(b"!");
        assert_eq!(replay.end(), 1009);
    }

    /// Collect events until `done` accepts the accumulated output or an
    /// exit, or the deadline passes.
    fn wait_for(
        rx: &std::sync::mpsc::Receiver<ClientEvent>,
        mut done: impl FnMut(&ClientEvent, &[u8]) -> bool,
    ) -> Result<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut output = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = rx.recv_timeout(left).map_err(|_| {
                anyhow::anyhow!("timed out; output so far: {:?}", String::from_utf8_lossy(&output))
            })?;
            if let ClientEvent::Data { bytes, .. } = &event {
                output.extend_from_slice(bytes);
            }
            if done(&event, &output) {
                return Ok(output);
            }
        }
    }

    fn contains(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|w| w == needle.as_bytes())
    }

    /// A server on `endpoint` ("s.sock": Unix socket, "s.port": the TCP
    /// transport used on Windows).
    fn test_host_at(name: &str, endpoint: &str) -> Result<(PathBuf, LocalServer)> {
        let dir = std::env::temp_dir().join(format!("nmx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let socket = dir.join(endpoint);
        let listener = Listener::bind(&socket)?;
        let host = start_host(socket.clone(), "test".into(), None, false)?;
        std::thread::spawn(move || accept_loop(host, listener));
        let server = LocalServer {
            socket,
            executable: PathBuf::from("/nonexistent"),
            version: "test".into(),
        };
        Ok((dir, server))
    }

    fn test_host(name: &str) -> Result<(PathBuf, LocalServer)> {
        test_host_at(name, "s.sock")
    }

    /// Echoes requests, spawns a terminal on `spawn:<id>`, broadcasts on
    /// `event:<text>`, and reports exits to a channel.
    struct EchoExtension {
        context: Mutex<Option<ServerContext>>,
        exits: Mutex<mpsc::Sender<(String, Option<u32>)>>,
    }

    impl ServerExtension for EchoExtension {
        fn started(&self, context: ServerContext) {
            *self.context.lock() = Some(context);
        }

        fn handle(&self, body: &str) -> String {
            let Some(context) = self.context.lock().clone() else {
                return "no context".into();
            };
            if let Some(id) = body.strip_prefix("spawn:") {
                let command = super::super::protocol::ExactCommand {
                    argv: vec!["/bin/sh".into(), "-c".into(), "exit 3".into()],
                    env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                    cwd: None,
                };
                return match context.spawn(id, command, true, TermSize::default()) {
                    Ok(info) => format!("spawned {}", info.terminal_id),
                    Err(e) => format!("failed {e:#}"),
                };
            }
            if let Some(text) = body.strip_prefix("event:") {
                context.broadcast(text.to_string());
                return "sent".into();
            }
            format!("echo {body}")
        }

        fn terminal_exited(&self, terminal_id: &str, exit_code: Option<u32>) {
            let _ = self.exits.lock().send((terminal_id.to_string(), exit_code));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_extension_answers_broadcasts_spawns_and_hears_exits() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nmx-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let socket = dir.join("s.sock");
        let (exit_tx, exit_rx) = mpsc::channel();
        let extension = Arc::new(EchoExtension {
            context: Mutex::new(None),
            exits: Mutex::new(exit_tx),
        });
        let listener = Listener::bind(&socket)?;
        let host = start_host(socket.clone(), "test".into(), Some(extension.clone()), false)?;
        extension.started(ServerContext {
            host: Arc::downgrade(&host),
        });
        std::thread::spawn(move || accept_loop(host, listener));
        let server = LocalServer {
            socket,
            executable: PathBuf::from("/nonexistent"),
            version: "test".into(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let client = server.connect("ext", Box::new(move |e| {
            let _ = tx.send(e);
        }))?;
        assert_eq!(client.extension("hi", Duration::from_secs(5))?, "echo hi");
        assert_eq!(client.extension("event:placed", Duration::from_secs(5))?, "sent");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = false;
        while Instant::now() < deadline && !seen {
            if let Ok(ClientEvent::Extension { body }) = rx.recv_timeout(Duration::from_millis(100)) {
                seen = body == "placed";
            }
        }
        assert!(seen, "the event reached the client");
        assert_eq!(client.extension("spawn:x1", Duration::from_secs(5))?, "spawned x1");
        let (id, code) = exit_rx.recv_timeout(Duration::from_secs(5))?;
        assert_eq!((id.as_str(), code), ("x1", Some(3)));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn the_tcp_transport_runs_terminals_and_refuses_a_wrong_token() -> Result<()> {
        let (dir, server) = test_host_at("tcp", "s.port")?;
        let (tx, rx) = std::sync::mpsc::channel();
        let client = server.connect("tcp", Box::new(move |e| {
            let _ = tx.send(e);
        }))?;
        client.spawn("t1", shell("echo over-tcp; exec sleep 30"), false, TermSize::default())?;
        wait_for(&rx, |_, out| contains(out, "over-tcp"))?;
        client.kill("t1");

        // A connection with a wrong token gets nothing.
        let text = std::fs::read_to_string(&server.socket)?;
        let port: u16 = text
            .split_whitespace()
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("bad endpoint file"))?;
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
        stream.write_all(&encode_control(&ClientMessage::Auth {
            token: "wrong".into(),
        })?)?;
        stream.write_all(&encode_control(&ClientMessage::Hello {
            protocol: PROTOCOL_VERSION,
            version: "x".into(),
            client: "intruder".into(),
        })?)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        assert!(matches!(read_frame(&mut stream), Ok(None) | Err(_)));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    fn shell(script: &str) -> SpawnSpec {
        SpawnSpec::Exact {
            command: ExactCommand {
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
                env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                cwd: Some("/".into()),
            },
        }
    }

    #[test]
    fn spawn_attach_replay_screen_and_kill_over_a_socket() -> Result<()> {
        let (dir, server) = test_host("e2e")?;
        let (tx1, rx1) = std::sync::mpsc::channel();
        let first = server.connect("first", Box::new(move |e| {
            let _ = tx1.send(e);
        }))?;
        let info = first.spawn(
            "term-1",
            shell("printf 'hello-from-pty\\n'; exec sleep 30"),
            false,
            TermSize::default(),
        )?;
        assert!(info.pid.is_some());
        wait_for(&rx1, |_, out| contains(out, "hello-from-pty"))?;

        // The server's own emulator sees the screen.
        let screen = first.screen("term-1")?;
        assert!(screen.iter().any(|l| l.contains("hello-from-pty")), "{screen:?}");

        // A second client attaches later and gets the buffered output,
        // flagged as replay.
        let (tx2, rx2) = std::sync::mpsc::channel();
        let second = server.connect("second", Box::new(move |e| {
            let _ = tx2.send(e);
        }))?;
        let attached = second.attach("term-1")?;
        assert!(attached.is_some_and(|t| !t.exited && t.clients == 2));
        wait_for(&rx2, |event, out| {
            matches!(event, ClientEvent::Data { replay: true, .. }) && contains(out, "hello-from-pty")
        })?;
        assert!(second.attach("unknown")?.is_none());

        // Layouts are kept by the server. (`set_layout` is fire-and-forget;
        // a later request on the same connection is ordered after it.)
        second.set_layout("tui", "{\"tabs\":1}");
        assert_eq!(second.layout("tui")?.as_deref(), Some("{\"tabs\":1}"));

        // Every client can ask for the machine's resource usage (the values
        // may still be unknown right after the server started).
        let usage = second.resources()?;
        if let (Some(used), Some(total)) = (usage.memory_used_bytes, usage.memory_total_bytes) {
            assert!(used <= total);
        }

        // A kill by one client is reported to the other.
        first.kill("term-1");
        wait_for(&rx2, |event, _| {
            matches!(event, ClientEvent::Exited { terminal_id, .. } if terminal_id == "term-1")
        })?;
        assert!(second.list()?.iter().all(|t| t.terminal_id != "term-1"));

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn terminals_saved_on_disk_come_back_restorable() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nmx-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let socket = dir.join("s.sock");
        let files = StateFiles::beside(&socket);
        let mut saved = SavedState::default();
        saved.layouts.insert("tui".into(), "L".into());
        saved.terminals.push(SavedTerminal {
            terminal_id: "old-1".into(),
            seq: 4,
            cwd: Some("/".into()),
            argv: Vec::new(),
            command: "login shell".into(),
            cols: 90,
            rows: 20,
            offset: 7,
        });
        files.save(&saved)?;
        files.save_replay("old-1", b"before\n")?;

        let listener = Listener::bind(&socket)?;
        let host = start_host(socket.clone(), "test".into(), None, false)?;
        std::thread::spawn(move || accept_loop(host, listener));
        let server = LocalServer {
            socket,
            executable: PathBuf::from("/nonexistent"),
            version: "test".into(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let client = server.connect("c", Box::new(move |e| {
            let _ = tx.send(e);
        }))?;
        let list = client.list()?;
        let old = list
            .iter()
            .find(|t| t.terminal_id == "old-1")
            .ok_or_else(|| anyhow::anyhow!("restorable terminal missing"))?;
        assert!(old.dormant && old.exited);
        assert_eq!(client.layout("tui")?.as_deref(), Some("L"));

        // Reviving with the same id continues the history.
        client.spawn("old-1", shell("echo after; exec sleep 30"), false, TermSize::default())?;
        let (tx2, rx2) = std::sync::mpsc::channel();
        let other = server.connect("o", Box::new(move |e| {
            let _ = tx2.send(e);
        }))?;
        other.attach("old-1")?;
        wait_for(&rx2, |_, out| contains(out, "before") && contains(out, "after"))?;
        drop(rx);
        client.kill("old-1");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// A shell command whose pane carries an agent-session slot.
    fn slot_shell(slot: &str, script: &str) -> SpawnSpec {
        SpawnSpec::Exact {
            command: ExactCommand {
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
                env: vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("NOTMUX_SLOT_ID".into(), slot.into()),
                ],
                cwd: Some("/".into()),
            },
        }
    }

    fn replay_of(host: &Host, terminal_id: &str) -> Vec<u8> {
        host.state
            .lock()
            .terminals
            .get(terminal_id)
            .map(|e| e.replay.raw().1)
            .unwrap_or_default()
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            if Instant::now() >= deadline {
                anyhow::bail!("timed out waiting for {what}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn confirmed(slot: &str, session_id: &str, updated_at: u64, pid: Option<u32>) -> Result<()> {
        crate::agent_sessions::confirm(
            slot,
            crate::agent_sessions::AgentSessionRecord {
                kind: "codex".into(),
                session_id: session_id.into(),
                cwd: None,
                transcript_path: None,
                pid,
                ended: false,
                exited_this_run: false,
                launch_args: Vec::new(),
                updated_at,
            },
        )
        .map_err(anyhow::Error::msg)
    }

    /// Restores the previous `NOTMUX_CONFIG_DIR` when dropped.
    struct ConfigDir(Option<String>);

    impl ConfigDir {
        fn set(dir: &Path) -> Self {
            let previous = std::env::var("NOTMUX_CONFIG_DIR").ok();
            // SAFETY: tests that read or write NOTMUX_CONFIG_DIR hold
            // `test_env_lock`.
            unsafe { std::env::set_var("NOTMUX_CONFIG_DIR", dir) };
            Self(previous)
        }
    }

    impl Drop for ConfigDir {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            match &self.0 {
                Some(v) => unsafe { std::env::set_var("NOTMUX_CONFIG_DIR", v) },
                None => unsafe { std::env::remove_var("NOTMUX_CONFIG_DIR") },
            }
        }
    }

    /// `notmux server stop` keeps the state, as notherdr saves its session on
    /// shutdown: the next start has the terminals, layouts and output, and
    /// restarting a terminal resumes its agent from the server, once per
    /// session, never an agent exited on purpose.
    #[test]
    fn a_stop_keeps_the_state_and_the_next_start_resumes_agents() -> Result<()> {
        let _env = crate::test_env_lock();
        let dir = std::env::temp_dir().join(format!("nmx-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let _config = ConfigDir::set(&dir.join("config"));
        let socket = dir.join("s.sock");
        let size = TermSize::default();

        let first = start_host(socket.clone(), "test".into(), None, true)?;
        first.state.lock().layouts.insert("tui".into(), "L".into());
        for (id, slot) in [
            ("keep", "slot-keep"),
            ("twin", "slot-keep"),
            ("gone", "slot-gone"),
            ("ended", "slot-ended"),
        ] {
            let script = format!("printf 'history-{id}\\n'; exec sleep 30");
            spawn(&first, None, id, slot_shell(slot, &script), false, size)?;
        }
        wait_until("output", || {
            contains(&replay_of(&first, "keep"), "history-keep")
                && contains(&replay_of(&first, "gone"), "history-gone")
        })?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        // Recorded before this server started, agent not running: restorable.
        confirmed("slot-keep", "k1", now - 100, None)?;
        // Ran during this server's lifetime and its process is gone: the
        // user exited it.
        confirmed("slot-gone", "g1", now, Some(0))?;
        // Ended on purpose (the agent's session-end hook).
        confirmed("slot-ended", "e1", now - 100, None)?;
        crate::agent_sessions::mark_ended("slot-ended", "codex").map_err(anyhow::Error::msg)?;

        // Saves, then ends the programs (a killed PTY reports no exit).
        stop_saving_state(&first);

        let second = start_host(socket.clone(), "test".into(), None, true)?;
        {
            let state = second.state.lock();
            assert_eq!(state.layouts.get("tui").map(String::as_str), Some("L"));
            for id in ["keep", "twin", "gone", "ended"] {
                assert!(state.terminals.get(id).is_some_and(|e| e.dormant), "{id} not restorable");
            }
        }
        assert!(contains(&replay_of(&second, "keep"), "history-keep"));

        // `cat` echoes what is typed into the restarted terminal.
        for id in ["keep", "gone", "ended"] {
            let slot = format!("slot-{id}");
            spawn(&second, None, id, slot_shell(&slot, "exec cat"), false, size)?;
        }
        wait_until("the resume", || {
            contains(&replay_of(&second, "keep"), "'codex' 'resume' 'k1'")
        })?;
        // The same session in a second terminal is not resumed again.
        spawn(&second, None, "twin", slot_shell("slot-keep", "exec cat"), false, size)?;
        std::thread::sleep(Duration::from_millis(300));
        for id in ["twin", "gone", "ended"] {
            assert!(!contains(&replay_of(&second, id), "'resume'"), "{id} was resumed");
        }

        for id in ["keep", "twin", "gone", "ended"] {
            kill(&second, id, None);
        }
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// A terminal that is started fresh (not restored) never gets a resume,
    /// and neither does any terminal when resuming is turned off.
    #[test]
    fn only_restored_terminals_are_resumed() -> Result<()> {
        let _env = crate::test_env_lock();
        let dir = std::env::temp_dir().join(format!("nmx-noresume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let _config = ConfigDir::set(&dir.join("config"));
        let socket = dir.join("s.sock");
        let size = TermSize::default();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        confirmed("slot-fresh", "f1", now - 100, None)?;
        confirmed("slot-off", "o1", now - 100, None)?;

        let host = start_host(socket.clone(), "test".into(), None, true)?;
        spawn(&host, None, "fresh", slot_shell("slot-fresh", "exec cat"), false, size)?;

        let saved = SavedState {
            version: 0,
            layouts: BTreeMap::new(),
            terminals: vec![SavedTerminal {
                terminal_id: "off".into(),
                seq: 1,
                cwd: Some("/".into()),
                argv: Vec::new(),
                command: "login shell".into(),
                cols: 80,
                rows: 24,
                offset: 0,
            }],
        };
        let off_socket = dir.join("off.sock");
        StateFiles::beside(&off_socket).save(&saved)?;
        let off = start_host(off_socket, "test".into(), None, false)?;
        spawn(&off, None, "off", slot_shell("slot-off", "exec cat"), false, size)?;

        std::thread::sleep(Duration::from_millis(300));
        assert!(!contains(&replay_of(&host, "fresh"), "'resume'"));
        assert!(!contains(&replay_of(&off, "off"), "'resume'"));
        kill(&host, "fresh", None);
        kill(&off, "off", None);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn a_client_of_another_protocol_is_refused() -> Result<()> {
        let (dir, server) = test_host("proto")?;
        let mut stream = super::super::transport::connect(&server.socket)?;
        let hello = encode_control(&ClientMessage::Hello {
            protocol: PROTOCOL_VERSION + 1,
            version: "future".into(),
            client: "test".into(),
        })?;
        stream.write_all(&hello)?;
        let answer = match read_frame(&mut stream)? {
            Some(Frame::Control(payload)) => decode_control::<ServerMessage>(&payload)?,
            other => anyhow::bail!("unexpected answer {other:?}"),
        };
        assert!(matches!(answer, ServerMessage::Refused { .. }));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_process_working_directory_is_read() -> Result<()> {
        let own = std::env::current_dir()?.canonicalize()?;
        let read = process_cwd(std::process::id()).ok_or_else(|| anyhow::anyhow!("no cwd"))?;
        assert_eq!(std::path::PathBuf::from(read).canonicalize()?, own);
        assert_eq!(process_cwd(u32::MAX), None);
        Ok(())
    }

    #[test]
    fn metadata_is_reported_listed_cleared_and_validated() -> Result<()> {
        let (dir, server) = test_host("meta")?;
        let client = server.connect("meta", Box::new(|_| {}))?;
        client.spawn("t1", shell("exec sleep 30"), false, TermSize::default())?;
        client.set_metadata(
            "t1",
            vec![("model".into(), Some("opus".into())), ("load".into(), Some("90".into()))],
        )?;
        let meta = |c: &super::super::client::ServerClient| -> Result<std::collections::BTreeMap<String, String>> {
            Ok(c.list()?
                .into_iter()
                .find(|t| t.terminal_id == "t1")
                .map(|t| t.metadata)
                .unwrap_or_default())
        };
        assert_eq!(meta(&client)?.get("model").map(String::as_str), Some("opus"));
        client.set_metadata("t1", vec![("model".into(), None)])?;
        assert_eq!(meta(&client)?.len(), 1);
        assert!(client.set_metadata("t1", vec![("bad key".into(), Some("x".into()))]).is_err());
        assert!(client.set_metadata("nope", vec![("k".into(), Some("x".into()))]).is_err());
        client.kill("t1");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_upgrade_is_reported_and_the_old_server_keeps_its_terminals() -> Result<()> {
        let (dir, server) = test_host("upfail")?;
        let (tx, rx) = std::sync::mpsc::channel();
        let client = server.connect("upfail", Box::new(move |e| {
            let _ = tx.send(e);
        }))?;
        client.spawn("t1", shell("echo first; exec cat"), false, TermSize::default())?;
        wait_for(&rx, |_, out| contains(out, "first"))?;
        // A "new server" that exits at once: the handoff must fail.
        client.upgrade(Path::new("/usr/bin/false"))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let reason = loop {
            if let Some(reason) = client.take_upgrade_failure() {
                break reason;
            }
            anyhow::ensure!(Instant::now() < deadline, "no upgrade failure reported");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(reason.contains("exited early"), "{reason}");
        client.send_input("t1", b"still-here\n");
        wait_for(&rx, |_, out| contains(out, "still-here"))?;
        client.kill("t1");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn an_adopted_pty_keeps_its_program_running() -> Result<()> {
        // Spawn, pass a duplicate of the master to a second HostPty (as a
        // handoff does), drop the first: the program must keep running and
        // answer through the adopted descriptor.
        let (tx, rx) = mpsc::channel();
        let freeze = Arc::new(Freeze::default());
        let mut command = CommandBuilder::new("/bin/cat");
        command.env_clear();
        let first = HostPty::spawn(
            "t",
            command,
            PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
            false,
            tx.clone(),
            freeze.clone(),
        )?;
        let master = first.dup_master()?;
        let pid = first.pid();
        drop(first);
        let adopted = HostPty::adopt("t", master, pid, tx, freeze)?;
        adopted.write(b"still-alive\n");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            if let Ok(PtyEvent::Output { bytes, .. }) = rx.recv_timeout(Duration::from_millis(200)) {
                seen.extend(bytes);
                if contains(&seen, "still-alive") {
                    adopted.kill();
                    return Ok(());
                }
            }
        }
        adopted.kill();
        anyhow::bail!("no output through the adopted PTY: {:?}", String::from_utf8_lossy(&seen))
    }

    #[test]
    fn ps_output_is_parsed_into_command_lines() {
        let parsed = parse_ps_command_lines(
            "  812 /bin/zsh -l\n 9021 node /opt/homebrew/bin/claude --resume x\nbogus\n",
        );
        assert_eq!(parsed.get(&812).map(String::as_str), Some("/bin/zsh -l"));
        assert_eq!(
            parsed.get(&9021).map(String::as_str),
            Some("node /opt/homebrew/bin/claude --resume x")
        );
        assert_eq!(parsed.len(), 2);
    }
}
