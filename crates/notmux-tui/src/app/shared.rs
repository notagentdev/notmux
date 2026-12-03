//! The pane arrangement comes from the session server of this machine: it
//! keeps every project's tree (the app's projects and this client's own
//! workspaces, as `tui:` projects) and announces each change. A workspace
//! with a project shows the server's tree; what the user does to it here
//! (drag, split, close, resize, switch tabs) goes to the server as an
//! operation and comes back as the new tree, for every client at once. The
//! focus is shared as well. Workspaces of other machines (SSH) stay this
//! client's own.

use super::*;
use notmux_layout::LayoutNode;
use notmux_layout::shared::{
    LayoutEnvelope, LayoutEvent, LayoutRequest, LayoutResponse, PaneOp, RightClick, SharedFocus, SharedProject,
    Side,
};
use std::collections::BTreeMap;

/// Project id prefix of this client's own workspaces on the server.
pub(crate) const OWN_PREFIX: &str = "tui:";

const TIMEOUT: Duration = Duration::from_secs(5);

/// The server's arrangement as this client last saw it.
#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) projects: HashMap<String, SharedProject>,
    pub(crate) focus: Option<SharedFocus>,
    /// The listing arrived (before it, nothing is mirrored from the server).
    pub(crate) ready: bool,
    /// Revision last mirrored per project.
    pub(crate) mirrored: HashMap<String, u64>,
    /// App projects whose saved tree was given to the server.
    pub(crate) seeded: HashSet<String>,
    /// The focus last sent.
    pub(crate) sent_focus: Option<SharedFocus>,
    /// The zoomed pane of each project that has one (`pane zoom`).
    pub(crate) zoomed: BTreeMap<String, String>,
    /// The panes whose right clicks go to their program (`pane input`).
    pub(crate) right_click: HashSet<String>,
}

/// The TUI's tree as the server's: splits keep direction and ratio, stacks
/// become tab groups.
pub(crate) fn to_layout(node: &Node, is_board: &dyn Fn(&str) -> bool) -> LayoutNode {
    let leaf = |pane: &PaneRef| {
        if is_board(&pane.id) {
            LayoutNode::Board { slot_id: pane.id.clone() }
        } else {
            LayoutNode::new_terminal_with_ids(uuid::Uuid::new_v4().to_string(), pane.id.clone())
        }
    };
    match node {
        Node::Pane { pane } => leaf(pane),
        Node::Split {
            vertical,
            ratio,
            first,
            second,
        } => LayoutNode::Split {
            direction: if *vertical {
                notmux_layout::SplitDirection::Vertical
            } else {
                notmux_layout::SplitDirection::Horizontal
            },
            sizes: vec![ratio * 100.0, (1.0 - ratio) * 100.0],
            children: vec![to_layout(first, is_board), to_layout(second, is_board)],
        },
        Node::Stack { panes, active } => LayoutNode::Tabs {
            children: panes.iter().map(leaf).collect(),
            active_tab: *active,
        },
    }
}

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
    /// The machine whose server keeps the arrangement (this machine).
    pub(super) fn local_index(&self) -> Option<usize> {
        self.machines.iter().position(|m| m.origin == Origin::Local)
    }

    fn layout_request(&self, request: LayoutRequest) -> Result<LayoutResponse, String> {
        let index = self.local_index().ok_or("no local server")?;
        let body = serde_json::to_string(&LayoutEnvelope::new(request)).map_err(|e| e.to_string())?;
        let answer = self.machines[index]
            .client
            .extension(&body, TIMEOUT)
            .map_err(|e| format!("{e:#}"))?;
        match serde_json::from_str::<LayoutResponse>(&answer) {
            Ok(LayoutResponse::Error { message, .. }) => Err(message),
            Ok(response) => Ok(response),
            Err(e) => Err(format!("unexpected answer: {e}")),
        }
    }

    /// Fetch every tree from the server (start, reconnect).
    pub(super) fn fetch_shared(&mut self) {
        match self.layout_request(LayoutRequest::List) {
            Ok(LayoutResponse::Projects {
                projects,
                focus,
                order,
                collapsed,
                zoomed,
                right_click,
            }) => {
                self.shared.projects = projects.into_iter().map(|p| (p.id.clone(), p)).collect();
                self.shared.focus = focus;
                self.shared.ready = true;
                self.shared.right_click = right_click.into_iter().collect();
                self.projects.set_order(order);
                self.projects.set_collapsed(collapsed);
                self.refresh_known_for_shared();
                self.take_zoom(zoomed);
            }
            Ok(_) => log::debug!("tui: unexpected answer to the layout listing"),
            Err(e) => log::debug!("tui: no arrangement from the server: {e}"),
        }
    }

    /// Terminals a new tree shows that the last listing did not know yet
    /// (a split the server just started): list again, so they open now.
    fn refresh_known_for_shared(&mut self) {
        let Some(index) = self.local_index() else {
            return;
        };
        let known: HashSet<String> = self
            .known
            .get(index)
            .map(|l| l.iter().map(|t| t.terminal_id.clone()).collect())
            .unwrap_or_default();
        let missing = self.shared.projects.values().any(|p| {
            p.layout
                .as_ref()
                .is_some_and(|l| l.collect_terminal_ids().iter().any(|id| !known.contains(id)))
        });
        if missing && let Ok(list) = self.machines[index].client.list() {
            self.known[index] = list;
        }
    }

    /// A layout event of the local server; false when the body is none.
    pub(super) fn on_layout_event(&mut self, index: usize, body: &str) -> bool {
        let Ok(event) = serde_json::from_str::<LayoutEvent>(body) else {
            return false;
        };
        if Some(index) != self.local_index() {
            return true;
        }
        match event {
            LayoutEvent::LayoutChanged { project } => {
                self.shared.projects.insert(project.id.clone(), project);
                self.refresh_known_for_shared();
                self.sync_projects();
            }
            LayoutEvent::LayoutRemoved { project_id } => {
                self.shared.projects.remove(&project_id);
                self.sync_projects();
            }
            LayoutEvent::OrderChanged { order } => {
                if self.projects.set_order(order) {
                    self.sync_projects();
                }
            }
            LayoutEvent::CollapsedChanged { groups } => {
                if self.projects.set_collapsed(groups) {
                    self.sync_projects();
                }
            }
            LayoutEvent::ZoomChanged { zoomed } => self.take_zoom(zoomed),
            LayoutEvent::RightClickChanged { panes } => {
                self.shared.right_click = panes.into_iter().collect();
            }
            LayoutEvent::LayoutFocus { focus } => {
                self.shared.sent_focus = Some(focus.clone());
                self.shared.focus = Some(focus.clone());
                let host = self.machines[index].name.clone();
                // A project without a pane (`notmux project focus`): its
                // workspace, when this client shows it.
                if focus.pane.is_none()
                    && let Some(w) = self.layout.project_workspace(&focus.project_id)
                    && w != self.layout.active
                {
                    self.switch_workspace(w);
                }
                if let Some(id) = focus.pane {
                    let pane = PaneRef { host, id };
                    if self.layout.locate(&pane).is_some() && self.focused().as_ref() != Some(&pane) {
                        self.remember_focus();
                        self.layout.focus(&pane);
                        self.layout_changed();
                    }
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

    /// Move a top-level sidebar entry before another (to the end with
    /// `None`): the new order goes to the server, which tells every client
    /// (this one included) — the app shows the same order.
    pub(crate) fn move_sidebar_entry(&mut self, id: &str, before: Option<&str>) {
        let Some(order) = notmux_layout::shared::move_before(&self.projects.top, id, before) else {
            return;
        };
        match self.layout_request(LayoutRequest::Order { order: order.clone() }) {
            // Shown at once; the server's event confirms it.
            Ok(_) => {
                if self.projects.set_order(order) {
                    self.sync_projects();
                }
            }
            Err(e) => self.say(format!("moving the project failed: {e}")),
        }
    }

    /// Fold or unfold a main project's worktrees: the change goes to the
    /// server, which tells every client (this one and the app).
    pub(crate) fn toggle_worktree_group(&mut self, id: &str) {
        let groups = self.projects.toggled_collapsed(id);
        match self.layout_request(LayoutRequest::Collapsed { groups: groups.clone() }) {
            // Shown at once; the server's event confirms it.
            Ok(_) => {
                if self.projects.set_collapsed(groups) {
                    self.sync_projects();
                }
            }
            Err(e) => self.say(format!("folding the worktrees failed: {e}")),
        }
    }

    /// The server's zooms: a workspace of a server project is zoomed when
    /// the server names a zoomed pane for it (the focus, which the server
    /// moves to that pane, picks which one shows).
    pub(super) fn take_zoom(&mut self, zoomed: BTreeMap<String, String>) {
        self.shared.zoomed = zoomed;
        let mut changed = false;
        for ws in &mut self.layout.workspaces {
            let Some(project) = ws.project.as_ref() else {
                continue;
            };
            if !self.shared.projects.contains_key(project) {
                continue;
            }
            let on = self.shared.zoomed.contains_key(project);
            if let Some(tab) = ws.tabs.first_mut()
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

    /// Zoom or unzoom a pane of a server project through the server, so
    /// every client (the app's fullscreen terminal too) follows. False when
    /// the pane is this client's own (the caller zooms it here).
    pub(crate) fn zoom_shared(&mut self, pane: &PaneRef) -> bool {
        if board::board_tab_project(&pane.id).is_some() {
            return false;
        }
        let Some(project) = self.backed(pane) else {
            return false;
        };
        let zoom = self.shared.zoomed.get(&project) != Some(&pane.id);
        let _ = self.pane_op(PaneOp::Zoom {
            pane: pane.id.clone(),
            zoom: Some(zoom),
        });
        true
    }

    /// Name a pane of a server project for every client (`None` clears).
    pub(crate) fn rename_shared(&mut self, pane: &PaneRef, name: Option<String>) {
        if self.backed(pane).is_some() && !self.is_board(pane) {
            let _ = self.pane_op(PaneOp::Rename {
                pane: pane.id.clone(),
                name,
            });
        }
    }

    /// Whether right clicks on the pane go to its program (herdr's "Send
    /// right-clicks to pane"; the server keeps it for every client).
    pub(crate) fn right_click_to_pane(&self, pane: &PaneRef) -> bool {
        self.local_index()
            .is_some_and(|index| pane.host == self.machines[index].name)
            && self.shared.right_click.contains(&pane.id)
    }

    /// Send right clicks on the pane to its program, or back to the menu.
    pub(crate) fn set_right_click(&mut self, pane: &PaneRef, to_pane: bool) {
        let right_click = if to_pane { RightClick::Pane } else { RightClick::Notmux };
        if self
            .pane_op(PaneOp::Input {
                pane: pane.id.clone(),
                right_click,
            })
            .is_ok()
        {
            // Shown at once; the server's event confirms it.
            if to_pane {
                self.shared.right_click.insert(pane.id.clone());
            } else {
                self.shared.right_click.remove(&pane.id);
            }
        }
    }

    /// Whether `id` is a board pane (a board leaf's slot id) in a tree of
    /// the local server.
    pub(crate) fn is_board_id(&self, id: &str) -> bool {
        self.shared
            .projects
            .values()
            .any(|p| p.layout.as_ref().is_some_and(|l| l.collect_boards().iter().any(|s| s == id)))
    }

    /// Whether the pane is a board (not a terminal): a board tab or a board
    /// pane of a server tree.
    pub(crate) fn is_board(&self, pane: &PaneRef) -> bool {
        self.local_index()
            .is_some_and(|index| pane.host == self.machines[index].name)
            && (board::board_tab_project(&pane.id).is_some() || self.is_board_id(&pane.id))
    }

    /// The server project whose workspace shows `pane` (a local pane in a
    /// workspace with a project the server has).
    pub(super) fn backed(&self, pane: &PaneRef) -> Option<String> {
        let index = self.local_index()?;
        if pane.host != self.machines[index].name {
            return None;
        }
        let (w, _) = self.layout.locate(pane)?;
        let project = self.layout.workspaces[w].project.clone()?;
        self.shared.projects.contains_key(&project).then_some(project)
    }

    /// Send an arrangement operation; the new tree arrives as an event.
    /// Returns the new pane's terminal id (split, tab) or `None`; an error
    /// is shown.
    pub(super) fn pane_op(&mut self, op: PaneOp) -> Result<Option<String>, String> {
        match self.layout_request(LayoutRequest::Op { op }) {
            Ok(LayoutResponse::Done { pane }) => Ok(pane),
            Ok(other) => Err(format!("unexpected answer: {other:?}")),
            Err(e) => {
                self.say(e.clone());
                Err(e)
            }
        }
    }

    /// Tell the server where the focus is, when it moved here.
    pub(super) fn share_focus(&mut self) {
        let Some(pane) = self.focused() else {
            return;
        };
        // A board tab is this client's own; the server's tree lacks it.
        if board::board_tab_project(&pane.id).is_some() {
            return;
        }
        let Some(project_id) = self.backed(&pane) else {
            return;
        };
        let focus = SharedFocus {
            project_id,
            pane: Some(pane.id.clone()),
        };
        if self.shared.sent_focus.as_ref() == Some(&focus) {
            return;
        }
        self.shared.sent_focus = Some(focus.clone());
        if let Err(e) = self.layout_request(LayoutRequest::Focus { focus }) {
            log::debug!("tui: focus not shared: {e}");
        }
    }

    /// This client's own workspaces on this machine become server projects
    /// (`tui:<id>`), so the server keeps and shows their arrangement too.
    pub(super) fn share_own_workspaces(&mut self) {
        let Some(index) = self.local_index() else {
            return;
        };
        if !self.shared.ready {
            return;
        }
        let host = self.machines[index].name.clone();
        for w in 0..self.layout.workspaces.len() {
            let ws = &self.layout.workspaces[w];
            if ws.project.is_some() {
                continue;
            }
            let Some(tab) = ws.tabs.first() else {
                continue;
            };
            if tab.root.panes().iter().any(|p| p.host != host) {
                continue;
            }
            let id = format!("{OWN_PREFIX}{}", uuid::Uuid::new_v4());
            let project = SharedProject {
                id: id.clone(),
                name: ws.name.clone(),
                path: ws.cwd.clone().unwrap_or_default(),
                layout: Some(to_layout(&tab.root, &|id| self.is_board_id(id))),
                terminal_names: tab
                    .root
                    .panes()
                    .iter()
                    .filter_map(|p| self.layout.pane_names.get(&p.key()).map(|n| (p.id.clone(), n.clone())))
                    .collect(),
                managed_runs: HashMap::new(),
                revision: 0,
            };
            match self.layout_request(LayoutRequest::Push {
                project: project.clone(),
                base: 0,
            }) {
                Ok(LayoutResponse::Accepted { revision }) => {
                    let mut project = project;
                    project.revision = revision;
                    self.shared.mirrored.insert(id.clone(), revision);
                    self.shared.projects.insert(id.clone(), project);
                    self.layout.workspaces[w].project = Some(id);
                    self.layout_changed();
                }
                other => log::debug!("tui: workspace {} not shared: {other:?}", self.layout.workspaces[w].name),
            }
        }
    }

    /// Give the server an app project's saved tree, once, when it does not
    /// have the project yet (the app is not running).
    pub(super) fn seed_project(&mut self, project: &crate::projects::Project) {
        if !self.shared.ready
            || self.shared.projects.contains_key(&project.id)
            || project.layout.is_none()
            || !self.shared.seeded.insert(project.id.clone())
        {
            return;
        }
        let shared = SharedProject {
            id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            layout: project.layout.clone(),
            terminal_names: project.terminal_names.clone(),
            managed_runs: HashMap::new(),
            revision: 0,
        };
        if let Err(e) = self.layout_request(LayoutRequest::Push { project: shared, base: 0 }) {
            log::debug!("tui: project {} not given to the server: {e}", project.id);
        }
    }

    /// Close a pane of a shared workspace: the server removes it (and kills
    /// its terminal). The last pane of an own workspace ends the workspace.
    pub(super) fn close_shared(&mut self, pane: &PaneRef, project: &str) {
        if self.pane_op(PaneOp::Close { pane: pane.id.clone() }).is_ok() {
            return;
        }
        // The last pane of an app project (the server keeps it): closed
        // as in the app.
        if !project.starts_with(OWN_PREFIX) && self.project_panes(project) <= 1 {
            self.close_project_panes(project);
            return;
        }
        if project.starts_with(OWN_PREFIX) {
            self.say_clear();
            if let Some(index) = self.machine_index(&pane.host) {
                self.machines[index].client.kill(&pane.id);
            }
            let _ = self.layout_request(LayoutRequest::Remove {
                project_id: project.to_string(),
            });
        }
    }

    /// How many panes the project's shared arrangement has.
    pub(super) fn project_panes(&self, project: &str) -> usize {
        self.shared
            .projects
            .get(project)
            .and_then(|p| p.layout.as_ref())
            .map_or(0, |l| l.collect_pane_ids().len())
    }

    /// Close every pane of an app project: as in the app after its last
    /// pane closed, the project stays without a layout and its terminals
    /// end.
    pub(super) fn close_project_panes(&mut self, project: &str) {
        let Some(current) = self.shared.projects.get(project).cloned() else {
            return;
        };
        let terminals = current.layout.as_ref().map(|l| l.collect_terminal_ids()).unwrap_or_default();
        let emptied = SharedProject {
            layout: None,
            terminal_names: HashMap::new(),
            managed_runs: HashMap::new(),
            ..current.clone()
        };
        match self.layout_request(LayoutRequest::Push {
            project: emptied,
            base: current.revision,
        }) {
            Ok(LayoutResponse::Accepted { .. }) => {}
            Ok(LayoutResponse::Stale { .. }) => {
                self.say(format!("{} changed meanwhile, try again", current.name));
                return;
            }
            Ok(other) => {
                self.say(format!("closing {} failed: {other:?}", current.name));
                return;
            }
            Err(e) => {
                self.say(format!("closing {} failed: {e}", current.name));
                return;
            }
        }
        self.say_clear();
        if let Some(index) = self.local_index() {
            for terminal in &terminals {
                self.machines[index].client.kill(terminal);
            }
        }
    }

    /// A shared pane's terminal ended: the server drops its pane (agent
    /// panes it drops itself).
    pub(super) fn exited_shared(&mut self, pane: &PaneRef, project: &str) {
        let last = self
            .shared
            .projects
            .get(project)
            .and_then(|p| p.layout.as_ref())
            .is_some_and(|l| l.collect_pane_ids().len() <= 1);
        if last {
            if project.starts_with(OWN_PREFIX) {
                let _ = self.layout_request(LayoutRequest::Remove {
                    project_id: project.to_string(),
                });
            }
            return;
        }
        let _ = self.layout_request(LayoutRequest::Op {
            op: PaneOp::Close { pane: pane.id.clone() },
        });
    }

    /// Split, in a shared workspace: the server starts the shell.
    pub(super) fn split_shared(&mut self, focus: &PaneRef, vertical: bool) {
        let cwd = self.info(focus).and_then(|i| i.cwd.clone());
        let _ = self.pane_op(PaneOp::Split {
            pane: focus.id.clone(),
            side: if vertical { Side::Right } else { Side::Down },
            cwd,
            ratio: None,
            focus: true,
        });
    }

    /// A new tab on the focused stack, in a shared workspace.
    pub(super) fn tab_shared(&mut self, focus: &PaneRef) {
        let cwd = self.info(focus).and_then(|i| i.cwd.clone());
        let _ = self.pane_op(PaneOp::Tab {
            pane: focus.id.clone(),
            cwd,
            focus: true,
        });
    }

    pub(super) fn resize_shared(&mut self, focus: &PaneRef, direction: Direction) {
        let _ = self.pane_op(PaneOp::Resize {
            pane: focus.id.clone(),
            side: side_of(direction),
            amount: Some(RESIZE_STEP),
        });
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
        let ids = |node: &Node| node.panes().into_iter().map(|p| p.id).collect::<Vec<_>>();
        let (first, second, ratio) = (ids(first), ids(second), *ratio);
        let _ = self.pane_op(PaneOp::Divide { first, second, ratio });
    }

    fn say_clear(&mut self) {
        self.message = None;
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

    fn pane(id: &str) -> PaneRef {
        PaneRef {
            host: "local".into(),
            id: id.into(),
        }
    }

    #[test]
    fn the_tui_tree_becomes_the_servers_with_its_ratios_and_stacks() {
        let node = Node::Split {
            vertical: true,
            ratio: 0.3,
            first: Box::new(Node::leaf(pane("a"))),
            second: Box::new(Node::Stack {
                panes: vec![pane("b"), pane("c")],
                active: 1,
            }),
        };
        let layout = to_layout(&node, &|id| id == "c");
        assert_eq!(layout.collect_terminal_ids(), vec!["a", "b"]);
        assert_eq!(layout.collect_boards(), vec!["c"]);
        match layout {
            LayoutNode::Split { sizes, children, .. } => {
                assert!((sizes[0] - 30.0).abs() < 0.01);
                assert!(matches!(children[1], LayoutNode::Tabs { active_tab: 1, .. }));
            }
            other => assert!(matches!(other, LayoutNode::Split { .. }), "{other:?}"),
        }
    }
}
