//! Client side of the session server: connects (starting the server when
//! none runs), performs the handshake, turns frames into events, and
//! reconnects transparently when the connection drops (a server upgrade, a
//! broken SSH link), asking only for the output it missed.
//!
//! Every wait has a deadline. A server that does not answer makes the call
//! fail with an error the caller can show or fall back from; nothing blocks
//! forever, and when reconnecting fails every attached terminal is reported
//! as exited instead of leaving dead panes behind.

use super::protocol::{
    ClientMessage, Frame, PROTOCOL_VERSION, QueryAnswer, Reply, ServerMessage, SpawnSpec,
    SurfaceFrame, TermSize, TerminalInfo, TerminalOp, TerminalQuery, decode_control,
    encode_control, encode_data, read_frame, write_frames,
};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use super::transport::{self, Stream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Deadline for the server's answer to the hello.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
/// Deadline for one request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a freshly started server gets to open its socket.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a dropped connection is retried before giving up.
const RECONNECT_WINDOW: Duration = Duration::from_secs(15);
/// How long an upgrade may take until the new server answers.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(20);

/// Something the server reported, delivered on the client's reader thread.
#[derive(Debug)]
pub enum ClientEvent {
    /// Terminal output. `replay`: history sent on attach, not new output;
    /// feed it to the emulator without letting it answer queries.
    Data {
        terminal_id: String,
        bytes: Vec<u8>,
        replay: bool,
    },
    Exited {
        terminal_id: String,
        exit_code: Option<u32>,
    },
    Resized {
        terminal_id: String,
        size: TermSize,
    },
    /// A shown terminal's surface changed (`subscribe`): a complete one, or
    /// a patch for the previous revision.
    Surface(SurfaceFrame),
    /// A Kitty image of a shown terminal; its surface places it.
    Image {
        terminal_id: String,
        id: u32,
        image: crate::kitty_graphics::Image,
    },
    /// The connection dropped and was re-established (possibly to a newer
    /// server); attached terminals continue where they were, shown ones
    /// arrive again complete.
    Reconnected,
    /// The connection is gone for good; no further events follow.
    Disconnected,
    /// An event of the server's extension (agent orchestration), as JSON.
    Extension { body: String },
}

pub type EventHandler = Box<dyn Fn(ClientEvent) + Send + Sync>;

/// A fresh byte stream to the same server.
pub type Streams = (Box<dyn Read + Send>, Box<dyn Write + Send>);
/// Opens a new connection when the current one drops.
pub type Reconnector = Box<dyn Fn() -> Result<Streams> + Send + Sync>;

/// Facts about the server learned during the handshake.
#[derive(Debug, Clone)]
pub struct ServerIdentity {
    pub version: String,
    pub pid: u32,
}

pub struct ServerClient {
    writer: Mutex<Box<dyn Write + Send>>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Reply>>>,
    next_request: AtomicU64,
    /// Terminals this client receives output for, with the byte offset of
    /// what it has received so far.
    attached: Mutex<HashMap<String, u64>>,
    /// Terminals this client shows (`subscribe`); subscribed again after a
    /// reconnect.
    viewing: Mutex<HashSet<String>>,
    connected: AtomicBool,
    identity: Mutex<ServerIdentity>,
    client_name: String,
    version: String,
    reconnect: Option<Reconnector>,
    /// The reason of the last upgrade the server reported as failed.
    upgrade_failure: Mutex<Option<String>>,
}

fn hello_exchange(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    client_name: &str,
    version: &str,
) -> Result<ServerIdentity> {
    let hello = encode_control(&ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        version: version.to_string(),
        client: client_name.to_string(),
    })?;
    let mut writer = writer;
    write_frames(&mut writer, &[hello]).context("send hello")?;
    let mut reader = reader;
    match read_frame(&mut reader).context("read welcome")? {
        Some(Frame::Control(payload)) => match decode_control::<ServerMessage>(&payload)? {
            ServerMessage::Welcome {
                protocol,
                version,
                pid,
            } if protocol == PROTOCOL_VERSION => Ok(ServerIdentity { version, pid }),
            ServerMessage::Refused { reason, .. } => {
                anyhow::bail!("server refused the connection: {reason}")
            }
            other => anyhow::bail!("unexpected handshake answer: {other:?}"),
        },
        Some(Frame::Data { .. } | Frame::Surface(_)) => {
            anyhow::bail!("server sent terminal content before welcome")
        }
        None => anyhow::bail!("server closed the connection during the handshake"),
    }
}

impl ServerClient {
    /// Run the handshake over any byte stream (a Unix socket, or the stdio
    /// of `ssh host notmux server bridge`) and start the reader thread.
    /// With a `reconnect`, a dropped connection is re-established.
    pub fn handshake(
        mut reader: Box<dyn Read + Send>,
        mut writer: Box<dyn Write + Send>,
        client_name: &str,
        version: &str,
        on_event: EventHandler,
        reconnect: Option<Reconnector>,
    ) -> Result<Arc<Self>> {
        let identity = hello_exchange(&mut *reader, &mut *writer, client_name, version)?;
        let client = Arc::new(Self {
            writer: Mutex::new(writer),
            pending: Mutex::new(HashMap::new()),
            next_request: AtomicU64::new(1),
            attached: Mutex::new(HashMap::new()),
            viewing: Mutex::new(HashSet::new()),
            connected: AtomicBool::new(true),
            identity: Mutex::new(identity),
            client_name: client_name.to_string(),
            version: version.to_string(),
            reconnect,
            upgrade_failure: Mutex::new(None),
        });
        let reader_client = client.clone();
        std::thread::Builder::new()
            .name("server-client-reader".into())
            .spawn(move || reader_client.read_loop(reader, on_event))
            .context("start reader thread")?;
        Ok(client)
    }

    /// The server currently connected to (it changes after an upgrade).
    pub fn identity(&self) -> ServerIdentity {
        self.identity.lock().clone()
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn read_loop(self: Arc<Self>, reader: Box<dyn Read + Send>, on_event: EventHandler) {
        let mut reader = reader;
        // Terminals between their `Attached` reply and `ReplayEnd`.
        let mut replaying: HashSet<String> = HashSet::new();
        // Re-attach requests sent after a reconnect: request → terminal.
        let mut reattaching: HashMap<u64, String> = HashMap::new();
        loop {
            match read_frame(&mut reader) {
                Ok(Some(Frame::Data { terminal_id, bytes })) => {
                    if let Some(offset) = self.attached.lock().get_mut(&terminal_id) {
                        *offset += bytes.len() as u64;
                    }
                    let replay = replaying.contains(&terminal_id);
                    on_event(ClientEvent::Data {
                        terminal_id,
                        bytes,
                        replay,
                    });
                }
                Ok(Some(Frame::Surface(frame))) => on_event(ClientEvent::Surface(frame)),
                Ok(Some(Frame::Control(payload))) => match decode_control::<ServerMessage>(&payload) {
                    Ok(ServerMessage::Reply { request, reply }) => {
                        self.note_reply(&reply, &mut replaying);
                        if let Some(terminal_id) = reattaching.remove(&request) {
                            let gone = match &reply {
                                Reply::Attached { info, .. } | Reply::Subscribed { info } => {
                                    info.exited
                                }
                                _ => true,
                            };
                            if gone {
                                self.attached.lock().remove(&terminal_id);
                                self.viewing.lock().remove(&terminal_id);
                                on_event(ClientEvent::Exited {
                                    terminal_id,
                                    exit_code: None,
                                });
                            }
                        } else if let Some(tx) = self.pending.lock().remove(&request) {
                            let _ = tx.send(reply);
                        }
                    }
                    Ok(ServerMessage::ReplayEnd { terminal_id }) => {
                        replaying.remove(&terminal_id);
                    }
                    Ok(ServerMessage::Exited {
                        terminal_id,
                        exit_code,
                    }) => {
                        self.attached.lock().remove(&terminal_id);
                        self.viewing.lock().remove(&terminal_id);
                        on_event(ClientEvent::Exited {
                            terminal_id,
                            exit_code,
                        });
                    }
                    Ok(ServerMessage::Resized { terminal_id, size }) => {
                        on_event(ClientEvent::Resized { terminal_id, size });
                    }
                    Ok(ServerMessage::UpgradeFailed { message }) => {
                        log::warn!("server client: the server's upgrade failed: {message}");
                        *self.upgrade_failure.lock() = Some(message);
                    }
                    Ok(ServerMessage::Event { body }) => on_event(ClientEvent::Extension { body }),
                    Ok(ServerMessage::Image {
                        terminal_id,
                        id,
                        image,
                    }) => on_event(ClientEvent::Image {
                        terminal_id,
                        id,
                        image,
                    }),
                    Ok(other) => log::debug!("server client: ignoring {other:?}"),
                    Err(e) => {
                        log::warn!("server client: invalid message: {e}");
                        if !self.recover(&mut reader, &mut replaying, &mut reattaching, &on_event) {
                            break;
                        }
                    }
                },
                Ok(None) | Err(_) => {
                    if !self.recover(&mut reader, &mut replaying, &mut reattaching, &on_event) {
                        break;
                    }
                }
            }
        }
        self.connected.store(false, Ordering::SeqCst);
        self.pending.lock().clear();
        let mut gone: HashSet<String> = self.attached.lock().drain().map(|(id, _)| id).collect();
        gone.extend(self.viewing.lock().drain());
        for terminal_id in gone {
            on_event(ClientEvent::Exited {
                terminal_id,
                exit_code: None,
            });
        }
        on_event(ClientEvent::Disconnected);
    }

    /// Track offsets and replay state from a reply, whoever asked for it.
    fn note_reply(&self, reply: &Reply, replaying: &mut HashSet<String>) {
        match reply {
            Reply::Attached { info, replay_from } => {
                replaying.insert(info.terminal_id.clone());
                if !info.exited {
                    self.attached
                        .lock()
                        .insert(info.terminal_id.clone(), *replay_from);
                }
            }
            Reply::Spawned { info } => {
                if let Some(offset) = self.attached.lock().get_mut(&info.terminal_id) {
                    *offset = info.offset;
                }
            }
            _ => {}
        }
    }

    /// The connection dropped: reconnect and re-attach every terminal from
    /// where it stopped. `false` when that is not possible.
    fn recover(
        &self,
        reader: &mut Box<dyn Read + Send>,
        replaying: &mut HashSet<String>,
        reattaching: &mut HashMap<u64, String>,
        on_event: &EventHandler,
    ) -> bool {
        self.connected.store(false, Ordering::SeqCst);
        // Waiting requests fail at once; their answers are lost with the
        // connection.
        self.pending.lock().clear();
        let Some(reconnect) = &self.reconnect else {
            return false;
        };
        log::info!("server client: connection lost, reconnecting");
        let deadline = Instant::now() + RECONNECT_WINDOW;
        let (new_reader, new_writer, identity) = loop {
            let attempt = reconnect().and_then(|(mut r, mut w)| {
                let identity = hello_exchange(&mut *r, &mut *w, &self.client_name, &self.version)?;
                Ok((r, w, identity))
            });
            match attempt {
                Ok(connection) => break connection,
                Err(e) if Instant::now() >= deadline => {
                    log::warn!("server client: reconnecting failed: {e:#}");
                    return false;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        };
        *reader = new_reader;
        *self.writer.lock() = new_writer;
        *self.identity.lock() = identity;
        self.connected.store(true, Ordering::SeqCst);
        replaying.clear();
        reattaching.clear();
        let attached: Vec<(String, u64)> = self
            .attached
            .lock()
            .iter()
            .map(|(id, offset)| (id.clone(), *offset))
            .collect();
        for (terminal_id, offset) in attached {
            let request = self.next_request.fetch_add(1, Ordering::Relaxed);
            reattaching.insert(request, terminal_id.clone());
            let message = ClientMessage::Attach {
                request,
                terminal_id,
                from_offset: Some(offset),
            };
            if self.send_message(&message).is_err() {
                return false;
            }
        }
        let viewing: Vec<String> = self.viewing.lock().iter().cloned().collect();
        for terminal_id in viewing {
            let request = self.next_request.fetch_add(1, Ordering::Relaxed);
            reattaching.insert(request, terminal_id.clone());
            if self
                .send_message(&ClientMessage::Subscribe {
                    request,
                    terminal_id,
                })
                .is_err()
            {
                return false;
            }
        }
        log::info!("server client: reconnected to notmux server {}", self.identity().version);
        on_event(ClientEvent::Reconnected);
        true
    }

    fn send(&self, frames: &[Vec<u8>]) -> Result<()> {
        if !self.is_connected() {
            anyhow::bail!("not connected to the notmux server");
        }
        let mut writer = self.writer.lock();
        write_frames(&mut *writer, frames).context("write to the notmux server")
    }

    fn send_message(&self, message: &ClientMessage) -> Result<()> {
        self.send(&[encode_control(message)?])
    }

    fn request(&self, build: impl FnOnce(u64) -> ClientMessage) -> Result<Reply> {
        self.request_within(REQUEST_TIMEOUT, build)
    }

    /// One request to the server's extension (agent orchestration), waiting
    /// at most `timeout` for the answer (long polls take long).
    pub fn extension(&self, body: &str, timeout: Duration) -> Result<String> {
        let body = body.to_string();
        match self.request_within(timeout, |request| ClientMessage::Extension { request, body })? {
            Reply::Extension { body } => Ok(body),
            Reply::Failed { message } => anyhow::bail!("{message}"),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }

    fn request_within(&self, timeout: Duration, build: impl FnOnce(u64) -> ClientMessage) -> Result<Reply> {
        let request = self.next_request.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().insert(request, tx);
        if let Err(e) = self.send_message(&build(request)) {
            self.pending.lock().remove(&request);
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(reply) => Ok(reply),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock().remove(&request);
                anyhow::bail!("the notmux server did not answer within {timeout:?}")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                anyhow::bail!("the connection to the notmux server was lost")
            }
        }
    }

    pub fn spawn(
        &self,
        terminal_id: &str,
        spec: SpawnSpec,
        managed: bool,
        size: TermSize,
    ) -> Result<TerminalInfo> {
        // Mark first: output can arrive before the reply is processed here.
        self.attached.lock().insert(terminal_id.to_string(), 0);
        let reply = self.request(|request| ClientMessage::Spawn {
            request,
            terminal_id: terminal_id.to_string(),
            spec,
            managed,
            size,
            view: false,
        });
        match reply {
            Ok(Reply::Spawned { info }) => Ok(info),
            other => {
                self.attached.lock().remove(terminal_id);
                match other {
                    Ok(Reply::Failed { message }) => anyhow::bail!("{message}"),
                    Ok(other) => anyhow::bail!("unexpected reply to spawn: {other:?}"),
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// Start a terminal and show it: its surface follows the reply.
    pub fn spawn_shown(
        &self,
        terminal_id: &str,
        spec: SpawnSpec,
        managed: bool,
        size: TermSize,
    ) -> Result<TerminalInfo> {
        self.viewing.lock().insert(terminal_id.to_string());
        let reply = self.request(|request| ClientMessage::Spawn {
            request,
            terminal_id: terminal_id.to_string(),
            spec,
            managed,
            size,
            view: true,
        });
        match reply {
            Ok(Reply::Spawned { info }) => Ok(info),
            other => {
                self.viewing.lock().remove(terminal_id);
                match other {
                    Ok(Reply::Failed { message }) => anyhow::bail!("{message}"),
                    Ok(other) => anyhow::bail!("unexpected reply to spawn: {other:?}"),
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// Show a terminal: its complete surface follows, then its changes as
    /// [`ClientEvent::Surface`]. `Ok(None)`: the server does not know it.
    /// An exited or restorable terminal sends its last surface once.
    pub fn subscribe(&self, terminal_id: &str) -> Result<Option<TerminalInfo>> {
        self.viewing.lock().insert(terminal_id.to_string());
        let reply = self.request(|request| ClientMessage::Subscribe {
            request,
            terminal_id: terminal_id.to_string(),
        });
        match reply {
            Ok(Reply::Subscribed { info }) => {
                if info.exited {
                    self.viewing.lock().remove(terminal_id);
                }
                Ok(Some(info))
            }
            other => {
                self.viewing.lock().remove(terminal_id);
                match other {
                    Ok(Reply::NotFound) => Ok(None),
                    Ok(other) => anyhow::bail!("unexpected reply to subscribe: {other:?}"),
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// Report this client's cell size in pixels (Kitty images sized in
    /// pixels).
    pub fn cell_size(&self, width: u32, height: u32) {
        if let Err(e) = self.send_message(&ClientMessage::CellSize { width, height }) {
            log::debug!("server client: cannot report the cell size: {e:#}");
        }
    }

    /// Act on a terminal; fire and forget, like typing.
    pub fn op(&self, terminal_id: &str, op: TerminalOp) {
        let message = ClientMessage::Op {
            terminal_id: terminal_id.to_string(),
            op,
        };
        if let Err(e) = self.send_message(&message) {
            log::debug!("server client: cannot send an operation: {e:#}");
        }
    }

    /// Ask about a terminal's content. `Ok(None)`: the server does not
    /// know it.
    pub fn query(&self, terminal_id: &str, query: TerminalQuery) -> Result<Option<QueryAnswer>> {
        match self.request(|request| ClientMessage::Query {
            request,
            terminal_id: terminal_id.to_string(),
            query,
        })? {
            Reply::Answer { answer } => Ok(Some(answer)),
            Reply::NotFound => Ok(None),
            other => anyhow::bail!("unexpected reply to a query: {other:?}"),
        }
    }

    /// Attach to a terminal. `Ok(None)`: the server does not know it.
    /// Exited and restorable terminals answer with their info but are not
    /// subscribed.
    pub fn attach(&self, terminal_id: &str) -> Result<Option<TerminalInfo>> {
        let reply = self.request(|request| ClientMessage::Attach {
            request,
            terminal_id: terminal_id.to_string(),
            from_offset: None,
        });
        match reply? {
            Reply::Attached { info, .. } => Ok(Some(info)),
            Reply::NotFound => Ok(None),
            other => anyhow::bail!("unexpected reply to attach: {other:?}"),
        }
    }

    pub fn list(&self) -> Result<Vec<TerminalInfo>> {
        match self.request(|request| ClientMessage::List { request })? {
            Reply::Terminals { terminals } => Ok(terminals),
            other => anyhow::bail!("unexpected reply to list: {other:?}"),
        }
    }

    /// The terminal's visible screen as the server sees it.
    pub fn screen(&self, terminal_id: &str) -> Result<Vec<String>> {
        match self.request(|request| ClientMessage::Screen {
            request,
            terminal_id: terminal_id.to_string(),
        })? {
            Reply::Screen { lines } => Ok(lines),
            Reply::NotFound => anyhow::bail!("no terminal {terminal_id} on the server"),
            other => anyhow::bail!("unexpected reply to screen: {other:?}"),
        }
    }

    /// Store a client layout on the server (kept across restarts).
    pub fn set_layout(&self, key: &str, value: &str) {
        let _ = self.send_message(&ClientMessage::SetLayout {
            key: key.to_string(),
            value: value.to_string(),
        });
    }

    pub fn layout(&self, key: &str) -> Result<Option<String>> {
        match self.request(|request| ClientMessage::GetLayout {
            request,
            key: key.to_string(),
        })? {
            Reply::Layout { value } => Ok(value),
            other => anyhow::bail!("unexpected reply to layout: {other:?}"),
        }
    }

    /// CPU, memory and disk usage of the server's machine.
    pub fn resources(&self) -> Result<crate::resources::ResourceUsage> {
        match self.request(|request| ClientMessage::Resources { request })? {
            Reply::Resources { usage } => Ok(usage),
            other => anyhow::bail!("unexpected reply to resources: {other:?}"),
        }
    }

    /// Report the state of the agent in a terminal (its hooks). Returns once
    /// the server has taken it: a hook process exits right after reporting,
    /// and a message the server has not read yet is lost when it tears the
    /// connection down (it does, once writing to the gone client fails).
    pub fn set_agent_state(&self, terminal_id: &str, state: &str) -> Result<()> {
        self.send_message(&ClientMessage::SetAgentState {
            terminal_id: terminal_id.to_string(),
            state: state.to_string(),
        })?;
        self.sync()
    }

    /// Wait until the server has handled everything this client sent
    /// before: it handles one connection's messages in order, so the answer
    /// to a request comes after them.
    pub fn sync(&self) -> Result<()> {
        match self.request(|request| ClientMessage::GetLayout {
            request,
            key: String::new(),
        })? {
            Reply::Layout { .. } => Ok(()),
            other => anyhow::bail!("unexpected reply to sync: {other:?}"),
        }
    }

    /// Set (`Some`) or clear (`None`) metadata values of a terminal.
    pub fn set_metadata(&self, terminal_id: &str, values: Vec<(String, Option<String>)>) -> Result<()> {
        match self.request(|request| ClientMessage::SetMetadata {
            request,
            terminal_id: terminal_id.to_string(),
            values,
        })? {
            Reply::Done => Ok(()),
            Reply::NotFound => anyhow::bail!("no terminal {terminal_id}"),
            Reply::Failed { message } => anyhow::bail!("{message}"),
            other => anyhow::bail!("unexpected reply to set_metadata: {other:?}"),
        }
    }

    /// Ask the server to hand its terminals to a new server started from
    /// `executable` and exit. This client reconnects to the new one.
    pub fn upgrade(&self, executable: &Path) -> Result<()> {
        *self.upgrade_failure.lock() = None;
        match self.request(|request| ClientMessage::Upgrade {
            request,
            executable: executable.to_string_lossy().into_owned(),
        })? {
            Reply::Upgrading => Ok(()),
            Reply::Failed { message } => anyhow::bail!("{message}"),
            other => anyhow::bail!("unexpected reply to upgrade: {other:?}"),
        }
    }

    /// Why the server's last upgrade failed, once it reported so (the old
    /// server then keeps every terminal).
    pub fn take_upgrade_failure(&self) -> Option<String> {
        self.upgrade_failure.lock().take()
    }

    /// Kill every terminal and stop the server.
    pub fn stop_server(&self) -> Result<()> {
        match self.request(|request| ClientMessage::Stop { request })? {
            Reply::Stopping => Ok(()),
            other => anyhow::bail!("unexpected reply to stop: {other:?}"),
        }
    }

    pub fn send_input(&self, terminal_id: &str, bytes: &[u8]) {
        match encode_data(terminal_id, bytes) {
            Ok(frames) => {
                if let Err(e) = self.send(&frames) {
                    log::warn!("server client: input for {terminal_id} lost: {e:#}");
                }
            }
            Err(e) => log::warn!("server client: cannot encode input: {e}"),
        }
    }

    pub fn resize(&self, terminal_id: &str, size: TermSize) {
        let _ = self.send_message(&ClientMessage::Resize {
            terminal_id: terminal_id.to_string(),
            size,
        });
    }

    pub fn kill(&self, terminal_id: &str) {
        self.attached.lock().remove(terminal_id);
        let _ = self.send_message(&ClientMessage::Kill {
            terminal_id: terminal_id.to_string(),
        });
    }

    pub fn detach(&self, terminal_id: &str) {
        self.attached.lock().remove(terminal_id);
        self.viewing.lock().remove(terminal_id);
        let _ = self.send_message(&ClientMessage::Detach {
            terminal_id: terminal_id.to_string(),
        });
    }

    pub fn forget(&self, terminal_id: &str) {
        self.attached.lock().remove(terminal_id);
        let _ = self.send_message(&ClientMessage::Forget {
            terminal_id: terminal_id.to_string(),
        });
    }
}

/// `a` is a newer dotted version than `b` (numeric parts; anything after
/// a `-` or `+` is ignored). Unparsable versions are never newer.
pub fn is_newer(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Option<Vec<u64>> {
        v.split(['-', '+'])
            .next()?
            .split('.')
            .map(|p| p.parse().ok())
            .collect()
    }
    match (parts(a), parts(b)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Where the local server is reached and how to start it.
#[derive(Debug, Clone)]
pub struct LocalServer {
    pub socket: PathBuf,
    /// The notmux executable; started as `<exe> server run --socket <socket>`.
    pub executable: PathBuf,
    /// This build's version, sent in the hello and compared with the server's.
    pub version: String,
}

impl LocalServer {
    /// Connect to the running server, or start one and connect.
    ///
    /// A server of another version is brought to this version without
    /// stopping anything: an idle one is replaced, one with running
    /// terminals is upgraded in place (it hands its terminals to a server
    /// started from this executable) when this build is newer. Only an
    /// older client leaves a newer server alone; the flag reports that.
    pub fn connect_or_start(
        &self,
        client_name: &str,
        on_event: impl Fn(ClientEvent) + Send + Sync + Clone + 'static,
    ) -> Result<(Arc<ServerClient>, bool)> {
        let client = match self.connect(client_name, Box::new(on_event.clone())) {
            Ok(client) => client,
            // A server of an older protocol refuses this client: it hands
            // its terminals over instead of being stopped.
            Err(_)
                if self.upgrade_older_server().unwrap_or_else(|e| {
                    log::warn!("handing an older notmux server over failed: {e:#}");
                    false
                }) =>
            {
                let deadline = Instant::now() + UPGRADE_TIMEOUT;
                loop {
                    match self.connect(client_name, Box::new(on_event.clone())) {
                        Ok(client) => break client,
                        Err(e) if Instant::now() >= deadline => {
                            return Err(e.context("the upgraded notmux server did not come up"));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            }
            Err(_) => {
                self.start()?;
                self.connect_with_retry(client_name, Box::new(on_event.clone()))?
            }
        };
        let server_version = client.identity().version;
        if server_version == self.version {
            return Ok((client, false));
        }
        let terminals = client.list().unwrap_or_default();
        if terminals.iter().all(|t| t.exited) {
            log::info!("replacing idle notmux server {server_version} with {}", self.version);
            client.stop_server()?;
            self.wait_until_gone()?;
            self.start()?;
            let client = self.connect_with_retry(client_name, Box::new(on_event))?;
            let mismatch = client.identity().version != self.version;
            return Ok((client, mismatch));
        }
        if !is_newer(&self.version, &server_version) {
            log::warn!(
                "notmux server {server_version} is newer than this {} client; leaving it alone",
                self.version
            );
            return Ok((client, true));
        }
        log::info!(
            "upgrading notmux server {server_version} to {} without stopping its terminals",
            self.version
        );
        if let Err(e) = client.upgrade(&self.executable) {
            log::warn!("upgrade refused: {e:#}");
            return Ok((client, true));
        }
        // The client reconnects to the new server by itself.
        let deadline = Instant::now() + UPGRADE_TIMEOUT;
        while Instant::now() < deadline {
            if client.is_connected() && client.identity().version == self.version {
                return Ok((client, false));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        log::warn!("the upgraded server did not answer in time");
        Ok((client.clone(), client.identity().version != self.version))
    }

    fn open(socket: &Path) -> Result<Streams> {
        let stream = transport::connect(socket)
            .with_context(|| format!("connect to {}", socket.display()))?;
        stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        let reader = stream.try_clone()?;
        Ok((
            Box::new(HandshakeReader {
                stream: reader,
                cleared: false,
            }),
            Box::new(stream),
        ))
    }

    /// A running server that speaks an older protocol refuses this client.
    /// The handoff of terminals is the same in every protocol, so ask it —
    /// in its own protocol — to hand them to this executable: nothing stops.
    /// `Ok(false)`: no older server answered.
    pub fn upgrade_older_server(&self) -> Result<bool> {
        let hello = |protocol: u32| {
            encode_control(&ClientMessage::Hello {
                protocol,
                version: self.version.clone(),
                client: "notmux-upgrade".into(),
            })
        };
        let older = {
            // No server at all: nothing to hand over.
            let Ok((mut reader, mut writer)) = Self::open(&self.socket) else {
                return Ok(false);
            };
            write_frames(&mut writer, &[hello(PROTOCOL_VERSION)?])?;
            match read_frame(&mut reader)? {
                Some(Frame::Control(payload)) => match decode_control::<ServerMessage>(&payload)? {
                    ServerMessage::Refused { protocol, .. } if protocol < PROTOCOL_VERSION => protocol,
                    _ => return Ok(false),
                },
                _ => return Ok(false),
            }
        };
        log::info!("notmux server speaks protocol {older}; asking it to hand its terminals to {}", self.executable.display());
        let (mut reader, mut writer) = Self::open(&self.socket)?;
        write_frames(&mut writer, &[hello(older)?])?;
        match read_frame(&mut reader)? {
            Some(Frame::Control(payload)) if matches!(decode_control::<ServerMessage>(&payload)?, ServerMessage::Welcome { .. }) => {}
            _ => anyhow::bail!("the older notmux server did not accept its own protocol"),
        }
        let upgrade = encode_control(&ClientMessage::Upgrade {
            request: 1,
            executable: self.executable.to_string_lossy().into_owned(),
        })?;
        write_frames(&mut writer, &[upgrade])?;
        let deadline = Instant::now() + UPGRADE_TIMEOUT;
        while Instant::now() < deadline {
            match read_frame(&mut reader) {
                Ok(Some(Frame::Control(payload))) => {
                    if let Ok(ServerMessage::Reply { request: 1, reply }) = decode_control::<ServerMessage>(&payload) {
                        return match reply {
                            Reply::Upgrading => Ok(true),
                            Reply::Failed { message } => anyhow::bail!("the older notmux server refused the upgrade: {message}"),
                            other => anyhow::bail!("unexpected answer to the upgrade: {other:?}"),
                        };
                    }
                }
                Ok(Some(Frame::Data { .. } | Frame::Surface(_))) => {}
                Ok(None) => anyhow::bail!("the older notmux server closed the connection"),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("the older notmux server did not answer the upgrade")
    }

    /// Connect to a running server; never starts one. The connection
    /// reconnects by itself (e.g. across a server upgrade).
    pub fn connect(&self, client_name: &str, on_event: EventHandler) -> Result<Arc<ServerClient>> {
        let (reader, writer) = Self::open(&self.socket)?;
        let socket = self.socket.clone();
        ServerClient::handshake(
            reader,
            writer,
            client_name,
            &self.version,
            on_event,
            Some(Box::new(move || Self::open(&socket))),
        )
    }

    fn connect_with_retry(
        &self,
        client_name: &str,
        on_event: EventHandler,
    ) -> Result<Arc<ServerClient>> {
        let on_event: Arc<EventHandler> = Arc::new(on_event);
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            let handler = on_event.clone();
            match self.connect(client_name, Box::new(move |event| handler(event))) {
                Ok(client) => return Ok(client),
                Err(e) if Instant::now() >= deadline => {
                    return Err(e.context(format!(
                        "the notmux server did not come up; see {}",
                        self.log_path().display()
                    )));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// A plain connection (authenticated, no handshake), starting the
    /// server when none runs.
    pub fn connect_raw_or_start(&self) -> Result<Stream> {
        if let Ok(stream) = transport::connect(&self.socket) {
            return Ok(stream);
        }
        self.start()?;
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            match transport::connect(&self.socket) {
                Ok(stream) => return Ok(stream),
                Err(e) if Instant::now() >= deadline => {
                    return Err(anyhow::Error::new(e).context(format!(
                        "the notmux server did not come up; see {}",
                        self.log_path().display()
                    )));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    fn wait_until_gone(&self) -> Result<()> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        while self.socket.exists() {
            if Instant::now() >= deadline {
                anyhow::bail!("the old notmux server did not stop");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    pub fn log_path(&self) -> PathBuf {
        self.socket.with_extension("log")
    }

    /// Start the server detached from this process: own session, no
    /// controlling terminal, output to the log file.
    fn start(&self) -> Result<()> {
        if let Some(dir) = self.socket.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
            .with_context(|| format!("open {}", self.log_path().display()))?;
        let mut command = Command::new(&self.executable);
        command
            .arg("server")
            .arg("run")
            .arg("--socket")
            .arg(&self.socket)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .current_dir(home_dir());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid is async-signal-safe and only detaches the
            // child from our session; it touches no memory shared with the
            // parent.
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // No console window, own process group: closing the app's
            // console or pressing Ctrl+C there does not reach the server.
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("start {}", self.executable.display()))?;
        // Reap the server when it exits while we still run; it outlives us
        // otherwise and is then reparented to init.
        let _ = std::thread::Builder::new()
            .name("server-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(())
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Socket reader that drops the handshake timeout after the first frame, so
/// an idle but healthy connection is never cut by it.
struct HandshakeReader {
    stream: Stream,
    cleared: bool,
}

impl Read for HandshakeReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.stream.read(buf)?;
        if !self.cleared {
            self.cleared = true;
            // The welcome arrived (or is arriving); later reads may wait as
            // long as the connection lives. A server that refused us has
            // closed its end already, and macOS then rejects the option
            // (EINVAL): the frame read is still good, so that is ignored.
            let _ = self.stream.set_read_timeout(None);
        }
        Ok(n)
    }
}

/// `notmux server bridge`: connect stdin/stdout to the local server so a
/// remote client can reach it through `ssh host notmux server bridge`.
pub fn bridge_stdio(server: &LocalServer) -> Result<()> {
    // Make sure a server runs; the bridge itself only copies bytes, and the
    // handshake is the remote client's.
    let stream = server.connect_raw_or_start()?;
    let mut to_server = stream.try_clone()?;
    let mut from_server = stream;
    let upstream = std::thread::Builder::new()
        .name("bridge-up".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let _ = std::io::copy(&mut stdin, &mut to_server);
            to_server.shutdown_write();
        })?;
    // Not `io::copy`: stdout is line-buffered, and binary frames rarely end
    // in a newline, so every chunk is flushed explicitly.
    let mut stdout = std::io::stdout().lock();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = match from_server.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
            break;
        }
    }
    drop(upstream);
    Ok(())
}

/// The ssh process behind a remote connection; replaced on reconnect.
#[derive(Clone, Default)]
pub struct SshLink {
    child: Arc<Mutex<Option<Child>>>,
}

impl SshLink {
    /// End the connection (the remote terminals keep running).
    pub fn close(&self) {
        if let Some(mut child) = self.child.lock().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn open(&self, host: &str, remote_command: &str) -> Result<Streams> {
        let mut child = Command::new("ssh")
            .arg("-T")
            .arg("-o")
            .arg("BatchMode=yes")
            .arg("-o")
            .arg("ServerAliveInterval=15")
            .arg("--")
            .arg(host)
            .arg(format!("{remote_command} server bridge"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start ssh")?;
        let stdin = child.stdin.take().context("ssh stdin")?;
        let stdout = child.stdout.take().context("ssh stdout")?;
        if let Some(mut old) = self.child.lock().replace(child) {
            let _ = old.kill();
            let _ = old.wait();
        }
        Ok((Box::new(stdout), Box::new(stdin)))
    }
}

/// Reach a server on another machine through `ssh <host> notmux server bridge`.
/// Authentication and encryption are SSH's; no port is opened anywhere. A
/// dropped link is re-established, and attached terminals continue.
pub fn connect_over_ssh(
    host: &str,
    remote_command: &str,
    client_name: &str,
    version: &str,
    on_event: EventHandler,
) -> Result<(Arc<ServerClient>, SshLink)> {
    if host.starts_with('-') {
        anyhow::bail!("invalid ssh host {host:?}");
    }
    let link = SshLink::default();
    let (reader, writer) = link.open(host, remote_command)?;
    let reconnect_link = link.clone();
    let (host_owned, command_owned) = (host.to_string(), remote_command.to_string());
    let reconnect: Reconnector =
        Box::new(move || reconnect_link.open(&host_owned, &command_owned));
    match ServerClient::handshake(reader, writer, client_name, version, on_event, Some(reconnect)) {
        Ok(client) => Ok((client, link)),
        Err(e) => {
            link.close();
            Err(e.context(format!("connect to the notmux server on {host}")))
        }
    }
}

/// A command for a client on the server's machine: the client's own,
/// current environment, cleaned of variables that describe the client's
/// terminal (an outer tmux, NotMux, herdr, the terminal emulator).
/// Empty `argv` runs the login shell.
pub fn local_command(cwd: &Path, argv: Vec<String>) -> super::protocol::ExactCommand {
    let inherited: Vec<(String, String)> = std::env::vars().collect();
    let mut env = super::host::scrub_environment(&inherited);
    env.retain(|(key, _)| key != "TERM" && key != "COLORTERM");
    env.push(("TERM".into(), "xterm-256color".into()));
    env.push(("COLORTERM".into(), "truecolor".into()));
    super::protocol::ExactCommand {
        argv,
        env,
        cwd: Some(cwd.to_string_lossy().into_owned()),
    }
}

/// Longest socket path we use; `sun_path` holds 104 bytes on macOS.
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 100;

/// The server endpoint for a NotMux config directory. Windows: the TCP
/// endpoint file `server/notmux.port` (see `transport`).
#[cfg(not(unix))]
pub fn socket_in(config_dir: &Path) -> PathBuf {
    config_dir.join("server").join("notmux.port")
}

/// The socket path for a NotMux config directory: inside it, or — when that
/// path is too long for a Unix socket — in the temp directory under a name
/// derived from the config directory, so each config dir keeps its server.
#[cfg(unix)]
pub fn socket_in(config_dir: &Path) -> PathBuf {
    let preferred = config_dir.join("server").join("notmux.sock");
    if preferred.as_os_str().len() <= MAX_SOCKET_PATH {
        return preferred;
    }
    // FNV-1a: stable across runs and builds, unlike the std hasher.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in config_dir.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir()
        .join(format!("notmux-{uid}"))
        .join(format!("{hash:016x}.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn short_config_dirs_keep_the_socket_inside() {
        let path = socket_in(Path::new("/Users/u/.notmux"));
        assert_eq!(path, PathBuf::from("/Users/u/.notmux/server/notmux.sock"));
    }

    #[cfg(unix)]
    #[test]
    fn long_config_dirs_get_a_stable_short_socket() {
        let long = PathBuf::from("/").join("x".repeat(120));
        let a = socket_in(&long);
        let b = socket_in(&long);
        assert_eq!(a, b);
        assert!(a.as_os_str().len() <= 104);
        assert_ne!(a, socket_in(&PathBuf::from("/").join("y".repeat(120))));
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("0.2.10", "0.2.9"));
        assert!(is_newer("0.3.0", "0.2.99"));
        assert!(is_newer("1.0.0-beta", "0.9.0"));
        assert!(!is_newer("0.2.1", "0.2.1"));
        assert!(!is_newer("0.2.0", "0.2.1"));
        assert!(!is_newer("dev", "0.2.1"));
    }
}
