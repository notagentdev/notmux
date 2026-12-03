//! The app's pane arrangement comes from the session server, which keeps
//! every project's tree for all clients (`notmux tui`, the orchestrator's
//! `notmux pane …`). The app pushes a project's tree after each local change
//! (on the server revision it knows), takes every tree the server announces,
//! and shares the focus. Without the server backend nothing here runs.

use super::NotMux;
use gpui::*;
use notmux_layout::shared::{
    LayoutEnvelope, LayoutEvent, LayoutRequest, LayoutResponse, PaneOp, RightClick, SharedFocus, SharedProject,
};
use notmux_workspace::state::{ProjectData, Workspace};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);

/// What the app and the server agreed on.
#[derive(Default)]
pub(crate) struct LayoutSync {
    /// Per project: the arrangement and revision last agreed with the server.
    known: HashMap<String, SharedProject>,
    /// The server's listing arrived; nothing is pushed before.
    ready: bool,
    /// A push pass is running; `again`: another change came meanwhile.
    busy: bool,
    again: bool,
    /// The focus last sent to or taken from the server.
    focus: Option<SharedFocus>,
    /// The sidebar order last agreed with the server (`None`: the server
    /// has none yet; the app's own goes to it).
    order: Option<Vec<String>>,
    /// The projects with folded worktrees last agreed with the server.
    collapsed: Option<Vec<String>>,
    /// The server's zoomed pane of each project.
    zoomed: BTreeMap<String, String>,
    /// The fullscreen pane (project, pane) last agreed with the server: the
    /// app shows one zoomed pane, as its fullscreen terminal.
    fullscreen: Option<(String, String)>,
    /// The panes passing right clicks on, last agreed with the server.
    right_click: Option<Vec<String>>,
}

/// The app's arrangement of a project, as the server keeps it.
fn shared_of(project: &ProjectData) -> SharedProject {
    SharedProject {
        id: project.id.clone(),
        name: project.name.clone(),
        path: project.path.clone(),
        layout: project.layout.clone(),
        terminal_names: project.terminal_names.clone(),
        managed_runs: project.managed_runs.clone(),
        revision: 0,
    }
}

/// The app's focused pane (terminal id, else slot id).
fn app_focus(ws: &Workspace) -> Option<SharedFocus> {
    let focused = ws.focus_manager.focused_terminal_state()?;
    let pane = ws
        .project(&focused.project_id)
        .and_then(|p| p.layout.as_ref())
        .and_then(|l| l.get_at_path(&focused.layout_path))
        .and_then(|n| n.terminal_id().or_else(|| n.slot_id()).map(str::to_string));
    Some(SharedFocus {
        project_id: focused.project_id,
        pane,
    })
}

fn request_body(request: LayoutRequest) -> Option<String> {
    serde_json::to_string(&LayoutEnvelope::new(request)).ok()
}

impl NotMux {
    /// Follow the server's arrangement: watch local changes and fetch the
    /// server's trees.
    pub(crate) fn start_layout_sync(&mut self, cx: &mut Context<Self>) {
        if self.pty_manager.server().is_none() {
            return;
        }
        cx.observe(&self.workspace, |this, _, cx| this.on_workspace_changed(cx))
            .detach();
        self.layout_resync(cx);
    }

    /// Fetch every tree from the server (start, reconnect): the server's
    /// tree wins for the projects it has; the others are pushed.
    pub(crate) fn layout_resync(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.pty_manager.server().cloned() else {
            return;
        };
        let Some(body) = request_body(LayoutRequest::List) else {
            return;
        };
        let answer = cx
            .background_executor()
            .spawn(async move { server.extension(&body, TIMEOUT) });
        cx.spawn(async move |this: WeakEntity<NotMux>, cx| {
            let answer = match answer.await {
                Ok(answer) => answer,
                Err(e) => {
                    log::warn!("layout sync: no arrangement from the server: {e:#}");
                    return;
                }
            };
            let Ok(LayoutResponse::Projects {
                projects,
                focus,
                order,
                collapsed,
                zoomed,
                right_click,
            }) = serde_json::from_str::<LayoutResponse>(&answer)
            else {
                log::warn!("layout sync: unexpected answer to the listing");
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.layout_sync.known.clear();
                for project in projects {
                    this.take_shared(project, cx);
                }
                this.layout_sync.ready = true;
                if let Some(focus) = focus {
                    this.take_focus(focus, cx);
                }
                if order.is_empty() {
                    this.layout_sync.order = None;
                } else {
                    this.take_order(order, cx);
                }
                // The server's folded worktrees win (none folded is a state
                // too): the app keeps them only in memory.
                this.take_collapsed(collapsed, cx);
                this.take_right_click(right_click, cx);
                // The focused project's zoom shows (the app has one
                // fullscreen pane).
                this.layout_sync.zoomed.clear();
                this.take_zoom(zoomed, cx);
                this.push_changes(cx);
                this.push_order(cx);
            });
        })
        .detach();
    }

    /// A layout event of the server; false when the body is none.
    pub(crate) fn on_layout_event(&mut self, body: &str, cx: &mut Context<Self>) -> bool {
        let Ok(event) = serde_json::from_str::<LayoutEvent>(body) else {
            return false;
        };
        match event {
            LayoutEvent::LayoutChanged { project } => self.take_shared(project, cx),
            LayoutEvent::LayoutRemoved { project_id } => {
                self.layout_sync.known.remove(&project_id);
            }
            LayoutEvent::LayoutFocus { focus } => self.take_focus(focus, cx),
            LayoutEvent::OrderChanged { order } => self.take_order(order, cx),
            LayoutEvent::CollapsedChanged { groups } => self.take_collapsed(groups, cx),
            LayoutEvent::ZoomChanged { zoomed } => self.take_zoom(zoomed, cx),
            LayoutEvent::RightClickChanged { panes } => self.take_right_click(panes, cx),
        }
        true
    }

    /// Show the server's zooms as the app's fullscreen pane: a pane just
    /// zoomed (by another client, `notmux pane zoom`) goes fullscreen; the
    /// fullscreen pane's project unzoomed leaves fullscreen. At a listing
    /// (nothing known before) the focused project's zoom shows.
    fn take_zoom(&mut self, zoomed: BTreeMap<String, String>, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.layout_sync.zoomed, zoomed.clone());
        let (current, focused) = {
            let ws = self.workspace.read(cx);
            let current = ws
                .focus_manager
                .fullscreen_state()
                .map(|(p, t)| (p.to_string(), t.to_string()));
            (current, ws.focus_manager.focused_project_id().cloned())
        };
        let newly = zoomed
            .iter()
            .filter(|(project, pane)| before.get(*project) != Some(*pane))
            .map(|(project, pane)| (project.clone(), pane.clone()))
            .next_back();
        let at_listing = before.is_empty();
        let target = match (&current, newly) {
            (_, Some(newly)) if !at_listing => Some(newly),
            (Some((project, _)), _) if !zoomed.contains_key(project) => None,
            (Some(shown), _) => Some(shown.clone()),
            (None, _) => focused.and_then(|p| zoomed.get(&p).map(|pane| (p, pane.clone()))),
        };
        // What the app shows now is agreed: on_workspace_changed must not
        // send it back.
        self.layout_sync.fullscreen = target.clone();
        if target == current {
            return;
        }
        self.workspace.update(cx, |ws, cx| match target {
            Some((project, pane)) => ws.set_fullscreen_terminal(project, pane, cx),
            None => ws.exit_fullscreen(cx),
        });
    }

    /// Send the app's fullscreen pane as the server's zoom when it changed
    /// here (entered, left or moved in the app).
    fn push_zoom(&mut self, cx: &mut Context<Self>) {
        let mine = self
            .workspace
            .read(cx)
            .focus_manager
            .fullscreen_state()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .filter(|(p, _)| !p.starts_with("remote:"));
        if self.layout_sync.fullscreen == mine {
            return;
        }
        let before = std::mem::replace(&mut self.layout_sync.fullscreen, mine.clone());
        let mut ops = Vec::new();
        if let Some((project, pane)) = before
            && mine.as_ref().is_none_or(|(p, _)| *p != project)
            && self.layout_sync.zoomed.get(&project) == Some(&pane)
        {
            ops.push(PaneOp::Zoom { pane, zoom: Some(false) });
        }
        if let Some((_, pane)) = mine {
            ops.push(PaneOp::Zoom { pane, zoom: Some(true) });
        }
        self.send_ops(ops, "zoom", cx);
    }

    /// Pass right clicks on for exactly the panes the server names.
    fn take_right_click(&mut self, panes: Vec<String>, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws, cx| ws.apply_shared_right_click(&panes, cx));
        self.layout_sync.right_click = Some(panes);
    }

    /// Send the panes switched in the app's terminal menu.
    fn push_right_click(&mut self, cx: &mut Context<Self>) {
        let mine = self.workspace.read(cx).right_click_panes();
        let Some(agreed) = self.layout_sync.right_click.replace(mine.clone()) else {
            return;
        };
        if agreed == mine {
            return;
        }
        let mut ops: Vec<PaneOp> = mine
            .iter()
            .filter(|p| !agreed.contains(p))
            .map(|pane| PaneOp::Input {
                pane: pane.clone(),
                right_click: RightClick::Pane,
            })
            .collect();
        ops.extend(agreed.iter().filter(|p| !mine.contains(p)).map(|pane| PaneOp::Input {
            pane: pane.clone(),
            right_click: RightClick::Notmux,
        }));
        self.send_ops(ops, "right-click setting", cx);
    }

    /// Send operations to the server in order, off the main thread.
    fn send_ops(&self, ops: Vec<PaneOp>, what: &'static str, cx: &mut Context<Self>) {
        if ops.is_empty() {
            return;
        }
        let Some(server) = self.pty_manager.server().cloned() else {
            return;
        };
        let bodies: Vec<String> = ops
            .into_iter()
            .filter_map(|op| request_body(LayoutRequest::Op { op }))
            .collect();
        cx.background_executor()
            .spawn(async move {
                for body in bodies {
                    if let Err(e) = server.extension(&body, TIMEOUT) {
                        log::debug!("layout sync: {what} not sent: {e:#}");
                    }
                }
            })
            .detach();
    }

    /// Fold the worktrees the server names (another client folded or
    /// unfolded a group).
    fn take_collapsed(&mut self, groups: Vec<String>, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws, cx| ws.apply_shared_collapsed(&groups, cx));
        self.layout_sync.collapsed = Some(groups);
    }

    /// Send the app's folded worktrees when they differ from the agreed
    /// ones (folded or unfolded in the app).
    fn push_collapsed(&mut self, cx: &mut Context<Self>) {
        let mine = self.workspace.read(cx).collapsed_worktree_groups();
        if self.layout_sync.collapsed.as_ref() == Some(&mine) {
            return;
        }
        self.layout_sync.collapsed = Some(mine.clone());
        if let (Some(server), Some(body)) =
            (self.pty_manager.server().cloned(), request_body(LayoutRequest::Collapsed { groups: mine }))
        {
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = server.extension(&body, TIMEOUT) {
                        log::debug!("layout sync: folded worktrees not sent: {e:#}");
                    }
                })
                .detach();
        }
    }

    /// Show the server's sidebar order (another client moved an entry).
    fn take_order(&mut self, order: Vec<String>, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws, cx| ws.apply_shared_order(&order, cx));
        self.layout_sync.order = Some(order);
    }

    /// Send the app's sidebar order when it differs from the agreed one
    /// (moved in the app, a project added or removed, or the server has
    /// none yet).
    fn push_order(&mut self, cx: &mut Context<Self>) {
        let mine = self.workspace.read(cx).sidebar_order();
        if self.layout_sync.order.as_ref() == Some(&mine) {
            return;
        }
        self.layout_sync.order = Some(mine.clone());
        if let (Some(server), Some(body)) =
            (self.pty_manager.server().cloned(), request_body(LayoutRequest::Order { order: mine }))
        {
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = server.extension(&body, TIMEOUT) {
                        log::debug!("layout sync: sidebar order not sent: {e:#}");
                    }
                })
                .detach();
        }
    }

    /// Show the server's arrangement of a project the app has.
    fn take_shared(&mut self, project: SharedProject, cx: &mut Context<Self>) {
        let current = self.workspace.read(cx).project(&project.id).map(shared_of);
        let Some(current) = current else {
            return;
        };
        log::debug!(
            "layout sync: server revision {} of {} ({})",
            project.revision,
            project.id,
            if current.same_arrangement(&project) { "as shown" } else { "taking it" }
        );
        if !current.same_arrangement(&project) {
            let applied = self.workspace.update(cx, |ws, cx| {
                ws.apply_shared_arrangement(
                    &project.id,
                    project.layout.clone(),
                    project.terminal_names.clone(),
                    project.managed_runs.clone(),
                    cx,
                )
            });
            if !applied {
                return;
            }
        }
        self.layout_sync.known.insert(project.id.clone(), project);
    }

    /// Focus the pane the server names (another client moved the focus).
    fn take_focus(&mut self, focus: SharedFocus, cx: &mut Context<Self>) {
        self.layout_sync.focus = Some(focus.clone());
        let Some(pane) = focus.pane.clone() else {
            // A project without a pane (`notmux project focus`): the app's
            // "Focus Project".
            self.workspace.update(cx, |ws, cx| {
                let shown = ws.focus_manager.focused_project_id() == Some(&focus.project_id);
                if !shown && ws.project(&focus.project_id).is_some() {
                    ws.set_focused_project(Some(focus.project_id.clone()), cx);
                }
            });
            return;
        };
        self.workspace.update(cx, |ws, cx| {
            if app_focus(ws).as_ref() == Some(&focus) {
                return;
            }
            let Some(path) = ws
                .project(&focus.project_id)
                .and_then(|p| p.layout.as_ref())
                .and_then(|l| l.find_pane_path(&pane))
            else {
                return;
            };
            ws.set_focused_project(Some(focus.project_id.clone()), cx);
            ws.set_focused_terminal(focus.project_id.clone(), path, cx);
        });
    }

    fn on_workspace_changed(&mut self, cx: &mut Context<Self>) {
        if !self.layout_sync.ready {
            return;
        }
        self.push_changes(cx);
        self.push_order(cx);
        self.push_collapsed(cx);
        self.push_zoom(cx);
        self.push_right_click(cx);
        // A remote project's focus stays here; its host has its own.
        let focus = app_focus(self.workspace.read(cx)).filter(|f| !f.project_id.starts_with("remote:"));
        if let Some(focus) = focus
            && self.layout_sync.focus.as_ref() != Some(&focus)
        {
            self.layout_sync.focus = Some(focus.clone());
            if let (Some(server), Some(body)) =
                (self.pty_manager.server().cloned(), request_body(LayoutRequest::Focus { focus }))
            {
                cx.background_executor()
                    .spawn(async move {
                        if let Err(e) = server.extension(&body, TIMEOUT) {
                            log::debug!("layout sync: focus not sent: {e:#}");
                        }
                    })
                    .detach();
            }
        }
    }

    /// Push every project whose arrangement differs from the agreed one,
    /// one pass at a time.
    fn push_changes(&mut self, cx: &mut Context<Self>) {
        if self.layout_sync.busy {
            self.layout_sync.again = true;
            return;
        }
        let Some(server) = self.pty_manager.server().cloned() else {
            return;
        };
        let changed: Vec<(SharedProject, u64)> = self
            .workspace
            .read(cx)
            .data()
            .projects
            .iter()
            .filter(|p| !p.is_remote)
            .map(shared_of)
            .filter_map(|mine| match self.layout_sync.known.get(&mine.id) {
                Some(agreed) if agreed.same_arrangement(&mine) => None,
                Some(agreed) => {
                    let base = agreed.revision;
                    Some((mine, base))
                }
                None => Some((mine, 0)),
            })
            .collect();
        let app_ids: std::collections::HashSet<String> =
            self.workspace.read(cx).data().projects.iter().map(|p| p.id.clone()).collect();
        let removed: Vec<String> = self
            .layout_sync
            .known
            .keys()
            .filter(|id| !app_ids.contains(*id))
            .cloned()
            .collect();
        if changed.is_empty() && removed.is_empty() {
            return;
        }
        for id in &removed {
            self.layout_sync.known.remove(id);
        }
        log::debug!(
            "layout sync: pushing {:?}, removing {removed:?}",
            changed.iter().map(|(p, base)| (&p.id, base)).collect::<Vec<_>>()
        );
        self.layout_sync.busy = true;
        let work = cx.background_executor().spawn(async move {
            let mut answers = Vec::new();
            for id in removed {
                if let Some(body) = request_body(LayoutRequest::Remove { project_id: id }) {
                    let _ = server.extension(&body, TIMEOUT);
                }
            }
            for (project, base) in changed {
                let Some(body) = request_body(LayoutRequest::Push {
                    project: project.clone(),
                    base,
                }) else {
                    continue;
                };
                let answer = server
                    .extension(&body, TIMEOUT)
                    .ok()
                    .and_then(|a| serde_json::from_str::<LayoutResponse>(&a).ok());
                answers.push((project, answer));
            }
            answers
        });
        cx.spawn(async move |this: WeakEntity<NotMux>, cx| {
            let answers = work.await;
            let _ = this.update(cx, |this, cx| {
                for (mut project, answer) in answers {
                    match answer {
                        Some(LayoutResponse::Accepted { revision }) => {
                            project.revision = revision;
                            this.layout_sync.known.insert(project.id.clone(), project);
                        }
                        // Changed on the server meanwhile: its tree wins.
                        Some(LayoutResponse::Stale { project }) => this.take_shared(project, cx),
                        other => log::warn!("layout sync: push of {} not taken: {other:?}", project.id),
                    }
                }
                this.layout_sync.busy = false;
                if std::mem::take(&mut this.layout_sync.again) {
                    this.push_changes(cx);
                }
            });
        })
        .detach();
    }
}
