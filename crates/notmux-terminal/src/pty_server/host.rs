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
    CellSide, ClientMessage, Frame, MAX_FRAME_LEN, PROTOCOL_VERSION, QueryAnswer, Reply,
    SelectKind, ServerMessage, SpawnSpec, SurfaceFrame, SurfaceUpdate, TermSize, TerminalInfo,
    TerminalOp, TerminalQuery, decode_control, encode_control, encode_data, encode_surface,
    read_frame,
};
use crate::surface::Surface;
use alacritty_terminal::index::Side;
use super::pty::{Freeze, HostPty, PtyEvent};
use super::state::{SavedState, SavedTerminal, StateFiles};
use super::transport::{Listener, Stream, tokens_match};
use crate::agent_detect::{self, ScreenSnapshot};
use crate::terminal::{Terminal, TerminalSize, TerminalTransport};
use notmux_core::agent_state::AgentState;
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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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

    /// Whether the terminal exists and its program runs.
    pub fn is_live(&self, terminal_id: &str) -> bool {
        self.host()
            .is_ok_and(|host| host.state.lock().terminals.get(terminal_id).is_some_and(Entry::is_live))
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

/// PTY reads (up to 64 KiB each) waiting for the emulator, for all
/// terminals together.
const PTY_EVENT_QUEUE: usize = 64;

/// Rows of history kept when a terminal is handed to a new server or saved
/// to be restored after a restart.
const RESTORE_ROWS: usize = 10_000;

/// Resets what `Terminal::restorable_state` restores to a terminal's
/// defaults: no mouse reporting or other input modes, a visible steady
/// block cursor, wrapping on. (Leaving the alternate screen is separate:
/// `ESC[?1049l` also restores the saved cursor, so on the normal screen it
/// would put the next program's output over the restored history.)
const DEFAULT_MODES: &[u8] = b"\x1b[?1l\x1b[?1000l\x1b[?1002l\x1b[?1003l\
\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1007l\x1b[?2004l\x1b[?6l\x1b[?25h\x1b[?7h\x1b>\x1b[4l\
\x1b[<u\x1b[0 q";

/// Shortest time between two surfaces of a terminal: output is coalesced
/// into at most this many updates per second for every viewer.
const FRAME_INTERVAL: Duration = Duration::from_millis(8);

/// The server's emulator writes to the terminal's program through this
/// while it runs: its answers to the program's queries and the clients'
/// operations (keys, paste, mouse).
#[derive(Default)]
struct PtyInput {
    sender: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
}

impl PtyInput {
    fn connect(&self, sender: Option<mpsc::Sender<Vec<u8>>>) {
        *self.sender.lock() = sender;
    }
}

impl TerminalTransport for PtyInput {
    fn send_input(&self, _terminal_id: &str, data: &[u8]) {
        if let Some(sender) = self.sender.lock().as_ref() {
            let _ = sender.send(data.to_vec());
        }
    }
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
    /// The terminal: the emulator every client's view comes from.
    screen: Terminal,
    input: Arc<PtyInput>,
    /// Clients with an emulator of their own that get the raw output
    /// (`Attach`).
    subscribers: HashSet<u64>,
    /// Clients that show the server's surface (`Subscribe`).
    viewers: HashSet<u64>,
    /// Viewers that skipped a surface while busy; they get the complete
    /// one next.
    stale_viewers: HashSet<u64>,
    /// The surface the viewers have, and its revision.
    surface: Option<Surface>,
    surface_revision: u64,
    /// The screen changed since `surface` was made.
    surface_dirty: bool,
    /// Kitty graphics the program placed.
    graphics: crate::kitty_graphics::Graphics,
    /// The agent's state from its hooks, the screen and the clients
    /// (`SetAgentState`), as every client shows it.
    lifecycle: super::lifecycle::Lifecycle,
    /// The agent kind whose screen evidence (OSC progress) is in the
    /// emulator; another agent's start clears it.
    screen_kind: Option<String>,
    /// The agent kind the last listing found in front. A hook may report
    /// before the agent is seen (it starts right then); only an agent seen
    /// and gone ends what its hooks reported.
    listed_agent: Option<String>,
    /// Clients that attached and have not sent a size yet. Their first
    /// resize always reaches the program, so full-screen programs redraw
    /// for the new client even when the size did not change.
    needs_redraw: HashSet<u64>,
    /// The size each client wants (its area for the terminal) and when it
    /// said so. The terminal gets the one of the client active last
    /// (`wanted_size`).
    sizes: HashMap<u64, (TermSize, u64)>,
    /// Start order; listings are sorted by it.
    seq: u64,
    /// Replay end offset last written to disk.
    persisted_offset: u64,
    /// Values reported with `SetMetadata`.
    metadata: std::collections::BTreeMap<String, String>,
}

impl Entry {
    fn new(terminal_id: &str, size: TermSize, seq: u64) -> Self {
        let input = Arc::new(PtyInput::default());
        let screen = Terminal::new(
            terminal_id.to_string(),
            TerminalSize {
                cols: size.cols.max(1),
                rows: size.rows.max(1),
                ..TerminalSize::default()
            },
            input.clone(),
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
            input,
            subscribers: HashSet::new(),
            viewers: HashSet::new(),
            stale_viewers: HashSet::new(),
            surface: None,
            surface_revision: 0,
            surface_dirty: false,
            graphics: crate::kitty_graphics::Graphics::default(),
            lifecycle: super::lifecycle::Lifecycle::default(),
            screen_kind: None,
            listed_agent: None,
            needs_redraw: HashSet::new(),
            sizes: HashMap::new(),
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
            clients: u32::try_from(self.subscribers.len() + self.viewers.len()).unwrap_or(u32::MAX),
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

    /// The surface for the viewers: the emulator's with the graphics.
    fn make_surface(&self) -> Surface {
        let mut surface = self.screen.surface();
        let mut images: Vec<u32> = self.graphics.images.keys().copied().collect();
        images.sort_unstable();
        surface.graphics = crate::surface::SurfaceGraphics {
            top: i64::from(surface.scroll.history) - i64::from(surface.scroll.offset),
            placements: self.graphics.placements.clone(),
            images,
        };
        surface
    }

    /// Feed the program's output to the emulator, taking Kitty graphics
    /// commands out. `answer`: the emulator answers queries in it. Returns
    /// the ids of images the output transmitted.
    fn feed(&mut self, bytes: &[u8], answer: bool, cell: (u32, u32)) -> Vec<u32> {
        let process = |screen: &Terminal, data: &[u8]| {
            if answer {
                screen.process_output(data);
            } else {
                screen.process_replayed_output(data);
            }
        };
        let mut transmitted = Vec::new();
        for piece in self.graphics.splitter.split(bytes) {
            match piece {
                crate::kitty_graphics::Piece::Bytes(data) => process(&self.screen, &data),
                crate::kitty_graphics::Piece::Command(keys, payload) => {
                    let cursor = self.screen.cursor_absolute();
                    let effect = self.graphics.apply(keys, payload, cursor, cell, true);
                    if let Some((cols, rows)) = effect.advance {
                        // Kitty moves the cursor past the image.
                        let mut moves = "\n".repeat(usize::from(rows.saturating_sub(1)));
                        moves.push_str(&format!("\x1b[{cols}C"));
                        self.screen.process_replayed_output(moves.as_bytes());
                    }
                    transmitted.extend(effect.transmitted);
                }
            }
        }
        transmitted
    }
}

struct ClientHandle {
    tx: SyncSender<Vec<u8>>,
    /// Frames queued for the client and not yet written to its socket.
    in_flight: Arc<AtomicUsize>,
}

/// A viewer with more frames than this not yet written gets no further
/// surfaces until it caught up, then the complete current one: the screen
/// is state, so a slow client skips stale screens instead of queueing
/// them (herdr: "stop queuing stale screens for clients that stop
/// reading").
const SURFACES_IN_FLIGHT: usize = 4;

#[derive(Default)]
struct HostState {
    terminals: HashMap<String, Entry>,
    exited_order: VecDeque<String>,
    clients: HashMap<u64, ClientHandle>,
    next_seq: u64,
    layouts: BTreeMap<String, String>,
    /// The manifest on disk is out of date.
    dirty: bool,
    /// Cell size in pixels the last client reported (Kitty images).
    cell: Option<(u32, u32)>,
    /// When each client last had input for a terminal (typed, pasted,
    /// clicked, scrolled), as herdr's foreground client: the client the
    /// user works in sizes the terminals it shows.
    activity: HashMap<u64, u64>,
    /// The client with the latest input.
    foreground: Option<u64>,
    /// Counter for `activity` and the order of the wanted sizes.
    stamp: u64,
    /// Terminals whose wanted size may have changed with a client that
    /// left (`settle_sizes`).
    sizes_changed: Vec<String>,
}

/// The size a terminal gets: the one wanted by the client with the latest
/// input; among clients without input, the size wanted last.
fn wanted_size(entry: &Entry, activity: &HashMap<u64, u64>) -> Option<TermSize> {
    entry
        .sizes
        .iter()
        .max_by_key(|(client, (_, order))| (activity.get(client).copied().unwrap_or(0), *order))
        .map(|(_, (size, _))| *size)
}

/// Cell size assumed until a client reports one.
const DEFAULT_CELL: (u32, u32) = (8, 16);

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
                    Ok(()) => {
                        handle.in_flight.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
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

    /// A message about a terminal for everyone who shows it, raw subscribers
    /// and viewers.
    fn notify(&mut self, terminal_id: &str, message: &ServerMessage, except: Option<u64>) {
        let Some(entry) = self.terminals.get(terminal_id) else {
            return;
        };
        let targets: Vec<u64> = entry
            .subscribers
            .union(&entry.viewers)
            .copied()
            .filter(|c| Some(*c) != except)
            .collect();
        for client in targets {
            self.send_message(client, message);
        }
    }

    /// Raw output frames for the raw subscribers.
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
        self.activity.remove(&client);
        if self.foreground == Some(client) {
            self.foreground = None;
        }
        for (terminal_id, entry) in &mut self.terminals {
            entry.subscribers.remove(&client);
            entry.viewers.remove(&client);
            entry.stale_viewers.remove(&client);
            entry.needs_redraw.remove(&client);
            if entry.sizes.remove(&client).is_some() {
                self.sizes_changed.push(terminal_id.clone());
            }
        }
    }

    fn next_stamp(&mut self) -> u64 {
        self.stamp += 1;
        self.stamp
    }

    /// Send the viewers of a terminal what changed on its screen since
    /// their surface. Nothing is sent when nothing changed.
    /// Frames queued for a client and not yet written.
    fn in_flight(&self, client: u64) -> usize {
        self.clients
            .get(&client)
            .map_or(0, |c| c.in_flight.load(Ordering::Relaxed))
    }

    /// Send the viewers of a terminal what changed on its screen since
    /// their surface; nothing when nothing changed. A viewer still busy
    /// with earlier frames skips this one and gets the complete surface
    /// once it caught up. `true` while such a viewer waits.
    fn publish_surface(&mut self, terminal_id: &str) -> bool {
        let Some(entry) = self.terminals.get_mut(terminal_id) else {
            return false;
        };
        entry.surface_dirty = false;
        if entry.viewers.is_empty() {
            // Made afresh for the next viewer.
            entry.surface = None;
            entry.stale_viewers.clear();
            return false;
        }
        let next = entry.make_surface();
        let update = match &entry.surface {
            Some(previous) => match previous.diff(&next) {
                Some(patch) => Some(SurfaceUpdate::Patch(patch)),
                None if previous.cols == next.cols && previous.rows == next.rows => None,
                None => Some(SurfaceUpdate::Full(next.clone())),
            },
            None => Some(SurfaceUpdate::Full(next.clone())),
        };
        if update.is_some() {
            entry.surface_revision += 1;
            entry.surface = Some(next);
        }
        let revision = entry.surface_revision;
        let encode = |update: SurfaceUpdate| {
            encode_surface(&SurfaceFrame {
                terminal_id: terminal_id.to_string(),
                revision,
                update,
            })
            .map_err(|e| log::error!("server: cannot encode the surface of {terminal_id}: {e}"))
            .ok()
        };
        let changed = update.and_then(encode);
        let viewers: Vec<u64> = entry.viewers.iter().copied().collect();
        let mut full: Option<Option<Vec<u8>>> = None;
        let mut sends: Vec<(u64, Vec<u8>)> = Vec::new();
        for client in viewers {
            let busy = self.in_flight(client) > SURFACES_IN_FLIGHT;
            let Some(entry) = self.terminals.get_mut(terminal_id) else {
                return false;
            };
            if busy {
                if changed.is_some() {
                    entry.stale_viewers.insert(client);
                }
                continue;
            }
            if entry.stale_viewers.remove(&client) {
                let bytes = full.get_or_insert_with(|| {
                    entry.surface.clone().and_then(|s| encode(SurfaceUpdate::Full(s)))
                });
                if let Some(bytes) = bytes {
                    sends.push((client, bytes.clone()));
                }
            } else if let Some(bytes) = &changed {
                sends.push((client, bytes.clone()));
            }
        }
        for (client, bytes) in sends {
            self.send(client, vec![bytes]);
        }
        self.terminals
            .get(terminal_id)
            .is_some_and(|e| !e.stale_viewers.is_empty())
    }

    /// Make `client` a viewer of a terminal: the other viewers are brought
    /// up to date first, then `client` gets the complete surface.
    fn add_viewer(&mut self, terminal_id: &str, client: u64) {
        self.publish_surface(terminal_id);
        let Some(entry) = self.terminals.get(terminal_id) else {
            return;
        };
        // The images first, so the surface's placements find them.
        let images: Vec<ServerMessage> = entry
            .graphics
            .images
            .iter()
            .map(|(id, image)| ServerMessage::Image {
                terminal_id: terminal_id.to_string(),
                id: *id,
                image: image.clone(),
            })
            .collect();
        for message in &images {
            self.send_message(client, message);
        }
        let Some(entry) = self.terminals.get_mut(terminal_id) else {
            return;
        };
        let surface = match &entry.surface {
            Some(surface) => surface.clone(),
            None => {
                let surface = entry.make_surface();
                entry.surface_revision += 1;
                entry.surface = Some(surface.clone());
                surface
            }
        };
        if entry.is_live() {
            entry.viewers.insert(client);
        } else if entry.viewers.is_empty() {
            // Nobody keeps an exited terminal's surface up to date.
            entry.surface = None;
        }
        let frame = SurfaceFrame {
            terminal_id: terminal_id.to_string(),
            revision: entry.surface_revision,
            update: SurfaceUpdate::Full(surface),
        };
        match encode_surface(&frame) {
            Ok(bytes) => self.send(client, vec![bytes]),
            Err(e) => log::error!("server: cannot encode the surface of {terminal_id}: {e}"),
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
    events: mpsc::SyncSender<PtyEvent>,
    /// Wakes the surface thread; holds at most one pending wake-up.
    surface_wake: SyncSender<()>,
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
    /// A terminal's screen changed: its viewers get a new surface with the
    /// next frame.
    fn screen_changed(&self, entry: &mut Entry) {
        if entry.viewers.is_empty() || entry.surface_dirty {
            return;
        }
        entry.surface_dirty = true;
        let _ = self.surface_wake.try_send(());
    }

    /// Give a terminal the size of its client with the latest input
    /// (`wanted_size`). `except` is not told when it wanted that size
    /// itself. `false` when the size stays.
    fn apply_wanted_size(&self, state: &mut HostState, terminal_id: &str, except: Option<u64>) -> bool {
        let (size, except) = {
            let HostState { terminals, activity, .. } = &mut *state;
            let Some(entry) = terminals.get_mut(terminal_id) else {
                return false;
            };
            let Some(size) = wanted_size(entry, activity) else {
                return false;
            };
            let Some(pty) = entry.pty.as_ref() else {
                return false;
            };
            if entry.size == size {
                return false;
            }
            pty.resize(size.cols, size.rows);
            entry.screen.resize_grid_only(size.cols, size.rows);
            entry.size = size;
            self.screen_changed(entry);
            let except = except.filter(|c| entry.sizes.get(c).map(|(wanted, _)| *wanted) == Some(size));
            (size, except)
        };
        state.dirty = true;
        let message = ServerMessage::Resized {
            terminal_id: terminal_id.to_string(),
            size,
        };
        state.notify(terminal_id, &message, except);
        true
    }

    /// A client had input: it becomes the foreground client, and the
    /// terminals it shows take its sizes.
    fn client_active(&self, state: &mut HostState, client: u64) {
        let stamp = state.next_stamp();
        state.activity.insert(client, stamp);
        if state.foreground == Some(client) {
            return;
        }
        state.foreground = Some(client);
        let shown: Vec<String> = state
            .terminals
            .iter()
            .filter(|(_, entry)| entry.sizes.contains_key(&client))
            .map(|(id, _)| id.clone())
            .collect();
        for terminal_id in shown {
            self.apply_wanted_size(state, &terminal_id, None);
        }
    }

    /// Terminals a departed client sized take the size of the client
    /// active next.
    fn settle_sizes(&self, state: &mut HostState) {
        for terminal_id in std::mem::take(&mut state.sizes_changed) {
            self.apply_wanted_size(state, &terminal_id, None);
        }
    }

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
    #[cfg(unix)]
    {
        let marked = super::fds::cloexec_inherited();
        if marked > 0 {
            log::info!("server: {marked} inherited descriptors marked close-on-exec");
        }
        match super::fds::raise_nofile_limit() {
            Ok(Some((previous, target))) => log::info!("server: descriptor limit raised from {previous} to {target}"),
            Ok(None) => {}
            Err(e) => log::warn!("server: cannot raise the descriptor limit: {e}"),
        }
    }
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
        // The program that set the saved modes is gone; the one started
        // when the terminal is restored begins with the defaults.
        if entry.screen.is_alt_screen() {
            entry.screen.process_replayed_output(b"\x1b[?1049l");
        }
        entry.screen.process_replayed_output(DEFAULT_MODES);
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

    // Bounded: a program that writes faster than the emulator reads waits
    // (as in any terminal) instead of the backlog growing without end.
    let (events, events_rx) = mpsc::sync_channel(PTY_EVENT_QUEUE);
    let (surface_wake, surface_wake_rx) = sync_channel(1);
    let host = Arc::new(Host {
        state: Mutex::new(state),
        events,
        surface_wake,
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
    let surface_host = Arc::downgrade(&host);
    std::thread::Builder::new()
        .name("server-surfaces".into())
        .spawn(move || publish_surfaces(surface_host, surface_wake_rx))?;
    Ok(host)
}

/// Send the viewers of every changed terminal its new surface, at most once
/// per [`FRAME_INTERVAL`]; output in between is coalesced. Sleeps while
/// nothing changes.
fn publish_surfaces(host: std::sync::Weak<Host>, wake: Receiver<()>) {
    while wake.recv().is_ok() {
        std::thread::sleep(FRAME_INTERVAL);
        let Some(host) = host.upgrade() else {
            return;
        };
        let mut state = host.state.lock();
        let dirty: Vec<String> = state
            .terminals
            .iter()
            .filter(|(_, e)| e.surface_dirty || !e.stale_viewers.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        let mut waiting = false;
        for terminal_id in dirty {
            waiting |= state.publish_surface(&terminal_id);
        }
        drop(state);
        if waiting {
            // A busy viewer gets the complete surface once it caught up:
            // look again shortly, also when nothing changes meanwhile.
            std::thread::sleep(Duration::from_millis(50));
            let _ = host.surface_wake.try_send(());
        }
    }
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
                // The server's emulator answers the program's queries,
                // unless a client with its own emulator answers them (two
                // answers would reach the program as input).
                let answer = entry.subscribers.is_empty();
                let cell = state.cell.unwrap_or(DEFAULT_CELL);
                let Some(entry) = state.terminals.get_mut(&terminal_id) else {
                    continue;
                };
                let transmitted = entry.feed(&bytes, answer, cell);
                host.screen_changed(entry);
                let images: Vec<ServerMessage> = transmitted
                    .into_iter()
                    .filter_map(|id| {
                        entry.graphics.images.get(&id).map(|image| ServerMessage::Image {
                            terminal_id: terminal_id.clone(),
                            id,
                            image: image.clone(),
                        })
                    })
                    .collect();
                let viewers: Vec<u64> = entry.viewers.iter().copied().collect();
                let raw = !entry.subscribers.is_empty();
                for message in &images {
                    for client in &viewers {
                        state.send_message(*client, message);
                    }
                }
                if !raw {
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
                entry.input.connect(None);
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
                // Viewers get the last surface first.
                state.publish_surface(&terminal_id);
                state.notify(&terminal_id, &message, None);
                if let Some(entry) = state.terminals.get_mut(&terminal_id) {
                    entry.viewers.clear();
                    entry.stale_viewers.clear();
                    entry.surface = None;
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
                    // The emulator's state, not the raw output (see
                    // `hand_off`).
                    replays.push((id.clone(), entry.screen.restorable_state(RESTORE_ROWS)));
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
    let in_flight = Arc::new(AtomicUsize::new(0));
    {
        let mut state = host.state.lock();
        state.clients.insert(
            client,
            ClientHandle {
                tx,
                in_flight: in_flight.clone(),
            },
        );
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
        .spawn(move || write_client(writer, rx, in_flight))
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
                let mut state = host.state.lock();
                if let Some(entry) = state.terminals.get_mut(&terminal_id)
                    && entry.is_live()
                {
                    // As typed: the view follows the output again.
                    entry.screen.send_bytes(&bytes);
                    host.screen_changed(entry);
                    // Typing in a client that shows the server's surface
                    // (raw subscribers also send their emulator's answers
                    // to queries, which are no sign of the user).
                    if entry.viewers.contains(&client) {
                        host.client_active(&mut state, client);
                    }
                }
            }
            Ok(Some(Frame::Surface(_))) => {
                log::warn!("server: client {client} sent a surface");
                break;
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
    {
        let mut state = host.state.lock();
        state.drop_client(client);
        host.settle_sizes(&mut state);
    }
    reader.shutdown();
    log::info!("server: client {client} disconnected");
}

fn write_client(mut stream: Stream, rx: Receiver<Vec<u8>>, in_flight: Arc<AtomicUsize>) {
    while let Ok(frame) = rx.recv() {
        if frame.len() > MAX_FRAME_LEN + 5 || stream.write_all(&frame).is_err() {
            break;
        }
        in_flight.fetch_sub(1, Ordering::Relaxed);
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
            view,
        } => {
            // On success `spawn` queues the reply itself, under the state
            // lock, so it precedes the first output frame.
            let by = Requester {
                client,
                request,
                view,
            };
            if let Err(e) = spawn(host, Some(by), &terminal_id, spec, managed, size) {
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
        ClientMessage::Subscribe {
            request,
            terminal_id,
        } => {
            let mut state = host.state.lock();
            let Some(entry) = state.terminals.get(&terminal_id) else {
                state.send_message(
                    client,
                    &ServerMessage::Reply {
                        request,
                        reply: Reply::NotFound,
                    },
                );
                return;
            };
            let mut info = entry.info(&terminal_id);
            if entry.is_live() && !entry.viewers.contains(&client) {
                // Counting the client that subscribes now, as `Attach` does.
                info.clients += 1;
            }
            state.send_message(
                client,
                &ServerMessage::Reply {
                    request,
                    reply: Reply::Subscribed { info },
                },
            );
            state.add_viewer(&terminal_id, client);
        }
        ClientMessage::Op { terminal_id, op } => {
            let mut state = host.state.lock();
            if let Some(entry) = state.terminals.get_mut(&terminal_id) {
                apply_op(entry, op);
                host.screen_changed(entry);
                // Pasting, clicking, scrolling: the user works in this client.
                host.client_active(&mut state, client);
            }
        }
        ClientMessage::Query {
            request,
            terminal_id,
            query,
        } => {
            let answer = {
                let state = host.state.lock();
                state
                    .terminals
                    .get(&terminal_id)
                    .map(|entry| answer_query(&entry.screen, query))
            };
            let reply_message = match answer {
                Some(answer) => Reply::Answer { answer },
                None => Reply::NotFound,
            };
            reply(host, client, request, reply_message);
        }
        // A hook's report, or a client's word that the user looked at the
        // pane or interrupted the agent there.
        ClientMessage::SetAgentState { terminal_id, state } => {
            let mut guard = host.state.lock();
            let Some(entry) = guard.terminals.get_mut(&terminal_id) else {
                return;
            };
            match state.as_str() {
                super::lifecycle::SEEN => entry.lifecycle.seen(),
                super::lifecycle::INTERRUPT => entry.lifecycle.interrupt(),
                other => match notmux_core::agent_state::AgentState::parse(other) {
                    Some(reported) => entry.lifecycle.report(reported),
                    None => log::warn!("server: unknown agent state {state:?} for {terminal_id}"),
                },
            }
        }
        ClientMessage::CellSize { width, height } => {
            if width > 0 && height > 0 {
                host.state.lock().cell = Some((width, height));
            }
        }
        ClientMessage::Detach { terminal_id } => {
            let mut state = host.state.lock();
            let sized = match state.terminals.get_mut(&terminal_id) {
                Some(entry) => {
                    entry.subscribers.remove(&client);
                    entry.viewers.remove(&client);
                    entry.stale_viewers.remove(&client);
                    entry.needs_redraw.remove(&client);
                    entry.sizes.remove(&client).is_some()
                }
                None => false,
            };
            if sized {
                host.apply_wanted_size(&mut state, &terminal_id, None);
            }
        }
        ClientMessage::Resize {
            terminal_id,
            size,
            active,
        } => {
            let mut state = host.state.lock();
            if active {
                host.client_active(&mut state, client);
            }
            let order = state.next_stamp();
            let first_after_attach = {
                let Some(entry) = state.terminals.get_mut(&terminal_id) else {
                    return;
                };
                if entry.pty.is_none() {
                    return;
                }
                entry.sizes.insert(client, (size, order));
                entry.needs_redraw.remove(&client)
            };
            if host.apply_wanted_size(&mut state, &terminal_id, Some(client)) || !first_after_attach {
                return;
            }
            // The size stays: a resize to the same value raises no SIGWINCH,
            // so step one row down and back for the new client's redraw.
            if let Some(entry) = state.terminals.get(&terminal_id)
                && let Some(pty) = entry.pty.as_ref()
                && entry.size.rows > 1
            {
                pty.resize(entry.size.cols, entry.size.rows - 1);
                pty.resize(entry.size.cols, entry.size.rows);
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
            #[allow(unused_mut)]
            let mut usage = crate::resources::cached_usage();
            #[cfg(unix)]
            {
                usage.server_descriptors = super::fds::open_count();
                usage.server_descriptor_limit = super::fds::soft_limit();
            }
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

fn side(side: CellSide) -> Side {
    match side {
        CellSide::Left => Side::Left,
        CellSide::Right => Side::Right,
    }
}

/// Carry out a client's operation on the terminal. Input reaches only a
/// running program; viewing (scrolling, selecting) works on any terminal.
fn apply_op(entry: &mut Entry, op: TerminalOp) {
    let screen = &entry.screen;
    let live = entry.pty.is_some();
    match op {
        TerminalOp::Paste { text } if live => screen.send_paste(&text),
        TerminalOp::Clear if live => screen.clear(),
        TerminalOp::Scroll { delta } => screen.scroll(delta),
        TerminalOp::ScrollTo { offset } => screen.scroll_to(offset as usize),
        // The emulator's selection takes visual rows; the protocol's are
        // buffer rows, so they mean the line the client showed.
        TerminalOp::SelectStart {
            col,
            row,
            kind,
            side: at,
        } => {
            let col = usize::from(col);
            let row = row + screen.display_offset() as i32;
            match kind {
                SelectKind::Simple => screen.start_selection(col, row, side(at)),
                SelectKind::Word => screen.start_word_selection(col, row),
                SelectKind::Line => screen.start_line_selection(col, row),
            }
        }
        TerminalOp::SelectUpdate { col, row, side: at } => {
            let row = row + screen.display_offset() as i32;
            screen.update_selection(usize::from(col), row, side(at));
        }
        TerminalOp::SelectEnd => screen.end_selection(),
        TerminalOp::SelectAll => screen.select_all(),
        TerminalOp::SelectClear => screen.clear_selection(),
        TerminalOp::DeleteSelection if live => {
            screen.delete_selection();
        }
        TerminalOp::MouseButton {
            button,
            pressed,
            col,
            row,
            modifiers,
        } if live => {
            screen.send_mouse_button(button, pressed, usize::from(col), usize::from(row), modifiers);
        }
        TerminalOp::MouseDrag {
            button,
            col,
            row,
            modifiers,
        } if live => screen.send_mouse_drag(button, usize::from(col), usize::from(row), modifiers),
        TerminalOp::MouseMotion {
            col,
            row,
            modifiers,
        } if live => screen.send_mouse_motion(usize::from(col), usize::from(row), modifiers),
        TerminalOp::MouseScroll {
            button,
            col,
            row,
            count,
        } if live => screen.send_mouse_scroll(button, usize::from(col), usize::from(row), usize::from(count)),
        TerminalOp::MoveCursorToClick { col, row } if live => {
            screen.move_cursor_to_click(usize::from(col), row);
        }
        // Input for a terminal whose program has ended.
        _ => {}
    }
}

fn answer_query(screen: &Terminal, query: TerminalQuery) -> QueryAnswer {
    match query {
        TerminalQuery::SelectedText => QueryAnswer::Text {
            text: screen.get_selected_text(),
        },
        TerminalQuery::Search {
            text,
            case_sensitive,
            regex,
        } => QueryAnswer::Matches {
            matches: screen.search_grid(&text, case_sensitive, regex),
        },
        TerminalQuery::Links => QueryAnswer::Links {
            links: screen.detect_urls(),
        },
        TerminalQuery::Buffer => QueryAnswer::Buffer(screen.buffer_text()),
    }
}

/// Kill a terminal and drop it; its clients (except `by`, who asked) hear
/// that it exited, and so does the extension. Returns once its program is
/// gone, so a caller may reuse what it held (a worktree) right away.
fn kill(host: &Host, terminal_id: &str, by: Option<u64>) {
    let mut state = host.state.lock();
    let was_live = state.terminals.get(terminal_id).is_some_and(Entry::is_live);
    let message = ServerMessage::Exited {
        terminal_id: terminal_id.to_string(),
        exit_code: None,
    };
    state.notify(terminal_id, &message, by);
    let entry = state.terminals.remove(terminal_id);
    state.dirty = true;
    host.files.remove_replay(terminal_id);
    drop(state);
    // Waited for outside the lock: the program may take its grace time.
    if let Some(pty) = entry.as_ref().and_then(|e| e.pty.as_ref())
        && !pty.terminate()
    {
        log::warn!("server: terminal {terminal_id} is still running after the kill");
    }
    // The PTY's own exit event finds no entry any more: report it here.
    if was_live {
        host.report_exit(terminal_id, None);
    }
}

/// The listing with foreground programs and agent states.
fn list_terminals(host: &Host) -> Vec<TerminalInfo> {
    #[cfg(unix)]
    super::fds::warn_near_limit();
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
            // The agent left the terminal: what its hooks reported and the
            // screen evidence of it are over.
            if let Some(entry) = state.terminals.get_mut(&info.terminal_id)
                && entry.listed_agent.take().is_some()
            {
                entry.lifecycle.ended();
                if entry.screen_kind.take().is_some() {
                    entry.screen.clear_osc_progress();
                }
            }
            continue;
        };
        let Some(entry) = state.terminals.get_mut(&info.terminal_id) else {
            continue;
        };
        entry.listed_agent = Some(kind.to_string());
        info.agent_kind = Some(kind.to_string());
        info.agent_state = agent_state(entry, kind);
    }
    terminals
}

/// An agent's state (`lifecycle`: hooks first, the screen fills the gaps),
/// the screen read with the agent's manifest where it may still decide.
fn agent_state(entry: &mut Entry, kind: &str) -> Option<String> {
    if entry.screen_kind.as_deref().is_some_and(|k| k != kind) {
        // Another agent took the terminal: the old progress is not its own.
        entry.screen.clear_osc_progress();
    }
    entry.screen_kind = Some(kind.to_string());
    let detection = (!entry.lifecycle.reported() || entry.lifecycle.shown() == Some(AgentState::Blocked))
        .then(|| {
            let lines = entry.screen.screen_text_lines();
            let title = entry.screen.title();
            let progress = entry.screen.osc_progress();
            agent_detect::detect(
                kind,
                ScreenSnapshot {
                    lines: &lines,
                    title: title.as_deref(),
                    progress: Some(&progress),
                },
            )
        })
        .flatten();
    entry.lifecycle.screen(detection.as_ref());
    entry.lifecycle.shown().map(|state| state.as_str().to_string())
}

/// The client that asked for a terminal to start.
#[derive(Clone, Copy)]
struct Requester {
    client: u64,
    request: u64,
    /// It shows the terminal as a viewer, not with the raw output.
    view: bool,
}

/// Start a terminal. `by`: the client that asked; it is subscribed (or made
/// a viewer) and gets the reply before the first output. Without one (the
/// extension) nobody is subscribed yet.
fn spawn(
    host: &Arc<Host>,
    by: Option<Requester>,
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
    let mut command = match spec {
        SpawnSpec::Exact { command } => command.into_builder(),
        SpawnSpec::Shell { cwd, argv, env } => build_shell_command(cwd, argv, env),
    };
    with_config_dir(&mut command);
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
    entry.input.connect(Some(pty.input()));
    entry.pty = Some(pty);
    entry.managed = managed;
    entry.exited = false;
    entry.exit_code = None;
    entry.dormant = false;
    entry.size = size;
    entry.command = label;
    entry.cwd = cwd;
    entry.argv = argv;
    if let Some(by) = by
        && !by.view
    {
        entry.subscribers.insert(by.client);
    }
    let info = entry.info(terminal_id);
    state.terminals.insert(terminal_id.to_string(), entry);
    state.dirty = true;
    if let Some(by) = by {
        state.send_message(
            by.client,
            &ServerMessage::Reply {
                request: by.request,
                reply: Reply::Spawned { info: info.clone() },
            },
        );
        if by.view {
            state.add_viewer(terminal_id, by.client);
        }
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
            // Not the raw output: replayed at another size or cut at the
            // front it no longer gives this screen. The new server starts
            // from the state of this emulator (herdr hands over the same).
            let bytes = entry.screen.restorable_state(RESTORE_ROWS);
            let start = entry.replay.end().saturating_sub(bytes.len() as u64);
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
        if entry.screen.is_alt_screen() && size.rows > 1 {
            // A full-screen program's screen is not handed over: a size
            // change makes it draw it again.
            pty.resize(size.cols, size.rows - 1);
            pty.resize(size.cols, size.rows);
        }
        entry.pid = t.pid;
        entry.input.connect(Some(pty.input()));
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

/// The server's config directory for a terminal that names none: agent
/// hooks in it record their sessions where this server looks for them when
/// it restores the terminal (panes drop the client's `NOTMUX_*`).
fn with_config_dir(command: &mut CommandBuilder) {
    let set = command.get_env("NOTMUX_CONFIG_DIR").is_some_and(|d| !d.is_empty());
    if !set && let Some(dir) = std::env::var_os("NOTMUX_CONFIG_DIR").filter(|d| !d.is_empty()) {
        command.env("NOTMUX_CONFIG_DIR", dir);
    }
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

    #[test]
    fn the_client_with_the_latest_input_sizes_the_terminal() {
        let size = |cols: u16| TermSize { cols, rows: 24 };
        let mut entry = Entry::new("t", size(80), 1);
        let mut activity = HashMap::new();
        assert_eq!(wanted_size(&entry, &activity), None, "no client wanted a size yet");
        // Without input anywhere the size wanted last wins.
        entry.sizes.insert(1, (size(100), 1));
        entry.sizes.insert(2, (size(60), 2));
        assert_eq!(wanted_size(&entry, &activity), Some(size(60)));
        // Client 1 had input: its size wins, even over a later wish of 2.
        activity.insert(1, 3);
        entry.sizes.insert(2, (size(50), 4));
        assert_eq!(wanted_size(&entry, &activity), Some(size(100)));
        // Client 2 has input after it.
        activity.insert(2, 5);
        assert_eq!(wanted_size(&entry, &activity), Some(size(50)));
        // A client without a size for the terminal does not count.
        activity.insert(3, 6);
        assert_eq!(wanted_size(&entry, &activity), Some(size(50)));
        // Client 2 left: the one active before it.
        entry.sizes.remove(&2);
        assert_eq!(wanted_size(&entry, &activity), Some(size(100)));
    }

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

    /// The surfaces a viewer has, built from the frames it receives; a patch
    /// must follow the revision it was made for.
    #[derive(Default)]
    struct Shown {
        surfaces: HashMap<String, (u64, Surface)>,
    }

    impl Shown {
        fn apply(&mut self, frame: SurfaceFrame) -> Result<()> {
            match frame.update {
                SurfaceUpdate::Full(surface) => {
                    self.surfaces.insert(frame.terminal_id, (frame.revision, surface));
                }
                SurfaceUpdate::Patch(patch) => {
                    let (revision, surface) = self
                        .surfaces
                        .get_mut(&frame.terminal_id)
                        .context("a patch before the surface")?;
                    anyhow::ensure!(
                        *revision + 1 == frame.revision,
                        "patch {} after revision {revision}",
                        frame.revision
                    );
                    surface.apply(patch);
                    *revision = frame.revision;
                }
            }
            Ok(())
        }

        /// Apply frames until `terminal_id`'s surface satisfies `done`.
        fn wait(
            &mut self,
            rx: &std::sync::mpsc::Receiver<ClientEvent>,
            terminal_id: &str,
            mut done: impl FnMut(&Surface) -> bool,
        ) -> Result<Surface> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some((_, surface)) = self.surfaces.get(terminal_id)
                    && done(surface)
                {
                    return Ok(surface.clone());
                }
                let left = deadline.saturating_duration_since(Instant::now());
                let event = rx.recv_timeout(left).map_err(|_| {
                    let rows: Vec<String> = self
                        .surfaces
                        .get(terminal_id)
                        .map(|(_, s)| (0..s.rows).map(|r| s.row_text(r)).collect())
                        .unwrap_or_default();
                    anyhow::anyhow!("timed out; surface so far: {rows:?}")
                })?;
                if let ClientEvent::Surface(frame) = event {
                    self.apply(frame)?;
                }
            }
        }
    }

    fn text_of(surface: &Surface) -> String {
        (0..surface.rows)
            .map(|r| surface.row_text(r))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(unix)]
    #[test]
    fn viewers_show_the_servers_surface_and_drive_the_terminal() -> Result<()> {
        let (dir, server) = test_host("view")?;
        let (tx1, rx1) = std::sync::mpsc::channel();
        let first = server.connect("first", Box::new(move |e| {
            let _ = tx1.send(e);
        }))?;
        let size = TermSize { cols: 30, rows: 5 };
        first.spawn_shown("view-1", shell("exec cat"), false, size)?;
        let mut shown = Shown::default();
        let surface = shown.wait(&rx1, "view-1", |_| true)?;
        assert_eq!((surface.cols, surface.rows), (30, 5));

        // Typing reaches the program; cat's echo shows on the surface.
        first.send_input("view-1", b"hi");
        shown.wait(&rx1, "view-1", |s| s.row_text(0) == "hi")?;

        // A client that comes later sees the same screen at once: nothing
        // is replayed.
        let (tx2, rx2) = std::sync::mpsc::channel();
        let second = server.connect("second", Box::new(move |e| {
            let _ = tx2.send(e);
        }))?;
        let info = second.subscribe("view-1")?.context("the terminal exists")?;
        assert_eq!(info.clients, 2);
        let mut later = Shown::default();
        let surface = later.wait(&rx2, "view-1", |_| true)?;
        assert_eq!(surface.row_text(0), "hi");

        // The selection lives in the server: one client selects, the other
        // sees it marked and both can copy it.
        second.op(
            "view-1",
            TerminalOp::SelectStart {
                col: 0,
                row: 0,
                kind: SelectKind::Simple,
                side: CellSide::Left,
            },
        );
        second.op(
            "view-1",
            TerminalOp::SelectUpdate {
                col: 1,
                row: 0,
                side: CellSide::Right,
            },
        );
        shown.wait(&rx1, "view-1", |s| {
            s.cell(0, 1).is_some_and(|c| c.has(crate::surface::flags::SELECTED))
        })?;
        let answer = first.query("view-1", TerminalQuery::SelectedText)?;
        assert!(matches!(answer, Some(QueryAnswer::Text { text: Some(t) }) if t == "hi"));

        // The end of the program reaches every viewer.
        first.kill("view-1");
        wait_for(&rx2, |event, _| {
            matches!(event, ClientEvent::Exited { terminal_id, .. } if terminal_id == "view-1")
        })?;
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// Agents without screen rules (notagent-lite) are known by what their
    /// hooks report; the report ends with the agent's program.
    #[cfg(unix)]
    #[test]
    fn hook_reported_states_count_for_agents_without_screen_rules() -> Result<()> {
        let (dir, server) = test_host("reported")?;
        // A program named like the agent.
        let agent = dir.join("notagent-lite");
        std::os::unix::fs::symlink("/bin/sleep", &agent)?;
        let client = server.connect("hooks", Box::new(|_| {}))?;
        let script = format!("exec '{}' 30", agent.display());
        client.spawn("lite-1", shell(&script), false, TermSize::default())?;
        let listed = |client: &super::super::client::ServerClient| -> Result<(Option<String>, Option<String>)> {
            let info = client
                .list()?
                .into_iter()
                .find(|t| t.terminal_id == "lite-1")
                .context("listed")?;
            Ok((info.agent_kind, info.agent_state))
        };
        wait_until("the agent is recognised", || {
            listed(&client).is_ok_and(|(kind, _)| kind.as_deref() == Some("notagent-lite"))
        })?;
        assert_eq!(listed(&client)?.1, None);
        client.set_agent_state("lite-1", "working")?;
        wait_until("working", || listed(&client).is_ok_and(|(_, s)| s.as_deref() == Some("working")))?;
        client.set_agent_state("lite-1", "done")?;
        wait_until("done", || listed(&client).is_ok_and(|(_, s)| s.as_deref() == Some("done")))?;
        client.kill("lite-1");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// Without clients that emulate, the server's emulator answers the
    /// program's queries (here: the cursor position).
    #[cfg(unix)]
    #[test]
    fn the_server_answers_queries_for_its_viewers() -> Result<()> {
        let (dir, server) = test_host("answers")?;
        let (tx, rx) = std::sync::mpsc::channel();
        let client = server.connect("viewer", Box::new(move |e| {
            let _ = tx.send(e);
        }))?;
        let script = "stty -echo -icanon min 6; printf '\\033[6n'; \
                      reply=$(dd bs=6 count=1 2>/dev/null | tr -d '\\033'); \
                      printf '\\ngot:%s\\n' \"$reply\"; exec sleep 30";
        client.spawn_shown("ask-1", shell(script), false, TermSize { cols: 30, rows: 5 })?;
        let mut shown = Shown::default();
        let surface = shown.wait(&rx, "ask-1", |s| text_of(s).contains("got:"))?;
        assert!(text_of(&surface).contains("got:[1;1R"), "{}", text_of(&surface));
        client.kill("ask-1");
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

    /// The terminal's text (history and screen) as the server has it.
    fn replay_of(host: &Host, terminal_id: &str) -> Vec<u8> {
        host.state
            .lock()
            .terminals
            .get(terminal_id)
            .map(|e| {
                e.screen
                    .buffer_text()
                    .lines
                    .iter()
                    .map(|l| l.trim_end())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into_bytes()
            })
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
    /// Hooks in a pane write the agent sessions where the server reads
    /// them: the pane gets the server's config directory unless its command
    /// names one.
    #[test]
    fn terminals_get_the_servers_config_directory() {
        let _env = crate::test_env_lock();
        let _config = ConfigDir::set(Path::new("/server/config"));
        let mut plain = CommandBuilder::new("/bin/sh");
        with_config_dir(&mut plain);
        assert_eq!(plain.get_env("NOTMUX_CONFIG_DIR"), Some(std::ffi::OsStr::new("/server/config")));
        let mut own = CommandBuilder::new("/bin/sh");
        own.env("NOTMUX_CONFIG_DIR", "/own");
        with_config_dir(&mut own);
        assert_eq!(own.get_env("NOTMUX_CONFIG_DIR"), Some(std::ffi::OsStr::new("/own")));
    }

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
        let (tx, rx) = mpsc::sync_channel(PTY_EVENT_QUEUE);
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
