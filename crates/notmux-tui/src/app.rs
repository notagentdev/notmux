//! The `notmux tui` client, modelled on herdr: workspaces of tabs of split
//! panes over the terminals of one or more machines; a sidebar with the
//! workspaces (Spaces) and every agent with its state; herdr's prefix keys
//! (`ctrl+b`), navigate, resize and copy modes, a goto picker, rename
//! dialogs and the mouse. The layout is saved on the (first) server and
//! comes back on the next attach; terminals left over from a server or
//! machine restart are started again where they were.

use crate::copy::CopyState;
use alacritty_terminal::grid::Dimensions as _;
use crate::git::GitWatcher;
use crate::keymap::{Action, Keymap};
use crate::layout::{Direction, Layout, Node, PaneRef, SplitHandle, neighbor, ratio_at};
use crate::textfield::{Edit, TextField};
use crate::theme::{AgentStatus, Palette};
use crate::{config, keys, ui};
use anyhow::Result;
use notmux_terminal::agent_sessions;
use notmux_terminal::pty_server::client::local_command;
use notmux_terminal::pty_server::{
    ClientEvent, ServerClient, SpawnSpec, SshLink, TermSize, TerminalInfo,
};
use notmux_terminal::terminal::{Terminal, TerminalSize, TerminalTransport};
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::DefaultTerminal;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

pub(crate) const MESSAGE_TTL: Duration = Duration::from_secs(4);
const LIST_INTERVAL: Duration = Duration::from_secs(1);
const LAYOUT_SAVE_DELAY: Duration = Duration::from_millis(500);
/// Key under which the layout is stored on the server.
const LAYOUT_KEY: &str = "tui";
/// Terminals placed in tabs automatically on a first start.
const AUTO_TABS: usize = 9;
/// Share of a split one resize step moves.
const RESIZE_STEP: f32 = 0.05;

/// Where a machine's server runs; decides how new terminals are built.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// This machine: new terminals get this client's own environment.
    Local,
    /// Over SSH: the remote server builds terminals from its environment.
    Remote,
}

pub struct Machine {
    pub name: String,
    pub client: Arc<ServerClient>,
    pub origin: Origin,
    pub link: Option<SshLink>,
}

/// Why the client stopped.
pub enum Exit {
    Detached,
    ConnectionLost,
}

/// Emulator replies (cursor reports, device attributes) go to the server.
/// Resizes are sent explicitly by the app, never by the emulator.
struct ServerTransport {
    client: Arc<ServerClient>,
}

impl TerminalTransport for ServerTransport {
    fn send_input(&self, terminal_id: &str, data: &[u8]) {
        self.client.send_input(terminal_id, data);
    }

    fn resize(&self, _terminal_id: &str, _cols: u16, _rows: u16) {}

    fn uses_mouse_backend(&self) -> bool {
        false
    }
}

pub(crate) struct Pane {
    pub(crate) term: Arc<Terminal>,
    /// The size this client last gave the PTY. Resizes by other clients do
    /// not change it, so two clients never fight over the size.
    pub(crate) sent_size: Option<TermSize>,
    pub(crate) size: TermSize,
    /// The connection to its machine is gone.
    pub(crate) lost: bool,
    /// When this client added it: listings asked for earlier do not know
    /// it yet and must not remove it.
    added: Instant,
    /// Kitty graphics shown in it.
    graphics: crate::kitty::PaneGraphics,
}

/// Something clickable drawn in the last frame.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Hit {
    Workspace(usize),
    Agent(PaneRef),
    Tab(usize),
    NewTab,
    GotoRow(usize),
    MenuItem(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Prompt {
    RenameWorkspace(usize),
    RenameTab(usize, usize),
    RenamePane(PaneRef),
    NewWorktree,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Confirm {
    ClosePane(PaneRef),
    CloseTab(usize, usize),
    CloseWorkspace(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuAction {
    /// Focus the pane (if any), then run the action.
    Run(Option<PaneRef>, Action),
    RunOnTab(usize, Action),
    RunOnWorkspace(usize, Action),
    Theme(&'static str),
}

pub(crate) struct Menu {
    pub(crate) title: String,
    pub(crate) items: Vec<(String, MenuAction)>,
    pub(crate) at: Position,
    pub(crate) cursor: usize,
}

#[derive(Default)]
pub(crate) struct Goto {
    pub(crate) query: TextField,
    pub(crate) searching: bool,
    /// Index into the selectable rows.
    pub(crate) cursor: usize,
    pub(crate) filter: Option<AgentStatus>,
}

pub(crate) enum Mode {
    Terminal,
    Prefix,
    /// Workspace navigation; `cursor` is the highlighted workspace.
    Navigate {
        cursor: usize,
    },
    Resize,
    Copy(Box<CopyState>),
    Help {
        filter: TextField,
        typing: bool,
        scroll: usize,
    },
    Goto(Goto),
    Prompt {
        purpose: Prompt,
        field: TextField,
    },
    Confirm(Confirm),
    Menu(Menu),
}

/// A terminal as the sidebar and the goto picker list it.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) pane: PaneRef,
    pub(crate) info: TerminalInfo,
    /// Workspace and tab, when it is in the layout.
    pub(crate) place: Option<(usize, usize)>,
    /// Agent state; `None` for plain terminals.
    pub(crate) status: Option<AgentStatus>,
}

/// One row of the goto picker.
pub(crate) enum GotoRow {
    Header(String),
    Entry(Entry),
}

/// What the last frame drew where.
#[derive(Default)]
pub(crate) struct View {
    /// Visible panes: outer frame and terminal content area.
    pub(crate) panes: Vec<(PaneRef, Rect, Rect)>,
    pub(crate) splits: Vec<SplitHandle>,
    pub(crate) hits: Vec<(Rect, Hit)>,
    pub(crate) panes_area: Rect,
    pub(crate) bordered: bool,
}

/// The program name of a command line: the basename of its first word,
/// skipping interpreters such as `node`.
pub(crate) fn program_name(command: &str) -> String {
    let mut words = command.split_whitespace();
    let first = words.next().unwrap_or("shell");
    let base = |w: &str| w.rsplit('/').next().unwrap_or(w).to_string();
    let name = base(first);
    let name = name.trim_start_matches('-').to_string();
    if matches!(name.as_str(), "node" | "python" | "python3" | "bun" | "deno")
        && let Some(script) = words.find(|w| !w.starts_with('-'))
    {
        return base(script);
    }
    name
}

/// Tell the programs in a local terminal which terminal they run in, as the
/// app does: the agent hooks record their conversation under this id
/// (`notmux agent-session`), which stays the same when the terminal is
/// restored, so a restored terminal can resume it.
fn with_identity(
    mut command: notmux_terminal::pty_server::protocol::ExactCommand,
    terminal_id: &str,
) -> notmux_terminal::pty_server::protocol::ExactCommand {
    for key in ["NOTMUX_TERMINAL_ID", "NOTMUX_SURFACE_ID", "NOTMUX_SLOT_ID"] {
        command.env.retain(|(k, _)| k != key);
        command.env.push((key.to_string(), terminal_id.to_string()));
    }
    command
}

/// What a terminal runs: its agent, else its foreground program.
pub(crate) fn label(info: &TerminalInfo) -> String {
    if let Some(kind) = &info.agent_kind {
        return notmux_terminal::agent_detect::display_name(kind);
    }
    match info.foreground.as_deref() {
        Some(command) => program_name(command),
        None => program_name(&info.command),
    }
}

pub(crate) fn dir_name(cwd: Option<&str>) -> String {
    cwd.map(|c| {
        Path::new(c)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| c.to_string())
    })
    .unwrap_or_default()
}

/// Does `entry` match a goto search (case-insensitive, any field)?
fn matches_query(entry: &Entry, haystack: &[String], query: &str) -> bool {
    let query = query.to_lowercase();
    query.is_empty()
        || haystack.iter().any(|h| h.to_lowercase().contains(&query))
        || entry
            .info
            .agent_kind
            .as_deref()
            .is_some_and(|k| k.to_lowercase().contains(&query))
}

pub struct App {
    pub(crate) machines: Vec<Machine>,
    /// Machines whose connection is gone.
    pub(crate) down: Vec<bool>,
    events: Receiver<(usize, ClientEvent)>,
    /// Listings, with the time each was asked for.
    lists: Receiver<(usize, Instant, Vec<TerminalInfo>)>,
    /// Every terminal of every machine, in each server's start order.
    pub(crate) known: Vec<Vec<TerminalInfo>>,
    pub(crate) panes: HashMap<PaneRef, Pane>,
    pub(crate) layout: Layout,
    layout_changed: Option<Instant>,
    pub(crate) sidebar: bool,
    pub(crate) mode: Mode,
    pub(crate) message: Option<(String, Instant)>,
    exit: Option<Exit>,
    /// Resume a recorded agent conversation in a restored local terminal
    /// (the app's `auto_resume_agent_sessions` setting).
    resume_agents: bool,
    pub(crate) keymap: Keymap,
    pub(crate) palette: Palette,
    pub(crate) config: config::Config,
    pub(crate) view: View,
    /// A split separator being dragged.
    drag: Option<SplitHandle>,
    /// The pane a mouse press went to (for drags and releases).
    mouse_target: Option<PaneRef>,
    /// A text selection being made with the mouse.
    selecting: Option<PaneRef>,
    /// The server's last agent state per terminal.
    raw_status: HashMap<PaneRef, AgentStatus>,
    /// Agents that finished while not visible: shown as done until seen.
    pub(crate) unseen: HashSet<PaneRef>,
    /// Panes that asked for attention, latest last.
    pub(crate) notifications: Vec<PaneRef>,
    last_pane: Option<PaneRef>,
    pub(crate) git: GitWatcher,
    /// The open popup terminal, if any.
    pub(crate) popup: Option<crate::popup::OpenPopup>,
    /// The whole screen, last frame.
    pub(crate) screen: Rect,
    /// The terminal this client itself runs in (when it runs inside a
    /// terminal of the local server): never shown, or it would mirror
    /// itself and shrink its own screen.
    own_terminal: Option<PaneRef>,
    /// The named session, `None` for the default one.
    pub(crate) session: Option<String>,
    /// Notifications waiting for `ui.toast.delay_seconds`.
    pending: Vec<PendingNotice>,
    /// The notification toast on screen (`delivery = "herdr"`).
    pub(crate) notice: Option<(String, Instant)>,
    /// Workspace metadata reported with `report-metadata --workspace`.
    pub(crate) workspace_metadata: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    metadata_fetched: Option<Instant>,
    input_source: crate::inputsource::Switcher,
    /// The outer terminal's cell size in pixels (for Kitty images).
    cell: (u32, u32),
    /// Kitty images placed in the outer terminal.
    outer_images: crate::kitty::Outer,
}

/// The outer terminal's cell size in pixels; a common default when it
/// does not say.
fn cell_size() -> (u32, u32) {
    match ratatui::crossterm::terminal::window_size() {
        Ok(size) if size.columns > 0 && size.rows > 0 && size.width > 0 && size.height > 0 => (
            u32::from(size.width) / u32::from(size.columns),
            u32::from(size.height) / u32::from(size.rows),
        ),
        _ => (8, 16),
    }
}

/// A notification waiting to pop up.
struct PendingNotice {
    pane: PaneRef,
    title: String,
    body: String,
    due: Instant,
}

/// The local terminal this process runs in: named by the environment, or
/// started for this process or its parent shell.
fn own_terminal(machines: &[Machine], known: &[Vec<TerminalInfo>]) -> Option<PaneRef> {
    let index = machines.iter().position(|m| m.origin == Origin::Local)?;
    let list = known.get(index)?;
    let by_env = std::env::var("NOTMUX_TERMINAL_ID").ok().filter(|s| !s.is_empty());
    let own = std::process::id();
    #[cfg(unix)]
    let parent = Some(std::os::unix::process::parent_id());
    #[cfg(not(unix))]
    let parent: Option<u32> = None;
    let info = list.iter().find(|t| {
        by_env.as_deref() == Some(t.terminal_id.as_str())
            || t.pid.is_some_and(|pid| pid == own || Some(pid) == parent)
    })?;
    Some(PaneRef {
        host: machines[index].name.clone(),
        id: info.terminal_id.clone(),
    })
}

impl App {
    pub fn new(
        machines: Vec<Machine>,
        events: Receiver<(usize, ClientEvent)>,
        initial_message: Option<String>,
        options: &crate::Options,
    ) -> Result<Self> {
        let resume_agents = options.resume_agents;
        let (list_tx, lists) = std::sync::mpsc::channel();
        for (index, machine) in machines.iter().enumerate() {
            let client = machine.client.clone();
            let tx = list_tx.clone();
            std::thread::Builder::new()
                .name(format!("tui-list-{index}"))
                .spawn(move || {
                    loop {
                        std::thread::sleep(LIST_INTERVAL);
                        if !client.is_connected() {
                            continue;
                        }
                        let asked = Instant::now();
                        if let Ok(list) = client.list()
                            && tx.send((index, asked, list)).is_err()
                        {
                            break;
                        }
                    }
                })?;
        }
        let known: Vec<Vec<TerminalInfo>> = machines
            .iter()
            .map(|m| m.client.list().unwrap_or_default())
            .collect();
        let down = vec![false; machines.len()];
        let (config, problems) = config::Config::load(&options.config_dir);
        let (keymap, key_problems) = config.keymap();
        let mut notes: Vec<String> = initial_message.into_iter().collect();
        notes.extend(problems);
        notes.extend(key_problems);
        let own_terminal = own_terminal(&machines, &known);
        let mut app = Self {
            machines,
            down,
            events,
            lists,
            known,
            panes: HashMap::new(),
            layout: Layout::default(),
            layout_changed: None,
            sidebar: !config.ui.sidebar_start_collapsed,
            mode: Mode::Terminal,
            message: (!notes.is_empty()).then(|| (notes.join(" · "), Instant::now())),
            exit: None,
            resume_agents,
            keymap,
            palette: config.palette(),
            config,
            view: View::default(),
            drag: None,
            mouse_target: None,
            selecting: None,
            raw_status: HashMap::new(),
            unseen: HashSet::new(),
            notifications: Vec::new(),
            last_pane: None,
            git: GitWatcher::start(),
            popup: None,
            screen: Rect::default(),
            own_terminal,
            session: options.session.clone(),
            pending: Vec::new(),
            notice: None,
            workspace_metadata: Default::default(),
            metadata_fetched: None,
            input_source: crate::inputsource::Switcher::default(),
            cell: cell_size(),
            outer_images: crate::kitty::Outer::default(),
        };
        app.restore_layout();
        app.seed_statuses();
        Ok(app)
    }

    pub fn mouse_capture(&self) -> bool {
        self.config.ui.mouse_capture
    }

    pub(crate) fn machine_index(&self, host: &str) -> Option<usize> {
        self.machines.iter().position(|m| m.name == host)
    }

    pub(crate) fn info(&self, pane: &PaneRef) -> Option<&TerminalInfo> {
        let index = self.machine_index(&pane.host)?;
        self.known.get(index)?.iter().find(|t| t.terminal_id == pane.id)
    }

    fn pane_ref(&self, index: usize, terminal_id: &str) -> Option<PaneRef> {
        Some(PaneRef {
            host: self.machines.get(index)?.name.clone(),
            id: terminal_id.to_string(),
        })
    }

    /// The name a pane shows: the user's, else what it runs.
    pub(crate) fn pane_label(&self, pane: &PaneRef) -> String {
        if let Some(name) = self.layout.pane_name(pane) {
            return name.to_string();
        }
        self.info(pane).map(label).unwrap_or_else(|| "terminal".into())
    }

    /// The label in a pane's top border: the user's name, else the agent
    /// (`ui.show_agent_labels_on_pane_borders`) or the foreground program.
    pub(crate) fn border_label(&self, pane: &PaneRef) -> String {
        if let Some(name) = self.layout.pane_name(pane) {
            return name.to_string();
        }
        let Some(info) = self.info(pane) else {
            return "terminal".into();
        };
        if self.config.ui.show_agent_labels_on_pane_borders && info.agent_kind.is_some() {
            return label(info);
        }
        match info.foreground.as_deref() {
            Some(command) => program_name(command),
            None => program_name(&info.command),
        }
    }

    /// The name a tab shows: the user's, else its focused pane's.
    pub(crate) fn tab_label(&self, workspace: usize, tab: usize) -> String {
        let Some(t) = self.layout.workspaces.get(workspace).and_then(|w| w.tabs.get(tab)) else {
            return String::new();
        };
        if t.named {
            return t.name.clone();
        }
        self.pane_label(&t.focus)
    }

    /// Bring back the saved layout, start terminals left over from a
    /// restart, and fall back to tabs for what runs (or a new shell).
    fn restore_layout(&mut self) {
        let saved = self
            .machines
            .first()
            .and_then(|m| m.client.layout(LAYOUT_KEY).ok().flatten())
            .and_then(|json| Layout::from_json(&json));
        if let Some(saved) = saved {
            self.layout = saved;
            let known: Vec<PaneRef> = self.all_known().into_iter().map(|(p, _)| p).collect();
            self.layout.retain(|p| known.contains(p));
            for pane in self.layout.all_panes() {
                if !self.open(&pane) {
                    self.layout.remove_pane(&pane);
                }
            }
        }
        if self.layout.workspaces.is_empty() {
            let candidates: Vec<PaneRef> = self
                .all_known()
                .into_iter()
                .filter(|(_, info)| !info.exited || info.dormant)
                .map(|(p, _)| p)
                .take(AUTO_TABS)
                .collect();
            for pane in candidates {
                if self.open(&pane) {
                    self.layout.add_tab(pane);
                }
            }
            if let Some(workspace) = self.layout.workspaces.first_mut() {
                workspace.active = 0;
            }
            self.layout.active = 0;
        }
        if self.layout.workspaces.is_empty() {
            self.new_workspace();
        }
        self.layout_changed = Some(Instant::now());
    }

    /// Every terminal of every machine, except the one this client runs in.
    pub(crate) fn all_known(&self) -> Vec<(PaneRef, TerminalInfo)> {
        self.known
            .iter()
            .enumerate()
            .flat_map(|(index, list)| {
                list.iter().filter_map(move |info| {
                    Some((self.pane_ref(index, &info.terminal_id)?, info.clone()))
                })
            })
            .filter(|(pane, _)| self.own_terminal.as_ref() != Some(pane))
            .collect()
    }

    /// Make sure the terminal is attached and emulated here; a restorable
    /// one is started again. `false` when that is not possible.
    fn open(&mut self, pane: &PaneRef) -> bool {
        if self.panes.contains_key(pane) {
            return true;
        }
        let Some(index) = self.machine_index(&pane.host) else {
            return false;
        };
        let client = self.machines[index].client.clone();
        let info = match self.info(pane).cloned() {
            Some(info) if info.dormant => match self.revive(index, &info) {
                Ok(info) => info,
                Err(e) => {
                    self.say(format!("restoring {} failed: {e:#}", label(&info)));
                    return false;
                }
            },
            _ => match client.attach(&pane.id) {
                Ok(Some(info)) if !info.exited => info,
                Ok(Some(info)) if info.dormant => match self.revive(index, &info) {
                    Ok(info) => info,
                    Err(_) => return false,
                },
                _ => return false,
            },
        };
        self.add_pane(pane.clone(), &client, &info, None);
        true
    }

    /// Start a restorable terminal again under its id, with a fresh
    /// environment: this client's (same machine) or the server's (SSH).
    fn revive(&mut self, index: usize, info: &TerminalInfo) -> Result<TerminalInfo> {
        let spec = match self.machines[index].origin {
            Origin::Local => {
                let cwd = info
                    .cwd
                    .as_deref()
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir())
                    .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                    .unwrap_or_else(|| PathBuf::from("/"));
                SpawnSpec::Exact {
                    command: with_identity(local_command(&cwd, info.argv.clone()), &info.terminal_id),
                }
            }
            Origin::Remote => SpawnSpec::Shell {
                cwd: info.cwd.clone(),
                argv: info.argv.clone(),
                env: Vec::new(),
            },
        };
        let client = self.machines[index].client.clone();
        let revived = client.spawn(&info.terminal_id, spec, false, info.size)?;
        // The agent hooks recorded this terminal's conversation under its id
        // (the agent-session store lives on this machine, so local only);
        // a live agent process or an intentional exit yields nothing.
        if self.resume_agents
            && self.machines[index].origin == Origin::Local
            && let Some(input) = agent_sessions::take_resume_input(&info.terminal_id)
        {
            client.send_input(&info.terminal_id, input.as_bytes());
        }
        Ok(revived)
    }

    fn add_pane(
        &mut self,
        pane: PaneRef,
        client: &Arc<ServerClient>,
        info: &TerminalInfo,
        sent_size: Option<TermSize>,
    ) {
        let size = TerminalSize {
            cols: info.size.cols.max(1),
            rows: info.size.rows.max(1),
            ..TerminalSize::default()
        };
        let term = Arc::new(Terminal::new(
            info.terminal_id.clone(),
            size,
            Arc::new(ServerTransport {
                client: client.clone(),
            }),
            info.cwd.clone().unwrap_or_default(),
        ));
        self.panes.insert(
            pane,
            Pane {
                term,
                sent_size,
                size: info.size,
                lost: false,
                added: Instant::now(),
                graphics: crate::kitty::PaneGraphics::default(),
            },
        );
    }

    pub(crate) fn say(&mut self, message: impl Into<String>) {
        self.message = Some((message.into(), Instant::now()));
    }

    fn layout_changed(&mut self) {
        self.layout_changed = Some(Instant::now());
    }

    pub(crate) fn focused(&self) -> Option<PaneRef> {
        self.layout.focused().cloned()
    }

    pub(crate) fn focused_pane(&self) -> Option<(&PaneRef, &Pane)> {
        let focus = self.layout.focused()?;
        self.panes.get_key_value(focus)
    }

    fn client_of(&self, pane: &PaneRef) -> Option<Arc<ServerClient>> {
        let index = self.machine_index(&pane.host)?;
        Some(self.machines[index].client.clone())
    }

    /// The machine new terminals go to: the focused terminal's.
    fn current_machine(&self) -> usize {
        self.focused()
            .and_then(|p| self.machine_index(&p.host))
            .unwrap_or(0)
    }

    /// Where a new terminal on machine `index` starts: the focused
    /// terminal's directory there, else the workspace's (local only).
    fn new_terminal_cwd(&self, index: usize) -> Option<String> {
        let machine = self.machines.get(index)?;
        let focused = self
            .focused()
            .filter(|p| p.host == machine.name)
            .and_then(|p| self.info(&p).and_then(|i| i.cwd.clone()));
        focused.or_else(|| {
            (machine.origin == Origin::Local)
                .then(|| self.layout.workspace().and_then(|w| w.cwd.clone()))
                .flatten()
        })
    }

    /// Start a new terminal on machine `index` in `cwd`.
    fn spawn_terminal(&mut self, index: usize, size: TermSize, cwd: Option<String>) -> Option<PaneRef> {
        let machine = self.machines.get(index)?;
        let terminal_id = uuid::Uuid::new_v4().to_string();
        let spec = match machine.origin {
            Origin::Local => {
                let dir = cwd
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir())
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| PathBuf::from("/"));
                SpawnSpec::Exact {
                    command: with_identity(local_command(&dir, Vec::new()), &terminal_id),
                }
            }
            Origin::Remote => SpawnSpec::Shell {
                cwd,
                argv: Vec::new(),
                env: Vec::new(),
            },
        };
        let client = machine.client.clone();
        match client.spawn(&terminal_id, spec, false, size) {
            Ok(info) => {
                let pane = self.pane_ref(index, &terminal_id)?;
                if let Some(list) = self.known.get_mut(index) {
                    list.push(info.clone());
                }
                self.add_pane(pane.clone(), &client, &info, Some(size));
                Some(pane)
            }
            Err(e) => {
                self.say(format!("new terminal failed: {e:#}"));
                None
            }
        }
    }

    /// The terminal size of a pane filling the pane area.
    fn full_size(&self) -> TermSize {
        let area = self.view.panes_area;
        if area.width > 0 && area.height > 0 {
            TermSize {
                cols: area.width,
                rows: area.height,
            }
        } else {
            TermSize::default()
        }
    }

    fn new_tab(&mut self) {
        let index = self.current_machine();
        let cwd = self.new_terminal_cwd(index);
        let size = self.full_size();
        if let Some(pane) = self.spawn_terminal(index, size, cwd) {
            self.remember_focus();
            self.layout.add_tab(pane);
            self.layout_changed();
        }
    }

    /// A new tab the user asked for: ask for its name
    /// (`ui.prompt_new_tab_name`; Esc keeps the default).
    fn new_tab_asked(&mut self) {
        let before = self.layout.workspace().map(|w| w.tabs.len());
        self.new_tab();
        if self.config.ui.prompt_new_tab_name && self.layout.workspace().map(|w| w.tabs.len()) != before {
            let w = self.layout.active;
            if let Some(ws) = self.layout.workspaces.get(w) {
                self.mode = Mode::Prompt {
                    purpose: Prompt::RenameTab(w, ws.active),
                    field: TextField::with_text(&ws.tabs[ws.active].name),
                };
            }
        }
    }

    /// A new workspace the user asked for (`ui.prompt_new_workspace_name`).
    fn new_workspace_asked(&mut self) {
        let before = self.layout.workspaces.len();
        self.new_workspace();
        if self.config.ui.prompt_new_workspace_name && self.layout.workspaces.len() != before {
            let w = self.layout.active;
            if let Some(ws) = self.layout.workspaces.get(w) {
                self.mode = Mode::Prompt {
                    purpose: Prompt::RenameWorkspace(w),
                    field: TextField::with_text(&ws.name),
                };
            }
        }
    }

    fn new_workspace(&mut self) {
        let index = self.current_machine();
        let cwd = self
            .new_terminal_cwd(index)
            .or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()));
        self.new_workspace_in(index, cwd);
    }

    fn new_workspace_in(&mut self, index: usize, cwd: Option<String>) {
        let size = self.full_size();
        if let Some(pane) = self.spawn_terminal(index, size, cwd.clone()) {
            self.remember_focus();
            let local = self.machines.get(index).is_some_and(|m| m.origin == Origin::Local);
            self.layout.add_workspace(cwd.filter(|_| local), pane);
            self.layout_changed();
        }
    }

    fn split(&mut self, vertical: bool) {
        let Some(focus) = self.focused() else {
            self.new_tab();
            return;
        };
        let current = self
            .view
            .panes
            .iter()
            .find(|(p, _, _)| *p == focus)
            .map(|(_, outer, _)| *outer)
            .unwrap_or(self.view.panes_area);
        // Bordered panes lose two cells per axis to their frame.
        let size = if vertical {
            TermSize {
                cols: (current.width / 2).saturating_sub(2).max(2),
                rows: current.height.saturating_sub(2).max(2),
            }
        } else {
            TermSize {
                cols: current.width.saturating_sub(2).max(2),
                rows: (current.height / 2).saturating_sub(2).max(2),
            }
        };
        let index = self.current_machine();
        let cwd = self.new_terminal_cwd(index);
        let Some(pane) = self.spawn_terminal(index, size, cwd) else {
            return;
        };
        self.remember_focus();
        if let Some(tab) = self.layout.active_tab_mut() {
            tab.root.split(&focus, pane.clone(), vertical);
            tab.focus = pane;
            tab.zoom = false;
        }
        self.layout_changed();
    }

    pub fn run(mut self, terminal: &mut DefaultTerminal) -> Result<Exit> {
        let mut dirty = true;
        let mut last_draw = Instant::now();
        loop {
            dirty |= self.drain_events();
            dirty |= self.drain_lists();
            dirty |= self.deliver_notices();
            if event::poll(Duration::from_millis(16))? {
                loop {
                    let event = event::read()?;
                    self.handle_event(event);
                    dirty = true;
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
            if let Some(exit) = self.exit.take() {
                self.save_layout();
                return Ok(exit);
            }
            if self
                .layout_changed
                .is_some_and(|at| at.elapsed() >= LAYOUT_SAVE_DELAY)
            {
                self.save_layout();
            }
            if dirty || last_draw.elapsed() >= Duration::from_millis(500) {
                terminal.draw(|frame| ui::draw(&mut self, frame))?;
                self.place_images();
                self.mark_visible_seen();
                dirty = false;
                last_draw = Instant::now();
            }
        }
    }

    fn save_layout(&mut self) {
        self.layout_changed = None;
        let Some(machine) = self.machines.first() else {
            return;
        };
        if let Ok(json) = serde_json::to_string(&self.layout) {
            machine.client.set_layout(LAYOUT_KEY, &json);
        }
    }

    fn drain_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok((index, event)) = self.events.try_recv() {
            changed = true;
            match event {
                ClientEvent::Data {
                    terminal_id,
                    bytes,
                    replay,
                } => {
                    let Some(pane_ref) = self.pane_ref(index, &terminal_id) else {
                        continue;
                    };
                    let local = self.machines[index].origin == Origin::Local;
                    let kitty = self.config.kitty_graphics;
                    let cell = self.cell;
                    if let Some(pane) = self.panes.get_mut(&pane_ref) {
                        let feed = |term: &Terminal, data: &[u8]| {
                            if replay {
                                term.process_replayed_output(data);
                            } else {
                                term.process_output(data);
                            }
                        };
                        if !kitty {
                            feed(&pane.term, &bytes);
                            continue;
                        }
                        for piece in pane.graphics.splitter.split(&bytes) {
                            match piece {
                                crate::kitty::Piece::Bytes(data) => feed(&pane.term, &data),
                                crate::kitty::Piece::Command(keys, payload) => {
                                    let cursor = pane.term.with_content(|t| {
                                        let grid = t.grid();
                                        let point = grid.cursor.point;
                                        (
                                            i64::try_from(grid.history_size()).unwrap_or(0) + i64::from(point.line.0),
                                            u16::try_from(point.column.0).unwrap_or(0),
                                        )
                                    });
                                    let effect = pane.graphics.apply(keys, payload, cursor, cell, local);
                                    if let Some((cols, rows)) = effect.advance {
                                        // Kitty moves the cursor past the image.
                                        let mut moves = "\n".repeat(usize::from(rows.saturating_sub(1)));
                                        moves.push_str(&format!("\x1b[{cols}C"));
                                        feed(&pane.term, moves.as_bytes());
                                    }
                                }
                            }
                        }
                    }
                }
                ClientEvent::Exited {
                    terminal_id,
                    exit_code,
                } => self.on_exit(index, &terminal_id, exit_code),
                ClientEvent::Resized { terminal_id, size } => {
                    let Some(pane) = self.pane_ref(index, &terminal_id) else {
                        continue;
                    };
                    if let Some(pane) = self.panes.get_mut(&pane) {
                        pane.term.resize_grid_only(size.cols, size.rows);
                        pane.size = size;
                    }
                }
                ClientEvent::Reconnected => {
                    if let Some(down) = self.down.get_mut(index) {
                        *down = false;
                    }
                    for pane in self.panes.iter_mut().filter(|(p, _)| self.machines[index].name == p.host) {
                        pane.1.lost = false;
                    }
                    let name = self.machines[index].name.clone();
                    self.say(format!("reconnected to {name}"));
                }
                ClientEvent::Disconnected => {
                    if let Some(down) = self.down.get_mut(index) {
                        *down = true;
                    }
                    let name = self.machines[index].name.clone();
                    self.say(format!("connection to {name} lost; its terminals keep running there"));
                    if self.down.iter().all(|d| *d) {
                        self.exit = Some(Exit::ConnectionLost);
                    }
                }
            }
        }
        changed
    }

    fn on_exit(&mut self, index: usize, terminal_id: &str, exit_code: Option<u32>) {
        let Some(pane) = self.pane_ref(index, terminal_id) else {
            return;
        };
        if self.popup.as_ref().is_some_and(|p| p.pane == pane) {
            self.popup = None;
            self.panes.remove(&pane);
            self.machines[index].client.forget(terminal_id);
            if let Some(list) = self.known.get_mut(index) {
                list.retain(|t| t.terminal_id != terminal_id);
            }
            return;
        }
        if !self.machines[index].client.is_connected() {
            // The connection is gone, not the program.
            if let Some(p) = self.panes.get_mut(&pane) {
                p.lost = true;
            }
            return;
        }
        let name = self.pane_label(&pane);
        self.panes.remove(&pane);
        self.machines[index].client.forget(terminal_id);
        if let Some(list) = self.known.get_mut(index) {
            list.retain(|t| t.terminal_id != terminal_id);
        }
        if self.layout.locate(&pane).is_some() {
            self.layout.remove_pane(&pane);
            self.layout_changed();
            match exit_code {
                Some(code) if code != 0 => self.say(format!("{name} exited with {code}")),
                _ => self.say(format!("{name} exited")),
            }
        }
    }

    /// Merge the periodic listings: agent states, programs, directories;
    /// terminals killed elsewhere leave the layout.
    fn drain_lists(&mut self) -> bool {
        let mut changed = false;
        while let Ok((index, asked, mut list)) = self.lists.try_recv() {
            changed = true;
            // Terminals started after the listing was asked for are not in
            // it yet: keep them.
            let newer: Vec<String> = self
                .panes
                .iter()
                .filter(|(p, pane)| pane.added >= asked && self.machine_index(&p.host) == Some(index))
                .map(|(p, _)| p.id.clone())
                .collect();
            if let Some(old) = self.known.get(index) {
                for info in old {
                    if newer.contains(&info.terminal_id) && !list.iter().any(|t| t.terminal_id == info.terminal_id) {
                        list.push(info.clone());
                    }
                }
            }
            let gone: Vec<PaneRef> = self
                .panes
                .iter()
                .filter(|(p, pane)| pane.added < asked && self.machine_index(&p.host) == Some(index))
                .filter(|(p, _)| !list.iter().any(|t| t.terminal_id == p.id && !t.exited))
                .map(|(p, _)| p.clone())
                .collect();
            if let Some(slot) = self.known.get_mut(index) {
                *slot = list;
            }
            for pane in gone {
                self.panes.remove(&pane);
                self.layout.remove_pane(&pane);
                self.layout_changed();
            }
            self.track_statuses();
        }
        if changed {
            self.watch_git();
            self.fetch_workspace_metadata();
        }
        if self.layout.workspaces.is_empty() && self.exit.is_none() && !self.machines.is_empty() {
            self.new_workspace();
        }
        changed
    }

    /// Workspace metadata from the first server, at most every two seconds.
    fn fetch_workspace_metadata(&mut self) {
        if self.metadata_fetched.is_some_and(|at| at.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.metadata_fetched = Some(Instant::now());
        let Some(machine) = self.machines.first() else {
            return;
        };
        if let Ok(value) = machine
            .client
            .layout(notmux_terminal::pty_server::protocol::WORKSPACE_METADATA_KEY)
        {
            self.workspace_metadata = value
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default();
        }
    }

    /// Record the first states without notifying.
    fn seed_statuses(&mut self) {
        for (pane, info) in self.all_known() {
            if info.agent_kind.is_some() {
                let raw = info
                    .agent_state
                    .as_deref()
                    .map(AgentStatus::from_state)
                    .unwrap_or(AgentStatus::Unknown);
                self.raw_status.insert(pane, raw);
            }
        }
        self.watch_git();
    }

    /// Done-until-seen and notifications from state changes.
    fn track_statuses(&mut self) {
        for (pane, info) in self.all_known() {
            if info.agent_kind.is_none() {
                self.raw_status.remove(&pane);
                continue;
            }
            let raw = info
                .agent_state
                .as_deref()
                .map(AgentStatus::from_state)
                .unwrap_or(AgentStatus::Unknown);
            let previous = self.raw_status.insert(pane.clone(), raw);
            let visible = self.is_visible(&pane);
            let finished = matches!(raw, AgentStatus::Idle | AgentStatus::Done);
            match previous {
                Some(AgentStatus::Working | AgentStatus::Blocked) if finished && !visible => {
                    self.unseen.insert(pane.clone());
                    self.notify(&pane, &info, crate::sound::Sound::Done);
                }
                Some(before) if raw == AgentStatus::Blocked && before != AgentStatus::Blocked && !visible => {
                    self.notify(&pane, &info, crate::sound::Sound::Request);
                }
                _ => {}
            }
        }
    }

    /// An agent finished or needs input while not visible: remember it for
    /// the notification key, play the sound now, pop up after the delay.
    fn notify(&mut self, pane: &PaneRef, info: &TerminalInfo, kind: crate::sound::Sound) {
        self.notifications.retain(|p| p != pane);
        self.notifications.push(pane.clone());
        let agent = info.agent_kind.clone().unwrap_or_default();
        if self.config.ui.sound.plays_for(&agent) {
            crate::sound::play(&self.config.ui.sound, kind);
        }
        if self.config.ui.bell {
            use std::io::Write;
            let mut out = std::io::stdout();
            let _ = out.write_all(b"\x07");
            let _ = out.flush();
        }
        let place = self
            .layout
            .locate(pane)
            .map(|(w, t)| format!("{} · {}", self.layout.workspaces[w].name, self.tab_label(w, t)))
            .unwrap_or_else(|| "not open".into());
        let what = match kind {
            crate::sound::Sound::Done => "is done",
            crate::sound::Sound::Request => "needs input",
        };
        self.pending.retain(|p| &p.pane != pane);
        self.pending.push(PendingNotice {
            pane: pane.clone(),
            title: format!("{} {what}", label(info)),
            body: place,
            due: Instant::now() + Duration::from_secs(self.config.ui.toast.delay_seconds),
        });
    }

    /// Pop up notifications whose delay passed and whose pane is still not
    /// visible (herdr suppresses popups for the active tab).
    fn deliver_notices(&mut self) -> bool {
        let now = Instant::now();
        let (due, waiting): (Vec<PendingNotice>, Vec<PendingNotice>) =
            std::mem::take(&mut self.pending).into_iter().partition(|p| p.due <= now);
        self.pending = waiting;
        let mut shown = false;
        for notice in due {
            if self.is_visible(&notice.pane) {
                continue;
            }
            match self.config.ui.toast.delivery {
                config::Delivery::Herdr => {
                    let key = self
                        .keymap
                        .keys_for(Action::OpenNotificationTarget)
                        .into_iter()
                        .next()
                        .unwrap_or_default()
                        .replace("prefix+", &format!("{} ", self.keymap.prefix_label()));
                    self.notice = Some((format!("{} · {} — {key}", notice.title, notice.body), now));
                    shown = true;
                }
                config::Delivery::Terminal => crate::notify::to_terminal(&notice.title, &notice.body),
                config::Delivery::System => crate::notify::to_system(&notice.title, &notice.body),
                config::Delivery::Off => {}
            }
        }
        shown
    }

    /// Visible: in the active tab of the active workspace (and not hidden
    /// behind a zoomed pane).
    pub(crate) fn is_visible(&self, pane: &PaneRef) -> bool {
        self.layout
            .active_tab()
            .is_some_and(|t| t.root.contains(pane) && (!t.zoom || &t.focus == pane))
    }

    /// Place the Kitty images of the visible panes in the outer terminal
    /// (and remove those no longer visible).
    fn place_images(&mut self) {
        if !self.config.kitty_graphics {
            return;
        }
        let cell = self.cell;
        let mut want: Vec<(crate::kitty::Shown, Option<crate::kitty::Image>)> = Vec::new();
        // Dialogs cover panes completely enough: hide images under them.
        let covered = !matches!(self.mode, Mode::Terminal | Mode::Prefix | Mode::Copy(_) | Mode::Resize | Mode::Navigate { .. });
        if !covered && self.popup.is_none() {
            for (pane_ref, _, content) in self.view.panes.clone() {
                let Some(pane) = self.panes.get(&pane_ref) else {
                    continue;
                };
                if pane.graphics.placements.is_empty() {
                    continue;
                }
                let top = pane.term.with_content(|t| {
                    let grid = t.grid();
                    i64::try_from(grid.history_size()).unwrap_or(0) - i64::try_from(grid.display_offset()).unwrap_or(0)
                });
                let placements = pane.graphics.placements.clone();
                let images = pane.graphics.images.clone();
                for (index, x, y, cols, rows, skip) in crate::kitty::visible(&placements, top, content) {
                    let placement = &placements[index];
                    let image = self.outer_images.outer_id(&pane_ref.key(), placement.image);
                    want.push((
                        crate::kitty::Shown {
                            image,
                            placement: placement.id,
                            x,
                            y,
                            cols,
                            rows,
                            skip_rows: skip,
                        },
                        images.get(&placement.image).cloned(),
                    ));
                }
            }
        }
        let refs = want.iter().map(|(s, i)| (s.clone(), i.as_ref())).collect();
        let out = self.outer_images.update(refs, cell);
        if !out.is_empty() {
            use std::io::Write;
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(out.as_bytes());
            let _ = stdout.flush();
        }
    }

    fn mark_visible_seen(&mut self) {
        let visible: Vec<PaneRef> = self.view.panes.iter().map(|(p, _, _)| p.clone()).collect();
        for pane in visible {
            self.unseen.remove(&pane);
            self.notifications.retain(|p| *p != pane);
        }
    }

    /// The directories of local workspaces, for the git watcher.
    fn watch_git(&self) {
        let dirs: Vec<String> = (0..self.layout.workspaces.len())
            .filter_map(|w| self.workspace_dir(w))
            .collect();
        self.git.watch(dirs);
    }

    /// A workspace's directory on this machine: its focused local pane's,
    /// else the one it was created in.
    pub(crate) fn workspace_dir(&self, workspace: usize) -> Option<String> {
        let ws = self.layout.workspaces.get(workspace)?;
        let local = |p: &PaneRef| {
            self.machine_index(&p.host)
                .is_some_and(|i| self.machines[i].origin == Origin::Local)
        };
        ws.active_tab()
            .map(|t| &t.focus)
            .filter(|p| local(p))
            .and_then(|p| self.info(p).and_then(|i| i.cwd.clone()))
            .or_else(|| ws.cwd.clone())
    }

    /// The agent state the UI shows for a terminal; `None` without agent.
    pub(crate) fn status_of(&self, pane: &PaneRef, info: &TerminalInfo) -> Option<AgentStatus> {
        info.agent_kind.as_ref()?;
        let raw = info
            .agent_state
            .as_deref()
            .map(AgentStatus::from_state)
            .unwrap_or(AgentStatus::Unknown);
        Some(match raw {
            AgentStatus::Idle | AgentStatus::Done => {
                if self.unseen.contains(pane) {
                    AgentStatus::Done
                } else {
                    AgentStatus::Idle
                }
            }
            other => other,
        })
    }

    /// The most urgent agent state in a workspace.
    pub(crate) fn workspace_status(&self, workspace: usize) -> Option<AgentStatus> {
        let ws = self.layout.workspaces.get(workspace)?;
        ws.panes()
            .iter()
            .filter_map(|p| self.info(p).and_then(|i| self.status_of(p, i)))
            .max()
    }

    pub(crate) fn tab_status(&self, workspace: usize, tab: usize) -> Option<AgentStatus> {
        let t = self.layout.workspaces.get(workspace)?.tabs.get(tab)?;
        t.root
            .panes()
            .iter()
            .filter_map(|p| self.info(p).and_then(|i| self.status_of(p, i)))
            .max()
    }

    /// Every live or restorable terminal: those in the layout in layout
    /// order, then the others in server order.
    pub(crate) fn entries(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for (w, ws) in self.layout.workspaces.iter().enumerate() {
            for (t, tab) in ws.tabs.iter().enumerate() {
                for pane in tab.root.panes() {
                    if let Some(info) = self.info(&pane).cloned() {
                        seen.insert(pane.clone());
                        out.push(Entry {
                            status: self.status_of(&pane, &info),
                            pane,
                            info,
                            place: Some((w, t)),
                        });
                    }
                }
            }
        }
        let popup = self.popup.as_ref().map(|p| p.pane.clone());
        for (pane, info) in self.all_known() {
            if seen.contains(&pane) || (info.exited && !info.dormant) || popup.as_ref() == Some(&pane) {
                continue;
            }
            out.push(Entry {
                status: self.status_of(&pane, &info),
                pane,
                info,
                place: None,
            });
        }
        out
    }

    pub(crate) fn agent_entries(&self) -> Vec<Entry> {
        self.entries().into_iter().filter(|e| e.status.is_some()).collect()
    }

    /// The goto picker's rows, grouped by workspace.
    pub(crate) fn goto_rows(&self, goto: &Goto) -> Vec<GotoRow> {
        let mut rows = Vec::new();
        let mut current: Option<Option<usize>> = None;
        let query = if goto.query.is_empty() { String::new() } else { goto.query.text() };
        for entry in self.entries() {
            if let Some(filter) = goto.filter
                && entry.status != Some(filter)
            {
                continue;
            }
            let workspace = entry.place.map(|(w, _)| w);
            let ws_name = workspace
                .and_then(|w| self.layout.workspaces.get(w))
                .map(|w| w.name.clone())
                .unwrap_or_else(|| "not open".into());
            let tab = entry
                .place
                .map(|(w, t)| self.tab_label(w, t))
                .unwrap_or_default();
            let branch = workspace
                .and_then(|w| self.workspace_dir(w))
                .and_then(|d| self.git.get(&d))
                .map(|g| g.branch)
                .unwrap_or_default();
            let haystack = [
                self.pane_label(&entry.pane),
                label(&entry.info),
                tab,
                ws_name.clone(),
                branch,
                entry.info.cwd.clone().unwrap_or_default(),
                entry.pane.host.clone(),
            ];
            if !matches_query(&entry, &haystack, &query) {
                continue;
            }
            if current != Some(workspace) {
                current = Some(workspace);
                rows.push(GotoRow::Header(ws_name));
            }
            rows.push(GotoRow::Entry(entry));
        }
        rows
    }

    fn goto_entries(&self, goto: &Goto) -> Vec<Entry> {
        self.goto_rows(goto)
            .into_iter()
            .filter_map(|r| match r {
                GotoRow::Entry(e) => Some(e),
                GotoRow::Header(_) => None,
            })
            .collect()
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.handle_key(key),
            Event::Paste(text) => self.paste(&text),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            _ => {}
        }
        self.sync_input_source();
    }

    /// ASCII input while prefix keys and the modes they open read keys;
    /// the user's own input source for terminals and text fields.
    fn sync_input_source(&mut self) {
        let ascii = self.popup.is_none()
            && match &self.mode {
                Mode::Terminal | Mode::Prompt { .. } => false,
                Mode::Help { typing, .. } => !typing,
                Mode::Goto(goto) => !goto.searching,
                Mode::Copy(state) => state.search.is_none(),
                Mode::Prefix | Mode::Navigate { .. } | Mode::Resize | Mode::Confirm(_) | Mode::Menu(_) => true,
            };
        let enabled = self.config.experimental.switch_ascii_input_source_in_prefix;
        self.input_source.sync(enabled, ascii);
    }

    fn paste(&mut self, text: &str) {
        if let Some(popup) = &self.popup {
            if let Some(pane) = self.panes.get(&popup.pane) {
                pane.term.send_paste(text);
            }
            return;
        }
        match &mut self.mode {
            Mode::Prompt { field, .. } => field.insert_str(text),
            Mode::Goto(goto) if goto.searching => goto.query.insert_str(text),
            Mode::Help { filter, typing: true, .. } => filter.insert_str(text),
            Mode::Terminal | Mode::Prefix => {
                if let Some((_, pane)) = self.focused_pane() {
                    pane.term.send_paste(text);
                }
            }
            _ => {}
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        // A popup takes every key until its command exits.
        if let Some(popup) = self.popup.clone() {
            if let Some(pane) = self.panes.get(&popup.pane)
                && let Some(bytes) = keys::encode(&key, pane.term.is_app_cursor_mode())
                && let Some(client) = self.client_of(&popup.pane)
            {
                client.send_input(&popup.pane.id, &bytes);
            }
            return;
        }
        let mode = std::mem::replace(&mut self.mode, Mode::Terminal);
        self.mode = match mode {
            Mode::Terminal => {
                if self.keymap.is_prefix(&key) {
                    Mode::Prefix
                } else if let Some(action) = self.keymap.direct(&key) {
                    self.do_action(action);
                    return;
                } else {
                    self.send_key(&key);
                    Mode::Terminal
                }
            }
            Mode::Prefix => {
                if self.keymap.is_prefix(&key) {
                    // Prefix twice: the program gets the key itself.
                    self.send_key(&key);
                } else if let Some(action) = self.keymap.after_prefix(&key) {
                    self.do_action(action);
                    return;
                } else if key.code != KeyCode::Esc {
                    let help = self.keymap.keys_for(Action::Help).join(", ");
                    self.say(format!("unknown key after the prefix ({help} for help)"));
                }
                Mode::Terminal
            }
            Mode::Navigate { cursor } => return self.navigate_key(key, cursor),
            Mode::Resize => return self.resize_key(key),
            Mode::Copy(state) => return self.copy_key(key, state),
            Mode::Help {
                filter,
                typing,
                scroll,
            } => return self.help_key(key, filter, typing, scroll),
            Mode::Goto(goto) => return self.goto_key(key, goto),
            Mode::Prompt { purpose, field } => return self.prompt_key(key, purpose, field),
            Mode::Confirm(confirm) => {
                if matches!(key.code, KeyCode::Char('y' | 'Y') | KeyCode::Enter) {
                    self.confirmed(confirm);
                } else {
                    self.say("kept running");
                }
                Mode::Terminal
            }
            Mode::Menu(menu) => return self.menu_key(key, menu),
        };
    }

    fn send_key(&mut self, key: &KeyEvent) {
        let Some((pane_ref, pane)) = self.focused_pane() else {
            return;
        };
        if pane.lost {
            return;
        }
        let Some(index) = self.machine_index(&pane_ref.host) else {
            return;
        };
        if let Some(bytes) = keys::encode(key, pane.term.is_app_cursor_mode()) {
            pane.term.scroll_to_bottom();
            pane.term.clear_selection();
            self.machines[index].client.send_input(&pane_ref.id, &bytes);
        }
    }

    fn remember_focus(&mut self) {
        if let Some(focus) = self.focused() {
            self.last_pane = Some(focus);
        }
    }

    fn focus_pane(&mut self, pane: &PaneRef) {
        if self.focused().as_ref() == Some(pane) && self.layout.locate(pane).is_some() {
            return;
        }
        self.remember_focus();
        if self.layout.focus(pane) {
            self.layout_changed();
        }
    }

    /// Show a terminal: focus it where it is, or open it in a new tab of
    /// the active workspace.
    pub(crate) fn show(&mut self, pane: &PaneRef) {
        if self.layout.locate(pane).is_some() {
            self.focus_pane(pane);
            return;
        }
        if self.open(pane) {
            self.remember_focus();
            self.layout.add_tab(pane.clone());
            self.layout_changed();
        }
    }

    fn move_focus(&mut self, direction: Direction) {
        let Some(focus) = self.focused() else {
            return;
        };
        let placed: Vec<(PaneRef, Rect)> =
            self.view.panes.iter().map(|(p, outer, _)| (p.clone(), *outer)).collect();
        if let Some(next) = neighbor(&placed, &focus, direction) {
            self.focus_pane(&next);
        }
    }

    fn swap_pane(&mut self, direction: Direction) {
        let Some(focus) = self.focused() else {
            return;
        };
        let placed: Vec<(PaneRef, Rect)> =
            self.view.panes.iter().map(|(p, outer, _)| (p.clone(), *outer)).collect();
        let Some(other) = neighbor(&placed, &focus, direction) else {
            return;
        };
        if let Some(tab) = self.layout.active_tab_mut() {
            tab.root.swap(&focus, &other);
        }
        self.layout_changed();
    }

    fn resize_focused(&mut self, direction: Direction) {
        let Some(focus) = self.focused() else {
            return;
        };
        let delta = match direction {
            Direction::Left | Direction::Up => -RESIZE_STEP,
            Direction::Right | Direction::Down => RESIZE_STEP,
        };
        if let Some(tab) = self.layout.active_tab_mut() {
            tab.root.resize(&focus, direction.horizontal(), delta);
        }
        self.layout_changed();
    }

    fn switch_workspace(&mut self, index: usize) {
        if index < self.layout.workspaces.len() && index != self.layout.active {
            self.remember_focus();
            self.layout.active = index;
            self.layout_changed();
        }
    }

    fn switch_tab(&mut self, index: usize) {
        let changed = match self.layout.workspace_mut() {
            Some(ws) if index < ws.tabs.len() && ws.active != index => {
                ws.active = index;
                true
            }
            _ => false,
        };
        if changed {
            self.layout_changed();
        }
    }

    fn step_tab(&mut self, forward: bool) {
        let Some(ws) = self.layout.workspace() else {
            return;
        };
        let n = ws.tabs.len();
        if n == 0 {
            return;
        }
        let next = if forward { (ws.active + 1) % n } else { (ws.active + n - 1) % n };
        self.switch_tab(next);
    }

    fn move_tab(&mut self, forward: bool) {
        let Some(ws) = self.layout.workspace_mut() else {
            return;
        };
        let n = ws.tabs.len();
        let from = ws.active;
        let to = if forward { from + 1 } else { from.wrapping_sub(1) };
        if to < n {
            ws.tabs.swap(from, to);
            ws.active = to;
            self.layout_changed();
        }
    }

    fn step_agent(&mut self, forward: bool) {
        let agents = self.agent_entries();
        if agents.is_empty() {
            return;
        }
        let focus = self.focused();
        let pos = agents.iter().position(|e| Some(&e.pane) == focus.as_ref());
        let next = match (pos, forward) {
            (Some(p), true) => (p + 1) % agents.len(),
            (Some(p), false) => (p + agents.len() - 1) % agents.len(),
            (None, _) => 0,
        };
        let pane = agents[next].pane.clone();
        self.show(&pane);
    }

    fn kill(&mut self, pane: &PaneRef) {
        let Some(index) = self.machine_index(&pane.host) else {
            return;
        };
        self.machines[index].client.kill(&pane.id);
        self.panes.remove(pane);
        if let Some(list) = self.known.get_mut(index) {
            list.retain(|t| t.terminal_id != pane.id);
        }
        self.layout.remove_pane(pane);
        self.layout_changed();
    }

    /// Ask before closing (`ui.confirm_close`), or close at once.
    fn ask(&mut self, confirm: Confirm, question: String) {
        if self.config.ui.confirm_close {
            self.say(question);
            self.mode = Mode::Confirm(confirm);
        } else {
            self.confirmed(confirm);
        }
    }

    fn confirmed(&mut self, confirm: Confirm) {
        match confirm {
            Confirm::ClosePane(pane) => self.kill(&pane),
            Confirm::CloseTab(w, t) => {
                for pane in self.layout.close_tab(w, t) {
                    self.kill(&pane);
                }
            }
            Confirm::CloseWorkspace(w) => {
                for pane in self.layout.close_workspace(w) {
                    self.kill(&pane);
                }
            }
        }
        self.layout_changed();
    }

    pub(crate) fn do_action(&mut self, action: Action) {
        match action {
            Action::Help => {
                self.mode = Mode::Help {
                    filter: TextField::default(),
                    typing: false,
                    scroll: 0,
                }
            }
            Action::Settings => self.open_settings(),
            Action::NewWorkspace => self.new_workspace_asked(),
            Action::NewWorktree => {
                if self.worktree_repo().is_none() {
                    self.say("the focused terminal is not in a local git repository");
                    return;
                }
                self.mode = Mode::Prompt {
                    purpose: Prompt::NewWorktree,
                    field: TextField::default(),
                };
            }
            Action::RenameWorkspace => {
                let w = self.layout.active;
                if let Some(ws) = self.layout.workspaces.get(w) {
                    self.mode = Mode::Prompt {
                        purpose: Prompt::RenameWorkspace(w),
                        field: TextField::with_text(&ws.name),
                    };
                }
            }
            Action::CloseWorkspace => {
                let w = self.layout.active;
                if let Some(ws) = self.layout.workspaces.get(w) {
                    let n = ws.panes().len();
                    let question = format!("close workspace {} and kill its {n} terminal(s)? y to confirm", ws.name);
                    self.ask(Confirm::CloseWorkspace(w), question);
                }
            }
            Action::WorkspacePicker => {
                self.mode = Mode::Navigate {
                    cursor: self.layout.active,
                }
            }
            Action::Goto => {
                let mut goto = Goto::default();
                let focus = self.focused();
                if let Some(pos) = self
                    .goto_entries(&goto)
                    .iter()
                    .position(|e| Some(&e.pane) == focus.as_ref())
                {
                    goto.cursor = pos;
                }
                self.mode = Mode::Goto(goto);
            }
            Action::Detach => self.exit = Some(Exit::Detached),
            Action::ReloadConfig => self.reload_config(),
            Action::OpenNotificationTarget => match self.notifications.pop() {
                Some(pane) => self.show(&pane),
                None => self.say("no notification"),
            },
            Action::PreviousWorkspace | Action::NextWorkspace => {
                let n = self.layout.workspaces.len();
                if n > 0 {
                    let a = self.layout.active;
                    let next = if action == Action::NextWorkspace { (a + 1) % n } else { (a + n - 1) % n };
                    self.switch_workspace(next);
                }
            }
            Action::PreviousAgent => self.step_agent(false),
            Action::NextAgent => self.step_agent(true),
            Action::FocusAgent(n) => {
                if let Some(entry) = self.agent_entries().get(usize::from(n).saturating_sub(1)) {
                    let pane = entry.pane.clone();
                    self.show(&pane);
                }
            }
            Action::NewTab => self.new_tab_asked(),
            Action::RenameTab => {
                let w = self.layout.active;
                if let Some(ws) = self.layout.workspaces.get(w) {
                    let t = ws.active;
                    self.mode = Mode::Prompt {
                        purpose: Prompt::RenameTab(w, t),
                        field: TextField::with_text(&self.tab_label(w, t)),
                    };
                }
            }
            Action::PreviousTab => self.step_tab(false),
            Action::NextTab => self.step_tab(true),
            Action::MoveTabPrevious => self.move_tab(false),
            Action::MoveTabNext => self.move_tab(true),
            Action::SwitchTab(n) => self.switch_tab(usize::from(n).saturating_sub(1)),
            Action::SwitchWorkspace(n) => self.switch_workspace(usize::from(n).saturating_sub(1)),
            Action::CloseTab => {
                let w = self.layout.active;
                if let Some(ws) = self.layout.workspaces.get(w) {
                    let t = ws.active;
                    let n = ws.tabs.get(t).map(|t| t.root.panes().len()).unwrap_or(0);
                    let question = format!("close tab {} and kill its {n} terminal(s)? y to confirm", self.tab_label(w, t));
                    self.ask(Confirm::CloseTab(w, t), question);
                }
            }
            Action::RenamePane => {
                if let Some(focus) = self.focused() {
                    self.mode = Mode::Prompt {
                        field: TextField::with_text(&self.pane_label(&focus)),
                        purpose: Prompt::RenamePane(focus),
                    };
                }
            }
            Action::EditScrollback => self.edit_scrollback(),
            Action::ClearPane => {
                if let Some((pane_ref, pane)) = self.focused_pane() {
                    pane.term.clear();
                    if let Some(client) = self.client_of(pane_ref) {
                        // Ctrl+L: the program redraws a clean screen.
                        client.send_input(&pane_ref.id, b"\x0c");
                    }
                }
            }
            Action::CopyMode => {
                if let Some((pane_ref, pane)) = self.focused_pane() {
                    let state = CopyState::new(pane_ref.clone(), &pane.term);
                    self.mode = Mode::Copy(Box::new(state));
                }
            }
            Action::FocusPaneLeft => self.move_focus(Direction::Left),
            Action::FocusPaneDown => self.move_focus(Direction::Down),
            Action::FocusPaneUp => self.move_focus(Direction::Up),
            Action::FocusPaneRight => self.move_focus(Direction::Right),
            Action::SwapPaneLeft => self.swap_pane(Direction::Left),
            Action::SwapPaneDown => self.swap_pane(Direction::Down),
            Action::SwapPaneUp => self.swap_pane(Direction::Up),
            Action::SwapPaneRight => self.swap_pane(Direction::Right),
            Action::CyclePaneNext | Action::CyclePanePrevious => {
                if let Some(next) = self.layout.cycle_pane(action == Action::CyclePaneNext) {
                    self.focus_pane(&next);
                }
            }
            Action::LastPane => {
                if let Some(last) = self.last_pane.clone()
                    && self.layout.locate(&last).is_some()
                {
                    self.focus_pane(&last);
                }
            }
            Action::SplitVertical => self.split(true),
            Action::SplitHorizontal => self.split(false),
            Action::ClosePane => {
                if let Some(focus) = self.focused() {
                    let name = self.pane_label(&focus);
                    self.ask(Confirm::ClosePane(focus), format!("close {name} and kill it? y to confirm"));
                }
            }
            Action::Zoom => {
                if let Some(tab) = self.layout.active_tab_mut() {
                    tab.zoom = !tab.zoom;
                }
                self.layout_changed();
            }
            Action::ResizeMode => self.mode = Mode::Resize,
            Action::ResizePaneLeft => self.resize_focused(Direction::Left),
            Action::ResizePaneDown => self.resize_focused(Direction::Down),
            Action::ResizePaneUp => self.resize_focused(Direction::Up),
            Action::ResizePaneRight => self.resize_focused(Direction::Right),
            Action::ToggleSidebar => self.sidebar = !self.sidebar,
            Action::Command(index) => self.run_command(index),
        }
    }

    fn navigate_key(&mut self, key: KeyEvent, cursor: usize) {
        let n = self.layout.workspaces.len().max(1);
        let ctrl_bracket = key.code == KeyCode::Char('[') && key.modifiers.contains(KeyModifiers::CONTROL);
        self.mode = match key.code {
            KeyCode::Esc => Mode::Terminal,
            _ if ctrl_bracket => Mode::Terminal,
            KeyCode::Up => Mode::Navigate {
                cursor: (cursor + n - 1) % n,
            },
            KeyCode::Down => Mode::Navigate {
                cursor: (cursor + 1) % n,
            },
            KeyCode::Enter => {
                self.switch_workspace(cursor);
                Mode::Terminal
            }
            KeyCode::Char(c @ '1'..='9') => {
                self.switch_workspace(usize::from(c as u8 - b'1'));
                Mode::Terminal
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.move_focus(Direction::Left);
                Mode::Navigate { cursor }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.move_focus(Direction::Right);
                Mode::Navigate { cursor }
            }
            KeyCode::Char('j') => {
                self.move_focus(Direction::Down);
                Mode::Navigate { cursor }
            }
            KeyCode::Char('k') => {
                self.move_focus(Direction::Up);
                Mode::Navigate { cursor }
            }
            _ => Mode::Navigate { cursor },
        };
    }

    fn resize_key(&mut self, key: KeyEvent) {
        let direction = match key.code {
            KeyCode::Char('h') | KeyCode::Left => Some(Direction::Left),
            KeyCode::Char('j') | KeyCode::Down => Some(Direction::Down),
            KeyCode::Char('k') | KeyCode::Up => Some(Direction::Up),
            KeyCode::Char('l') | KeyCode::Right => Some(Direction::Right),
            _ => None,
        };
        self.mode = match (direction, key.code) {
            (Some(direction), _) => {
                self.resize_focused(direction);
                Mode::Resize
            }
            (None, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) => Mode::Terminal,
            _ => Mode::Resize,
        };
    }

    fn copy_key(&mut self, key: KeyEvent, mut state: Box<CopyState>) {
        let Some(pane) = self.panes.get(&state.pane) else {
            return;
        };
        let term = pane.term.clone();
        // The prefix keeps its meaning in copy mode.
        if self.keymap.is_prefix(&key) {
            term.clear_selection();
            self.mode = Mode::Prefix;
            return;
        }
        match state.handle(&key, &term) {
            crate::copy::Outcome::Stay => self.mode = Mode::Copy(state),
            crate::copy::Outcome::Exit => {
                term.clear_selection();
                term.scroll_to_bottom();
            }
            crate::copy::Outcome::Copy(text) => {
                term.clear_selection();
                term.scroll_to_bottom();
                self.copy_to_clipboard(&text);
            }
        }
    }

    pub(crate) fn copy_to_clipboard(&mut self, text: &str) {
        crate::clipboard::copy(text);
        let lines = text.lines().count().max(1);
        self.say(format!("copied {lines} line(s) to the clipboard"));
    }

    fn help_key(&mut self, key: KeyEvent, mut filter: TextField, typing: bool, scroll: usize) {
        if typing {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.mode = Mode::Help {
                        filter,
                        typing: false,
                        scroll: 0,
                    }
                }
                _ => {
                    filter.handle(&key);
                    self.mode = Mode::Help {
                        filter,
                        typing: true,
                        scroll: 0,
                    };
                }
            }
            return;
        }
        let scroll = match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => return,
            KeyCode::Char('/') => {
                self.mode = Mode::Help {
                    filter,
                    typing: true,
                    scroll: 0,
                };
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => scroll + 1,
            KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
            KeyCode::PageDown => scroll + 10,
            KeyCode::PageUp => scroll.saturating_sub(10),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                filter.clear();
                0
            }
            KeyCode::Backspace => {
                filter.handle(&key);
                0
            }
            _ => scroll,
        };
        self.mode = Mode::Help {
            filter,
            typing: false,
            scroll,
        };
    }

    fn goto_key(&mut self, key: KeyEvent, mut goto: Goto) {
        let entries = self.goto_entries(&goto);
        let n = entries.len();
        if goto.searching {
            match key.code {
                KeyCode::Esc => goto.searching = false,
                KeyCode::Enter => {
                    if let Some(entry) = entries.get(goto.cursor) {
                        let pane = entry.pane.clone();
                        self.show(&pane);
                        return;
                    }
                    goto.searching = false;
                }
                KeyCode::Up => goto.cursor = goto.cursor.saturating_sub(1),
                KeyCode::Down => goto.cursor = (goto.cursor + 1).min(n.saturating_sub(1)),
                _ => {
                    if goto.query.handle(&key) == Edit::Changed {
                        goto.cursor = 0;
                    }
                }
            }
            self.mode = Mode::Goto(goto);
            return;
        }
        let ctrl_bracket = key.code == KeyCode::Char('[') && key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return,
            _ if ctrl_bracket => return,
            KeyCode::Enter => {
                if let Some(entry) = entries.get(goto.cursor) {
                    let pane = entry.pane.clone();
                    self.show(&pane);
                }
                return;
            }
            KeyCode::Char('/') => goto.searching = true,
            KeyCode::Up | KeyCode::Char('k') => goto.cursor = goto.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                goto.cursor = (goto.cursor + 1).min(n.saturating_sub(1))
            }
            KeyCode::Left | KeyCode::Right => {
                // The first entry of the previous / next workspace section.
                let section = |e: &Entry| e.place.map(|(w, _)| w);
                if let Some(here) = entries.get(goto.cursor).map(section) {
                    let target = if key.code == KeyCode::Right {
                        entries
                            .iter()
                            .enumerate()
                            .skip(goto.cursor)
                            .find(|(_, e)| section(e) != here)
                            .map(|(i, _)| i)
                    } else {
                        let start = entries
                            .iter()
                            .enumerate()
                            .take(goto.cursor)
                            .rev()
                            .find(|(_, e)| section(e) != here)
                            .map(|(i, e)| (i, section(e)));
                        start.map(|(i, prev)| {
                            entries
                                .iter()
                                .enumerate()
                                .take(i + 1)
                                .rev()
                                .take_while(|(_, e)| section(e) == prev)
                                .last()
                                .map(|(j, _)| j)
                                .unwrap_or(i)
                        })
                    };
                    if let Some(target) = target {
                        goto.cursor = target;
                    }
                }
            }
            KeyCode::Char('b') => {
                goto.filter = Some(AgentStatus::Blocked);
                goto.cursor = 0;
            }
            KeyCode::Char('w') => {
                goto.filter = Some(AgentStatus::Working);
                goto.cursor = 0;
            }
            KeyCode::Char('i') => {
                goto.filter = Some(AgentStatus::Idle);
                goto.cursor = 0;
            }
            KeyCode::Char('d') => {
                goto.filter = Some(AgentStatus::Done);
                goto.cursor = 0;
            }
            KeyCode::Char('a') => {
                goto.filter = None;
                goto.cursor = 0;
            }
            _ => {}
        }
        self.mode = Mode::Goto(goto);
    }

    fn prompt_key(&mut self, key: KeyEvent, purpose: Prompt, mut field: TextField) {
        match key.code {
            KeyCode::Esc => {}
            KeyCode::Enter => self.prompt_done(purpose, field.text()),
            _ => {
                field.handle(&key);
                self.mode = Mode::Prompt { purpose, field };
            }
        }
    }

    fn prompt_done(&mut self, purpose: Prompt, text: String) {
        let text = text.trim().to_string();
        match purpose {
            Prompt::RenameWorkspace(w) => {
                if let Some(ws) = self.layout.workspaces.get_mut(w)
                    && !text.is_empty()
                {
                    ws.name = text;
                    ws.named = true;
                }
            }
            Prompt::RenameTab(w, t) => {
                if let Some(tab) = self.layout.workspaces.get_mut(w).and_then(|ws| ws.tabs.get_mut(t)) {
                    tab.named = !text.is_empty();
                    if !text.is_empty() {
                        tab.name = text;
                    }
                }
            }
            Prompt::RenamePane(pane) => {
                if text.is_empty() {
                    self.layout.pane_names.remove(&pane.key());
                } else {
                    self.layout.pane_names.insert(pane.key(), text);
                }
            }
            Prompt::NewWorktree => {
                if !text.is_empty() {
                    self.create_worktree(&text);
                }
            }
        }
        self.layout_changed();
    }

    /// The repository a new worktree is made from: the focused local
    /// terminal's (or the workspace's) directory.
    fn worktree_repo(&self) -> Option<String> {
        let dir = self.workspace_dir(self.layout.active)?;
        let output = std::process::Command::new("git")
            .args(["-C", &dir, "rev-parse", "--show-toplevel"])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// `git worktree add` for `branch` (new or existing) under the
    /// configured worktree directory, then a workspace there.
    fn create_worktree(&mut self, branch: &str) {
        let Some(repo) = self.worktree_repo() else {
            self.say("no local git repository here");
            return;
        };
        let repo_name = dir_name(Some(&repo));
        let target = self
            .config
            .worktree_dir()
            .join(&repo_name)
            .join(branch.replace('/', "-"));
        let target_text = target.to_string_lossy().into_owned();
        let exists = std::process::Command::new("git")
            .args(["-C", &repo, "rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
            .output()
            .is_ok_and(|o| o.status.success());
        let mut command = std::process::Command::new("git");
        command.args(["-C", &repo, "worktree", "add"]);
        if exists {
            command.args([&target_text, branch]);
        } else {
            command.args(["-b", branch, &target_text]);
        }
        match command.output() {
            Ok(output) if output.status.success() => {
                let local = self
                    .machines
                    .iter()
                    .position(|m| m.origin == Origin::Local)
                    .unwrap_or(0);
                self.new_workspace_in(local, Some(target_text.clone()));
                if let Some(ws) = self.layout.workspace_mut() {
                    ws.name = format!("{repo_name}/{branch}");
                }
                crate::plugins::Plugins::new(&self.config.dir).fire(
                    "worktree.created",
                    &serde_json::json!({
                        "event": "worktree.created",
                        "repository": repo,
                        "branch": branch,
                        "path": target_text,
                        "workspace": format!("{repo_name}/{branch}"),
                    }),
                );
            }
            Ok(output) => {
                let err = String::from_utf8_lossy(&output.stderr);
                self.say(format!("git worktree add failed: {}", err.trim()));
            }
            Err(e) => self.say(format!("git: {e}")),
        }
    }

    fn open_settings(&mut self) {
        let mut items: Vec<(String, MenuAction)> = Palette::NAMES
            .iter()
            .map(|name| {
                let mark = if self.config.theme.name == *name { "● " } else { "  " };
                (format!("{mark}theme: {name}"), MenuAction::Theme(name))
            })
            .collect();
        items.push((
            format!("  sidebar: {}", if self.sidebar { "shown" } else { "hidden" }),
            MenuAction::Run(None, Action::ToggleSidebar),
        ));
        items.push(("  reload config".into(), MenuAction::Run(None, Action::ReloadConfig)));
        self.mode = Mode::Menu(Menu {
            title: "settings".into(),
            items,
            at: Position::new(self.view.panes_area.x + 2, self.view.panes_area.y + 1),
            cursor: 0,
        });
    }

    fn reload_config(&mut self) {
        let (config, problems) = config::Config::load(&self.config.dir);
        let (keymap, key_problems) = config.keymap();
        self.keymap = keymap;
        self.palette = config.palette();
        self.config = config;
        let mut notes = problems;
        notes.extend(key_problems);
        if notes.is_empty() {
            self.say(format!("config reloaded from {}", self.config.path().display()));
        } else {
            self.say(notes.join(" · "));
        }
    }

    fn run_command(&mut self, index: usize) {
        let Some(command) = self.config.commands.get(index).cloned() else {
            return;
        };
        let cwd = self
            .focused()
            .and_then(|p| self.info(&p).and_then(|i| i.cwd.clone()));
        let env = self.command_env();
        match command.kind.as_str() {
            "popup" => self.open_popup(crate::popup::Popup {
                command: command.command.clone(),
                cwd,
                env,
                width: command.width.clone(),
                height: command.height.clone(),
                local: false,
                argv: None,
            }),
            "pane" => {
                // A temporary zoomed pane that closes when the command exits.
                let index = self.current_machine();
                let size = self.full_size();
                let Some(machine) = self.machines.get(index) else {
                    return;
                };
                let terminal_id = uuid::Uuid::new_v4().to_string();
                let spec = match machine.origin {
                    Origin::Local => {
                        let dir = cwd
                            .clone()
                            .map(PathBuf::from)
                            .filter(|p| p.is_dir())
                            .unwrap_or_else(|| PathBuf::from("/"));
                        let mut exact = local_command(&dir, crate::popup::shell_argv(&command.command));
                        exact.env.extend(env);
                        SpawnSpec::Exact { command: exact }
                    }
                    Origin::Remote => SpawnSpec::Shell {
                        cwd: cwd.clone(),
                        argv: crate::popup::shell_argv(&command.command),
                        env,
                    },
                };
                let client = machine.client.clone();
                match client.spawn(&terminal_id, spec, false, size) {
                    Ok(info) => {
                        if let Some(pane) = self.pane_ref(index, &terminal_id) {
                            if let Some(list) = self.known.get_mut(index) {
                                list.push(info.clone());
                            }
                            self.add_pane(pane.clone(), &client, &info, Some(size));
                            self.remember_focus();
                            self.layout.add_tab(pane);
                            if let Some(tab) = self.layout.active_tab_mut() {
                                tab.zoom = true;
                            }
                            self.layout_changed();
                        }
                    }
                    Err(e) => self.say(format!("command failed: {e:#}")),
                }
            }
            "shell" => {
                let mut process = std::process::Command::new(crate::popup::shell_program());
                process
                    .arg("-c")
                    .arg(&command.command)
                    .envs(env)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                if let Some(dir) = cwd.filter(|d| Path::new(d).is_dir()) {
                    process.current_dir(dir);
                }
                if let Err(e) = process.spawn() {
                    self.say(format!("command failed: {e}"));
                }
            }
            "plugin_action" => self.invoke_plugin_action(&command.command, Vec::new()),
            "plugin_pane" => self.open_plugin_pane(&command.command),
            other => self.say(format!("unknown command type {other:?}")),
        }
    }

    /// The invocation context plugins get (`NOTMUX_PLUGIN_CONTEXT_JSON` and
    /// the common ids as variables).
    fn plugin_context(&self, source: &str, extra: &[(&str, String)]) -> (serde_json::Value, Vec<(String, String)>) {
        let mut context = serde_json::Map::new();
        context.insert("invocation_source".into(), source.into());
        let mut env = Vec::new();
        if let Some(ws) = self.layout.workspace() {
            context.insert("workspace".into(), ws.name.clone().into());
            env.push(("NOTMUX_WORKSPACE_ID".to_string(), ws.name.clone()));
            if let Some(tab) = ws.active_tab() {
                let tab_name = self.tab_label(self.layout.active, ws.active);
                context.insert("tab".into(), tab_name.clone().into());
                context.insert("pane_id".into(), tab.focus.id.clone().into());
                env.push(("NOTMUX_TAB_ID".to_string(), tab_name));
                env.push(("NOTMUX_PANE_ID".to_string(), tab.focus.id.clone()));
                if let Some(info) = self.info(&tab.focus) {
                    if let Some(cwd) = &info.cwd {
                        context.insert("cwd".into(), cwd.clone().into());
                    }
                    if let Some(agent) = &info.agent_kind {
                        context.insert("agent".into(), agent.clone().into());
                    }
                }
                context.insert("machine".into(), tab.focus.host.clone().into());
            }
        }
        if let Some(dir) = self.workspace_dir(self.layout.active)
            && let Some(git) = self.git.get(&dir)
        {
            context.insert("branch".into(), git.branch.into());
        }
        for (k, v) in extra {
            context.insert((*k).to_string(), v.clone().into());
        }
        let context = serde_json::Value::Object(context);
        env.push(("NOTMUX_PLUGIN_CONTEXT_JSON".to_string(), context.to_string()));
        (context, env)
    }

    /// Run a plugin action (`plugin.id.action`).
    fn invoke_plugin_action(&mut self, qualified: &str, extra: Vec<(&str, String)>) {
        let plugins = crate::plugins::Plugins::new(&self.config.dir);
        let Some((plugin, _, action)) = plugins.action(qualified) else {
            self.say(format!("no plugin action {qualified}"));
            return;
        };
        let source = if extra.iter().any(|(k, _)| *k == "clicked_url") { "link_click" } else { "keybinding" };
        let (_, mut env) = self.plugin_context(source, &extra);
        env.push(("NOTMUX_PLUGIN_ACTION_ID".to_string(), action.id.clone()));
        for (k, v) in &extra {
            match *k {
                "clicked_url" => env.push(("NOTMUX_PLUGIN_CLICKED_URL".to_string(), v.clone())),
                "link_handler_id" => env.push(("NOTMUX_PLUGIN_LINK_HANDLER_ID".to_string(), v.clone())),
                _ => {}
            }
        }
        if let Err(e) = plugins.spawn(&plugin, &action.command, &env, &format!("action-{}", action.id)) {
            self.say(e);
        }
    }

    /// Open a plugin pane (`plugin.id.pane`) with its placement.
    fn open_plugin_pane(&mut self, qualified: &str) {
        let plugins = crate::plugins::Plugins::new(&self.config.dir);
        let Some((plugin_id, pane_id)) = qualified.rsplit_once('.') else {
            self.say(format!("plugin pane {qualified:?}: expected plugin.id.pane"));
            return;
        };
        let Some((plugin, _, pane)) = plugins.pane(plugin_id, pane_id) else {
            self.say(format!("no plugin pane {qualified}"));
            return;
        };
        let (_, mut env) = self.plugin_context("keybinding", &[]);
        env.push(("NOTMUX_PLUGIN_ENTRYPOINT_ID".to_string(), pane.id.clone()));
        let env = plugins.env(&plugin, &env);
        let root = plugin.root.to_string_lossy().into_owned();
        if pane.placement == "popup" {
            self.open_popup(crate::popup::Popup {
                command: pane.command.join(" "),
                cwd: Some(root),
                env,
                width: pane.width.clone(),
                height: pane.height.clone(),
                local: true,
                argv: Some(pane.command.clone()),
            });
            return;
        }
        // overlay, zoomed, tab, split: a terminal of this machine.
        let Some(index) = self.machines.iter().position(|m| m.origin == Origin::Local) else {
            self.say("plugin panes need the local machine");
            return;
        };
        let size = self.full_size();
        let terminal_id = uuid::Uuid::new_v4().to_string();
        let mut command = local_command(&plugin.root, pane.command.clone());
        command.env.extend(env);
        let client = self.machines[index].client.clone();
        let info = match client.spawn(&terminal_id, SpawnSpec::Exact { command }, false, size) {
            Ok(info) => info,
            Err(e) => {
                self.say(format!("plugin pane failed: {e:#}"));
                return;
            }
        };
        let Some(pane_ref) = self.pane_ref(index, &terminal_id) else {
            return;
        };
        if let Some(list) = self.known.get_mut(index) {
            list.push(info.clone());
        }
        self.add_pane(pane_ref.clone(), &client, &info, Some(size));
        if !pane.title.is_empty() {
            self.layout.pane_names.insert(pane_ref.key(), pane.title.clone());
        }
        let focus = self.focused();
        self.remember_focus();
        match (pane.placement.as_str(), focus) {
            ("split", Some(focus)) => {
                if let Some(tab) = self.layout.active_tab_mut() {
                    tab.root.split(&focus, pane_ref.clone(), true);
                    tab.focus = pane_ref;
                    tab.zoom = false;
                }
            }
            (placement, _) => {
                self.layout.add_tab(pane_ref);
                if placement != "tab"
                    && let Some(tab) = self.layout.active_tab_mut()
                {
                    tab.zoom = true;
                }
            }
        }
        self.layout_changed();
    }

    /// Ctrl+click on a URL: a plugin link handler, else open HTTP(S) links.
    fn click_link(&mut self, pane_ref: &PaneRef, col: usize, row: i32) -> bool {
        let Some(pane) = self.panes.get(pane_ref) else {
            return false;
        };
        let Some(link) = pane
            .term
            .detect_urls()
            .into_iter()
            .find(|l| l.is_url && l.line == row && col >= l.col && col < l.col + l.len)
        else {
            return false;
        };
        let url = link.text.clone();
        let plugins = crate::plugins::Plugins::new(&self.config.dir);
        if let Some((plugin, handler, action)) = plugins.link_handler(&url) {
            let qualified = format!("{}.{}", plugin.id, action.id);
            self.invoke_plugin_action(&qualified, vec![("clicked_url", url), ("link_handler_id", handler.id)]);
            return true;
        }
        if url.starts_with("http://") || url.starts_with("https://") {
            let opener = if cfg!(target_os = "macos") {
                "open"
            } else if cfg!(windows) {
                "explorer"
            } else {
                "xdg-open"
            };
            let _ = std::process::Command::new(opener)
                .arg(&url)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            return true;
        }
        false
    }

    /// Variables custom commands get (herdr's names with our prefix).
    fn command_env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            env.push(("NOTMUX_BIN_PATH".into(), exe.to_string_lossy().into_owned()));
        }
        if let Some(ws) = self.layout.workspace() {
            env.push(("NOTMUX_ACTIVE_WORKSPACE".into(), ws.name.clone()));
            if let Some(tab) = ws.active_tab() {
                env.push(("NOTMUX_ACTIVE_TAB".into(), self.tab_label(self.layout.active, ws.active)));
                env.push(("NOTMUX_ACTIVE_TERMINAL_ID".into(), tab.focus.id.clone()));
                if let Some(cwd) = self.info(&tab.focus).and_then(|i| i.cwd.clone()) {
                    env.push(("NOTMUX_ACTIVE_PANE_CWD".into(), cwd));
                }
            }
        }
        env
    }

    /// Write the focused pane's scrollback to a file and open it in
    /// `$EDITOR` in a popup.
    fn edit_scrollback(&mut self) {
        let Some((pane_ref, pane)) = self.focused_pane() else {
            return;
        };
        let text = crate::copy::all_text(&pane.term);
        let path = std::env::temp_dir().join(format!("notmux-scrollback-{}.txt", pane_ref.id));
        if let Err(e) = std::fs::write(&path, text) {
            self.say(format!("cannot write {}: {e}", path.display()));
            return;
        }
        let editor = std::env::var("VISUAL")
            .or_else(|_| std::env::var("EDITOR"))
            .unwrap_or_else(|_| "vi".into());
        let quoted = format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
        self.open_popup(crate::popup::Popup {
            command: format!("{editor} {quoted}"),
            cwd: None,
            env: Vec::new(),
            width: Some("90%".into()),
            height: Some("90%".into()),
            local: true,
            argv: None,
        });
    }

    /// Start a popup's command in a terminal of the focused machine (or
    /// this one) and show it over the layout.
    fn open_popup(&mut self, popup: crate::popup::Popup) {
        let index = if popup.local {
            self.machines.iter().position(|m| m.origin == Origin::Local)
        } else {
            Some(self.current_machine())
        };
        let Some(index) = index else {
            self.say("no local machine for this popup");
            return;
        };
        let frame = crate::popup::rect(self.screen, popup.width.as_deref(), popup.height.as_deref());
        let size = TermSize {
            cols: frame.width.saturating_sub(2).max(2),
            rows: frame.height.saturating_sub(2).max(2),
        };
        let Some(machine) = self.machines.get(index) else {
            return;
        };
        let argv = popup
            .argv
            .clone()
            .unwrap_or_else(|| crate::popup::shell_argv(&popup.command));
        let terminal_id = uuid::Uuid::new_v4().to_string();
        let spec = match machine.origin {
            Origin::Local => {
                let dir = popup
                    .cwd
                    .clone()
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir())
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| PathBuf::from("/"));
                let mut exact = local_command(&dir, argv);
                exact.env.extend(popup.env.clone());
                SpawnSpec::Exact { command: exact }
            }
            Origin::Remote => SpawnSpec::Shell {
                cwd: popup.cwd.clone(),
                argv,
                env: popup.env.clone(),
            },
        };
        let client = machine.client.clone();
        match client.spawn(&terminal_id, spec, false, size) {
            Ok(info) => {
                let Some(pane) = self.pane_ref(index, &terminal_id) else {
                    return;
                };
                self.add_pane(pane.clone(), &client, &info, Some(size));
                self.popup = Some(crate::popup::OpenPopup {
                    pane,
                    width: popup.width,
                    height: popup.height,
                });
            }
            Err(e) => self.say(format!("popup failed: {e:#}")),
        }
    }

    fn menu_key(&mut self, key: KeyEvent, mut menu: Menu) {
        let n = menu.items.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {}
            KeyCode::Up | KeyCode::Char('k') => {
                menu.cursor = (menu.cursor + n.max(1) - 1) % n.max(1);
                self.mode = Mode::Menu(menu);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                menu.cursor = (menu.cursor + 1) % n.max(1);
                self.mode = Mode::Menu(menu);
            }
            KeyCode::Enter => {
                if let Some((_, action)) = menu.items.get(menu.cursor).cloned() {
                    self.menu_action(action);
                }
            }
            _ => self.mode = Mode::Menu(menu),
        }
    }

    fn menu_action(&mut self, action: MenuAction) {
        match action {
            MenuAction::Run(pane, action) => {
                if let Some(pane) = pane {
                    self.focus_pane(&pane);
                }
                self.do_action(action);
            }
            MenuAction::RunOnTab(t, action) => {
                self.switch_tab(t);
                self.do_action(action);
            }
            MenuAction::RunOnWorkspace(w, action) => {
                self.switch_workspace(w);
                self.do_action(action);
            }
            MenuAction::Theme(name) => {
                if let Some(palette) = Palette::named(name) {
                    self.palette = palette;
                    self.config.theme.name = name.to_string();
                    match self.config.save_theme(name) {
                        Ok(()) => self.say(format!("theme {name}")),
                        Err(e) => self.say(format!("theme {name} (not saved: {e})")),
                    }
                }
            }
        }
    }

    fn hit_at(&self, at: Position) -> Option<Hit> {
        self.view
            .hits
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(at))
            .map(|(_, hit)| hit.clone())
    }

    fn pane_at(&self, at: Position) -> Option<(PaneRef, Rect, Rect)> {
        self.view
            .panes
            .iter()
            .find(|(_, outer, _)| outer.contains(at))
            .cloned()
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        let at = Position::new(mouse.column, mouse.row);
        // Overlays take the mouse first.
        match &self.mode {
            Mode::Menu(_) | Mode::Goto(_) | Mode::Help { .. } | Mode::Prompt { .. } | Mode::Confirm(_) => {
                if let MouseEventKind::Down(_) = mouse.kind {
                    match self.hit_at(at) {
                        Some(Hit::MenuItem(i)) => {
                            let action = match &self.mode {
                                Mode::Menu(menu) => menu.items.get(i).map(|(_, a)| a.clone()),
                                _ => None,
                            };
                            self.mode = Mode::Terminal;
                            if let Some(action) = action {
                                self.menu_action(action);
                            }
                        }
                        Some(Hit::GotoRow(i)) => {
                            let entry = match &self.mode {
                                Mode::Goto(goto) => self.goto_entries(goto).get(i).cloned(),
                                _ => None,
                            };
                            self.mode = Mode::Terminal;
                            if let Some(entry) = entry {
                                self.show(&entry.pane);
                            }
                        }
                        _ => self.mode = Mode::Terminal,
                    }
                }
                return;
            }
            _ => {}
        }
        match mouse.kind {
            MouseEventKind::Down(button) => self.mouse_down(button, at, &mouse),
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(handle) = self.drag.clone() {
                    let position = if handle.vertical { at.x } else { at.y };
                    let ratio = ratio_at(handle.area, handle.vertical, position);
                    if let Some(tab) = self.layout.active_tab_mut()
                        && let Some(Node::Split { ratio: r, .. }) = tab.root.at_path_mut(&handle.path)
                    {
                        *r = ratio;
                    }
                    self.layout_changed();
                } else if let Some(pane) = self.mouse_target.clone() {
                    self.forward_mouse(&pane, at, None, true);
                } else if let Some(pane) = self.selecting.clone() {
                    self.extend_selection(&pane, at);
                }
            }
            MouseEventKind::Up(button) => {
                self.drag = None;
                if let Some(pane) = self.mouse_target.take() {
                    self.forward_mouse(&pane, at, Some((button, false)), false);
                }
                if let Some(pane) = self.selecting.take()
                    && let Some(p) = self.panes.get(&pane)
                {
                    let text = p.term.get_selected_text().filter(|t| !t.is_empty());
                    p.term.end_selection();
                    // ui.copy_on_select; otherwise the selection stays for
                    // copy mode's `y`.
                    if let Some(text) = text.filter(|_| self.config.ui.copy_on_select) {
                        p.term.clear_selection();
                        self.copy_to_clipboard(&text);
                    }
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.scroll(at, mouse.kind == MouseEventKind::ScrollUp)
            }
            _ => {}
        }
    }

    fn mouse_down(&mut self, button: MouseButton, at: Position, mouse: &MouseEvent) {
        let hit = self.hit_at(at);
        if button == MouseButton::Right {
            self.context_menu(at, hit);
            return;
        }
        if button != MouseButton::Left {
            if let Some((pane, _, _)) = self.pane_at(at) {
                self.forward_mouse(&pane, at, Some((button, true)), false);
            }
            return;
        }
        match hit {
            Some(Hit::Workspace(w)) => {
                self.switch_workspace(w);
                return;
            }
            Some(Hit::Agent(pane)) => {
                self.show(&pane);
                return;
            }
            Some(Hit::Tab(t)) => {
                self.switch_tab(t);
                return;
            }
            Some(Hit::NewTab) => {
                self.new_tab_asked();
                return;
            }
            _ => {}
        }
        if let Some(handle) = self
            .view
            .splits
            .iter()
            .find(|s| s.separator.contains(at))
            .cloned()
        {
            self.drag = Some(handle);
            return;
        }
        let Some((pane, _, content)) = self.pane_at(at) else {
            return;
        };
        self.focus_pane(&pane);
        if !content.contains(at) {
            return;
        }
        // Ctrl+click: plugin link handlers, else open the link.
        if mouse.modifiers.contains(KeyModifiers::CONTROL)
            && self.click_link(&pane, usize::from(at.x - content.x), i32::from(at.y - content.y))
        {
            return;
        }
        let mouse_mode = self.panes.get(&pane).is_some_and(|p| p.term.is_mouse_mode());
        if mouse_mode && !mouse.modifiers.contains(KeyModifiers::SHIFT) {
            self.mouse_target = Some(pane.clone());
            self.forward_mouse(&pane, at, Some((MouseButton::Left, true)), false);
        } else if let Some(p) = self.panes.get(&pane) {
            // Text selection; shift bypasses a program's mouse mode.
            // Visual rows: the terminal accounts for the scroll offset.
            let (col, row) = (usize::from(at.x - content.x), at.y - content.y);
            p.term.clear_selection();
            p.term.start_selection(col, i32::from(row), alacritty_terminal::index::Side::Left);
            self.selecting = Some(pane);
        }
    }

    fn extend_selection(&mut self, pane: &PaneRef, at: Position) {
        let Some((_, _, content)) = self.view.panes.iter().find(|(p, _, _)| p == pane).cloned() else {
            return;
        };
        let Some(p) = self.panes.get(pane) else {
            return;
        };
        let x = at.x.clamp(content.x, content.right().saturating_sub(1));
        let y = at.y.clamp(content.y, content.bottom().saturating_sub(1));
        p.term.update_selection(
            usize::from(x - content.x),
            i32::from(y - content.y),
            alacritty_terminal::index::Side::Right,
        );
    }

    /// Send a press, release or drag to a program that asked for the mouse.
    fn forward_mouse(&self, pane: &PaneRef, at: Position, button: Option<(MouseButton, bool)>, drag: bool) {
        let Some((_, _, content)) = self.view.panes.iter().find(|(p, _, _)| p == pane) else {
            return;
        };
        let Some(p) = self.panes.get(pane) else {
            return;
        };
        let col = usize::from(at.x.saturating_sub(content.x).min(content.width.saturating_sub(1)));
        let row = usize::from(at.y.saturating_sub(content.y).min(content.height.saturating_sub(1)));
        let code = |b: MouseButton| match b {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        };
        if drag {
            if p.term.supports_mouse_drag() {
                p.term.send_mouse_drag(0, col, row, 0);
            }
        } else if let Some((b, pressed)) = button {
            p.term.send_mouse_button(code(b), pressed, col, row, 0);
        }
    }

    fn scroll(&mut self, at: Position, up: bool) {
        let Some((pane_ref, _, content)) = self.pane_at(at) else {
            return;
        };
        let Some(pane) = self.panes.get(&pane_ref) else {
            return;
        };
        let col = usize::from(at.x.saturating_sub(content.x));
        let row = usize::from(at.y.saturating_sub(content.y));
        if pane.term.is_mouse_mode() {
            pane.term.send_mouse_scroll(if up { 64 } else { 65 }, col, row, 1);
        } else if pane.term.is_alt_screen() {
            // Full-screen programs without mouse support scroll by cursor
            // keys, as in most terminals.
            if let Some(index) = self.machine_index(&pane_ref.host) {
                let code = if up { KeyCode::Up } else { KeyCode::Down };
                let key = KeyEvent::new(code, KeyModifiers::NONE);
                if let Some(bytes) = keys::encode(&key, pane.term.is_app_cursor_mode()) {
                    for _ in 0..self.config.ui.mouse_scroll_lines {
                        self.machines[index].client.send_input(&pane_ref.id, &bytes);
                    }
                }
            }
        } else {
            let lines = i32::from(self.config.ui.mouse_scroll_lines);
            pane.term.scroll(if up { lines } else { -lines });
        }
    }

    fn context_menu(&mut self, at: Position, hit: Option<Hit>) {
        let (title, items) = match hit {
            Some(Hit::Workspace(w)) => (
                self.layout.workspaces.get(w).map(|ws| ws.name.clone()).unwrap_or_default(),
                vec![
                    ("rename workspace".to_string(), MenuAction::RunOnWorkspace(w, Action::RenameWorkspace)),
                    ("new tab".to_string(), MenuAction::RunOnWorkspace(w, Action::NewTab)),
                    ("close workspace".to_string(), MenuAction::RunOnWorkspace(w, Action::CloseWorkspace)),
                    ("new workspace".to_string(), MenuAction::Run(None, Action::NewWorkspace)),
                ],
            ),
            Some(Hit::Tab(t)) => (
                self.tab_label(self.layout.active, t),
                vec![
                    ("rename tab".to_string(), MenuAction::RunOnTab(t, Action::RenameTab)),
                    ("close tab".to_string(), MenuAction::RunOnTab(t, Action::CloseTab)),
                    ("new tab".to_string(), MenuAction::Run(None, Action::NewTab)),
                ],
            ),
            Some(Hit::Agent(pane)) => (
                self.pane_label(&pane),
                vec![
                    ("go to".to_string(), MenuAction::Run(Some(pane.clone()), Action::Zoom)),
                    ("rename pane".to_string(), MenuAction::Run(Some(pane.clone()), Action::RenamePane)),
                    ("close pane".to_string(), MenuAction::Run(Some(pane), Action::ClosePane)),
                ],
            ),
            _ => {
                let Some((pane, _, _)) = self.pane_at(at) else {
                    return;
                };
                let some = Some(pane.clone());
                (
                    self.pane_label(&pane),
                    vec![
                        ("split right".to_string(), MenuAction::Run(some.clone(), Action::SplitVertical)),
                        ("split down".to_string(), MenuAction::Run(some.clone(), Action::SplitHorizontal)),
                        ("zoom".to_string(), MenuAction::Run(some.clone(), Action::Zoom)),
                        ("copy mode".to_string(), MenuAction::Run(some.clone(), Action::CopyMode)),
                        ("rename pane".to_string(), MenuAction::Run(some.clone(), Action::RenamePane)),
                        ("close pane".to_string(), MenuAction::Run(some, Action::ClosePane)),
                    ],
                )
            }
        };
        self.mode = Mode::Menu(Menu {
            title,
            items,
            at,
            cursor: 0,
        });
    }

    /// Give a visible terminal the size of its area once per change.
    pub(crate) fn sync_size(&mut self, pane_ref: &PaneRef, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let size = TermSize {
            cols: area.width,
            rows: area.height,
        };
        let Some(index) = self.machine_index(&pane_ref.host) else {
            return;
        };
        let Some(pane) = self.panes.get_mut(pane_ref) else {
            return;
        };
        if pane.lost || pane.sent_size == Some(size) {
            return;
        }
        pane.term.resize_grid_only(size.cols, size.rows);
        pane.size = size;
        pane.sent_size = Some(size);
        self.machines[index].client.resize(&pane_ref.id, size);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let clear = self.outer_images.clear();
        if !clear.is_empty() {
            use std::io::Write;
            let mut out = std::io::stdout();
            let _ = out.write_all(clear.as_bytes());
            let _ = out.flush();
        }
        for machine in &self.machines {
            if let Some(link) = &machine.link {
                link.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_names_skip_paths_and_interpreters() {
        assert_eq!(program_name("/bin/zsh -l"), "zsh");
        assert_eq!(program_name("-zsh"), "zsh");
        assert_eq!(program_name("node /opt/homebrew/bin/claude --resume"), "claude");
        assert_eq!(program_name("python3 -u /usr/local/bin/aider"), "aider");
        assert_eq!(program_name("vim notes.md"), "vim");
    }

    #[test]
    fn goto_search_matches_any_field_case_insensitively() {
        let entry = Entry {
            pane: PaneRef {
                host: "local".into(),
                id: "t".into(),
            },
            info: TerminalInfo {
                agent_kind: Some("claude".into()),
                ..TerminalInfo::default()
            },
            place: None,
            status: Some(AgentStatus::Idle),
        };
        let hay = ["Build".to_string(), "/src/App".to_string()];
        assert!(matches_query(&entry, &hay, "app"));
        assert!(matches_query(&entry, &hay, "CLAUDE"));
        assert!(matches_query(&entry, &hay, ""));
        assert!(!matches_query(&entry, &hay, "zzz"));
    }
}
