//! The pane arrangement comes from each machine's session server: it keeps
//! every project's tree and the project list (a new pane without a project
//! goes into the listed project of its directory), and announces
//! each change. This client only shows them: what the user does (open,
//! split, close, drag, resize, switch tabs, close or delete a project) goes
//! to the server of that machine as an operation and comes back as the new
//! tree, for every client at once. Of its own this client keeps where it
//! looks (the shown project, herdr's per-client location) and its chrome.
//! A machine whose server keeps no arrangement (older than this client)
//! gets workspaces of this client's own.

use super::*;
use crate::projects;
use notmux_layout::shared::{
    LayoutEnvelope, LayoutEvent, LayoutRequest, LayoutResponse, PaneOp, RightClick, SharedFocus, SharedProject,
    Side,
};
use notmux_state::registry::{RegistryEnvelope, RegistryEvent, RegistryRequest, RegistryResponse};
use std::collections::BTreeMap;

/// Project id prefix of the server's projects of their own (workspaces).
pub(crate) const OWN_PREFIX: &str = notmux_layout::shared::OWN_PROJECT_PREFIX;

const TIMEOUT: Duration = Duration::from_secs(5);

/// A machine's arrangement as this client last saw it.
#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) projects: HashMap<String, SharedProject>,
    pub(crate) focus: Option<SharedFocus>,
    /// The listing arrived (before it, nothing is mirrored from the server;
    /// a server that never answers keeps no arrangement).
    pub(crate) ready: bool,
    /// Revision last mirrored per project.
    pub(crate) mirrored: HashMap<String, u64>,
    /// The focus last sent.
    pub(crate) sent_focus: Option<SharedFocus>,
    /// The focus this client had when it last looked: only a change here
    /// is reported (a focus it was told and could not follow is not sent
    /// back, so clients never answer each other).
    pub(crate) local_focus: Option<SharedFocus>,
    /// The zoomed pane of each project that has one (`pane zoom`).
    pub(crate) zoomed: BTreeMap<String, String>,
    /// The panes whose right clicks go to their program (`pane input`).
    pub(crate) right_click: HashSet<String>,
    /// The project list arrived; until then a failed fetch is tried again
    /// (at most every [`REGISTRY_RETRY`]).
    pub(crate) registry_known: bool,
    pub(crate) registry_tried: Option<Instant>,
}

/// How often a project list that did not arrive is asked for again.
const REGISTRY_RETRY: Duration = Duration::from_secs(30);

/// The entry a drop at row `y` goes before: the first whose first row is
/// at or below the pointer's row (the upper half of an entry's rows puts it
/// before that entry); `None` after the last.
pub(crate) fn drop_before(entries: &[(String, Rect)], y: u16) -> Option<String> {
    entries
        .iter()
        .find(|(_, rect)| y < rect.y + rect.height.div_ceil(2))
        .map(|(id, _)| id.clone())
}

fn side_of(direction: Direction) -> Side {
    match direction {
        Direction::Left => Side::Left,
        Direction::Right => Side::Right,
        Direction::Up => Side::Up,
        Direction::Down => Side::Down,
    }
}

impl App {
    /// This machine (its server runs beside this client).
    pub(super) fn local_index(&self) -> Option<usize> {
        self.machines.iter().position(|m| m.origin == Origin::Local)
    }

    /// This machine's index, for drawing.
    pub(crate) fn local_index_pub(&self) -> Option<usize> {
        self.local_index()
    }

    /// How this client names machine `index`'s project `id`.
    pub(crate) fn key_of(&self, index: usize, id: &str) -> String {
        if Some(index) == self.local_index() {
            id.to_string()
        } else {
            projects::key(self.machines.get(index).map(|m| m.name.as_str()), id)
        }
    }

    /// The machine and the project id of a project key.
    pub(crate) fn target_of(&self, key: &str) -> Option<(usize, String)> {
        match projects::split_key(key) {
            (None, id) => Some((self.local_index()?, id.to_string())),
            (Some(host), id) => Some((self.machine_index(host)?, id.to_string())),
        }
    }

    /// Whether the machine's server keeps the arrangement of its panes.
    pub(super) fn served(&self, index: usize) -> bool {
        self.shared.get(index).is_some_and(|s| s.ready)
    }

    fn layout_request(&self, index: usize, request: LayoutRequest) -> Result<LayoutResponse, String> {
        let machine = self.machines.get(index).ok_or("no such machine")?;
        let body = serde_json::to_string(&LayoutEnvelope::new(request)).map_err(|e| e.to_string())?;
        let answer = machine.client.extension(&body, TIMEOUT).map_err(|e| format!("{e:#}"))?;
        match serde_json::from_str::<LayoutResponse>(&answer) {
            Ok(LayoutResponse::Error { message, .. }) => Err(message),
            Ok(response) => Ok(response),
            // Not an arrangement answer: a server older than this client
            // that does not know the request.
            Err(e) => {
                log::debug!("tui: unexpected answer to a layout request: {e}: {answer}");
                Err(format!(
                    "the session server of {} is older than this client; run `notmux server upgrade` there",
                    machine.name
                ))
            }
        }
    }

    /// Fetch every tree and the project list from machine `index`'s server
    /// (start, reconnect).
    pub(super) fn fetch_shared(&mut self, index: usize) {
        let listing = self.layout_request(index, LayoutRequest::List);
        let Some(shared) = self.shared.get_mut(index) else {
            return;
        };
        match listing {
            Ok(LayoutResponse::Projects {
                projects,
                focus,
                order,
                collapsed,
                zoomed,
                right_click,
            }) => {
                shared.projects = projects.into_iter().map(|p| (p.id.clone(), p)).collect();
                shared.focus = focus;
                shared.ready = true;
                shared.right_click = right_click.into_iter().collect();
                if let Some(list) = self.projects.get_mut(index) {
                    list.set_trees(&shared.projects);
                    list.set_order(order);
                    list.set_collapsed(collapsed);
                }
                self.refresh_known_for_shared(index);
                self.take_zoom(index, zoomed);
            }
            Ok(_) => log::debug!("tui: unexpected answer to the layout listing"),
            Err(e) => log::debug!("tui: no arrangement from machine {index}: {e}"),
        }
        self.fetch_registry(index);
    }

    fn registry_request(&self, index: usize, request: RegistryRequest) -> Result<RegistryResponse, String> {
        let machine = self.machines.get(index).ok_or("no such machine")?;
        let body = serde_json::to_string(&RegistryEnvelope::new(request)).map_err(|e| e.to_string())?;
        let answer = machine.client.extension(&body, TIMEOUT).map_err(|e| format!("{e:#}"))?;
        match serde_json::from_str::<RegistryResponse>(&answer) {
            Ok(RegistryResponse::Error { message, .. }) => Err(message),
            Ok(response) => Ok(response),
            Err(e) => {
                log::debug!("tui: unexpected answer to a registry request: {e}: {answer}");
                Err(format!(
                    "the session server of {} is older than this client; run `notmux server upgrade` there",
                    machine.name
                ))
            }
        }
    }

    /// Fetch machine `index`'s project list.
    pub(super) fn fetch_registry(&mut self, index: usize) {
        if let Some(shared) = self.shared.get_mut(index) {
            shared.registry_tried = Some(Instant::now());
        }
        match self.registry_request(index, RegistryRequest::Get) {
            Ok(RegistryResponse::Registry { registry }) => {
                if let Some(list) = self.projects.get_mut(index) {
                    list.set_registry(registry);
                }
                if let Some(shared) = self.shared.get_mut(index) {
                    shared.registry_known = true;
                }
            }
            Ok(_) => log::debug!("tui: unexpected answer to the registry request"),
            Err(e) => {
                if Some(index) == self.local_index() {
                    self.say(format!("no project list from the session server: {e}"));
                } else {
                    log::debug!("tui: no project list from machine {index}: {e}");
                }
            }
        }
    }

    /// A project list event of machine `index`'s server; false when the
    /// body is none.
    pub(super) fn on_registry_event(&mut self, index: usize, body: &str) -> bool {
        let Ok(RegistryEvent::RegistryChanged { registry }) = serde_json::from_str::<RegistryEvent>(body) else {
            return false;
        };
        if let Some(shared) = self.shared.get_mut(index) {
            shared.registry_known = true;
        }
        if self.projects.get_mut(index).is_some_and(|list| list.set_registry(registry)) {
            self.sync_projects();
        }
        true
    }

    /// Ask again for the project lists of served machines that did not
    /// arrive (a slow link, a timeout), at most every [`REGISTRY_RETRY`].
    pub(super) fn retry_registries(&mut self) {
        for index in 0..self.machines.len() {
            let due = self.shared.get(index).is_some_and(|s| {
                s.ready && !s.registry_known && s.registry_tried.is_none_or(|t| t.elapsed() >= REGISTRY_RETRY)
            });
            if due {
                self.fetch_registry(index);
                if self.shared[index].registry_known {
                    self.sync_projects();
                }
            }
        }
    }

    /// Terminals a new tree shows that the last listing did not know yet
    /// (a split the server just started): list again, so they open now.
    fn refresh_known_for_shared(&mut self, index: usize) {
        let known: HashSet<String> = self
            .known
            .get(index)
            .map(|l| l.iter().map(|t| t.terminal_id.clone()).collect())
            .unwrap_or_default();
        let missing = self.shared.get(index).is_some_and(|shared| {
            shared.projects.values().any(|p| {
                p.layout
                    .as_ref()
                    .is_some_and(|l| l.collect_terminal_ids().iter().any(|id| !known.contains(id)))
            })
        });
        if missing && let Ok(list) = self.machines[index].client.list() {
            self.known[index] = list;
        }
    }

    /// A layout event of machine `index`'s server; false when the body is
    /// none.
    pub(super) fn on_layout_event(&mut self, index: usize, body: &str) -> bool {
        let Ok(event) = serde_json::from_str::<LayoutEvent>(body) else {
            return false;
        };
        if index >= self.shared.len() {
            return true;
        }
        match event {
            LayoutEvent::LayoutChanged { project } => {
                self.projects[index].set_tree(&project);
                self.shared[index].projects.insert(project.id.clone(), project);
                self.refresh_known_for_shared(index);
                self.sync_projects();
            }
            LayoutEvent::LayoutRemoved { project_id } => {
                self.projects[index].remove_tree(&project_id);
                self.shared[index].projects.remove(&project_id);
                self.sync_projects();
            }
            LayoutEvent::OrderChanged { order } => {
                if self.projects[index].set_order(order) {
                    self.sync_projects();
                }
            }
            LayoutEvent::CollapsedChanged { groups } => {
                if self.projects[index].set_collapsed(groups) {
                    self.sync_projects();
                }
            }
            LayoutEvent::ZoomChanged { zoomed } => self.take_zoom(index, zoomed),
            LayoutEvent::RightClickChanged { panes } => {
                self.shared[index].right_click = panes.into_iter().collect();
            }
            LayoutEvent::LayoutFocus { focus, explicit } => {
                // A move this client's user made before this event goes to
                // the server first (else it would count as told, not made).
                self.share_focus();
                self.shared[index].sent_focus = Some(focus.clone());
                self.shared[index].focus = Some(focus.clone());
                let host = self.machines[index].name.clone();
                let pane = focus.pane.clone().map(|id| PaneRef { host, id });
                if explicit {
                    // Asked for (`pane focus`, `project focus`): shown here
                    // too.
                    match pane.filter(|p| self.layout.locate(p).is_some()) {
                        Some(pane) => self.focus_pane(&pane),
                        None => {
                            let key = self.key_of(index, &focus.project_id);
                            self.show_project(&key);
                        }
                    }
                } else if let Some(pane) = pane
                    && self.layout.locate(&pane).is_some_and(|(w, _)| w == self.layout.active)
                    && self.focused().as_ref() != Some(&pane)
                {
                    // Another client's user moved inside the project shown
                    // here: the focus follows. Another project stays there
                    // (herdr's per-client location).
                    self.remember_focus();
                    self.layout.focus(&pane);
                    self.layout_changed();
                }
                // Not a move of this client's user: never sent back.
                if let Some((machine, focus)) = self.current_focus() {
                    self.shared[machine].local_focus = Some(focus);
                } else {
                    self.shared[index].local_focus = None;
                }
            }
        }
        true
    }

    /// Where a dragged sidebar entry would go with the pointer at `at`:
    /// before an entry (`Some(Some(id))`), last (`Some(None)`); `None` off
    /// the projects list (the drag is dropped).
    pub(crate) fn entry_drop_target(&self, at: Position) -> Option<Option<String>> {
        let area = self.view.projects_area;
        if !area.contains(at) {
            return None;
        }
        Some(drop_before(&self.view.entries, at.y))
    }

    /// Move a top-level sidebar entry (a key) before another of the same
    /// machine (to that machine's end with `None` or one of another
    /// machine): the new order goes to its server, which tells every client
    /// (this one included) — the app shows the same order.
    pub(crate) fn move_sidebar_entry(&mut self, key: &str, before: Option<&str>) {
        let Some((index, id)) = self.target_of(key) else {
            return;
        };
        let before = before
            .and_then(|b| self.target_of(b))
            .filter(|(machine, _)| *machine == index)
            .map(|(_, id)| id);
        let Some(order) = notmux_layout::shared::move_before(&self.projects[index].top, &id, before.as_deref()) else {
            return;
        };
        match self.layout_request(index, LayoutRequest::Order { order: order.clone() }) {
            // Shown at once; the server's event confirms it.
            Ok(_) => {
                if self.projects[index].set_order(order) {
                    self.sync_projects();
                }
            }
            Err(e) => self.say(format!("moving the project failed: {e}")),
        }
    }

    /// Fold or unfold a main project's worktrees (a key): the change goes
    /// to its machine's server, which tells every client (this one and the
    /// app).
    pub(crate) fn toggle_worktree_group(&mut self, key: &str) {
        let Some((index, id)) = self.target_of(key) else {
            return;
        };
        let groups = self.projects[index].toggled_collapsed(&id);
        match self.layout_request(index, LayoutRequest::Collapsed { groups: groups.clone() }) {
            // Shown at once; the server's event confirms it.
            Ok(_) => {
                if self.projects[index].set_collapsed(groups) {
                    self.sync_projects();
                }
            }
            Err(e) => self.say(format!("folding the worktrees failed: {e}")),
        }
    }

    /// Machine `index`'s zooms: a workspace of one of its server projects
    /// is zoomed when the server names a zoomed pane for it (the focus,
    /// which the server moves to that pane, picks which one shows).
    pub(super) fn take_zoom(&mut self, index: usize, zoomed: BTreeMap<String, String>) {
        let Some(shared) = self.shared.get_mut(index) else {
            return;
        };
        shared.zoomed = zoomed;
        let mut changed = false;
        for w in 0..self.layout.workspaces.len() {
            let Some((machine, id)) = self.layout.workspaces[w].project.clone().and_then(|k| self.target_of(&k)) else {
                continue;
            };
            if machine != index || !self.shared[index].projects.contains_key(&id) {
                continue;
            }
            let on = self.shared[index].zoomed.contains_key(&id);
            if let Some(tab) = self.layout.workspaces[w].tabs.first_mut()
                && tab.zoom != on
            {
                tab.zoom = on;
                changed = true;
            }
        }
        if changed {
            self.layout_changed();
        }
    }

    /// Zoom or unzoom a pane of a server project through its server, so
    /// every client (the app's fullscreen terminal too) follows. False when
    /// the pane is this client's own (the caller zooms it here).
    pub(crate) fn zoom_shared(&mut self, pane: &PaneRef) -> bool {
        if board::board_tab_project(&pane.id).is_some() {
            return false;
        }
        let Some((index, project)) = self.backed_on(pane) else {
            return false;
        };
        let zoom = self.shared[index].zoomed.get(&project) != Some(&pane.id);
        let _ = self.pane_op(
            index,
            PaneOp::Zoom {
                pane: pane.id.clone(),
                zoom: Some(zoom),
            },
        );
        true
    }

    /// Name a pane of a server project for every client (`None` clears).
    pub(crate) fn rename_shared(&mut self, pane: &PaneRef, name: Option<String>) {
        if let Some((index, _)) = self.backed_on(pane)
            && !self.is_board(pane)
        {
            let _ = self.pane_op(
                index,
                PaneOp::Rename {
                    pane: pane.id.clone(),
                    name,
                },
            );
        }
    }

    /// Whether right clicks on the pane go to its program (herdr's "Send
    /// right-clicks to pane"; its server keeps it for every client).
    pub(crate) fn right_click_to_pane(&self, pane: &PaneRef) -> bool {
        self.machine_index(&pane.host)
            .and_then(|index| self.shared.get(index))
            .is_some_and(|shared| shared.right_click.contains(&pane.id))
    }

    /// Send right clicks on the pane to its program, or back to the menu.
    pub(crate) fn set_right_click(&mut self, pane: &PaneRef, to_pane: bool) {
        let Some(index) = self.machine_index(&pane.host) else {
            return;
        };
        let right_click = if to_pane { RightClick::Pane } else { RightClick::Notmux };
        if self
            .pane_op(
                index,
                PaneOp::Input {
                    pane: pane.id.clone(),
                    right_click,
                },
            )
            .is_ok()
        {
            // Shown at once; the server's event confirms it.
            if to_pane {
                self.shared[index].right_click.insert(pane.id.clone());
            } else {
                self.shared[index].right_click.remove(&pane.id);
            }
        }
    }

    /// Whether `id` is a board pane (a board leaf's slot id) in a tree of
    /// machine `index`.
    pub(crate) fn is_board_id_on(&self, index: usize, id: &str) -> bool {
        self.shared.get(index).is_some_and(|shared| {
            shared
                .projects
                .values()
                .any(|p| p.layout.as_ref().is_some_and(|l| l.collect_boards().iter().any(|s| s == id)))
        })
    }

    /// Whether the pane is a board (not a terminal): a board tab or a board
    /// pane of its server's tree.
    pub(crate) fn is_board(&self, pane: &PaneRef) -> bool {
        self.machine_index(&pane.host)
            .is_some_and(|index| board::board_tab_project(&pane.id).is_some() || self.is_board_id_on(index, &pane.id))
    }

    /// The server project (machine and id) whose workspace shows `pane` (a
    /// pane in a workspace of a project its machine's server has).
    pub(super) fn backed_on(&self, pane: &PaneRef) -> Option<(usize, String)> {
        let index = self.machine_index(&pane.host)?;
        let (w, _) = self.layout.locate(pane)?;
        let (machine, id) = self.target_of(self.layout.workspaces[w].project.as_deref()?)?;
        (machine == index && self.shared[index].projects.contains_key(&id)).then_some((index, id))
    }

    /// The server project whose workspace shows `pane`, as its key.
    pub(super) fn backed(&self, pane: &PaneRef) -> Option<String> {
        self.backed_on(pane).map(|(index, id)| self.key_of(index, &id))
    }

    /// Send an arrangement operation to machine `index`'s server; the new
    /// tree arrives as an event. Returns the new pane's terminal id
    /// (split, tab) or `None`; an error is shown.
    pub(super) fn pane_op(&mut self, index: usize, op: PaneOp) -> Result<Option<String>, String> {
        match self.layout_request(index, LayoutRequest::Op { op }) {
            Ok(LayoutResponse::Done { pane }) => Ok(pane),
            Ok(other) => Err(format!("unexpected answer: {other:?}")),
            Err(e) => {
                self.say(e.clone());
                Err(e)
            }
        }
    }

    /// The focused pane of a server project (its machine), as its server
    /// names it.
    fn current_focus(&self) -> Option<(usize, SharedFocus)> {
        let pane = self.focused()?;
        // A board tab is this client's own; the server's tree lacks it.
        if board::board_tab_project(&pane.id).is_some() {
            return None;
        }
        let (index, project_id) = self.backed_on(&pane)?;
        Some((
            index,
            SharedFocus {
                project_id,
                pane: Some(pane.id),
            },
        ))
    }

    /// Tell the focused pane's server where this client's user moved the
    /// focus. Only a move made here is sent: a focus this client was told
    /// and did not follow (another project) is not answered.
    pub(super) fn share_focus(&mut self) {
        let Some((index, focus)) = self.current_focus() else {
            return;
        };
        // The user is on this machine now: coming back to another one later
        // is a move there, reported again.
        for (machine, shared) in self.shared.iter_mut().enumerate() {
            if machine != index {
                shared.local_focus = None;
            }
        }
        if self.shared[index].local_focus.as_ref() == Some(&focus) {
            return;
        }
        self.shared[index].local_focus = Some(focus.clone());
        if self.shared[index].sent_focus.as_ref() == Some(&focus) {
            return;
        }
        self.shared[index].sent_focus = Some(focus.clone());
        if let Err(e) = self.layout_request(index, LayoutRequest::Focus { focus }) {
            log::debug!("tui: focus not shared: {e}");
        }
    }

    /// Start a shell in a project through machine `index`'s server
    /// (`project: None`: a new project of its own named `name` in `path`);
    /// the server answers with its tree, and this client shows the new pane
    /// once it is there.
    pub(super) fn open_in(
        &mut self,
        index: usize,
        project: Option<String>,
        name: Option<String>,
        path: Option<String>,
        cwd: Option<String>,
        rename: bool,
    ) {
        let Some(host) = self.machines.get(index).map(|m| m.name.clone()) else {
            return;
        };
        let opened = self.pane_op(
            index,
            PaneOp::Open {
                project,
                name,
                path,
                cwd,
                focus: true,
            },
        );
        if let Ok(Some(id)) = opened {
            self.show_when_there(PaneRef { host, id }, rename);
        }
    }

    /// Put a running terminal into the project shown here (when it is of
    /// the terminal's machine), else into the project of its directory on
    /// that machine (its server lists one when it has none); it is focused
    /// once it is there.
    pub(super) fn adopt(&mut self, pane: &PaneRef) -> bool {
        let Some(index) = self.machine_index(&pane.host) else {
            return false;
        };
        let project = self
            .location
            .as_deref()
            .and_then(|key| self.target_of(key))
            .filter(|(machine, id)| *machine == index && self.shared[index].projects.contains_key(id))
            .map(|(_, id)| id);
        // Without the shown project: the project of the terminal's
        // directory (the server lists one there when it has none).
        let path = if project.is_none() {
            self.info(pane).and_then(|i| i.cwd.clone())
        } else {
            None
        };
        let name: Option<String> = None;
        let adopted = self.pane_op(
            index,
            PaneOp::Adopt {
                project,
                terminal: pane.id.clone(),
                name,
                path,
            },
        );
        if adopted.is_ok() {
            self.show_when_there(pane.clone(), false);
        }
        adopted.is_ok()
    }

    /// Whether the pane's machine keeps the arrangement of its panes (its
    /// server's).
    pub(super) fn is_local(&self, pane: &PaneRef) -> bool {
        self.machine_index(&pane.host).is_some_and(|index| self.served(index))
    }

    /// A terminal started here (a command's or a plugin's pane): its
    /// machine's server puts it into the shown project (else a new one of
    /// its own), beside the focused pane on `side` (`None`: as a tab), named
    /// and zoomed as asked; one the server refuses is ended, never kept as
    /// this client's own. False for a machine whose server keeps no
    /// arrangement: the caller shows it as this client's own.
    pub(super) fn place_started(&mut self, pane: &PaneRef, side: Option<Side>, zoom: bool, name: Option<String>) -> bool {
        if !self.is_local(pane) {
            return false;
        }
        let Some(index) = self.machine_index(&pane.host) else {
            return false;
        };
        let focus = self.focused().filter(|f| f.host == pane.host && self.backed(f).is_some());
        if !self.adopt(pane) {
            self.machines[index].client.kill(&pane.id);
            self.panes.remove(pane);
            return true;
        }
        if let (Some(side), Some(focus)) = (side, focus) {
            let zone = match side {
                Side::Left => notmux_layout::shared::Zone::Left,
                Side::Right => notmux_layout::shared::Zone::Right,
                Side::Up => notmux_layout::shared::Zone::Up,
                Side::Down => notmux_layout::shared::Zone::Down,
            };
            let _ = self.pane_op(
                index,
                PaneOp::Move {
                    pane: pane.id.clone(),
                    target: focus.id,
                    zone,
                },
            );
        }
        if let Some(name) = name {
            let _ = self.pane_op(
                index,
                PaneOp::Rename {
                    pane: pane.id.clone(),
                    name: Some(name),
                },
            );
        }
        if zoom {
            let _ = self.pane_op(
                index,
                PaneOp::Zoom {
                    pane: pane.id.clone(),
                    zoom: Some(true),
                },
            );
        }
        true
    }

    /// Name a project of its own (a key) through its machine's server.
    pub(super) fn rename_project(&mut self, key: &str, name: String) {
        if let Some((index, project)) = self.target_of(key) {
            let _ = self.pane_op(index, PaneOp::RenameProject { project, name });
        }
    }

    /// Close every pane of a project (a key) through its machine's server:
    /// a listed project stays without panes, a project of its own ends.
    pub(super) fn close_project(&mut self, key: &str) {
        if let Some((index, project)) = self.target_of(key) {
            let _ = self.pane_op(index, PaneOp::CloseProject { project });
        }
    }

    /// Close a pane of a server project: the server removes it and kills
    /// its terminal; after the last pane a listed project stays without
    /// panes and a project of its own ends (the server decides).
    pub(super) fn close_shared(&mut self, pane: &PaneRef) {
        if let Some(index) = self.machine_index(&pane.host) {
            let _ = self.pane_op(index, PaneOp::Close { pane: pane.id.clone() });
        }
    }

    /// Whether the project (a key) has a tree on its machine's server.
    pub(super) fn has_shared(&self, key: &str) -> bool {
        self.target_of(key)
            .is_some_and(|(index, id)| self.shared[index].projects.contains_key(&id))
    }

    /// How many panes the project's (a key) tree on its server has.
    pub(super) fn project_panes(&self, key: &str) -> usize {
        self.target_of(key)
            .and_then(|(index, id)| self.shared[index].projects.get(&id).cloned())
            .and_then(|p| p.layout)
            .map_or(0, |l| l.collect_pane_ids().len())
    }

    /// A server project's shell ended: its pane closes, as herdr closes a
    /// pane with its process (agent panes the server closes itself). Every
    /// client asks; once it is gone the others' requests find nothing.
    pub(super) fn exited_shared(&mut self, pane: &PaneRef) {
        if let Some(index) = self.machine_index(&pane.host) {
            let _ = self.layout_request(
                index,
                LayoutRequest::Op {
                    op: PaneOp::Close { pane: pane.id.clone() },
                },
            );
        }
    }

    /// Split, in a shared workspace: the server starts the shell.
    pub(super) fn split_shared(&mut self, focus: &PaneRef, vertical: bool) {
        let Some(index) = self.machine_index(&focus.host) else {
            return;
        };
        let cwd = self.info(focus).and_then(|i| i.cwd.clone());
        let _ = self.pane_op(
            index,
            PaneOp::Split {
                pane: focus.id.clone(),
                side: if vertical { Side::Right } else { Side::Down },
                cwd,
                ratio: None,
                focus: true,
            },
        );
    }

    /// A new tab on the focused stack, in a shared workspace.
    pub(super) fn tab_shared(&mut self, focus: &PaneRef) {
        let Some(index) = self.machine_index(&focus.host) else {
            return;
        };
        let cwd = self.info(focus).and_then(|i| i.cwd.clone());
        let _ = self.pane_op(
            index,
            PaneOp::Tab {
                pane: focus.id.clone(),
                cwd,
                focus: true,
            },
        );
    }

    pub(super) fn resize_shared(&mut self, focus: &PaneRef, direction: Direction) {
        let Some(index) = self.machine_index(&focus.host) else {
            return;
        };
        let _ = self.pane_op(
            index,
            PaneOp::Resize {
                pane: focus.id.clone(),
                side: side_of(direction),
                amount: Some(RESIZE_STEP),
            },
        );
    }

    /// A dragged separator, released: both sides' panes get their share.
    pub(super) fn divide_shared(&mut self, handle: &SplitHandle) {
        let Some(tab) = self.layout.active_tab() else {
            return;
        };
        let mut root = tab.root.clone();
        let Some(Node::Split { ratio, first, second, .. }) = root.at_path_mut(&handle.path) else {
            return;
        };
        let Some(index) = first.panes().first().and_then(|p| self.machine_index(&p.host)) else {
            return;
        };
        let ids = |node: &Node| node.panes().into_iter().map(|p| p.id).collect::<Vec<_>>();
        let (first, second, ratio) = (ids(first), ids(second), *ratio);
        let _ = self.pane_op(index, PaneOp::Divide { first, second, ratio });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_goes_before_the_entry_under_the_upper_half_of_the_pointer() {
        // A folder (one row) at 2, a project (two rows) at 4, its worktree
        // below at 6, another project at 8.
        let entries = vec![
            ("f".to_string(), Rect::new(0, 2, 20, 1)),
            ("p".to_string(), Rect::new(0, 4, 20, 2)),
            ("q".to_string(), Rect::new(0, 8, 20, 2)),
        ];
        assert_eq!(drop_before(&entries, 2).as_deref(), Some("f"));
        assert_eq!(drop_before(&entries, 3).as_deref(), Some("p"));
        assert_eq!(drop_before(&entries, 4).as_deref(), Some("p"));
        // The project's second row and its worktree: after it.
        assert_eq!(drop_before(&entries, 5).as_deref(), Some("q"));
        assert_eq!(drop_before(&entries, 7).as_deref(), Some("q"));
        assert_eq!(drop_before(&entries, 9), None);
    }
}
