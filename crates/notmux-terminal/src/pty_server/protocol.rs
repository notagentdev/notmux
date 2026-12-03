//! Wire protocol between `notmux server` and its clients.
//!
//! A frame is a big-endian `u32` length (kind byte + payload), one kind byte
//! and the payload. Control frames carry one JSON message; data frames carry
//! terminal bytes as `[terminal id length: u8][terminal id][bytes]`, so PTY
//! output never goes through JSON; surface frames carry a terminal's cells
//! ([`SurfaceFrame`], bincode). The same framing runs over the local Unix
//! socket and over `ssh host notmux server bridge`.

use crate::surface::{Surface, SurfacePatch};
use portable_pty::CommandBuilder;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// Bumped on every incompatible change. A client and a server that disagree
/// refuse each other with a message instead of misreading frames.
pub const PROTOCOL_VERSION: u32 = 4;

/// Upper bound for one frame, checked before anything is allocated.
pub const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Data frames are cut into chunks of at most this many bytes.
const MAX_DATA_CHUNK: usize = 1024 * 1024;

const KIND_CONTROL: u8 = 0;
const KIND_DATA: u8 = 1;
const KIND_SURFACE: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for TermSize {
    fn default() -> Self {
        Self { cols: 80, rows: 24 }
    }
}

/// A fully prepared command: argv, working directory and the complete
/// environment. Built from a `CommandBuilder` on the client and rebuilt on
/// the server without merging anything of the server's own environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactCommand {
    /// Empty: the login shell named by `SHELL` in `env`.
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
}

impl ExactCommand {
    pub fn from_builder(command: &CommandBuilder) -> Self {
        Self {
            argv: command
                .get_argv()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
            env: command
                .iter_full_env_as_str()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            cwd: command.get_cwd().map(|c| c.to_string_lossy().into_owned()),
        }
    }

    pub fn into_builder(self) -> CommandBuilder {
        let mut command = if self.argv.is_empty() {
            CommandBuilder::new_default_prog()
        } else {
            CommandBuilder::from_argv(self.argv.into_iter().map(Into::into).collect())
        };
        command.env_clear();
        for (key, value) in self.env {
            command.env(key, value);
        }
        if let Some(cwd) = self.cwd {
            command.cwd(cwd);
        }
        command
    }
}

/// What the server runs in a new PTY.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpawnSpec {
    /// Run exactly this command. The client built argv, working directory
    /// and the complete environment, so a long-running server never hands
    /// its own (possibly stale) environment to new panes.
    Exact { command: ExactCommand },
    /// Build the command on the server from its own login environment, with
    /// client-scoped variables removed. Used by clients on another machine
    /// (over SSH), whose environment means nothing on this host.
    Shell {
        cwd: Option<String>,
        /// Empty: the user's login shell.
        argv: Vec<String>,
        env: Vec<(String, String)>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// First message on a TCP connection (Windows): the token from the
    /// endpoint file. Unix sockets check the peer's uid instead.
    Auth { token: String },
    Hello {
        protocol: u32,
        version: String,
        /// Free-form client name for `notmux server status`.
        client: String,
    },
    Spawn {
        request: u64,
        terminal_id: String,
        spec: SpawnSpec,
        /// Managed launches (agent orchestration) run an executable directly
        /// and report its exit code.
        managed: bool,
        size: TermSize,
        /// Show it as a viewer (`Subscribe`) instead of getting the raw
        /// output.
        #[serde(default)]
        view: bool,
    },
    /// Subscribe to a terminal: the reply is followed by the buffered output.
    /// `from_offset`: the client already has the output up to this byte
    /// offset (re-attach after a reconnect) and only needs the rest.
    Attach {
        request: u64,
        terminal_id: String,
        #[serde(default)]
        from_offset: Option<u64>,
    },
    /// Show a terminal: the reply is followed by its complete surface, then
    /// by patches whenever it changes. The server's emulator answers the
    /// program's queries; the client only shows the cells.
    Subscribe { request: u64, terminal_id: String },
    /// Act on a terminal (keys, paste, scrolling, selection, mouse); the
    /// server carries it out on its emulator.
    Op { terminal_id: String, op: TerminalOp },
    /// Ask about a terminal's content; answered with `Reply::Answer`.
    Query {
        request: u64,
        terminal_id: String,
        query: TerminalQuery,
    },
    /// The agent in a terminal reports its state through its hooks
    /// (`notmux agent-status`, `notmux notify`): `working`, `blocked`,
    /// `idle`, `done`. It counts over what the server reads off the screen
    /// until the agent's program leaves the terminal.
    SetAgentState { terminal_id: String, state: String },
    /// The pixel size of this client's cells: Kitty images sized in pixels
    /// take as many cells as they need at this size (the last client to
    /// report wins).
    CellSize { width: u32, height: u32 },
    /// Stop receiving a terminal's output; the terminal keeps running.
    Detach { terminal_id: String },
    /// The size of this client's area for the terminal. `active`: the user
    /// works in this client now (its input, its window in front), so its
    /// sizes win over those of the other clients (herdr's foreground
    /// client). Older servers ignore the field.
    Resize {
        terminal_id: String,
        size: TermSize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        active: bool,
    },
    Kill { terminal_id: String },
    /// Drop an exited or restorable terminal's record.
    Forget { terminal_id: String },
    List { request: u64 },
    /// The terminal's visible screen as text, as the server's own emulator
    /// sees it.
    Screen { request: u64, terminal_id: String },
    /// Store a client layout (opaque to the server) under a key; it is kept
    /// across server restarts and upgrades.
    SetLayout { key: String, value: String },
    GetLayout { request: u64, key: String },
    /// CPU, memory and disk usage of the server's machine (status bars).
    Resources { request: u64 },
    /// Set (`Some`) or clear (`None`) named metadata values of a terminal,
    /// for clients' displays (herdr's `report-metadata`).
    SetMetadata {
        request: u64,
        terminal_id: String,
        values: Vec<(String, Option<String>)>,
    },
    /// A request for the server's extension (agent orchestration), as JSON
    /// the extension understands; answered with `Reply::Extension`. It may
    /// take long (`wait`, `next`): other requests are served meanwhile.
    Extension { request: u64, body: String },
    /// Hand every terminal to a new server started from `executable`,
    /// without stopping them, and exit.
    Upgrade { request: u64, executable: String },
    /// Kill every terminal and stop the server.
    Stop { request: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Welcome {
        protocol: u32,
        version: String,
        pid: u32,
    },
    Refused {
        protocol: u32,
        version: String,
        reason: String,
    },
    Reply {
        request: u64,
        reply: Reply,
    },
    Exited {
        terminal_id: String,
        exit_code: Option<u32>,
    },
    Resized {
        terminal_id: String,
        size: TermSize,
    },
    /// Sent after the buffered output that follows an `Attached` reply.
    /// Data in between is history: an emulator must not answer queries in
    /// it, or the answers would reach the running program as input.
    ReplayEnd {
        terminal_id: String,
    },
    /// An upgrade (handoff) failed before the new server took over; this
    /// server keeps every terminal and goes on serving. Sent to all clients.
    UpgradeFailed {
        message: String,
    },
    /// Something the extension tells every client (a worker pane to show,
    /// a run's state), as JSON the extension defines.
    Event {
        body: String,
    },
    /// A Kitty image of a shown terminal, sent to its viewers once (and
    /// again when the program transmits it anew); the surface places it.
    Image {
        terminal_id: String,
        id: u32,
        image: crate::kitty_graphics::Image,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply {
    Spawned {
        info: TerminalInfo,
    },
    /// `replay_from`: byte offset of the first replayed byte; the client
    /// counts from there to know what it has.
    Attached {
        info: TerminalInfo,
        replay_from: u64,
    },
    /// Followed by the terminal's surface (running terminals only).
    Subscribed {
        info: TerminalInfo,
    },
    Answer {
        answer: QueryAnswer,
    },
    NotFound,
    Terminals {
        terminals: Vec<TerminalInfo>,
    },
    Screen {
        lines: Vec<String>,
    },
    Layout {
        value: Option<String>,
    },
    Resources {
        usage: crate::resources::ResourceUsage,
    },
    /// The extension's answer to `ClientMessage::Extension`.
    Extension {
        body: String,
    },
    Upgrading,
    Stopping,
    /// The request was carried out.
    Done,
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub terminal_id: String,
    pub pid: Option<u32>,
    pub managed: bool,
    pub exited: bool,
    pub exit_code: Option<u32>,
    pub size: TermSize,
    /// Clients currently receiving this terminal's output.
    pub clients: u32,
    /// argv[0] or the login shell, for listings.
    pub command: String,
    pub cwd: Option<String>,
    /// Command line of the program in the foreground (filled by `List`),
    /// read on the server's machine so it also works over SSH.
    #[serde(default)]
    pub foreground: Option<String>,
    /// Process group leader in the foreground (filled by `List`); equal to
    /// `pid` when the shell itself waits at its prompt.
    #[serde(default)]
    pub foreground_pid: Option<u32>,
    /// argv the terminal was started with (empty: login shell).
    #[serde(default)]
    pub argv: Vec<String>,
    /// Left over from before a server or machine restart: not running, but
    /// restorable — spawning with the same id continues its history.
    #[serde(default)]
    pub dormant: bool,
    /// Agent running in the terminal and its state, from the server's own
    /// reading of the screen (filled by `List`).
    #[serde(default)]
    pub agent_kind: Option<String>,
    #[serde(default)]
    pub agent_state: Option<String>,
    /// Byte offset at the end of the terminal's output so far.
    #[serde(default)]
    pub offset: u64,
    /// Metadata reported for the terminal (`SetMetadata`).
    #[serde(default)]
    pub metadata: std::collections::BTreeMap<String, String>,
}

/// Client layout key holding workspace metadata (`report-metadata
/// --workspace`): a JSON object of workspace name to key/value pairs.
pub const WORKSPACE_METADATA_KEY: &str = "tui-workspace-metadata";

/// Limits for terminal metadata.
pub const METADATA_MAX_KEYS: usize = 32;
pub const METADATA_MAX_VALUE: usize = 256;

/// Metadata keys: letters, digits, `_` and `-`, at most 64.
pub fn valid_metadata_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// How a selection grows from where it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectKind {
    Simple,
    /// Whole words (double click).
    Word,
    /// Whole lines (triple click).
    Line,
}

/// Which half of a cell a pointer is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellSide {
    Left,
    Right,
}

/// Something a client does to a terminal. Rows of selections are buffer
/// rows: 0 is the top of the screen, negative rows are history (the
/// surface's visual row minus its scroll offset). Mouse positions are
/// visual cells of the surface.
///
/// Keys are not among them: what a key sends depends on the client (the
/// app maps Cmd and Option keys on macOS, `notmux tui` gets keys its own
/// terminal already encoded), so a client encodes them for the modes in
/// the surface and sends the bytes as data.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TerminalOp {
    /// Pasted text, bracketed when the program asked for it.
    Paste { text: String },
    /// Clear the screen.
    Clear,
    /// Scroll the view: positive towards the history.
    Scroll { delta: i32 },
    /// Scroll to rows back from the bottom (0: follow the output).
    ScrollTo { offset: u32 },
    SelectStart {
        col: u16,
        row: i32,
        kind: SelectKind,
        side: CellSide,
    },
    SelectUpdate { col: u16, row: i32, side: CellSide },
    SelectEnd,
    SelectAll,
    SelectClear,
    /// Delete the selected text on the prompt line with arrow keys and
    /// backspaces.
    DeleteSelection,
    /// `button`: 0 left, 1 middle, 2 right; `modifiers`: 4 shift, 8 alt,
    /// 16 control.
    MouseButton {
        button: u8,
        pressed: bool,
        col: u16,
        row: u16,
        modifiers: u8,
    },
    MouseDrag {
        button: u8,
        col: u16,
        row: u16,
        modifiers: u8,
    },
    MouseMotion { col: u16, row: u16, modifiers: u8 },
    /// `button`: 64 up, 65 down.
    MouseScroll {
        button: u8,
        col: u16,
        row: u16,
        count: u16,
    },
    /// Move the shell's cursor to a clicked cell on its line.
    MoveCursorToClick { col: u16, row: i32 },
}

/// A question about a terminal's content.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "query", rename_all = "snake_case")]
pub enum TerminalQuery {
    SelectedText,
    /// Matches in history and screen as `(buffer row, column, length)`.
    Search {
        text: String,
        case_sensitive: bool,
        regex: bool,
    },
    /// URLs and file paths on the screen.
    Links,
    /// History and screen as text, one character per cell (keyboard copy
    /// mode).
    Buffer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum QueryAnswer {
    Text { text: Option<String> },
    Matches { matches: Vec<(i32, usize, usize)> },
    Links { links: Vec<crate::terminal::DetectedLink> },
    Buffer(crate::terminal::BufferText),
}

/// A terminal's surface for its subscribers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceFrame {
    pub terminal_id: String,
    /// Counts the terminal's surfaces; a patch applies to `revision - 1`.
    pub revision: u64,
    pub update: SurfaceUpdate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurfaceUpdate {
    Full(Surface),
    Patch(SurfacePatch),
}

#[derive(Debug)]
pub enum Frame {
    Control(Vec<u8>),
    Data { terminal_id: String, bytes: Vec<u8> },
    Surface(SurfaceFrame),
}

fn bincode_config() -> impl bincode::config::Config {
    bincode::config::standard().with_limit::<MAX_FRAME_LEN>()
}

/// Encode a surface frame.
pub fn encode_surface(frame: &SurfaceFrame) -> io::Result<Vec<u8>> {
    let payload = bincode::serde::encode_to_vec(frame, bincode_config()).map_err(io::Error::other)?;
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.extend_from_slice(&frame_header(KIND_SURFACE, payload.len())?);
    out.extend_from_slice(&payload);
    Ok(out)
}

fn frame_header(kind: u8, payload_len: usize) -> io::Result<[u8; 5]> {
    let len = payload_len + 1;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("frame of {len} bytes exceeds {MAX_FRAME_LEN}"),
        ));
    }
    let len = u32::try_from(len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    let b = len.to_be_bytes();
    Ok([b[0], b[1], b[2], b[3], kind])
}

/// Encode one JSON control frame.
pub fn encode_control<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(message).map_err(io::Error::other)?;
    let mut frame = Vec::with_capacity(payload.len() + 5);
    frame.extend_from_slice(&frame_header(KIND_CONTROL, payload.len())?);
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Encode terminal bytes as one or more data frames.
pub fn encode_data(terminal_id: &str, bytes: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    let id = terminal_id.as_bytes();
    let id_len = u8::try_from(id.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "terminal id too long"))?;
    let mut frames = Vec::new();
    for chunk in bytes.chunks(MAX_DATA_CHUNK) {
        let payload_len = 1 + id.len() + chunk.len();
        let mut frame = Vec::with_capacity(payload_len + 5);
        frame.extend_from_slice(&frame_header(KIND_DATA, payload_len)?);
        frame.push(id_len);
        frame.extend_from_slice(id);
        frame.extend_from_slice(chunk);
        frames.push(frame);
    }
    Ok(frames)
}

/// Write frames produced by the encoders.
pub fn write_frames(writer: &mut impl Write, frames: &[Vec<u8>]) -> io::Result<()> {
    for frame in frames {
        writer.write_all(frame)?;
    }
    writer.flush()
}

/// Read one frame. `Ok(None)` is a clean end of stream between frames.
pub fn read_frame(reader: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut header = [0u8; 5];
    let mut filled = 0;
    while filled < header.len() {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid frame length {len}"),
        ));
    }
    let mut payload = vec![0u8; len - 1];
    reader.read_exact(&mut payload)?;
    match header[4] {
        KIND_CONTROL => Ok(Some(Frame::Control(payload))),
        KIND_DATA => {
            let Some((&id_len, rest)) = payload.split_first() else {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "empty data frame"));
            };
            let id_len = id_len as usize;
            if rest.len() < id_len {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "short data frame"));
            }
            let terminal_id = std::str::from_utf8(&rest[..id_len])
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "terminal id not utf-8"))?
                .to_string();
            Ok(Some(Frame::Data {
                terminal_id,
                bytes: rest[id_len..].to_vec(),
            }))
        }
        KIND_SURFACE => {
            let (frame, _) = bincode::serde::decode_from_slice(&payload, bincode_config())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(Some(Frame::Surface(frame)))
        }
        kind => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown frame kind {kind}"),
        )),
    }
}

/// Parse a control frame's JSON.
pub fn decode_control<T: for<'de> Deserialize<'de>>(payload: &[u8]) -> io::Result<T> {
    serde_json::from_slice(payload).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(frames: &[Vec<u8>]) -> Vec<Frame> {
        let bytes: Vec<u8> = frames.concat();
        let mut cursor = io::Cursor::new(bytes);
        let mut out = Vec::new();
        while let Ok(Some(frame)) = read_frame(&mut cursor) {
            out.push(frame);
        }
        out
    }

    #[test]
    fn control_frame_roundtrips() -> io::Result<()> {
        let frame = encode_control(&ClientMessage::Kill {
            terminal_id: "t1".into(),
        })?;
        let frames = roundtrip(&[frame]);
        assert_eq!(frames.len(), 1);
        let Some(Frame::Control(payload)) = frames.first() else {
            return Err(io::Error::other("expected a control frame"));
        };
        let message: ClientMessage = decode_control(payload)?;
        assert!(matches!(message, ClientMessage::Kill { terminal_id } if terminal_id == "t1"));
        Ok(())
    }

    #[test]
    fn large_data_is_chunked_and_reassembles() -> io::Result<()> {
        let bytes: Vec<u8> = (0..(MAX_DATA_CHUNK * 2 + 17)).map(|i| (i % 251) as u8).collect();
        let frames = encode_data("term", &bytes)?;
        assert_eq!(frames.len(), 3);
        let mut joined = Vec::new();
        for frame in roundtrip(&frames) {
            let Frame::Data { terminal_id, bytes } = frame else {
                return Err(io::Error::other("expected a data frame"));
            };
            assert_eq!(terminal_id, "term");
            joined.extend(bytes);
        }
        assert_eq!(joined, bytes);
        Ok(())
    }

    #[test]
    fn surface_frames_roundtrip() -> io::Result<()> {
        let mut surface = Surface::blank(3, 2);
        if let Some(cell) = surface.cells.first_mut() {
            cell.text = "é".into();
            cell.fg = crate::surface::SurfaceColor::Rgb(1, 2, 3);
        }
        surface.title = Some("t".into());
        let frame = SurfaceFrame {
            terminal_id: "t1".into(),
            revision: 7,
            update: SurfaceUpdate::Full(surface),
        };
        let frames = roundtrip(&[encode_surface(&frame)?]);
        let Some(Frame::Surface(decoded)) = frames.into_iter().next() else {
            return Err(io::Error::other("expected a surface frame"));
        };
        assert_eq!(decoded, frame);
        Ok(())
    }

    #[test]
    fn ops_and_queries_are_json() -> io::Result<()> {
        let frame = encode_control(&ClientMessage::Op {
            terminal_id: "t".into(),
            op: TerminalOp::SelectStart {
                col: 1,
                row: -3,
                kind: SelectKind::Word,
                side: CellSide::Left,
            },
        })?;
        let frames = roundtrip(&[frame]);
        let Some(Frame::Control(payload)) = frames.first() else {
            return Err(io::Error::other("expected a control frame"));
        };
        let message: ClientMessage = decode_control(payload)?;
        assert!(matches!(
            message,
            ClientMessage::Op {
                op: TerminalOp::SelectStart { row: -3, kind: SelectKind::Word, .. },
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn oversized_length_is_rejected_before_allocation() {
        let mut header = ((MAX_FRAME_LEN + 1) as u32).to_be_bytes().to_vec();
        header.push(KIND_CONTROL);
        let result = read_frame(&mut io::Cursor::new(header));
        assert!(result.is_err());
    }

    #[test]
    fn truncated_header_is_an_error_but_clean_eof_is_not() {
        assert!(matches!(read_frame(&mut io::Cursor::new(Vec::new())), Ok(None)));
        assert!(read_frame(&mut io::Cursor::new(vec![0, 0])).is_err());
    }

    #[test]
    fn exact_spawn_spec_keeps_the_client_environment() -> io::Result<()> {
        let mut command = CommandBuilder::new("/bin/echo");
        command.arg("hi");
        command.env_clear();
        command.env("ONLY", "this");
        command.cwd("/tmp");
        let frame = encode_control(&ClientMessage::Spawn {
            request: 1,
            terminal_id: "t".into(),
            spec: SpawnSpec::Exact {
                command: ExactCommand::from_builder(&command),
            },
            managed: false,
            size: TermSize::default(),
            view: false,
        })?;
        let frames = roundtrip(&[frame]);
        let Some(Frame::Control(payload)) = frames.first() else {
            return Err(io::Error::other("expected a control frame"));
        };
        let ClientMessage::Spawn {
            spec: SpawnSpec::Exact { command },
            ..
        } = decode_control(payload)?
        else {
            return Err(io::Error::other("expected an exact spawn"));
        };
        let rebuilt = command.into_builder();
        let env: Vec<(&str, &str)> = rebuilt.iter_full_env_as_str().collect();
        assert_eq!(env, vec![("ONLY", "this")]);
        assert_eq!(rebuilt.get_argv().len(), 2);
        assert_eq!(rebuilt.get_cwd().map(|c| c.to_string_lossy().into_owned()), Some("/tmp".into()));
        Ok(())
    }
}
