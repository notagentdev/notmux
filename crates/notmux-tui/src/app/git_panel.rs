//! notherdr's Git changes panel (`client/shell/git_panel.rs`,
//! `git_panel_render.rs`, `git_history.rs`) for the checkout of the focused
//! workspace on this machine: files grouped as conflicts, tracked and
//! untracked, stage and unstage per file or all, a commit message and
//! commit, and the commit history. Git runs off the UI thread; the status is
//! asked again every 2 s while the panel is open.

use super::*;
use notmux_git::{FileStatus, WorkingFile};
use ratatui::buffer::Buffer;
use ratatui::style::{Modifier, Style};
use std::sync::mpsc::{self, Sender};

/// How often the status is asked again (herdr).
const POLL: Duration = Duration::from_secs(2);
/// History page size and the deepest offset herdr asks for.
const HISTORY_PAGE: usize = 50;
const HISTORY_MAX_OFFSET: usize = 100_000;
/// The panel's width bounds and default (herdr).
const MIN_WIDTH: u16 = 32;
const MAX_WIDTH: u16 = 72;
const DEFAULT_WIDTH: u16 = 44;
/// Below this main width the panel covers the panes instead (herdr).
const SIDE_MIN_MAIN: u16 = 57;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Focus {
    #[default]
    Terminal,
    List,
    Editor,
    Commit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Group(u8),
    File(usize),
    Commit(usize),
}

/// A changed file, as herdr's `GitFileInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitFile {
    pub(crate) path: String,
    pub(crate) index: Option<FileStatus>,
    pub(crate) worktree: Option<FileStatus>,
    pub(crate) conflict: bool,
    pub(crate) untracked: bool,
    pub(crate) added: Option<u64>,
    pub(crate) removed: Option<u64>,
}

impl GitFile {
    fn staged(&self) -> bool {
        self.index.is_some()
    }
    fn unstaged(&self) -> bool {
        self.worktree.is_some()
    }
    fn mutable(&self) -> bool {
        !self.conflict
    }
    fn group(&self) -> u8 {
        if self.conflict {
            0
        } else if self.untracked {
            2
        } else {
            1
        }
    }
    fn status_label(&self) -> &'static str {
        if self.conflict {
            "!"
        } else if self.untracked {
            "?"
        } else {
            self.index.or(self.worktree).map_or("M", |s| s.short_label())
        }
    }
}

/// A checkout's state, as herdr's `GitStatusInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    /// The checkout root: mutations run there, drafts are kept per root.
    pub(crate) root: String,
    pub(crate) branch: Option<String>,
    pub(crate) head: Option<String>,
    pub(crate) files: Vec<GitFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Commit {
    pub(crate) hash: String,
    pub(crate) subject: String,
    pub(crate) author: String,
    pub(crate) refs: String,
}

enum Msg {
    Status { generation: u64, result: Result<Status, String> },
    Mutation { generation: u64, root: String, message: Option<String>, result: Result<(), String> },
    History { generation: u64, offset: usize, result: Result<(Vec<Commit>, bool), String> },
}

#[derive(Default)]
pub(crate) struct Hits {
    pub(crate) area: Rect,
    pub(crate) editor: Rect,
    pub(crate) commit: Rect,
    pub(crate) close: Rect,
    pub(crate) changes_tab: Rect,
    pub(crate) history_tab: Rect,
    pub(crate) load_more: Rect,
    pub(crate) stage_all: Rect,
    pub(crate) unstage_all: Rect,
    pub(crate) divider: Rect,
    pub(crate) rows: Vec<(Rect, Row)>,
    pub(crate) list: Rect,
    pub(crate) scrollbar: Rect,
    /// Rows the list can scroll and rows it shows.
    pub(crate) scroll_metrics: Option<(usize, usize)>,
}

pub(crate) struct History {
    pub(crate) active: bool,
    context: Option<(String, Option<String>)>,
    generation: u64,
    pub(crate) entries: Vec<Commit>,
    loaded: bool,
    has_more: bool,
    want_more: bool,
    pending: bool,
    error: Option<String>,
    next: Instant,
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
}

impl Default for History {
    fn default() -> Self {
        Self {
            active: false,
            context: None,
            generation: 0,
            entries: Vec::new(),
            loaded: false,
            has_more: false,
            want_more: true,
            pending: false,
            error: None,
            next: Instant::now(),
            selected: 0,
            scroll: 0,
        }
    }
}

pub(crate) struct Panel {
    pub(crate) open: bool,
    pub(crate) width: u16,
    pub(crate) focus: Focus,
    /// The workspace directory the panel follows.
    target: Option<String>,
    generation: u64,
    pub(crate) status: Option<Status>,
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<String>,
    pending: bool,
    mutation_pending: bool,
    next: Instant,
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
    pub(crate) collapsed: [bool; 3],
    pub(crate) rows: Vec<Row>,
    pub(crate) staged: usize,
    drafts: HashMap<String, TextField>,
    pub(crate) hits: Hits,
    dragging: bool,
    scroll_drag: Option<u16>,
    pub(crate) totals: Option<(u64, u64)>,
    pub(crate) history: History,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl Default for Panel {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            open: false,
            width: DEFAULT_WIDTH,
            focus: Focus::Terminal,
            target: None,
            generation: 0,
            status: None,
            error: None,
            notice: None,
            pending: false,
            mutation_pending: false,
            next: Instant::now(),
            selected: 0,
            scroll: 0,
            collapsed: [false; 3],
            rows: Vec::new(),
            staged: 0,
            drafts: HashMap::new(),
            hits: Hits::default(),
            dragging: false,
            scroll_drag: None,
            totals: None,
            history: History::default(),
            tx,
            rx,
        }
    }
}

impl Panel {
    fn list_scroll_mut(&mut self) -> &mut usize {
        if self.history.active { &mut self.history.scroll } else { &mut self.scroll }
    }

    pub(crate) fn draft(&self) -> Option<&TextField> {
        self.drafts.get(&self.status.as_ref()?.root)
    }

    fn draft_mut(&mut self) -> Option<&mut TextField> {
        let root = self.status.as_ref()?.root.clone();
        Some(self.drafts.entry(root).or_insert_with(TextField::multiline))
    }

    pub(crate) fn busy(&self) -> bool {
        self.mutation_pending
    }

    pub(crate) fn can_mutate(&self) -> bool {
        !self.busy() && self.error.is_none() && self.status.is_some()
    }

    pub(crate) fn can_commit(&self) -> bool {
        self.can_mutate() && self.staged > 0 && self.draft().is_some_and(|d| !d.text().trim().is_empty())
    }

    /// The rows of the changes list: a heading per group, its files unless
    /// collapsed (herdr's `rebuild`).
    fn rebuild(&mut self) {
        self.rows.clear();
        self.staged = 0;
        self.totals = None;
        let Some(status) = &self.status else {
            return;
        };
        self.totals = status.files.iter().try_fold((0u64, 0u64), |(a, r), file| {
            Some((a.checked_add(file.added?)?, r.checked_add(file.removed?)?))
        });
        let mut group = None;
        for (index, file) in status.files.iter().enumerate() {
            self.staged += usize::from(file.staged());
            let next = file.group();
            if group != Some(next) {
                self.rows.push(Row::Group(next));
                group = Some(next);
            }
            if !self.collapsed[usize::from(next)] {
                self.rows.push(Row::File(index));
            }
        }
        self.selected = self.selected.min(status.files.len().saturating_sub(1));
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(1));
    }

    /// The panel's place: at the right of `main` when it is wide enough,
    /// else over the panes (herdr's `layout`). Returns the panel and the
    /// space left for the panes, or `None` when the panel is closed.
    pub(crate) fn place(&self, main: Rect) -> Option<(Rect, Rect, bool)> {
        if !self.open {
            return None;
        }
        if main.width >= SIDE_MIN_MAIN {
            let width = self.width.clamp(MIN_WIDTH, MAX_WIDTH).min(main.width - 25);
            let panel = Rect::new(main.right() - width, main.y, width, main.height);
            let rest = Rect::new(main.x, main.y, main.width - width - 1, main.height);
            Some((panel, rest, false))
        } else {
            Some((main, main, true))
        }
    }
}

/// A changed file from `notmux-git`'s working-tree status.
fn git_file(file: &WorkingFile, conflict: bool, untracked: bool) -> GitFile {
    GitFile {
        path: file.path.clone(),
        index: file.index_status,
        worktree: file.worktree_status,
        conflict,
        untracked,
        added: (!untracked).then_some(file.added as u64),
        removed: (!untracked).then_some(file.removed as u64),
    }
}

/// The checkout state of `dir` (runs Git; off the UI thread).
fn collect(dir: &str) -> Result<Status, String> {
    let root = notmux_git::get_repo_root(Path::new(dir)).ok_or("not a Git checkout")?;
    let tree = notmux_git::get_working_tree_status(&root);
    let root_str = root.to_string_lossy().into_owned();
    let head = std::process::Command::new("git")
        .args(["-C", &root_str, "rev-parse", "--verify", "-q", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty());
    let mut files: Vec<GitFile> = tree.conflicts.iter().map(|f| git_file(f, true, false)).collect();
    files.extend(tree.tracked.iter().map(|f| git_file(f, false, false)));
    files.extend(tree.untracked.iter().map(|f| git_file(f, false, true)));
    Ok(Status {
        root: root_str,
        branch: tree.branch,
        head,
        files,
    })
}

/// One page of history from `offset` (runs Git; off the UI thread).
fn history_page(root: &str, head: Option<&str>, offset: usize) -> (Vec<Commit>, bool) {
    let mut log = notmux_git::get_commit_log(Path::new(root), offset, HISTORY_PAGE + 1, head);
    let has_more = log.len() > HISTORY_PAGE;
    log.truncate(HISTORY_PAGE);
    let commits = log
        .into_iter()
        .map(|c| Commit {
            hash: if c.full_hash.is_empty() { c.hash } else { c.full_hash },
            subject: c.message,
            author: c.author,
            refs: c.refs.join(", "),
        })
        .collect();
    (commits, has_more)
}

/// `path` shown as `name directory`, cut to `width` (herdr).
fn file_path_label(path: &str, width: usize) -> String {
    let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
    if directory.is_empty() {
        return truncate_end(name, width);
    }
    truncate_end(&format!("{name} {directory}"), width)
}

/// `text` cut to `width` characters with a trailing ellipsis.
fn truncate_end(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

impl App {
    /// The checkout the panel shows for a workspace (herdr: the worktree
    /// space's checkout, else the first tab's root pane's directory, else
    /// the workspace's own): an app project's path, else the first pane's
    /// directory, else the workspace's. `None` on another machine.
    fn git_dir(&self, workspace: usize) -> Option<String> {
        let ws = self.layout.workspaces.get(workspace)?;
        let first = ws.tabs.first().and_then(|t| t.root.panes().into_iter().next());
        let local = |p: &PaneRef| {
            self.machine_index(&p.host)
                .is_some_and(|i| self.machines[i].origin == Origin::Local)
        };
        if first.as_ref().is_some_and(|p| !local(p)) {
            return None;
        }
        if ws
            .project
            .as_deref()
            .is_some_and(|key| !crate::projects::raw_id(key).starts_with(shared::OWN_PREFIX))
            && let Some(cwd) = &ws.cwd
        {
            return Some(cwd.clone());
        }
        first
            .and_then(|p| self.info(&p).and_then(|i| i.cwd.clone()))
            .or_else(|| ws.cwd.clone())
    }

    /// Open or close the panel (herdr's `toggle_git_panel`).
    pub(crate) fn toggle_git_panel(&mut self) {
        let panel = &mut self.git_panel;
        panel.open = !panel.open;
        panel.focus = if panel.open { Focus::List } else { Focus::Terminal };
        panel.next = Instant::now();
        panel.hits = Hits::default();
        self.tick_git_panel();
    }

    /// Take Git results and ask for the status again when due; true when
    /// the panel changed.
    pub(crate) fn tick_git_panel(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.git_panel.rx.try_recv() {
            changed |= self.git_result(msg);
        }
        if !self.git_panel.open {
            return changed;
        }
        let now = Instant::now();
        let desired = self.git_dir(self.layout.active);
        let panel = &mut self.git_panel;
        if desired != panel.target {
            panel.generation += 1;
            panel.target = desired;
            panel.status = None;
            panel.error = None;
            panel.notice = None;
            panel.pending = false;
            panel.mutation_pending = false;
            panel.next = now;
            panel.selected = 0;
            panel.scroll = 0;
            panel.rebuild();
            changed = true;
        }
        match panel.target.clone() {
            None => {
                let message = "No checkout on this machine for this workspace";
                if panel.error.as_deref() != Some(message) {
                    panel.error = Some(message.into());
                    changed = true;
                }
            }
            Some(dir) if !panel.pending && now >= panel.next => {
                panel.next = now + POLL;
                panel.pending = true;
                let tx = panel.tx.clone();
                let generation = panel.generation;
                std::thread::spawn(move || {
                    let _ = tx.send(Msg::Status { generation, result: collect(&dir) });
                });
            }
            Some(_) => {}
        }
        changed |= self.tick_git_history(now);
        changed
    }

    fn git_result(&mut self, msg: Msg) -> bool {
        let panel = &mut self.git_panel;
        match msg {
            Msg::Status { generation, result } => {
                if generation != panel.generation {
                    return false;
                }
                panel.pending = false;
                match result {
                    Ok(status) => {
                        let previous = panel.status.as_ref().and_then(|s| s.files.get(panel.selected)).map(|f| f.path.clone());
                        let changed = panel.status.as_ref() != Some(&status) || panel.error.is_some();
                        if let Some(path) = previous
                            && let Some(index) = status.files.iter().position(|f| f.path == path)
                        {
                            panel.selected = index;
                        }
                        panel.status = Some(status);
                        panel.error = None;
                        panel.rebuild();
                        let _ = panel.draft_mut();
                        self.sync_git_history();
                        changed
                    }
                    Err(error) => {
                        let changed = panel.error.as_deref() != Some(error.as_str());
                        panel.error = Some(error);
                        panel.status = None;
                        panel.rebuild();
                        changed
                    }
                }
            }
            Msg::Mutation { generation, root, message, result } => {
                let current = generation == panel.generation;
                if current {
                    panel.mutation_pending = false;
                }
                match result {
                    Ok(()) => {
                        // A committed message leaves its draft (herdr).
                        if let Some(message) = message
                            && let Some(draft) = panel.drafts.get_mut(&root)
                            && draft.text() == message
                        {
                            draft.clear();
                        }
                        if current {
                            panel.notice = None;
                        }
                    }
                    Err(error) if current => panel.notice = Some(error),
                    Err(_) => {}
                }
                if current {
                    panel.next = Instant::now();
                }
                true
            }
            Msg::History { generation, offset, result } => {
                let history = &mut panel.history;
                if generation != history.generation || offset != history.entries.len() {
                    return false;
                }
                history.pending = false;
                match result {
                    Ok((entries, has_more)) => {
                        history.entries.extend(entries);
                        history.loaded = true;
                        history.has_more = has_more && history.entries.len() <= HISTORY_MAX_OFFSET;
                        history.want_more = false;
                        history.error = None;
                    }
                    Err(error) => history.error = Some(error),
                }
                true
            }
        }
    }

    /// Stage (`Some(true)`), unstage (`Some(false)`) the selected or all
    /// files, or commit (`None`) the staged ones (herdr's `git_mutate`).
    fn git_mutate(&mut self, stage: Option<bool>, all: bool) {
        let panel = &mut self.git_panel;
        if panel.history.active || !panel.can_mutate() {
            return;
        }
        if stage.is_none() && (!panel.can_commit() || panel.hits.commit.is_empty()) {
            return;
        }
        let Some(status) = panel.status.as_ref() else {
            return;
        };
        let root = status.root.clone();
        let generation = panel.generation;
        let tx = panel.tx.clone();
        match stage {
            Some(stage) => {
                let files: Vec<String> = status
                    .files
                    .iter()
                    .enumerate()
                    .filter(|(i, f)| {
                        (all || *i == panel.selected) && f.mutable() && if stage { f.unstaged() } else { f.staged() }
                    })
                    .map(|(_, f)| f.path.clone())
                    .collect();
                if files.is_empty() {
                    return;
                }
                let dir = root.clone();
                std::thread::spawn(move || {
                    let path = Path::new(&dir);
                    let result = files.iter().try_for_each(|file| {
                        if stage { notmux_git::stage_file(path, file) } else { notmux_git::unstage_file(path, file) }
                    });
                    let _ = tx.send(Msg::Mutation { generation, root: dir.clone(), message: None, result });
                });
            }
            None => {
                let message = panel.draft().map(TextField::text).unwrap_or_default();
                let dir = root.clone();
                std::thread::spawn(move || {
                    let result = notmux_git::commit(Path::new(&dir), &message, false, false);
                    let _ = tx.send(Msg::Mutation { generation, root: dir.clone(), message: Some(message), result });
                });
            }
        }
        panel.mutation_pending = true;
        panel.notice = None;
    }

    /// A new checkout or HEAD starts the history over (herdr's
    /// `sync_git_history`).
    fn sync_git_history(&mut self) -> bool {
        let panel = &mut self.git_panel;
        let context = panel.status.as_ref().map(|s| (s.root.clone(), s.head.clone()));
        if context == panel.history.context {
            return false;
        }
        panel.history = History {
            active: panel.history.active,
            generation: panel.history.generation.wrapping_add(1),
            context,
            ..History::default()
        };
        panel.scroll_drag = None;
        true
    }

    fn switch_git_history(&mut self, active: bool) {
        let panel = &mut self.git_panel;
        panel.history.active = active;
        panel.focus = Focus::List;
        panel.scroll_drag = None;
        panel.hits = Hits::default();
        self.tick_git_history(Instant::now());
    }

    /// Ask for the next history page when the tab shows and more is wanted
    /// or the list nears its end (herdr's `tick_git_history`).
    fn tick_git_history(&mut self, now: Instant) -> bool {
        let changed = self.sync_git_history();
        let panel = &mut self.git_panel;
        let history = &panel.history;
        if !panel.open || !history.active || history.pending || history.error.is_some() || panel.error.is_some() || now < history.next {
            return changed;
        }
        let near_tail = history.scroll + usize::from(panel.hits.list.height) + 10 >= history.entries.len();
        if history.loaded && (!history.has_more || (!history.want_more && !near_tail)) {
            return changed;
        }
        let Some((root, head)) = history.context.clone() else {
            return changed;
        };
        let offset = history.entries.len();
        let generation = history.generation;
        let tx = panel.tx.clone();
        std::thread::spawn(move || {
            let result = Ok(history_page(&root, head.as_deref(), offset));
            let _ = tx.send(Msg::History { generation, offset, result });
        });
        panel.history.pending = true;
        panel.history.next = now + Duration::from_millis(500);
        true
    }

    /// Pasted text for the commit message; true when the panel took it.
    pub(crate) fn git_paste(&mut self, text: &str) -> bool {
        let panel = &mut self.git_panel;
        if !panel.open || panel.focus == Focus::Terminal || !matches!(self.mode, Mode::Terminal) {
            return false;
        }
        if panel.focus == Focus::Editor && !panel.history.active && !panel.busy()
            && let Some(editor) = panel.draft_mut()
        {
            editor.insert_str(text);
        }
        true
    }

    /// A key while the panel has the focus; true when it took the key
    /// (herdr's `git_key`).
    pub(crate) fn git_key(&mut self, key: &KeyEvent) -> bool {
        let panel = &self.git_panel;
        if !panel.open || panel.focus == Focus::Terminal || !matches!(self.mode, Mode::Terminal) {
            return false;
        }
        if panel.history.active {
            self.git_history_key(key);
            return true;
        }
        if panel.focus == Focus::List && key.code == KeyCode::Right {
            self.switch_git_history(true);
            return true;
        }
        let panel = &mut self.git_panel;
        match key.code {
            KeyCode::Esc => {
                if panel.focus == Focus::Editor {
                    panel.focus = Focus::List;
                } else {
                    self.toggle_git_panel();
                }
            }
            KeyCode::Tab => {
                panel.focus = match panel.focus {
                    Focus::List => Focus::Editor,
                    Focus::Editor => Focus::Commit,
                    _ => Focus::List,
                };
            }
            KeyCode::BackTab => {
                panel.focus = match panel.focus {
                    Focus::Editor => Focus::List,
                    Focus::Commit => Focus::Editor,
                    _ => Focus::Commit,
                };
            }
            _ if panel.focus == Focus::Editor => {
                if !panel.busy()
                    && let Some(editor) = panel.draft_mut()
                {
                    editor.handle(key);
                }
            }
            KeyCode::Enter if panel.focus == Focus::Commit => self.git_mutate(None, false),
            KeyCode::Up | KeyCode::Down => {
                if let Some(status) = &panel.status {
                    panel.selected = if key.code == KeyCode::Up {
                        panel.selected.saturating_sub(1)
                    } else {
                        panel.selected.saturating_add(1).min(status.files.len().saturating_sub(1))
                    };
                    let selected = panel.selected;
                    if let Some(row) = panel.rows.iter().position(|r| matches!(r, Row::File(i) if *i == selected)) {
                        panel.scroll = row.saturating_sub(usize::from(panel.hits.list.height.saturating_sub(1)));
                    }
                }
            }
            KeyCode::Char(' ') if key.modifiers == KeyModifiers::NONE => {
                let stage = panel
                    .status
                    .as_ref()
                    .and_then(|s| s.files.get(panel.selected))
                    .is_some_and(|f| !f.staged() || f.unstaged());
                self.git_mutate(Some(stage), false);
            }
            KeyCode::Char('u') => self.git_mutate(Some(false), false),
            KeyCode::Char('r') => panel.next = Instant::now(),
            _ => {}
        }
        true
    }

    fn git_history_key(&mut self, key: &KeyEvent) {
        match key.code {
            KeyCode::Esc => self.toggle_git_panel(),
            KeyCode::Left | KeyCode::Tab | KeyCode::BackTab => self.switch_git_history(false),
            KeyCode::Char('r') | KeyCode::Enter => {
                let history = &mut self.git_panel.history;
                history.error = None;
                history.want_more = true;
                history.next = Instant::now();
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {
                let height = usize::from(self.git_panel.hits.list.height).max(1);
                let history = &mut self.git_panel.history;
                history.selected = match key.code {
                    KeyCode::Up => history.selected.saturating_sub(1),
                    KeyCode::Down => history.selected.saturating_add(1),
                    KeyCode::PageUp => history.selected.saturating_sub(height),
                    KeyCode::PageDown => history.selected.saturating_add(height),
                    KeyCode::Home => 0,
                    _ => history.entries.len().saturating_sub(1),
                }
                .min(history.entries.len().saturating_sub(1));
                if history.selected < history.scroll {
                    history.scroll = history.selected;
                }
                if history.selected >= history.scroll + height {
                    history.scroll = history.selected + 1 - height;
                }
            }
            _ => {}
        }
        self.tick_git_history(Instant::now());
    }

    /// The scroll offset for a click or drag on the list's scrollbar.
    fn git_scroll_to(&mut self, row: u16, grab: u16) {
        let hits = &self.git_panel.hits;
        let Some((max, visible)) = hits.scroll_metrics else {
            return;
        };
        let track = hits.scrollbar;
        let thumb = thumb_len(track.height, max, visible);
        let room = track.height.saturating_sub(thumb).max(1);
        let top = row.saturating_sub(track.y).saturating_sub(grab).min(room);
        let offset = usize::from(top) * max / usize::from(room);
        *self.git_panel.list_scroll_mut() = offset.min(max);
    }

    /// A mouse event for the panel; true when it took it (herdr's
    /// `git_mouse`).
    pub(crate) fn git_mouse(&mut self, mouse: &MouseEvent) -> bool {
        if !self.git_panel.open {
            return false;
        }
        let at = Position::new(mouse.column, mouse.row);
        if let Some(grab) = self.git_panel.scroll_drag {
            if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                self.git_scroll_to(mouse.row, grab);
            }
            if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                self.git_panel.scroll_drag = None;
            }
            return true;
        }
        if self.git_panel.hits.scrollbar.contains(at) && mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if let Some((max, visible)) = self.git_panel.hits.scroll_metrics {
                let track = self.git_panel.hits.scrollbar;
                let thumb = thumb_len(track.height, max, visible);
                let room = track.height.saturating_sub(thumb);
                let scroll = (*self.git_panel.list_scroll_mut()).min(max);
                let top = track.y + if max == 0 { 0 } else { (usize::from(room) * scroll / max) as u16 };
                let grab = if (top..top + thumb).contains(&mouse.row) { mouse.row - top } else { thumb / 2 };
                self.git_panel.scroll_drag = Some(grab);
                self.git_scroll_to(mouse.row, grab);
            }
            return true;
        }
        if self.git_panel.dragging {
            if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                let right = self.screen.right();
                self.git_panel.width = right.saturating_sub(mouse.column).clamp(MIN_WIDTH, MAX_WIDTH);
            }
            if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                self.git_panel.dragging = false;
            }
            return true;
        }
        if self.git_panel.hits.divider.contains(at) && mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            self.git_panel.dragging = true;
            return true;
        }
        if !self.git_panel.hits.area.contains(at) {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                self.git_panel.focus = Focus::Terminal;
            }
            return false;
        }
        if matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
            let panel = &mut self.git_panel;
            let len = if panel.history.active { panel.history.entries.len() } else { panel.rows.len() };
            let up = mouse.kind == MouseEventKind::ScrollUp;
            let scroll = panel.list_scroll_mut();
            *scroll = if up { scroll.saturating_sub(3) } else { (*scroll + 3).min(len.saturating_sub(1)) };
            self.tick_git_history(Instant::now());
            return true;
        }
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return true;
        }
        let hits = &self.git_panel.hits;
        if hits.close.contains(at) {
            self.toggle_git_panel();
        } else if hits.changes_tab.contains(at) {
            self.switch_git_history(false);
        } else if hits.history_tab.contains(at) {
            self.switch_git_history(true);
        } else if hits.load_more.contains(at) {
            let history = &mut self.git_panel.history;
            history.error = None;
            history.want_more = true;
            history.next = Instant::now();
            self.tick_git_history(Instant::now());
        } else if hits.editor.contains(at) {
            self.git_panel.focus = Focus::Editor;
        } else if hits.commit.contains(at) {
            self.git_panel.focus = Focus::Commit;
            self.git_mutate(None, false);
        } else if hits.stage_all.contains(at) {
            self.git_mutate(Some(true), true);
        } else if hits.unstage_all.contains(at) {
            self.git_mutate(Some(false), true);
        } else if let Some((rect, row)) = hits.rows.iter().find(|(rect, _)| rect.contains(at)).copied() {
            let panel = &mut self.git_panel;
            panel.focus = Focus::List;
            match row {
                Row::Commit(index) => panel.history.selected = index,
                Row::Group(group) => {
                    panel.collapsed[usize::from(group)] ^= true;
                    panel.rebuild();
                }
                Row::File(index) => {
                    panel.selected = index;
                    if mouse.column >= rect.right().saturating_sub(3) {
                        let stage = panel
                            .status
                            .as_ref()
                            .and_then(|s| s.files.get(index))
                            .is_some_and(|f| !f.staged() || f.unstaged());
                        self.git_mutate(Some(stage), false);
                    }
                }
            }
        } else {
            self.git_panel.focus = Focus::List;
        }
        true
    }

    /// The pointer shape over the panel's parts, if over the panel.
    pub(crate) fn git_pointer(&self, at: Position) -> Option<&'static str> {
        let panel = &self.git_panel;
        if !panel.open {
            return None;
        }
        if panel.dragging || panel.hits.divider.contains(at) {
            return Some("ew-resize");
        }
        if !panel.hits.area.contains(at) {
            return None;
        }
        let hits = &panel.hits;
        let clickable = [hits.close, hits.changes_tab, hits.history_tab, hits.load_more, hits.commit, hits.stage_all, hits.unstage_all, hits.scrollbar]
            .iter()
            .any(|r| r.contains(at))
            || hits.rows.iter().any(|(r, _)| r.contains(at));
        if hits.editor.contains(at) {
            return Some("text");
        }
        Some(if clickable { "pointer" } else { "default" })
    }
}

/// The scrollbar thumb's length for `max` rows to scroll past `visible`.
fn thumb_len(track: u16, max: usize, visible: usize) -> u16 {
    let total = max + visible;
    if total == 0 {
        return track;
    }
    ((usize::from(track) * visible / total) as u16).clamp(1, track.max(1))
}

/// Draw the panel at `area` (`overlay`: over the panes); the commit
/// message's cursor when it has the focus (herdr's `render`).
pub(crate) fn draw(app: &mut App, buffer: &mut Buffer, area: Rect, overlay: bool) -> Option<Position> {
    let p = app.palette;
    let endpoint = app.machines.first().map(|m| m.name.clone()).unwrap_or_else(|| "local".into());
    let panel = &app.git_panel;
    let mut hits = Hits { area, ..Hits::default() };
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        app.git_panel.hits = hits;
        return None;
    }
    let normal = Style::new().fg(p.text).bg(p.sidebar_bg);
    let dim = normal.fg(p.overlay0);
    let active = normal.fg(p.accent).add_modifier(Modifier::BOLD);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.set_symbol(" ").set_style(normal);
            }
        }
    }
    if !overlay && area.x > 0 {
        hits.divider = Rect::new(area.x - 1, area.y, 1, area.height);
        for y in hits.divider.top()..hits.divider.bottom() {
            if let Some(cell) = buffer.cell_mut((hits.divider.x, y)) {
                cell.set_symbol("│").set_style(Style::new().fg(p.surface1).bg(p.sidebar_bg));
            }
        }
    }
    let text = |buffer: &mut Buffer, rect: Rect, value: &str, style: Style| {
        if !rect.is_empty() {
            buffer.set_stringn(rect.x, rect.y, value, usize::from(rect.width), style);
        }
    };
    let line = |row: u16| Rect::new(area.x + 1, area.y.saturating_add(row), area.width.saturating_sub(2), 1).intersection(area);
    hits.changes_tab = Rect::new(area.x + 1, area.y, 7, 1).intersection(area);
    hits.history_tab = Rect::new(area.x + 10, area.y, 7, 1).intersection(area);
    let history_active = panel.history.active;
    text(buffer, hits.changes_tab, "changes", if history_active { dim } else { dim.add_modifier(Modifier::BOLD) });
    text(buffer, hits.history_tab, "history", if history_active { dim.add_modifier(Modifier::BOLD) } else { dim });
    hits.close = Rect::new(area.right().saturating_sub(4), area.y, 3.min(area.width), 1).intersection(area);
    text(buffer, hits.close, "[x]", active);
    if area.height < 8 || area.width < 20 {
        text(buffer, line(1), "Enlarge terminal to edit or commit", dim);
        app.git_panel.hits = hits;
        return None;
    }
    let status = panel.status.as_ref();
    let branch = status.map_or("", |s| s.branch.as_deref().unwrap_or(if s.head.is_none() { "unborn" } else { "detached" }));
    text(buffer, line(1), &format!("{endpoint} · {branch}"), dim);
    text(
        buffer,
        line(2),
        &status.map_or_else(|| "Resolving checkout...".to_owned(), |s| truncate_end(&s.root, usize::from(line(2).width))),
        dim,
    );
    if history_active {
        draw_history(app, buffer, area, &mut hits);
        app.git_panel.hits = hits;
        return None;
    }
    let summary = format!("{} files / {} staged", status.map_or(0, |s| s.files.len()), panel.staged);
    let summary_area = line(3);
    text(buffer, summary_area, &summary, dim);
    if let Some((added, removed)) = panel.totals {
        let x = summary_area.x + (summary.len() as u16).min(summary_area.width);
        let added = format!(" +{added} ");
        let width = (added.len() as u16).min(summary_area.right().saturating_sub(x));
        text(buffer, Rect::new(x, summary_area.y, width, 1), &added, normal.fg(p.green));
        text(
            buffer,
            Rect::new(x + width, summary_area.y, summary_area.right().saturating_sub(x + width), 1),
            &format!("-{removed}"),
            normal.fg(p.red),
        );
    }
    hits.stage_all = Rect::new(area.x + 1, area.y + 4, 11.min(area.width.saturating_sub(2)), 1);
    hits.unstage_all = Rect::new(area.x + 13, area.y + 4, 13.min(area.width.saturating_sub(14)), 1);
    let enabled = if panel.can_mutate() { active } else { dim };
    text(buffer, hits.stage_all, "[Stage all]", enabled);
    text(buffer, hits.unstage_all, "[Unstage all]", enabled);
    let footer_height = if area.height >= 14 { 7 } else { 3 };
    let footer_y = area.bottom().saturating_sub(footer_height);
    hits.list = Rect::new(area.x + 1, area.y + 5, area.width.saturating_sub(2), footer_y.saturating_sub(area.y + 5));
    let message = panel.error.as_deref().or(panel.notice.as_deref());
    if let Some(message) = message {
        text(buffer, hits.list, message, normal.fg(p.red));
    }
    let skip = usize::from(message.is_some());
    let visible = usize::from(hits.list.height).saturating_sub(skip);
    let max_scroll = panel.rows.len().saturating_sub(visible);
    let scroll = panel.scroll.min(max_scroll);
    if max_scroll > 0 && visible > 0 {
        let track = Rect::new(area.right() - 1, hits.list.y + skip as u16, 1, visible as u16);
        draw_scrollbar(buffer, track, max_scroll, visible, scroll, &p);
        hits.scrollbar = track;
        hits.scroll_metrics = Some((max_scroll, visible));
    }
    for (offset, row) in panel.rows.iter().skip(scroll).take(visible).enumerate() {
        let rect = Rect::new(hits.list.x, hits.list.y + (offset + skip) as u16, hits.list.width, 1);
        hits.rows.push((rect, *row));
        match *row {
            Row::Commit(_) => continue,
            Row::Group(group) => {
                let label = ["Conflicts", "Tracked", "Untracked"][usize::from(group)];
                let sign = if panel.collapsed[usize::from(group)] { "+" } else { "-" };
                text(buffer, rect, &format!("{sign} {label}"), dim);
            }
            Row::File(index) => {
                let Some(file) = status.and_then(|s| s.files.get(index)) else {
                    continue;
                };
                let style = if panel.focus == Focus::List && panel.selected == index { active.bg(p.surface1) } else { normal };
                let mut path_area = Rect::new(rect.x, rect.y, rect.width.saturating_sub(6), 1);
                let counts = file.added.zip(file.removed).map_or(String::new(), |(a, r)| format!(" +{a} -{r}"));
                let status_label = file.status_label();
                let count_width = (counts.len() as u16).min(path_area.width / 2);
                path_area.width = path_area.width.saturating_sub(count_width);
                text(buffer, path_area, &file_path_label(&file.path, usize::from(path_area.width)), style);
                if let Some(split) = counts.find('-') {
                    let (added, removed) = counts.split_at(split);
                    let added_width = (added.len() as u16).min(count_width);
                    text(buffer, Rect::new(path_area.right(), rect.y, added_width, 1), added, style.fg(p.green));
                    text(
                        buffer,
                        Rect::new(path_area.right() + added_width, rect.y, count_width.saturating_sub(added_width), 1),
                        removed,
                        style.fg(p.red),
                    );
                }
                let status_color = match status_label {
                    "A" | "?" => p.green,
                    "D" | "!" | "U" => p.red,
                    "R" | "C" => p.blue,
                    _ => p.yellow,
                };
                text(buffer, Rect::new(rect.right().saturating_sub(5), rect.y, 1, 1), status_label, style.fg(status_color));
                let marker = if file.staged() && file.unstaged() {
                    "[~]"
                } else if file.staged() {
                    "[x]"
                } else {
                    "[ ]"
                };
                if file.mutable() {
                    text(buffer, Rect::new(rect.right().saturating_sub(3), rect.y, 3, 1), marker, style);
                }
            }
        }
    }
    if panel.rows.is_empty() && panel.error.is_none() {
        text(
            buffer,
            Rect::new(hits.list.x, hits.list.y + skip as u16, hits.list.width, hits.list.height.saturating_sub(skip as u16)),
            if status.is_some() { "Working tree clean" } else { "Loading..." },
            dim,
        );
    }
    text(
        buffer,
        Rect::new(area.x + 1, footer_y, area.width.saturating_sub(2), 1),
        "Commit message",
        if panel.focus == Focus::Editor { active } else { dim },
    );
    hits.editor = Rect::new(area.x + 1, footer_y + 1, area.width.saturating_sub(2), footer_height.saturating_sub(3));
    let mut cursor = None;
    if let Some(editor) = panel.draft() {
        let (rows, (col, row)) = editor.lines_view(usize::from(hits.editor.width), usize::from(hits.editor.height));
        for (i, value) in rows.iter().enumerate() {
            text(buffer, Rect::new(hits.editor.x, hits.editor.y + i as u16, hits.editor.width, 1), value, normal);
        }
        if hits.editor.height > 0 {
            cursor = Some(Position::new(hits.editor.x + col as u16, hits.editor.y + row as u16));
        }
    }
    if panel.focus != Focus::Editor {
        cursor = None;
    }
    hits.commit = Rect::new(area.x + 1, area.bottom() - 2, area.width.saturating_sub(2), 1);
    text(
        buffer,
        hits.commit,
        if panel.busy() { "Working..." } else { "[Commit staged]" },
        if panel.can_commit() { active } else { dim },
    );
    text(
        buffer,
        Rect::new(area.x + 1, area.bottom() - 1, area.width.saturating_sub(2), 1),
        "Tab: focus  Space: stage  u: unstage",
        dim,
    );
    if hits.editor.height == 0 {
        hits.commit = Rect::default();
    }
    app.git_panel.hits = hits;
    cursor
}

fn draw_history(app: &App, buffer: &mut Buffer, area: Rect, hits: &mut Hits) {
    let p = app.palette;
    let panel = &app.git_panel;
    let history = &panel.history;
    let normal = Style::new().fg(p.text).bg(p.sidebar_bg);
    let dim = normal.fg(p.overlay0);
    let text = |buffer: &mut Buffer, rect: Rect, value: &str, style: Style| {
        if !rect.is_empty() {
            buffer.set_stringn(rect.x, rect.y, value, usize::from(rect.width), style);
        }
    };
    let line = |row: u16| Rect::new(area.x + 1, area.y.saturating_add(row), area.width.saturating_sub(2), 1).intersection(area);
    hits.list = Rect::new(area.x + 1, area.y + 4, area.width.saturating_sub(2), area.height.saturating_sub(6));
    let error = panel.error.as_deref().or(history.error.as_deref());
    if let Some(error) = error {
        text(buffer, line(3), &truncate_end(error, usize::from(line(3).width)), normal.fg(p.red));
    } else {
        let loading = if history.pending { " · loading..." } else { "" };
        text(buffer, line(3), &format!("{} commits{loading}", history.entries.len()), dim);
    }
    let visible = usize::from(hits.list.height);
    let max_scroll = history.entries.len().saturating_sub(visible);
    let scroll = history.scroll.min(max_scroll);
    if max_scroll > 0 && visible > 0 {
        hits.scrollbar = Rect::new(area.right() - 1, hits.list.y, 1, hits.list.height);
        draw_scrollbar(buffer, hits.scrollbar, max_scroll, visible, scroll, &p);
        hits.scroll_metrics = Some((max_scroll, visible));
    }
    for (index, entry) in history.entries.iter().enumerate().skip(scroll).take(visible) {
        let rect = Rect::new(hits.list.x, hits.list.y + (index - scroll) as u16, hits.list.width, 1);
        hits.rows.push((rect, Row::Commit(index)));
        let style = if panel.focus == Focus::List && history.selected == index { normal.bg(p.surface1) } else { normal };
        let author_width = entry.author.chars().count().min(usize::from(rect.width / 3)) as u16;
        let refs_width = if entry.refs.is_empty() { 0 } else { entry.refs.chars().count().min(usize::from(rect.width / 3)) as u16 };
        let subject_width = rect.width.saturating_sub(author_width + refs_width + 2);
        text(buffer, Rect::new(rect.x, rect.y, subject_width, 1), &truncate_end(&entry.subject, usize::from(subject_width)), style);
        text(
            buffer,
            Rect::new(rect.x + subject_width + 1, rect.y, refs_width, 1),
            &truncate_end(&entry.refs, usize::from(refs_width)),
            style.fg(p.green),
        );
        text(
            buffer,
            Rect::new(rect.right() - author_width, rect.y, author_width, 1),
            &truncate_end(&entry.author, usize::from(author_width)),
            style.fg(p.overlay0),
        );
    }
    if history.entries.is_empty() && error.is_none() {
        text(buffer, hits.list, if history.loaded { "No commits" } else { "Loading..." }, dim);
    }
    if history.error.is_some() || history.has_more {
        hits.load_more = line(area.height.saturating_sub(2));
        let label = if history.pending {
            "Loading..."
        } else if history.error.is_some() {
            "[Retry]"
        } else {
            "[Load more]"
        };
        text(buffer, hits.load_more, label, normal.fg(p.accent));
    } else if let Some(entry) = history.entries.get(history.selected) {
        let row = line(area.height.saturating_sub(2));
        text(buffer, row, &truncate_end(&entry.hash, usize::from(area.width.saturating_sub(2))), dim);
    }
    text(buffer, line(area.height.saturating_sub(1)), "Left: changes  Up/Down: select", dim);
}

/// A list scrollbar: a dim track with the visible part as the thumb.
fn draw_scrollbar(buffer: &mut Buffer, track: Rect, max: usize, visible: usize, scroll: usize, p: &Palette) {
    let thumb = thumb_len(track.height, max, visible);
    let room = track.height.saturating_sub(thumb);
    let top = if max == 0 { 0 } else { (usize::from(room) * scroll.min(max) / max) as u16 };
    for i in 0..track.height {
        let on = (top..top + thumb).contains(&i);
        if let Some(cell) = buffer.cell_mut((track.x, track.y + i)) {
            cell.set_symbol(if on { "┃" } else { "│" })
                .set_style(Style::new().fg(if on { p.overlay1 } else { p.surface1 }).bg(p.sidebar_bg));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, index: Option<FileStatus>, worktree: Option<FileStatus>, group: u8) -> GitFile {
        GitFile {
            path: path.into(),
            index,
            worktree,
            conflict: group == 0,
            untracked: group == 2,
            added: (group == 1).then_some(1),
            removed: (group == 1).then_some(2),
        }
    }

    /// herdr's `git_panel_path_ellipsis_matches_sidebar_end_truncation`.
    #[test]
    fn paths_show_the_name_first_and_cut_at_the_end() {
        assert_eq!(file_path_label("src/app.rs", 20), "app.rs src");
        assert_eq!(file_path_label("app.rs", 6), "app.rs");
        assert_eq!(file_path_label("long-file-name.rs", 8), "long-fi…");
        assert_eq!(file_path_label("very/long/prefix/src/app/file.rs", 20), "file.rs very/long/p…");
        assert_eq!(file_path_label("src/app.rs", 7), "app.rs…");
        assert_eq!(file_path_label("src/name.rs", 1), "…");
        assert_eq!(file_path_label("src/name.rs", 0), "");
    }

    /// Groups in order with headings; a collapsed group keeps its heading;
    /// staged files and totals are counted (untracked have no counts).
    #[test]
    fn rows_group_files_and_count_staged() {
        let mut panel = Panel {
            status: Some(Status {
                root: "/r".into(),
                branch: Some("main".into()),
                head: Some("h".into()),
                files: vec![
                    file("c.rs", Some(FileStatus::Conflict), None, 0),
                    file("a.rs", Some(FileStatus::Modified), None, 1),
                    file("b.rs", None, Some(FileStatus::Modified), 1),
                    file("n.rs", None, Some(FileStatus::Untracked), 2),
                ],
            }),
            ..Panel::default()
        };
        panel.rebuild();
        assert_eq!(
            panel.rows,
            vec![Row::Group(0), Row::File(0), Row::Group(1), Row::File(1), Row::File(2), Row::Group(2), Row::File(3)]
        );
        assert_eq!(panel.staged, 2);
        assert_eq!(panel.totals, None, "untracked files have no counts");
        panel.collapsed[1] = true;
        panel.rebuild();
        assert_eq!(panel.rows, vec![Row::Group(0), Row::File(0), Row::Group(1), Row::Group(2), Row::File(3)]);
    }

    /// A commit needs staged files and a message that is not blank.
    #[test]
    fn commit_needs_staged_files_and_a_message() {
        let mut panel = Panel {
            status: Some(Status {
                root: "/r".into(),
                branch: None,
                head: None,
                files: vec![file("a.rs", Some(FileStatus::Added), None, 1)],
            }),
            ..Panel::default()
        };
        panel.rebuild();
        assert!(!panel.can_commit());
        if let Some(draft) = panel.draft_mut() {
            draft.insert_str("  ");
        }
        assert!(!panel.can_commit(), "a blank message");
        if let Some(draft) = panel.draft_mut() {
            draft.insert_str("fix it");
        }
        assert!(panel.can_commit());
        panel.mutation_pending = true;
        assert!(!panel.can_commit(), "not while Git works");
    }

    /// Wide enough: the panel sits at the right with a divider column;
    /// narrow: it covers the panes (herdr's layout).
    #[test]
    fn the_panel_sits_beside_or_over_the_panes() {
        let panel = Panel { open: true, ..Panel::default() };
        let (side, rest, overlay) = panel.place(Rect::new(26, 0, 134, 40)).unwrap_or_default();
        assert!(!overlay);
        assert_eq!(side, Rect::new(116, 0, 44, 40));
        assert_eq!(rest, Rect::new(26, 0, 89, 40));
        let (side, rest, overlay) = panel.place(Rect::new(0, 0, 50, 20)).unwrap_or_default();
        assert!(overlay);
        assert_eq!(side, rest);
        assert!(Panel::default().place(Rect::new(0, 0, 100, 20)).is_none());
    }
}
