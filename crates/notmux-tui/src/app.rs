//! The `notmux tui` client, modelled on herdr: workspaces of tabs of split
//! panes over the terminals of one or more machines; a sidebar with the
//! workspaces (Spaces) and every agent with its state; herdr's prefix keys
//! (`ctrl+b`), navigate, resize and copy modes, a goto picker, rename
//! dialogs and the mouse. The layout is saved on the (first) server and
//! comes back on the next attach; terminals left over from a server or
//! machine restart are started again where they were.

use crate::copy::CopyState;
use crate::git::GitWatcher;
use crate::keymap::{Action, Keymap};
use crate::layout::{Direction, Layout, Node, PaneRef, SplitHandle, neighbor, ratio_at};
use crate::textfield::{Edit, TextField};
use crate::theme::{AgentStatus, Palette};
use crate::{config, keys, ui};
use anyhow::Result;
use notmux_terminal::resources::ResourceUsage;
use notmux_terminal::pty_server::client::local_command;
use notmux_terminal::pty_server::protocol::CellSide;
use notmux_terminal::pty_server::{
    ClientEvent, ServerClient, ShownTerminal, SpawnSpec, SshLink, TermSize, TerminalInfo,
};
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::DefaultTerminal;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use notmux_core::api::ActionRequest;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

pub(crate) mod board;
pub(crate) mod git_panel;
mod shared;

pub(crate) const MESSAGE_TTL: Duration = Duration::from_secs(4);
const LIST_INTERVAL: Duration = Duration::from_secs(1);
/// notherdr's resource bar refresh.
const RESOURCES_INTERVAL: Duration = Duration::from_secs(2);
/// How long an action handed to the app may take (the server gives a
/// worktree 90 s).
const APP_ACTION_TIMEOUT: Duration = Duration::from_secs(120);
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

pub(crate) struct Pane {
    /// The terminal as its server renders it.
    pub(crate) term: Arc<ShownTerminal>,
    /// The size this client last gave the PTY. Resizes by other clients do
    /// not change it, so two clients never fight over the size.
    pub(crate) sent_size: Option<TermSize>,
    pub(crate) size: TermSize,
    /// The connection to its machine is gone.
    pub(crate) lost: bool,
    /// When this client added it: listings asked for earlier do not know
    /// it yet and must not remove it.
    added: Instant,
}

/// Something clickable drawn in the last frame.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Hit {
    /// A NotMux project row (open it; drag a top-level one to move it).
    Project(String),
    /// A folder row of the projects list (drag it to move it).
    Folder(String),
    /// The fold toggle of a main project with worktrees.
    GroupToggle(String),
    Workspace(usize),
    Agent(PaneRef),
    /// A tab of a pane's strip (show it, or drag it) and the `+` behind the
    /// tabs (a new tab in that stack).
    StackTab(PaneRef),
    StackNew(PaneRef),
    GotoRow(usize),
    MenuItem(usize),
    /// A card of a board pane: column and row.
    BoardCard(PaneRef, usize, usize),
    /// A column of a board pane (its menu: plan, reload, show more).
    BoardColumn(PaneRef, usize),
    /// The `+` of a board's planned column: plan a ticket.
    BoardPlan(PaneRef),
    /// "Start Terminal" of the empty middle: in the project (its id) last
    /// shown, else in a new workspace.
    StartTerminal(Option<String>),
}

/// Ask the outer terminal for a mouse pointer shape (OSC 22, a CSS cursor
/// name; `default` restores the normal pointer).
pub(crate) fn set_pointer(shape: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]22;{shape}\x1b\\");
    let _ = out.flush();
}

/// A top-level entry of the projects list being dragged to another place
/// (herdr's sidebar drag of a space).
#[derive(Clone, Debug)]
pub(crate) struct EntryDrag {
    /// Project or folder id.
    pub(crate) id: String,
    pub(crate) at: Position,
    pub(crate) moved: bool,
}

/// A tab being dragged to another place (the app's drop zones).
#[derive(Clone, Debug)]
pub(crate) struct TabDrag {
    pub(crate) pane: PaneRef,
    /// Where the pointer is.
    pub(crate) at: Position,
    /// It moved since the press (else it was a click).
    pub(crate) moved: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Prompt {
    RenameWorkspace(usize),
    RenamePane(PaneRef),
    NewWorktree,
    /// The branch of a new worktree of an app project (its id): the app's
    /// "Create Worktree...".
    CreateWorktree(String),
    /// A new ticket on a project's board (project id).
    BoardAdd(String),
    /// A planned ticket's title (project id, ticket id).
    BoardRename(String, String),
    /// A planned ticket's description (project id, ticket id).
    BoardBody(String, String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Confirm {
    ClosePane(PaneRef),
    CloseWorkspace(usize),
    /// The app's "Close Worktree" of a worktree project (its id), merging
    /// first or not.
    CloseWorktree(String, bool),
    /// Close every pane of an app project (its id); the project stays,
    /// as in the app after its last pane closed.
    CloseProject(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuAction {
    /// Focus the pane (if any), then run the action.
    Run(Option<PaneRef>, Action),
    RunOnWorkspace(usize, Action),
    Theme(&'static str),
    /// Open the project (project id), then run the action in it.
    RunOnProject(String, Action),
    /// Open the project (project id).
    FocusProject(String),
    CopyPath(String),
    /// Fold or unfold a main project's worktrees (project id).
    ToggleWorktrees(String),
    /// A board command on a board pane (its selected card or the board).
    Board(PaneRef, board::BoardCommand),
    /// Ask for a branch and let the app make the worktree (project id).
    CreateWorktree(String),
    /// Ask before the app closes the worktree (project id, merge first).
    CloseWorktree(String, bool),
    /// Right clicks on the pane go to its program (true) or open the menu.
    RightClickToPane(PaneRef, bool),
    /// Drop the pane's name.
    ClearPaneName(PaneRef),
    /// Ask before closing every pane of the project (project id).
    CloseProject(String),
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

/// An entry of the sidebar's top list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpaceItem {
    /// A NotMux project (its id).
    Project(String),
    /// A workspace of this client only.
    Workspace(usize),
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
    /// The sidebar's right edge (drag: width; double click: default).
    pub(crate) sidebar_divider: Rect,
    /// The rule between spaces and agents (drag: their shares).
    pub(crate) section_divider: Rect,
    /// The sidebar's body the two sections share.
    pub(crate) sidebar_body: Rect,
    /// The sidebar's `menu` launcher (notherdr's global menu).
    pub(crate) menu_launcher: Rect,
    /// The sidebar's `new` button (a new workspace).
    pub(crate) new_launcher: Rect,
    /// The projects list and the first row of each top-level entry (the
    /// drop places of a dragged entry).
    pub(crate) projects_area: Rect,
    pub(crate) entries: Vec<(String, Rect)>,
    /// The focused pane's cursor cell, also when its program hides it.
    pub(crate) pane_cursor: Option<Position>,
    /// The last cursor shown.
    pub(crate) last_visible_cursor: Option<Position>,
    /// Where the hidden cursor rests after the frame (herdr's
    /// `resolve_host_cursor_state`), so it never stays on the cell drawn last.
    pub(crate) hidden_cursor: Option<Position>,
}

/// A drag of the sidebar chrome (notherdr's `ClientChromeDrag`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChromeDrag {
    SidebarWidth,
    SidebarSection,
}

/// The title of notherdr's global menu (and how it is told apart).
pub(crate) const GLOBAL_MENU: &str = "menu";

/// The default share of the sidebar the spaces take.
const SIDEBAR_SPLIT: f32 = 0.5;
/// Two clicks on the sidebar edge within this reset its width (herdr).
const DOUBLE_CLICK: Duration = Duration::from_millis(350);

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
    /// Resource usage answers per machine.
    resource_answers: Receiver<(usize, Option<ResourceUsage>)>,
    /// Actions handed to the app (worktrees): where their threads answer,
    /// and the answers.
    app_action_tx: Sender<String>,
    app_action_answers: Receiver<String>,
    /// Each machine's last resource usage (`None`: not known).
    pub(crate) resources: Vec<Option<ResourceUsage>>,
    /// Every terminal of every machine, in each server's start order.
    pub(crate) known: Vec<Vec<TerminalInfo>>,
    pub(crate) panes: HashMap<PaneRef, Pane>,
    pub(crate) layout: Layout,
    layout_changed: Option<Instant>,
    pub(crate) sidebar: bool,
    /// notherdr's Git changes panel.
    pub(crate) git_panel: git_panel::Panel,
    pub(crate) mode: Mode,
    pub(crate) message: Option<(String, Instant)>,
    exit: Option<Exit>,
    pub(crate) keymap: Keymap,
    pub(crate) palette: Palette,
    pub(crate) config: config::Config,
    pub(crate) view: View,
    /// A split separator being dragged.
    drag: Option<SplitHandle>,
    /// The sidebar edge or section rule being dragged.
    chrome_drag: Option<ChromeDrag>,
    /// The last click on the sidebar edge (a second one soon resets it).
    last_divider_click: Option<Instant>,
    /// A project or folder being dragged to another place in the list.
    pub(crate) entry_drag: Option<EntryDrag>,
    /// The mouse pointer shape last asked of the outer terminal (OSC 22).
    pointer: &'static str,
    /// The project of the workspace shown last: the empty middle offers to
    /// start a terminal in it again.
    pub(crate) last_project: Option<String>,
    /// A tab being dragged.
    pub(crate) tab_drag: Option<TabDrag>,
    /// The pane a mouse press went to (for drags and releases).
    mouse_target: Option<PaneRef>,
    /// A text selection being made with the mouse.
    selecting: Option<PaneRef>,
    /// The server's last agent state per terminal.
    raw_status: HashMap<PaneRef, AgentStatus>,
    /// Agents that finished while not visible: shown as done until seen.
    pub(crate) unseen: HashSet<PaneRef>,
    /// Agents whose turn ended (working or blocked → idle), as notherdr's
    /// pending completions: the "Turn Complete" badge shows until a key or
    /// a click goes into the pane, or the state changes again.
    completions: HashSet<PaneRef>,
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
    /// The NotMux app's projects (workspace.json).
    pub(crate) projects: crate::projects::Projects,
    projects_checked: Instant,
    /// The user works here (input): the next draw sends the sizes of the
    /// shown terminals as this client's, so they win over the other
    /// clients' (the server's foreground client). At most once a second.
    assert_sizes: bool,
    sizes_asserted: Option<Instant>,
    /// Per project, the app's terminals last mirrored: the app layout is
    /// mirrored again only when it changes, so the TUI's own arrangement
    /// (stacked, moved, added panes) stays otherwise.
    mirrored: HashMap<String, std::collections::BTreeSet<PaneRef>>,
    /// The arrangement the session server keeps (see `shared`).
    shared: shared::Shared,
    /// Board panes: the boards shown and their selection.
    pub(crate) boards: board::Boards,
    /// The outer terminal's cell size in pixels (for Kitty images).
    cell: (u32, u32),
    /// Kitty images placed in the outer terminal.
    outer_images: crate::kitty::Outer,
    /// Whether each pane had an attention badge at the last check (the
    /// edge detector of the frame flash; a pane seen first is seeded
    /// without flashing).
    badged: HashMap<PaneRef, bool>,
    /// Panes whose frame blinks: since when, and for which state.
    flashes: HashMap<PaneRef, (Instant, AgentStatus)>,
}

/// The frame flash of a pane whose agent finished or needs input: the
/// app's bell ring (two blinks in 0.9 s).
const FLASH_DURATION: f32 = 0.9;

/// Whether the blinking frame is lit `elapsed` seconds into the flash: the
/// app's keyframes [0, 1, 0, 1, 0] at quarter intervals, lit above half.
fn flash_lit(elapsed: f32) -> bool {
    if !(0.0..FLASH_DURATION).contains(&elapsed) {
        return false;
    }
    let phase = elapsed / FLASH_DURATION * 4.0;
    let segment = (phase as usize).min(3);
    let p = phase - segment as f32;
    let opacity = match segment {
        0 | 2 => 1.0 - (1.0 - p) * (1.0 - p),
        _ => 1.0 - p * p,
    };
    opacity > 0.5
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
        let (app_action_tx, app_action_answers) = std::sync::mpsc::channel();
        let (resource_tx, resource_answers) = std::sync::mpsc::channel();
        for (index, machine) in machines.iter().enumerate() {
            let client = machine.client.clone();
            let tx = resource_tx.clone();
            std::thread::Builder::new()
                .name(format!("tui-resources-{index}"))
                .spawn(move || {
                    loop {
                        let usage = if client.is_connected() {
                            client.resources().ok()
                        } else {
                            None
                        };
                        if tx.send((index, usage)).is_err() {
                            break;
                        }
                        std::thread::sleep(RESOURCES_INTERVAL);
                    }
                })?;
        }
        let known: Vec<Vec<TerminalInfo>> = machines
            .iter()
            .map(|m| m.client.list().unwrap_or_default())
            .collect();
        let down = vec![false; machines.len()];
        let (mut config, problems) = config::Config::load(&options.config_dir);
        config.app_theme = options.app_theme.clone();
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
            resource_answers,
            app_action_tx,
            app_action_answers,
            // One entry per machine (`known` has one per machine as well).
            resources: vec![None; known.len()],
            known,
            panes: HashMap::new(),
            layout: Layout::default(),
            layout_changed: None,
            sidebar: !config.ui.sidebar_start_collapsed,
            git_panel: git_panel::Panel::default(),
            mode: Mode::Terminal,
            message: (!notes.is_empty()).then(|| (notes.join(" · "), Instant::now())),
            exit: None,
            keymap,
            palette: config.palette(),
            config,
            view: View::default(),
            drag: None,
            chrome_drag: None,
            last_divider_click: None,
            entry_drag: None,
            pointer: "default",
            last_project: None,
            tab_drag: None,
            mouse_target: None,
            selecting: None,
            raw_status: HashMap::new(),
            unseen: HashSet::new(),
            completions: HashSet::new(),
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
            projects: crate::projects::Projects::new(&options.config_dir),
            projects_checked: Instant::now(),
            assert_sizes: false,
            sizes_asserted: None,
            mirrored: HashMap::new(),
            shared: shared::Shared::default(),
            boards: board::Boards::default(),
            cell: cell_size(),
            outer_images: crate::kitty::Outer::default(),
            badged: HashMap::new(),
            flashes: HashMap::new(),
        };
        // The servers size Kitty images in this terminal's cells.
        for machine in &app.machines {
            machine.client.cell_size(app.cell.0, app.cell.1);
        }
        app.restore_layout();
        if let Some(terminal) = &options.attach {
            app.attach_to(terminal);
        }
        app.seed_statuses();
        Ok(app)
    }

    /// `notmux agent attach`: show this local terminal focused and zoomed,
    /// as a new tab when the layout does not have it.
    fn attach_to(&mut self, terminal_id: &str) {
        let Some(local) = self.machines.iter().find(|m| m.origin == Origin::Local).map(|m| m.name.clone()) else {
            return;
        };
        let pane = PaneRef {
            host: local,
            id: terminal_id.to_string(),
        };
        if self.layout.locate(&pane).is_none() {
            if !self.open(&pane) {
                return;
            }
            self.layout.add_tab(pane.clone());
        }
        self.focus_pane(&pane);
        // A pane of a server project zooms through the server, which keeps
        // the zoom for every client.
        if self.backed(&pane).is_some()
            && self
                .pane_op(notmux_layout::shared::PaneOp::Zoom {
                    pane: pane.id.clone(),
                    zoom: Some(true),
                })
                .is_ok()
        {
            return;
        }
        if let Some(tab) = self.layout.active_tab_mut() {
            tab.zoom = true;
        }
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
        if self.is_board(pane) {
            return "Board".into();
        }
        self.info(pane).map(label).unwrap_or_else(|| "terminal".into())
    }

    /// The label in a pane's top border: the user's name, else the agent
    /// (`ui.show_agent_labels_on_pane_borders`) or the foreground program.
    pub(crate) fn border_label(&self, pane: &PaneRef) -> String {
        if let Some(name) = self.layout.pane_name(pane) {
            return name.to_string();
        }
        if self.is_board(pane) {
            return "Board".into();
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

    /// The tab token of an agent row, as notherdr shows it: only when the
    /// workspace has more than one tab or the tab has its own name. A
    /// project's board tab does not count, and its "Terminals" tab name is
    /// not an own name.
    pub(crate) fn agent_tab_label(&self, workspace: usize, tab: usize) -> Option<String> {
        let ws = self.layout.workspaces.get(workspace)?;
        let is_board = |t: &crate::layout::Tab| board::board_tab_project(&t.focus.id).is_some();
        let has_board = ws.tabs.iter().any(is_board);
        let count = ws.tabs.iter().filter(|t| !is_board(t)).count();
        let t = ws.tabs.get(tab)?;
        let own_name = t.named && !(has_board && tab == 0 && t.name == board::TERMINALS_TAB);
        (count > 1 || own_name).then(|| self.tab_label(workspace, tab))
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
        // The server's arrangement of every project (worker panes the
        // orchestration opened while this client was away included); the
        // app's projects with terminals on this server come first.
        self.fetch_shared();
        self.sync_projects();
        if let Some(first) = self
            .projects
            .rows
            .iter()
            .find_map(|r| match r {
                crate::projects::Row::Project(p) => self.layout.project_workspace(&p.id),
                crate::projects::Row::Folder { .. } => None,
            })
            && self.layout.workspace().and_then(|w| w.project.as_ref()).is_none()
        {
            self.layout.active = first;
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
        // This client's own workspaces here: kept by the server from now on.
        self.share_own_workspaces();
        self.layout_changed = Some(Instant::now());
    }

    /// Mirror the NotMux app's projects: a project whose terminals run on
    /// this machine's server gets a workspace with the app's layout of them
    /// (re-built when the app's layout changes); the app's terminal names
    /// carry over; workspaces of removed projects go (their terminals keep
    /// running).
    fn sync_projects(&mut self) {
        let Some(local) = self.machines.iter().position(|m| m.origin == Origin::Local) else {
            return;
        };
        let host = self.machines[local].name.clone();
        let live: HashSet<String> = self
            .known
            .get(local)
            .map(|list| {
                list.iter()
                    .filter(|t| !t.exited && !t.dormant)
                    .map(|t| t.terminal_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut changed = false;
        let mut projects: Vec<crate::projects::Project> = self
            .projects
            .rows
            .iter()
            .filter_map(|r| match r {
                crate::projects::Row::Project(p) => Some(p.clone()),
                crate::projects::Row::Folder { .. } => None,
            })
            .collect();
        // The server's arrangement wins: its tree and pane names; an app
        // project the server lacks gets the app's saved tree once.
        for p in &mut projects {
            match self.shared.projects.get(&p.id) {
                Some(s) => {
                    p.layout = s.layout.clone();
                    p.terminal_names = s.terminal_names.clone();
                }
                None => {
                    let p = p.clone();
                    self.seed_project(&p);
                }
            }
        }
        // This client's own workspaces kept by the server.
        let app_ids: HashSet<String> = projects.iter().map(|p| p.id.clone()).collect();
        for s in self.shared.projects.values() {
            if s.id.starts_with(shared::OWN_PREFIX) && !app_ids.contains(&s.id) {
                projects.push(crate::projects::Project::from_shared(s));
            }
        }
        for p in &projects {
            let revision = self.shared.projects.get(&p.id).map(|s| s.revision);
            // The server keeps the names of its projects' panes: a name it
            // dropped (`pane rename --clear`, another client) goes here too.
            if revision.is_some()
                && let Some(layout) = &p.layout
            {
                for id in layout.collect_terminal_ids() {
                    let key = PaneRef {
                        host: host.clone(),
                        id: id.clone(),
                    }
                    .key();
                    if !p.terminal_names.contains_key(&id) && self.layout.pane_names.remove(&key).is_some() {
                        changed = true;
                    }
                }
            }
            for (id, name) in &p.terminal_names {
                let key = PaneRef {
                    host: host.clone(),
                    id: id.clone(),
                }
                .key();
                if self.layout.pane_names.get(&key) != Some(name) && live.contains(id) {
                    self.layout.pane_names.insert(key, name.clone());
                    changed = true;
                }
            }
            let tabs = p
                .layout
                .as_ref()
                .map(|l| crate::projects::tabs(l, &host, &|id| live.contains(id)))
                .unwrap_or_default();
            let wanted: std::collections::BTreeSet<PaneRef> =
                tabs.iter().flat_map(|t| t.root.panes()).collect();
            let existing = self.layout.project_workspace(&p.id);
            if wanted.is_empty() {
                if let Some(w) = existing {
                    let ws = &mut self.layout.workspaces[w];
                    ws.name = p.name.clone();
                    ws.cwd = Some(p.path.clone());
                }
                continue;
            }
            let current: std::collections::BTreeSet<PaneRef> = existing
                .map(|w| self.layout.workspaces[w].panes().into_iter().collect())
                .unwrap_or_default();
            // An app project shows its board as a second tab, this client's
            // own (the server's tree never holds it).
            let board_tab = (!p.id.starts_with(shared::OWN_PREFIX)).then(|| board::board_tab_pane(&host, &p.id));
            let board_missing = board_tab.as_ref().is_some_and(|b| !current.contains(b));
            // A tree from the server is shown again when it changed (a new
            // revision) or more of its terminals run now. Without the
            // server's tree: an unchanged app layout, or (after a restart) a
            // saved workspace already holding all its terminals, keeps the
            // TUI's arrangement.
            let unchanged = match revision {
                Some(revision) => {
                    existing.is_some()
                        && self.shared.mirrored.get(&p.id) == Some(&revision)
                        && self.mirrored.get(&p.id) == Some(&wanted)
                }
                None => match self.mirrored.get(&p.id) {
                    Some(last) => *last == wanted && existing.is_some(),
                    None => existing.is_some() && wanted.is_subset(&current),
                },
            };
            if unchanged && !board_missing {
                self.mirrored.insert(p.id.clone(), wanted);
                continue;
            }
            self.mirrored.insert(p.id.clone(), wanted.clone());
            if let Some(revision) = revision {
                self.shared.mirrored.insert(p.id.clone(), revision);
            }
            // The pane focused here stays focused when it is still shown.
            let kept_focus = existing
                .and_then(|w| self.layout.workspaces[w].tabs.first())
                .map(|t| t.focus.clone());
            let mut tabs: Vec<crate::layout::Tab> = tabs
                .into_iter()
                .filter_map(|mut tab| {
                    let root = tab.root.clone().retain(&|pane| self.panes.contains_key(pane) || self.open_check(pane))?;
                    tab.focus = root.panes().into_iter().next()?;
                    tab.root = root;
                    Some(tab)
                })
                .collect();
            if tabs.is_empty() {
                continue;
            }
            if let Some(tab) = tabs.first_mut() {
                if revision.is_none() {
                    // Panes the TUI added to this project stay, stacked onto
                    // the mirrored layout's focused pane.
                    for pane in current.iter().filter(|p| !wanted.contains(*p) && self.panes.contains_key(*p)) {
                        let focus = tab.focus.clone();
                        tab.root.stack_onto(&focus, pane.clone());
                    }
                    let focus = tab.focus.clone();
                    tab.root.reveal(&focus);
                } else {
                    // The server's tree as it is: its shown tabs; the focus
                    // stays, else the shared focus, else the first pane.
                    let shared_focus = self
                        .shared
                        .focus
                        .as_ref()
                        .filter(|f| f.project_id == p.id)
                        .and_then(|f| f.pane.clone())
                        .map(|id| PaneRef { host: host.clone(), id });
                    let shown = |root: &Node, f: &PaneRef| {
                        root.leaf_of(f).is_some_and(|(panes, active)| panes.get(active) == Some(f))
                    };
                    let focus = [kept_focus, shared_focus]
                        .into_iter()
                        .flatten()
                        .find(|f| shown(&tab.root, f))
                        .or_else(|| tab.root.panes().into_iter().find(|f| shown(&tab.root, f)));
                    if let Some(focus) = focus {
                        tab.focus = focus;
                    }
                }
            }
            for pane in tabs.iter().flat_map(|t| t.root.panes()) {
                if !self.panes.contains_key(&pane) {
                    self.open(&pane);
                }
            }
            if let Some(board) = board_tab {
                if let Some(tab) = tabs.first_mut() {
                    tab.name = board::TERMINALS_TAB.into();
                    tab.named = true;
                }
                tabs.push(crate::layout::Tab {
                    name: board::BOARD_TAB.into(),
                    named: true,
                    root: Node::leaf(board.clone()),
                    focus: board,
                    zoom: false,
                });
            }
            match existing {
                Some(w) => {
                    let ws = &mut self.layout.workspaces[w];
                    let zoom = ws.tabs.first().is_some_and(|t| t.zoom);
                    ws.active = ws.active.min(tabs.len() - 1);
                    ws.tabs = tabs;
                    if let Some(tab) = ws.tabs.first_mut() {
                        tab.zoom = zoom && revision.is_some();
                    }
                    if !p.name.is_empty() {
                        ws.name = p.name.clone();
                    }
                    if !p.path.is_empty() {
                        ws.cwd = Some(p.path.clone());
                    }
                }
                None => {
                    self.layout.add_project_workspace(&p.id, &p.name, &p.path, tabs);
                }
            }
            changed = true;
        }
        let ids: HashSet<String> = projects.iter().map(|p| p.id.clone()).collect();
        let before = self.layout.workspaces.len();
        let active_project = self.layout.workspace().and_then(|w| w.project.clone());
        self.layout
            .workspaces
            .retain(|w| w.project.as_ref().is_none_or(|id| ids.contains(id)));
        if self.layout.workspaces.len() != before {
            self.layout.active = active_project
                .and_then(|id| self.layout.project_workspace(&id))
                .unwrap_or(0)
                .min(self.layout.workspaces.len().saturating_sub(1));
            changed = true;
        }
        if changed {
            self.layout_changed();
            // New workspaces of zoomed server projects start zoomed.
            let zoomed = self.shared.zoomed.clone();
            self.take_zoom(zoomed);
        }
    }

    /// Whether a pane of the project mirror can be attached (running here).
    fn open_check(&self, pane: &PaneRef) -> bool {
        self.is_board(pane) || self.info(pane).is_some_and(|i| !i.exited && !i.dormant)
    }

    /// Open a NotMux project: its workspace, or a new one with a shell in
    /// the project's directory.
    pub(crate) fn activate_project(&mut self, id: &str) {
        if let Some(w) = self.layout.project_workspace(id) {
            self.switch_workspace(w);
            return;
        }
        let Some(project) = self.projects.project(id).cloned() else {
            return;
        };
        let Some(local) = self.machines.iter().position(|m| m.origin == Origin::Local) else {
            self.say("projects open on this machine");
            return;
        };
        self.new_workspace_in(local, Some(project.path.clone()));
        if let Some(ws) = self.layout.workspace_mut() {
            ws.project = Some(project.id.clone());
            ws.name = project.name.clone();
            ws.named = true;
        }
        self.layout_changed();
    }

    /// What the sidebar's top list offers, in order: the app's projects,
    /// then this client's own workspaces.
    pub(crate) fn space_items(&self) -> Vec<SpaceItem> {
        let mut items: Vec<SpaceItem> = self
            .projects
            .rows
            .iter()
            .filter_map(|r| match r {
                crate::projects::Row::Project(p) => Some(SpaceItem::Project(p.id.clone())),
                crate::projects::Row::Folder { .. } => None,
            })
            .collect();
        items.extend(
            self.layout
                .workspaces
                .iter()
                .enumerate()
                .filter(|(_, w)| w.project.is_none())
                .map(|(i, _)| SpaceItem::Workspace(i)),
        );
        items
    }

    fn activate_item(&mut self, item: &SpaceItem) {
        match item {
            SpaceItem::Project(id) => self.activate_project(id),
            SpaceItem::Workspace(w) => self.switch_workspace(*w),
        }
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

    /// Make sure the terminal is shown here (its server sends its surface);
    /// a restorable one is started again. `false` when that is not
    /// possible.
    fn open(&mut self, pane: &PaneRef) -> bool {
        if self.panes.contains_key(pane) || self.is_board(pane) {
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
            _ => match client.subscribe(&pane.id) {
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
        // The server resumes the terminal's recorded agent conversation
        // itself when it restarts a restorable terminal (on every machine),
        // so nothing is typed here.
        client.spawn_shown(&info.terminal_id, spec, false, info.size)
    }

    /// Show a terminal this client subscribed to (or started shown); its
    /// surfaces arrive as events.
    fn add_pane(
        &mut self,
        pane: PaneRef,
        client: &Arc<ServerClient>,
        info: &TerminalInfo,
        sent_size: Option<TermSize>,
    ) {
        let term = Arc::new(ShownTerminal::new(client.clone(), &info.terminal_id));
        self.panes.insert(
            pane,
            Pane {
                term,
                sent_size,
                size: info.size,
                lost: false,
                added: Instant::now(),
            },
        );
    }

    pub(crate) fn say(&mut self, message: impl Into<String>) {
        self.message = Some((message.into(), Instant::now()));
    }

    fn layout_changed(&mut self) {
        self.layout_changed = Some(Instant::now());
    }

    /// The sidebar width: the dragged one, else `ui.sidebar_width`, within
    /// `ui.sidebar_min_width`..`ui.sidebar_max_width`.
    pub(crate) fn sidebar_width(&self) -> u16 {
        let ui = &self.config.ui;
        self.layout
            .sidebar_width
            .unwrap_or(ui.sidebar_width)
            .clamp(ui.sidebar_min_width, ui.sidebar_max_width)
    }

    /// The share of the sidebar the spaces take.
    pub(crate) fn sidebar_split(&self) -> f32 {
        self.layout.sidebar_split.unwrap_or(SIDEBAR_SPLIT).clamp(0.1, 0.9)
    }

    /// A press on the sidebar chrome: its edge (drag the width; a double
    /// click restores the default) or the section rule. False elsewhere.
    fn chrome_press(&mut self, at: Position) -> bool {
        if self.view.sidebar_divider.contains(at) {
            let now = Instant::now();
            let double = self.last_divider_click.is_some_and(|last| now.duration_since(last) <= DOUBLE_CLICK);
            self.last_divider_click = Some(now);
            if double {
                self.layout.sidebar_width = None;
                self.layout_changed();
            } else {
                self.chrome_drag = Some(ChromeDrag::SidebarWidth);
                self.chrome_drag_to(at);
            }
            return true;
        }
        if self.view.section_divider.contains(at) {
            self.chrome_drag = Some(ChromeDrag::SidebarSection);
            self.chrome_drag_to(at);
            return true;
        }
        false
    }

    /// Follow a chrome drag (herdr's `set_sidebar_width_from_column` and
    /// `set_sidebar_section_from_row`).
    fn chrome_drag_to(&mut self, at: Position) {
        match self.chrome_drag {
            Some(ChromeDrag::SidebarWidth) => {
                let ui = &self.config.ui;
                let width = at.x.saturating_add(1).clamp(ui.sidebar_min_width, ui.sidebar_max_width);
                self.layout.sidebar_width = Some(width);
            }
            Some(ChromeDrag::SidebarSection) => {
                let body = self.view.sidebar_body;
                if body.height > 0 {
                    let ratio = f32::from(at.y.saturating_sub(body.y)) / f32::from(body.height);
                    self.layout.sidebar_split = Some(ratio.clamp(0.1, 0.9));
                }
            }
            None => {}
        }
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
        match client.spawn_shown(&terminal_id, spec, false, size) {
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
        if let Some(focus) = self.focused()
            && self.backed(&focus).is_some()
        {
            self.tab_shared(&focus);
            return;
        }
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
        let before = self.focused();
        self.new_tab();
        if self.config.ui.prompt_new_tab_name
            && let Some(pane) = self.focused()
            && Some(&pane) != before.as_ref()
        {
            self.mode = Mode::Prompt {
                field: TextField::with_text(&self.pane_label(&pane)),
                purpose: Prompt::RenamePane(pane),
            };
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
            if local {
                self.share_own_workspaces();
            }
        }
    }

    fn split(&mut self, vertical: bool) {
        let Some(focus) = self.focused() else {
            self.new_tab();
            return;
        };
        if self.backed(&focus).is_some() {
            self.split_shared(&focus, vertical);
            return;
        }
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
            self.share_focus();
            dirty |= self.drain_lists();
            dirty |= self.drain_resources();
            dirty |= self.drain_app_actions();
            dirty |= self.deliver_notices();
            dirty |= self.tick_git_panel();
            dirty |= self.update_flashes();
            if self.projects_checked.elapsed() >= Duration::from_secs(2) {
                self.projects_checked = Instant::now();
                self.projects.refresh();
                self.sync_projects();
                dirty = true;
            }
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
            // SIGTERM / SIGHUP / SIGINT (a kill, the window closed) or a tty
            // that hung up without a signal: leave like a detach, so the
            // terminal is restored and the layout saved.
            if self.exit.is_none()
                && (crate::signals::requested() || crate::signals::terminal_hung_up())
            {
                self.exit = Some(Exit::Detached);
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
                // ratatui only hides the cursor; park it like herdr does.
                if let Some(at) = self.view.hidden_cursor {
                    terminal.set_cursor_position(at)?;
                }
                self.place_images();
                self.mark_visible_seen();
                if self.assert_sizes {
                    self.assert_sizes = false;
                    self.sizes_asserted = Some(Instant::now());
                }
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
                ClientEvent::Surface(frame) => {
                    let Some(pane_ref) = self.pane_ref(index, &frame.terminal_id) else {
                        continue;
                    };
                    if let Some(pane) = self.panes.get(&pane_ref)
                        && !pane.term.apply(frame)
                    {
                        // A frame went missing: start over from a complete one.
                        pane.term.resubscribe();
                    }
                }
                ClientEvent::Image {
                    terminal_id,
                    id,
                    image,
                } => {
                    if let Some(pane_ref) = self.pane_ref(index, &terminal_id)
                        && let Some(pane) = self.panes.get(&pane_ref)
                    {
                        pane.term.set_image(id, image);
                    }
                }
                // This client shows surfaces; it never attaches to the raw
                // output.
                ClientEvent::Data { .. } => {}
                ClientEvent::Exited {
                    terminal_id,
                    exit_code,
                } => self.on_exit(index, &terminal_id, exit_code),
                ClientEvent::Resized { terminal_id, size } => {
                    let Some(pane) = self.pane_ref(index, &terminal_id) else {
                        continue;
                    };
                    if let Some(pane) = self.panes.get_mut(&pane) {
                        pane.size = size;
                    }
                }
                ClientEvent::Extension { body } => {
                    if !self.on_layout_event(index, &body) {
                        self.on_orchestration_event(index, &body);
                    }
                }
                ClientEvent::Reconnected => {
                    if let Some(down) = self.down.get_mut(index) {
                        *down = false;
                    }
                    // Possibly a new server (an upgrade).
                    self.machines[index].client.cell_size(self.cell.0, self.cell.1);
                    if Some(index) == self.local_index() {
                        self.fetch_shared();
                        self.sync_projects();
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

    /// An event of a server's agent orchestration. The server places worker
    /// panes in the project's tree; it arrives as a layout event.
    fn on_orchestration_event(&mut self, index: usize, body: &str) {
        use notmux_core::orchestration::OrchestrationEvent;
        match serde_json::from_str::<OrchestrationEvent>(body) {
            Ok(OrchestrationEvent::PaneInserted { .. }) => {}
            // `notmux agent focus`: show and focus that terminal here.
            Ok(OrchestrationEvent::Focus { terminal_id }) => {
                if let Some(pane) = self.pane_ref(index, &terminal_id)
                    && self.layout.locate(&pane).is_some()
                {
                    self.focus_pane(&pane);
                }
            }
            Ok(OrchestrationEvent::Run { view }) => self.board_changed(&view.run.project_id),
            Ok(OrchestrationEvent::Board { project_id }) => self.board_changed(&project_id),
            Ok(OrchestrationEvent::PaneRemoved { .. }) => {}
            Err(e) => log::debug!("tui: unknown orchestration event: {e}"),
        }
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
        if let Some(project) = self.backed(&pane) {
            self.exited_shared(&pane, &project);
        }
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
    fn drain_resources(&mut self) -> bool {
        let mut changed = false;
        while let Ok((index, usage)) = self.resource_answers.try_recv() {
            if let Some(slot) = self.resources.get_mut(index)
                && *slot != usage
            {
                *slot = usage;
                changed = true;
            }
        }
        changed
    }

    /// The resource usage of the focused terminal's machine, while it is
    /// connected (the status bar).
    pub(crate) fn current_resources(&self) -> Option<&ResourceUsage> {
        let index = self.current_machine();
        if self.down.get(index).copied().unwrap_or(true) {
            return None;
        }
        self.resources.get(index)?.as_ref()
    }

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
        // No workspace left (the last pane closed): as in herdr, none is
        // opened; the middle offers to start a terminal.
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
                self.completions.remove(&pane);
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
            // Idle and done are both a finished turn: a move between them
            // keeps the badge.
            if !finished {
                self.completions.remove(&pane);
            } else if matches!(previous, Some(AgentStatus::Working | AgentStatus::Blocked)) {
                self.completions.insert(pane.clone());
            }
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
        let mut want: Vec<(crate::kitty::Shown, Option<notmux_terminal::kitty_graphics::Image>)> = Vec::new();
        // Dialogs cover panes completely enough: hide images under them.
        let covered = !matches!(self.mode, Mode::Terminal | Mode::Prefix | Mode::Copy(_) | Mode::Resize | Mode::Navigate { .. });
        if !covered && self.popup.is_none() {
            for (pane_ref, _, content) in self.view.panes.clone() {
                let Some(pane) = self.panes.get(&pane_ref) else {
                    continue;
                };
                // The server's graphics of the terminal, as of its surface.
                let (top, placements, images) = pane.term.with_graphics(|graphics, images| {
                    (graphics.top, graphics.placements.clone(), images.clone())
                });
                if placements.is_empty() {
                    continue;
                }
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

    /// The directories of local workspaces and the app's projects (their
    /// branch line in the sidebar), for the git watcher.
    fn watch_git(&self) {
        let mut dirs: Vec<String> = (0..self.layout.workspaces.len())
            .filter_map(|w| self.workspace_dir(w))
            .collect();
        for row in &self.projects.rows {
            if let crate::projects::Row::Project(project) = row
                && !project.path.is_empty()
                && !dirs.contains(&project.path)
            {
                dirs.push(project.path.clone());
            }
        }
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

    /// notherdr's attention badge of a pane: "Needs input" while the agent
    /// is blocked, "Turn Complete" until the finished turn is acknowledged.
    pub(crate) fn badge(&self, pane: &PaneRef) -> Option<AgentStatus> {
        if self.raw_status.get(pane) == Some(&AgentStatus::Blocked) {
            Some(AgentStatus::Blocked)
        } else if self.completions.contains(pane) {
            Some(AgentStatus::Done)
        } else {
            None
        }
    }

    /// Start a frame flash for every pane whose badge just appeared and end
    /// finished ones. `true` while a flash runs (it needs redraws).
    fn update_flashes(&mut self) -> bool {
        let flash = self.config.ui.flash_panes;
        let panes: Vec<PaneRef> = self.panes.keys().cloned().collect();
        for pane in panes {
            let badge = self.badge(&pane);
            let had = self.badged.insert(pane.clone(), badge.is_some());
            match (had, badge) {
                (Some(false), Some(status)) if flash => {
                    self.flashes.insert(pane, (Instant::now(), status));
                }
                (_, None) => {
                    self.flashes.remove(&pane);
                }
                _ => {}
            }
        }
        self.badged.retain(|pane, _| self.panes.contains_key(pane));
        self.flashes
            .retain(|pane, (start, _)| self.panes.contains_key(pane) && start.elapsed().as_secs_f32() < FLASH_DURATION);
        !self.flashes.is_empty()
    }

    /// The state whose colour a pane's blinking frame shows right now.
    pub(crate) fn flash(&self, pane: &PaneRef) -> Option<AgentStatus> {
        self.flashes
            .get(pane)
            .filter(|(start, _)| flash_lit(start.elapsed().as_secs_f32()))
            .map(|(_, status)| *status)
    }

    /// A key or click went into the pane: its finished turn is seen.
    pub(crate) fn acknowledge(&mut self, pane: &PaneRef) {
        self.completions.remove(pane);
    }

    /// The most urgent agent state in a workspace.
    pub(crate) fn workspace_status(&self, workspace: usize) -> Option<AgentStatus> {
        let ws = self.layout.workspaces.get(workspace)?;
        ws.panes()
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
        let input = matches!(event, Event::Key(_) | Event::Paste(_) | Event::Mouse(_));
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.handle_key(key),
            Event::Paste(text) if self.git_paste(&text) => {}
            Event::Paste(text) => self.paste(&text),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            _ => {}
        }
        if input
            && self.sizes_asserted.is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
        {
            self.assert_sizes = true;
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
                let pasted = self.focused_pane().map(|(pane_ref, pane)| {
                    pane.term.send_paste(text);
                    pane_ref.clone()
                });
                if let Some(pane_ref) = pasted {
                    self.completions.remove(&pane_ref);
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
                } else if self.git_key(&key) {
                    // The Git panel has the focus (notherdr's `git_key`).
                    std::mem::replace(&mut self.mode, Mode::Terminal)
                } else {
                    self.send_key(&key);
                    // A board pane may have opened a prompt.
                    std::mem::replace(&mut self.mode, Mode::Terminal)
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
                    // The question is answered.
                    self.message = None;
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
        if let Some(focus) = self.focused()
            && self.is_board(&focus)
        {
            self.board_key(&focus, key);
            return;
        }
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
            let pane_ref = pane_ref.clone();
            self.completions.remove(&pane_ref);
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
        // A hidden tab of a shared stack: the server shows it everywhere.
        let hidden = self.layout.locate(pane).is_some_and(|(w, t)| {
            self.layout.workspaces[w].tabs[t]
                .root
                .leaf_of(pane)
                .is_some_and(|(panes, active)| panes.get(active) != Some(pane))
        });
        self.remember_focus();
        if self.layout.focus(pane) {
            self.layout_changed();
        }
        if hidden && self.backed(pane).is_some() {
            let _ = self.pane_op(notmux_layout::shared::PaneOp::Focus { pane: pane.id.clone() });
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
        if self.backed(&focus).is_some() {
            let _ = self.pane_op(notmux_layout::shared::PaneOp::Swap {
                pane: focus.id.clone(),
                target: other.id.clone(),
            });
            return;
        }
        if let Some(tab) = self.layout.active_tab_mut() {
            tab.root.swap(&focus, &other);
        }
        self.layout_changed();
    }

    fn resize_focused(&mut self, direction: Direction) {
        let Some(focus) = self.focused() else {
            return;
        };
        if self.backed(&focus).is_some() {
            self.resize_shared(&focus, direction);
            return;
        }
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

    /// Show tab `index` of the focused pane's stack (tabs are stacked panes;
    /// there is no tab bar above the panes).
    fn switch_tab(&mut self, index: usize) {
        if let Some((panes, active)) = self.layout.focused_stack()
            && index != active
            && let Some(pane) = panes.get(index).cloned()
        {
            self.focus_pane(&pane);
        }
    }

    fn step_tab(&mut self, forward: bool) {
        let Some((panes, active)) = self.layout.focused_stack() else {
            return;
        };
        let n = panes.len();
        if n > 1 {
            let next = if forward { (active + 1) % n } else { (active + n - 1) % n };
            self.switch_tab(next);
        }
    }

    fn move_tab(&mut self, forward: bool) {
        let Some(focus) = self.focused() else {
            return;
        };
        if self.backed(&focus).is_some() {
            // Reordering is a move onto a neighbouring tab (it lands after
            // its target).
            let Some((panes, index)) = self.layout.focused_stack() else {
                return;
            };
            let (pane, target) = match (forward, index) {
                (true, i) if i + 1 < panes.len() => (focus.clone(), panes[i + 1].clone()),
                (false, i) if i >= 2 => (focus.clone(), panes[i - 2].clone()),
                (false, 1) => (panes[0].clone(), focus.clone()),
                _ => return,
            };
            let _ = self.pane_op(notmux_layout::shared::PaneOp::Move {
                pane: pane.id,
                target: target.id,
                zone: notmux_layout::shared::Zone::Stack,
            });
            return;
        }
        let moved = self
            .layout
            .active_tab_mut()
            .is_some_and(|tab| tab.root.reorder(&focus, forward));
        if moved {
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
        // Closing a board tab only leaves it (it has no terminal).
        if board::board_tab_project(&pane.id).is_some() {
            self.leave_board_tab(pane);
            return;
        }
        let Some(index) = self.machine_index(&pane.host) else {
            return;
        };
        if let Some(project) = self.backed(pane) {
            self.close_shared(pane, &project);
            return;
        }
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
            Confirm::CloseWorkspace(w) => {
                for pane in self.layout.close_workspace(w) {
                    self.kill(&pane);
                }
            }
            Confirm::CloseWorktree(id, merge) => {
                let name = self.projects.project(&id).map(|p| p.name.clone()).unwrap_or_default();
                let (doing, done) = if merge {
                    (format!("merging and closing {name}…"), format!("{name} merged and closed"))
                } else {
                    (format!("closing {name}…"), format!("{name} closed"))
                };
                self.send_app_action(ActionRequest::CloseWorktree { project_id: id, merge }, doing, done);
            }
            Confirm::CloseProject(id) => self.close_project_panes(&id),
        }
        self.layout_changed();
    }

    /// The app project a new worktree of project `id` belongs to: a main
    /// project in a git repository itself, a worktree's main project.
    fn worktree_owner(&self, id: &str) -> Option<String> {
        let project = self.projects.project(id)?;
        let main = match &project.parent {
            Some(parent) => self.projects.project(parent)?,
            None => project,
        };
        notmux_git::is_git_repo(Path::new(&main.path)).then(|| main.id.clone())
    }

    /// The app's "Create Worktree...": ask for the branch.
    fn ask_worktree_branch(&mut self, project_id: String) {
        self.mode = Mode::Prompt {
            purpose: Prompt::CreateWorktree(project_id),
            field: TextField::default(),
        };
    }

    /// The app's "Close Worktree" asks first (its dialog); always, as it
    /// can lose work.
    fn ask_close_worktree(&mut self, project_id: String, merge: bool) {
        let Some(project) = self.projects.project(&project_id) else {
            return;
        };
        let dirty = notmux_git::has_uncommitted_changes(Path::new(&project.path));
        let question = match (merge, dirty) {
            (true, _) => format!("merge {} into its main branch and close it? y to confirm", project.name),
            (false, true) => format!(
                "close {} and lose its uncommitted changes? y to confirm",
                project.name
            ),
            (false, false) => format!("close worktree {}? y to confirm", project.name),
        };
        self.say(question);
        self.mode = Mode::Confirm(Confirm::CloseWorktree(project_id, merge));
    }

    /// The app's "Create Worktree..." with `branch` (a new one unless the
    /// repository has it).
    fn create_app_worktree(&mut self, project_id: String, branch: String) {
        let Some(project) = self.projects.project(&project_id) else {
            return;
        };
        let create_branch = !notmux_git::list_branches(Path::new(&project.path)).contains(&branch);
        let doing = format!("creating worktree {branch}…");
        let done = format!("worktree {branch} created");
        self.send_app_action(
            ActionRequest::CreateWorktree {
                project_id,
                branch,
                create_branch,
            },
            doing,
            done,
        );
    }

    /// Hand an action to the NotMux app of this machine through the session
    /// server (as apps on other machines do), on a thread: worktrees take a
    /// while. The answer comes back as a message; the project list shows
    /// the change once the app saved it.
    fn send_app_action(&mut self, action: ActionRequest, doing: String, done: String) {
        use notmux_core::remote_project::{ProjectEnvelope, ProjectRequest, ProjectResponse};
        let Some(index) = self.local_index() else {
            self.say("no local session server");
            return;
        };
        let body = match serde_json::to_string(&ProjectEnvelope::new(ProjectRequest::Action { action })) {
            Ok(body) => body,
            Err(e) => {
                self.say(format!("cannot encode the request: {e}"));
                return;
            }
        };
        let client = self.machines[index].client.clone();
        let tx = self.app_action_tx.clone();
        self.say(doing);
        let spawned = std::thread::Builder::new().name("tui-app-action".into()).spawn(move || {
            let message = match client.extension(&body, APP_ACTION_TIMEOUT) {
                Ok(answer) => match serde_json::from_str::<ProjectResponse>(&answer) {
                    Ok(ProjectResponse::Ok { .. }) => done,
                    Ok(ProjectResponse::Error { message }) => message,
                    Ok(_) | Err(_) => "unexpected answer from the session server".to_string(),
                },
                Err(e) => format!("{e:#}"),
            };
            let _ = tx.send(message);
        });
        if let Err(e) = spawned {
            self.say(format!("cannot start the request: {e}"));
        }
    }

    /// Answers of actions handed to the app.
    fn drain_app_actions(&mut self) -> bool {
        let mut changed = false;
        while let Ok(message) = self.app_action_answers.try_recv() {
            self.say(message);
            self.projects.refresh();
            self.sync_projects();
            changed = true;
        }
        changed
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
                // In an app project the app makes it (its hooks, a project
                // under the main one); elsewhere a plain git worktree.
                let project = self.layout.workspace().and_then(|w| w.project.clone());
                if let Some(main) = project.and_then(|id| self.worktree_owner(&id)) {
                    self.ask_worktree_branch(main);
                    return;
                }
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
                let active = self.layout.active;
                let project = self.layout.workspace().and_then(|w| w.project.clone());
                let cursor = self
                    .space_items()
                    .iter()
                    .position(|item| match item {
                        SpaceItem::Project(id) => project.as_ref() == Some(id),
                        SpaceItem::Workspace(w) => *w == active,
                    })
                    .unwrap_or(0);
                self.mode = Mode::Navigate { cursor }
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
            // A tab is a stacked pane: renaming or closing a tab is renaming
            // or closing that pane.
            Action::RenameTab => self.do_action(Action::RenamePane),
            Action::PreviousTab => self.step_tab(false),
            Action::NextTab => self.step_tab(true),
            Action::MoveTabPrevious => self.move_tab(false),
            Action::MoveTabNext => self.move_tab(true),
            Action::SwitchTab(n) => self.switch_tab(usize::from(n).saturating_sub(1)),
            Action::SwitchWorkspace(n) => self.switch_workspace(usize::from(n).saturating_sub(1)),
            Action::CloseTab => self.do_action(Action::ClosePane),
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
                if let Some(pane) = self.focused()
                    && self.zoom_shared(&pane)
                {
                    return;
                }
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
            Action::OpenBoard => self.open_board(),
            Action::ToggleGitPanel => self.toggle_git_panel(),
            Action::Command(index) => self.run_command(index),
        }
    }

    fn navigate_key(&mut self, key: KeyEvent, cursor: usize) {
        let items = self.space_items();
        let n = items.len().max(1);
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
                if let Some(item) = items.get(cursor) {
                    self.activate_item(item);
                }
                Mode::Terminal
            }
            KeyCode::Char(c @ '1'..='9') => {
                if let Some(item) = items.get(usize::from(c as u8 - b'1')) {
                    self.activate_item(item);
                }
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
            Prompt::RenamePane(pane) => {
                let name = text.trim().to_string();
                if name.is_empty() {
                    self.layout.pane_names.remove(&pane.key());
                } else {
                    self.layout.pane_names.insert(pane.key(), name.clone());
                }
                // A pane of a server project: every client shows the name.
                self.rename_shared(&pane, (!name.is_empty()).then_some(name));
            }
            Prompt::NewWorktree => {
                if !text.is_empty() {
                    self.create_worktree(&text);
                }
            }
            Prompt::CreateWorktree(project_id) => {
                let branch = text.trim().to_string();
                if !branch.is_empty() {
                    self.create_app_worktree(project_id, branch);
                }
            }
            board @ (Prompt::BoardAdd(_) | Prompt::BoardRename(..) | Prompt::BoardBody(..)) => {
                self.board_prompt_done(board, text)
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

    /// notherdr's global menu, opened from the sidebar's `menu` launcher:
    /// its entries, plus the board (NotMux's addition).
    fn toggle_global_menu(&mut self) {
        if matches!(&self.mode, Mode::Menu(menu) if menu.title == GLOBAL_MENU) {
            self.mode = Mode::Terminal;
            return;
        }
        let items: Vec<(String, MenuAction)> = vec![
            ("settings".into(), MenuAction::Run(None, Action::Settings)),
            ("keybinds".into(), MenuAction::Run(None, Action::Help)),
            ("reload config".into(), MenuAction::Run(None, Action::ReloadConfig)),
            ("Git changes".into(), MenuAction::Run(None, Action::ToggleGitPanel)),
            ("Board".into(), MenuAction::Run(None, Action::OpenBoard)),
            ("detach".into(), MenuAction::Run(None, Action::Detach)),
        ];
        // Above the launcher, its right edge on the launcher's (herdr).
        let launcher = self.view.menu_launcher;
        let width = items.iter().map(|(t, _)| t.chars().count()).max().unwrap_or(8) as u16 + 4;
        let height = items.len() as u16 + 2;
        let at = Position::new(
            launcher.right().saturating_sub(width),
            launcher.y.saturating_sub(height),
        );
        self.mode = Mode::Menu(Menu {
            title: GLOBAL_MENU.into(),
            items,
            at,
            cursor: 0,
        });
    }

    fn reload_config(&mut self) {
        let (mut config, problems) = config::Config::load(&self.config.dir);
        config.app_theme = self.config.app_theme.clone();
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
                match client.spawn_shown(&terminal_id, spec, false, size) {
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
        let info = match client.spawn_shown(&terminal_id, SpawnSpec::Exact { command }, false, size) {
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
        match client.spawn_shown(&terminal_id, spec, false, size) {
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
            MenuAction::RunOnWorkspace(w, action) => {
                self.switch_workspace(w);
                self.do_action(action);
            }
            MenuAction::RunOnProject(id, action) => {
                self.activate_project(&id);
                self.do_action(action);
            }
            MenuAction::FocusProject(id) => self.activate_project(&id),
            MenuAction::CopyPath(path) => self.copy_to_clipboard(&path),
            MenuAction::ToggleWorktrees(id) => self.toggle_worktree_group(&id),
            MenuAction::Board(pane, command) => {
                self.focus_pane(&pane);
                self.board_command(&pane, command);
            }
            MenuAction::CreateWorktree(id) => self.ask_worktree_branch(id),
            MenuAction::CloseWorktree(id, merge) => self.ask_close_worktree(id, merge),
            MenuAction::CloseProject(id) => {
                let name = self.projects.project(&id).map(|p| p.name.clone()).unwrap_or_default();
                let n = self.project_panes(&id);
                self.ask(
                    Confirm::CloseProject(id),
                    format!("close project {name} and kill its {n} pane(s)? y to confirm"),
                );
            }
            MenuAction::RightClickToPane(pane, to_pane) => self.set_right_click(&pane, to_pane),
            MenuAction::ClearPaneName(pane) => {
                self.layout.pane_names.remove(&pane.key());
                self.rename_shared(&pane, None);
                self.layout_changed();
            }
            MenuAction::Theme(name) => {
                if name == "notmux" || Palette::named(name).is_some() {
                    self.config.theme.name = name.to_string();
                    self.palette = self.config.palette();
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

    /// The pointer shape for the mouse at `at`, as the app shows it: a
    /// resize arrow over a split separator (and while one is dragged), a
    /// closed hand while a tab is dragged, the hand over what a click
    /// opens, the arrow elsewhere (also over terminals).
    fn pointer_at(&self, at: Position) -> &'static str {
        let resize = |vertical: bool| if vertical { "ew-resize" } else { "ns-resize" };
        if let Some(handle) = &self.drag {
            return resize(handle.vertical);
        }
        match self.chrome_drag {
            Some(ChromeDrag::SidebarWidth) => return "ew-resize",
            Some(ChromeDrag::SidebarSection) => return "ns-resize",
            None => {}
        }
        if self.tab_drag.as_ref().is_some_and(|d| d.moved) || self.entry_drag.as_ref().is_some_and(|d| d.moved) {
            return "grabbing";
        }
        let overlay = matches!(
            self.mode,
            Mode::Menu(_) | Mode::Goto(_) | Mode::Help { .. } | Mode::Prompt { .. } | Mode::Confirm(_)
        );
        if !overlay
            && let Some(handle) = self.view.splits.iter().find(|s| s.separator.contains(at))
        {
            return resize(handle.vertical);
        }
        if !overlay && self.view.sidebar_divider.contains(at) {
            return "ew-resize";
        }
        if !overlay && self.view.section_divider.contains(at) {
            return "ns-resize";
        }
        if !overlay && (self.view.menu_launcher.contains(at) || self.view.new_launcher.contains(at)) {
            return "pointer";
        }
        if !overlay && let Some(shape) = self.git_pointer(at) {
            return shape;
        }
        if self.hit_at(at).is_some() {
            return "pointer";
        }
        "default"
    }

    /// Ask the outer terminal for the pointer shape (OSC 22) when it
    /// changes. Terminals without OSC 22 ignore the sequence.
    fn update_pointer(&mut self, at: Position) {
        let shape = self.pointer_at(at);
        if shape != self.pointer {
            self.pointer = shape;
            set_pointer(shape);
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        let at = Position::new(mouse.column, mouse.row);
        self.mouse_event(mouse);
        // After the event: a press may start a drag, a release ends it.
        self.update_pointer(at);
    }

    fn mouse_event(&mut self, mouse: MouseEvent) {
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
        // The Git panel next (notherdr's `git_mouse`): its parts, its edge,
        // its scrollbar; a press elsewhere takes the focus from it.
        if self.chrome_drag.is_none() && self.git_mouse(&mouse) {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if self.chrome_press(at) => {}
            MouseEventKind::Down(button) => self.mouse_down(button, at, &mouse),
            MouseEventKind::Drag(MouseButton::Left) if self.chrome_drag.is_some() => self.chrome_drag_to(at),
            MouseEventKind::Up(_) if self.chrome_drag.is_some() => {
                // Released: the width or split is kept with the layout.
                self.chrome_drag = None;
                self.layout_changed();
            }
            MouseEventKind::Drag(MouseButton::Left) if self.tab_drag.is_some() => {
                if let Some(drag) = &mut self.tab_drag {
                    drag.moved |= drag.at != at;
                    drag.at = at;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.entry_drag.is_some() => {
                if let Some(drag) = &mut self.entry_drag {
                    drag.moved |= drag.at.y != at.y;
                    drag.at = at;
                }
            }
            MouseEventKind::Up(_) if self.entry_drag.is_some() => {
                // Drop: before the entry under the pointer.
                if let Some(drag) = self.entry_drag.take()
                    && drag.moved
                    && let Some(before) = self.entry_drop_target(at)
                {
                    self.move_sidebar_entry(&drag.id, before.as_deref());
                }
            }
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
            MouseEventKind::Up(_) if self.tab_drag.is_some() => {
                // Drop: into the zone of the pane under the pointer.
                if let Some(drag) = self.tab_drag.take()
                    && drag.moved
                    && let Some((target, outer, _)) = self.pane_at(at)
                {
                    let zone = crate::layout::Zone::at(outer, at.x, at.y);
                    if self.backed(&drag.pane).is_some() {
                        use crate::layout::Zone as Local;
                        use notmux_layout::shared::Zone as Shared;
                        let zone = match zone {
                            Local::Center => Shared::Stack,
                            Local::Left => Shared::Left,
                            Local::Right => Shared::Right,
                            Local::Top => Shared::Up,
                            Local::Bottom => Shared::Down,
                        };
                        if drag.pane != target {
                            let _ = self.pane_op(notmux_layout::shared::PaneOp::Move {
                                pane: drag.pane.id.clone(),
                                target: target.id.clone(),
                                zone,
                            });
                        }
                    } else if self.layout.move_pane(&drag.pane, &target, zone) {
                        self.layout_changed();
                    }
                }
            }
            MouseEventKind::Up(button) => {
                // A separator of a shared tree, released: the server takes
                // the new sizes.
                if let Some(handle) = self.drag.take()
                    && let Some(pane) = self.focused()
                    && self.backed(&pane).is_some()
                {
                    self.divide_shared(&handle);
                }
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
            // "Send right-clicks to pane": a program reading the mouse gets
            // a plain right click on its content (herdr: a modifier still
            // opens the menu).
            if mouse.modifiers.is_empty()
                && let Some((pane, _, content)) = self.pane_at(at)
                && content.contains(at)
                && self.right_click_to_pane(&pane)
                && self.panes.get(&pane).is_some_and(|p| p.term.is_mouse_mode())
            {
                self.focus_pane(&pane);
                self.mouse_target = Some(pane.clone());
                self.forward_mouse(&pane, at, Some((button, true)), false);
                return;
            }
            self.context_menu(at, hit);
            return;
        }
        if button != MouseButton::Left {
            if let Some((pane, _, _)) = self.pane_at(at) {
                self.forward_mouse(&pane, at, Some((button, true)), false);
            }
            return;
        }
        if self.view.menu_launcher.contains(at) {
            self.toggle_global_menu();
            return;
        }
        if self.view.new_launcher.contains(at) {
            self.do_action(Action::NewWorkspace);
            return;
        }
        match hit {
            Some(Hit::GroupToggle(id)) => {
                self.toggle_worktree_group(&id);
                return;
            }
            Some(Hit::Project(id)) => {
                // Open it; a drag from a top-level one moves it.
                if self.projects.top.contains(&id) {
                    self.entry_drag = Some(EntryDrag {
                        id: id.clone(),
                        at,
                        moved: false,
                    });
                }
                self.activate_project(&id);
                return;
            }
            Some(Hit::Folder(id)) => {
                self.entry_drag = Some(EntryDrag { id, at, moved: false });
                return;
            }
            Some(Hit::Workspace(w)) => {
                self.switch_workspace(w);
                return;
            }
            Some(Hit::Agent(pane)) => {
                self.show(&pane);
                return;
            }
            Some(Hit::StackNew(pane)) => {
                self.focus_pane(&pane);
                self.new_tab_asked();
                return;
            }
            Some(Hit::StackTab(pane)) => {
                // Show it; a drag from here moves it (see Drag / Up).
                self.focus_pane(&pane);
                self.tab_drag = Some(TabDrag {
                    pane,
                    at,
                    moved: false,
                });
                return;
            }
            Some(Hit::BoardCard(pane, column, row)) => {
                self.focus_pane(&pane);
                self.board_click(&pane, column, row);
                return;
            }
            // The app's `+` on the planned column.
            Some(Hit::BoardPlan(pane)) => {
                self.focus_pane(&pane);
                self.board_command(&pane, board::BoardCommand::Plan);
                return;
            }
            Some(Hit::StartTerminal(project)) => {
                match project.filter(|id| self.projects.project(id).is_some()) {
                    Some(id) => self.activate_project(&id),
                    None => self.do_action(Action::NewWorkspace),
                }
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
        self.acknowledge(&pane);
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
            p.term.start_selection(col, i32::from(row), CellSide::Left);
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
            CellSide::Right,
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
            // The app's project menu, as far as the TUI can do it (names and
            // order as in notmux-views-sidebar's context menu).
            Some(Hit::Project(id) | Hit::GroupToggle(id)) => {
                let Some(project) = self.projects.project(&id) else {
                    return;
                };
                let mut items = vec![
                    ("Add Terminal".to_string(), MenuAction::RunOnProject(id.clone(), Action::NewTab)),
                    ("Copy Path".to_string(), MenuAction::CopyPath(project.path.clone())),
                    ("Focus Project".to_string(), MenuAction::FocusProject(id.clone())),
                ];
                match &project.parent {
                    // A worktree: as the app, back to its main project or
                    // closed (merged first or not, the close dialog's two
                    // answers).
                    Some(parent) => {
                        items.push(("Focus Parent Project".to_string(), MenuAction::FocusProject(parent.clone())));
                        items.push(("Merge & Close".to_string(), MenuAction::CloseWorktree(id.clone(), true)));
                        items.push(("Close Worktree".to_string(), MenuAction::CloseWorktree(id.clone(), false)));
                    }
                    None if notmux_git::is_git_repo(Path::new(&project.path)) => {
                        items.push(("Create Worktree...".to_string(), MenuAction::CreateWorktree(id.clone())));
                    }
                    None => {}
                }
                // herdr's group entry (the app folds by its arrow, no menu
                // entry to name it after).
                if project.worktrees > 0 {
                    let label = if project.collapsed { "Expand" } else { "Collapse" };
                    items.push((label.to_string(), MenuAction::ToggleWorktrees(id.clone())));
                }
                // As "close workspace": every pane of the project.
                if self.project_panes(&id) > 0 {
                    items.push(("Close Project".to_string(), MenuAction::CloseProject(id)));
                }
                (project.name.clone(), items)
            }
            Some(Hit::Workspace(w)) => (
                self.layout.workspaces.get(w).map(|ws| ws.name.clone()).unwrap_or_default(),
                vec![
                    ("rename workspace".to_string(), MenuAction::RunOnWorkspace(w, Action::RenameWorkspace)),
                    ("new tab".to_string(), MenuAction::RunOnWorkspace(w, Action::NewTab)),
                    ("close workspace".to_string(), MenuAction::RunOnWorkspace(w, Action::CloseWorkspace)),
                    ("new workspace".to_string(), MenuAction::Run(None, Action::NewWorkspace)),
                ],
            ),
            // The board's menus: a card's actions, a column's.
            Some(Hit::BoardCard(pane, column, row)) => {
                self.focus_pane(&pane);
                match self.board_card_menu(&pane, column, row) {
                    Some((title, items)) if !items.is_empty() => (title, items),
                    _ => return,
                }
            }
            Some(Hit::BoardColumn(pane, column)) => {
                self.focus_pane(&pane);
                match self.board_column_menu(&pane, column) {
                    Some(menu) => menu,
                    None => return,
                }
            }
            Some(Hit::BoardPlan(pane)) => {
                self.focus_pane(&pane);
                match self.board_column_menu(&pane, 0) {
                    Some(menu) => menu,
                    None => return,
                }
            }
            Some(Hit::StackTab(pane)) => (
                self.pane_label(&pane),
                vec![
                    ("rename tab".to_string(), MenuAction::Run(Some(pane.clone()), Action::RenamePane)),
                    ("new tab".to_string(), MenuAction::Run(Some(pane.clone()), Action::NewTab)),
                    ("split right".to_string(), MenuAction::Run(Some(pane.clone()), Action::SplitVertical)),
                    ("split down".to_string(), MenuAction::Run(Some(pane.clone()), Action::SplitHorizontal)),
                    ("close tab".to_string(), MenuAction::Run(Some(pane), Action::ClosePane)),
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
                let mut items = vec![
                    ("split right".to_string(), MenuAction::Run(some.clone(), Action::SplitVertical)),
                    ("split down".to_string(), MenuAction::Run(some.clone(), Action::SplitHorizontal)),
                    ("zoom".to_string(), MenuAction::Run(some.clone(), Action::Zoom)),
                    ("copy mode".to_string(), MenuAction::Run(some.clone(), Action::CopyMode)),
                    ("rename pane".to_string(), MenuAction::Run(some.clone(), Action::RenamePane)),
                ];
                if self.layout.pane_name(&pane).is_some() {
                    items.push(("clear pane name".to_string(), MenuAction::ClearPaneName(pane.clone())));
                }
                // herdr's passthrough; kept by the server, so only for its
                // panes. With it on, a right click with a modifier still
                // opens this menu.
                if self.backed(&pane).is_some() && !self.is_board(&pane) {
                    let to_pane = self.right_click_to_pane(&pane);
                    let label = if to_pane { "use notmux right-click menu" } else { "send right-clicks to pane" };
                    items.push((label.to_string(), MenuAction::RightClickToPane(pane.clone(), !to_pane)));
                }
                items.push(("close pane".to_string(), MenuAction::Run(some, Action::ClosePane)));
                (self.pane_label(&pane), items)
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
        if pane.lost || (pane.sent_size == Some(size) && !self.assert_sizes) {
            return;
        }
        pane.size = size;
        pane.sent_size = Some(size);
        if self.assert_sizes {
            self.machines[index].client.resize_active(&pane_ref.id, size);
        } else {
            self.machines[index].client.resize(&pane_ref.id, size);
        }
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
    fn the_frame_flash_blinks_twice_and_ends_dark() {
        let q = FLASH_DURATION / 4.0;
        let lit: Vec<bool> = [0.0, 0.5 * q, q, 1.5 * q, 2.0 * q, 2.5 * q, 3.0 * q, 3.9 * q, FLASH_DURATION, 5.0]
            .iter()
            .map(|t| flash_lit(*t))
            .collect();
        assert_eq!(lit, [false, true, true, true, false, true, true, false, false, false]);
    }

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
