//! The pane arrangement inside the session server: every project's tree
//! (the app's `LayoutNode` format) and the shared focus. Clients show these
//! trees; the app pushes a project's tree after a local change, `notmux
//! tui` and the orchestrator (`notmux pane …`) send operations
//! (`notmux_layout::shared`). Every change reaches every client as a
//! `layout_changed` event. Saved in `<config dir>/orchestration/layouts.json`,
//! so the arrangement survives server restarts with the terminals. The
//! project list every client shows (`notmux_state::registry`) lives here
//! too ([`registry`]), so a project and its tree change together.

mod registry;

use notmux_layout::LayoutNode;
use notmux_layout::shared::{
    self, LayoutEvent, LayoutResponse, OpError, PaneInfo, PaneOp, RightClick, SharedFocus, SharedProject, Side, Zone,
};
use notmux_terminal::pty_server::host::ServerContext;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    projects: BTreeMap<String, SharedProject>,
    #[serde(default)]
    focus: Option<SharedFocus>,
    /// Last revision given out (revisions only grow, across projects).
    #[serde(default)]
    revision: u64,
    /// The sidebar's top-level entries (project and folder ids) in order.
    #[serde(default)]
    order: Vec<String>,
    /// The projects whose worktrees are folded away in the sidebar.
    #[serde(default)]
    collapsed: Vec<String>,
    /// The zoomed pane of each project that has one.
    #[serde(default)]
    zoomed: BTreeMap<String, String>,
    /// The panes whose right clicks go to their program.
    #[serde(default)]
    right_click: BTreeSet<String>,
    /// Every project the store ever kept: an app project it removed is not
    /// started again from the app's saved tree ([`LayoutStore::seed`]).
    #[serde(default)]
    known: BTreeSet<String>,
    /// The projects and folders every client shows.
    #[serde(default)]
    registry: notmux_state::registry::Registry,
    /// The registry holds the app's projects: taken from its saved
    /// workspace once, at the first start of a server that keeps them.
    #[serde(default)]
    registry_ready: bool,
    /// Per project whose last commit only took its list entry's new name
    /// or directory: the revision before it. A client's tree pushed on that
    /// revision is not stale (its name came with the list).
    #[serde(skip)]
    name_only: BTreeMap<String, u64>,
}

impl State {
    fn shows(&self, project_id: &str, pane: &str) -> bool {
        self.projects
            .get(project_id)
            .and_then(|p| p.layout.as_ref())
            .is_some_and(|t| t.find_pane_path(pane).is_some())
    }

    fn shown_anywhere(&self, pane: &str) -> bool {
        self.projects
            .values()
            .any(|p| p.layout.as_ref().is_some_and(|t| t.find_pane_path(pane).is_some()))
    }
}

/// A run's pane to place (an orchestrated worker or a `lead` root).
pub struct WorkerPane<'a> {
    pub project_id: &'a str,
    pub slot_id: &'a str,
    pub terminal_id: &'a str,
    pub run_id: &'a str,
    pub name: &'a str,
    /// The root's terminal (workers).
    pub root: Option<&'a str>,
    /// The root's previous worker still shown.
    pub previous: Option<&'a str>,
    /// Take the focus (`lead`).
    pub focus: bool,
    /// Put the pane at this zone of this pane (`spawn --target --zone`;
    /// `Stack`: as a tab of its stack) instead of beside the root.
    pub at: Option<(&'a str, Zone)>,
}

/// Tells whether a terminal runs (the server's; unset in tests).
type Liveness = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// The home directory, where a terminal without one starts.
fn home_dir() -> Option<String> {
    std::env::var("HOME").ok().filter(|h| !h.is_empty())
}

/// Runs for a project the store made for a new pane (the app's
/// on_project_open hook; unset in tests).
type NewProjectHook = Box<dyn Fn(&notmux_state::registry::ProjectRecord) + Send + Sync>;

pub struct LayoutStore {
    state: Mutex<State>,
    file: Option<PathBuf>,
    live: std::sync::OnceLock<Liveness>,
    on_new_project: std::sync::OnceLock<NewProjectHook>,
}

impl LayoutStore {
    /// Load the saved arrangement (`None`: kept in memory only, for tests).
    pub fn open(file: Option<PathBuf>) -> Self {
        let state = file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| match serde_json::from_str::<State>(&text) {
                Ok(state) => Some(state),
                Err(e) => {
                    log::warn!("layouts: saved arrangement not readable, starting empty: {e}");
                    None
                }
            })
            .unwrap_or_default();
        let mut state = state;
        let ids: Vec<String> = state.projects.keys().cloned().collect();
        state.known.extend(ids);
        // Trees saved before a tab held one pane (splits in tabs) are
        // repaired as the app repairs them on load.
        for project in state.projects.values_mut() {
            if let Some(tree) = project.layout.as_mut() {
                tree.normalize();
            }
        }
        let repaired = repair_duplicates(&mut state);
        if repaired {
            clean_gone_panes(&mut state);
        }
        let store = Self {
            state: Mutex::new(state),
            file,
            live: std::sync::OnceLock::new(),
            on_new_project: std::sync::OnceLock::new(),
        };
        if repaired {
            log::info!("layouts: terminals shown by several projects now belong to one each");
            store.save(&store.lock());
        }
        store
    }

    /// How the store learns whether a terminal runs (`Adopt` takes only a
    /// running one).
    pub fn set_liveness(&self, live: impl Fn(&str) -> bool + Send + Sync + 'static) {
        let _ = self.live.set(Box::new(live));
    }

    /// What runs for a project the store makes for a new pane (the server:
    /// the app's on_project_open hook).
    pub fn set_new_project_hook(&self, hook: impl Fn(&notmux_state::registry::ProjectRecord) + Send + Sync + 'static) {
        let _ = self.on_new_project.set(Box::new(hook));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn save(&self, state: &State) {
        let Some(path) = &self.file else {
            return;
        };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let text = serde_json::to_string(state).map_err(std::io::Error::other)?;
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, text)?;
            std::fs::rename(&tmp, path)
        };
        if let Err(e) = write() {
            log::error!("layouts: cannot save {}: {e}", path.display());
        }
    }

    fn send(context: &ServerContext, event: &LayoutEvent) {
        match serde_json::to_string(event) {
            Ok(body) => context.broadcast(body),
            Err(e) => log::error!("layouts: cannot encode event: {e}"),
        }
    }

    /// Store a changed project under a new revision and tell every client.
    /// A terminal belongs to one project: the other projects showing one of
    /// its terminals let it go.
    fn commit(&self, state: &mut State, context: &ServerContext, mut project: SharedProject) -> u64 {
        // A terminal has one pane, too.
        shared::drop_duplicate_leaves(&mut project);
        state.name_only.remove(&project.id);
        state.revision += 1;
        project.revision = state.revision;
        let revision = state.revision;
        let id = project.id.clone();
        let terminals = project.layout.as_ref().map(LayoutNode::collect_terminal_ids).unwrap_or_default();
        let event = LayoutEvent::LayoutChanged {
            project: project.clone(),
        };
        state.known.insert(id.clone());
        state.projects.insert(id.clone(), project);
        self.save(state);
        Self::send(context, &event);
        self.release_elsewhere(state, context, &id, &terminals);
        self.forget_gone_panes(state, context);
        revision
    }

    /// Take `terminals` out of every project but `keep`. A project left
    /// without panes: an app project stays without a tree, a project of its
    /// own goes.
    fn release_elsewhere(&self, state: &mut State, context: &ServerContext, keep: &str, terminals: &[String]) {
        if terminals.is_empty() {
            return;
        }
        let others: Vec<String> = state
            .projects
            .iter()
            .filter(|(id, p)| {
                id.as_str() != keep
                    && p.layout
                        .as_ref()
                        .is_some_and(|tree| terminals.iter().any(|t| tree.find_pane_path(t).is_some()))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in others {
            let Some(mut project) = state.projects.get(&id).cloned() else {
                continue;
            };
            let empty = shared::drop_terminals(&mut project, terminals);
            if empty && shared::is_own_project(&id) {
                self.remove_project(state, context, &id);
            } else {
                self.commit(state, context, project);
            }
        }
    }

    /// Drop a project and tell every client.
    fn remove_project(&self, state: &mut State, context: &ServerContext, project_id: &str) {
        if state.projects.remove(project_id).is_none() {
            return;
        }
        if state.focus.as_ref().is_some_and(|f| f.project_id == project_id) {
            state.focus = None;
        }
        self.save(state);
        Self::send(
            context,
            &LayoutEvent::LayoutRemoved {
                project_id: project_id.to_string(),
            },
        );
        self.forget_gone_panes(state, context);
    }

    /// Drop the zoom and right-click settings of panes no tree shows any
    /// more (closed, moved away by a client), and a focus on such a pane
    /// (the project stays focused, without a pane).
    fn forget_gone_panes(&self, state: &mut State, context: &ServerContext) {
        let stale_focus = state
            .focus
            .as_ref()
            .is_some_and(|f| f.pane.as_ref().is_some_and(|pane| !state.shows(&f.project_id, pane)));
        if stale_focus {
            if let Some(focus) = state.focus.as_mut() {
                focus.pane = None;
            }
            self.save(state);
            if let Some(focus) = state.focus.clone() {
                Self::send(context, &LayoutEvent::LayoutFocus { focus, explicit: false });
            }
        }
        let gone_zooms: Vec<String> = state
            .zoomed
            .iter()
            .filter(|(project, pane)| !state.shows(project, pane))
            .map(|(project, _)| project.clone())
            .collect();
        if !gone_zooms.is_empty() {
            for project in gone_zooms {
                state.zoomed.remove(&project);
            }
            self.save(state);
            Self::send(
                context,
                &LayoutEvent::ZoomChanged {
                    zoomed: state.zoomed.clone(),
                },
            );
        }
        let gone_inputs: Vec<String> = state
            .right_click
            .iter()
            .filter(|pane| !state.shown_anywhere(pane))
            .cloned()
            .collect();
        if !gone_inputs.is_empty() {
            for pane in gone_inputs {
                state.right_click.remove(&pane);
            }
            self.save(state);
            Self::send(
                context,
                &LayoutEvent::RightClickChanged {
                    panes: state.right_click.iter().cloned().collect(),
                },
            );
        }
    }

    /// Move the shared focus. `explicit`: someone asked for it to be shown
    /// (see [`LayoutEvent::LayoutFocus`]); it is announced even when the
    /// focus was there already, since a client may show something else.
    fn set_focus(&self, state: &mut State, context: &ServerContext, focus: SharedFocus, explicit: bool) {
        if state.focus.as_ref() == Some(&focus) && !explicit {
            return;
        }
        state.focus = Some(focus.clone());
        self.save(state);
        Self::send(
            context,
            &LayoutEvent::LayoutFocus {
                focus: focus.clone(),
                explicit,
            },
        );
        // A zoomed project shows its focused pane (the TUI's zoom): the zoom
        // follows the focus.
        if let Some(pane) = focus.pane
            && let Some(zoomed) = state.zoomed.get(&focus.project_id)
            && *zoomed != pane
            && state.shows(&focus.project_id, &pane)
        {
            state.zoomed.insert(focus.project_id, pane);
            self.save(state);
            Self::send(
                context,
                &LayoutEvent::ZoomChanged {
                    zoomed: state.zoomed.clone(),
                },
            );
        }
    }

    /// Zoom `pane` of `project` (`Some(false)`: unzoom, `None`: toggle) and
    /// focus it; every client hears it.
    fn zoom(&self, context: &ServerContext, project: &str, pane: &str, zoom: Option<bool>) -> Result<bool, OpError> {
        let mut state = self.lock();
        if !state.shows(project, pane) {
            return Err(OpError::new("pane_not_found", format!("no pane {pane}")));
        }
        let zoomed_now = state.zoomed.get(project).is_some_and(|z| z == pane);
        let on = zoom.unwrap_or(!zoomed_now);
        let changed = if on {
            state.zoomed.insert(project.to_string(), pane.to_string()).as_deref() != Some(pane)
        } else {
            state.zoomed.remove(project).is_some()
        };
        if changed {
            self.save(&state);
            Self::send(
                context,
                &LayoutEvent::ZoomChanged {
                    zoomed: state.zoomed.clone(),
                },
            );
        }
        if on {
            self.set_focus(
                &mut state,
                context,
                SharedFocus {
                    project_id: project.to_string(),
                    pane: Some(pane.to_string()),
                },
                false,
            );
        }
        Ok(on)
    }

    fn set_right_click(&self, context: &ServerContext, pane: &str, right_click: RightClick) -> Result<(), OpError> {
        let mut state = self.lock();
        if !state.shown_anywhere(pane) {
            return Err(OpError::new("pane_not_found", format!("no pane {pane}")));
        }
        let changed = match right_click {
            RightClick::Pane => state.right_click.insert(pane.to_string()),
            RightClick::Notmux => state.right_click.remove(pane),
        };
        if changed {
            self.save(&state);
            Self::send(
                context,
                &LayoutEvent::RightClickChanged {
                    panes: state.right_click.iter().cloned().collect(),
                },
            );
        }
        Ok(())
    }

    pub fn list(&self) -> LayoutResponse {
        let state = self.lock();
        LayoutResponse::Projects {
            projects: state.projects.values().cloned().collect(),
            focus: state.focus.clone(),
            order: state.order.clone(),
            collapsed: state.collapsed.clone(),
            zoomed: state.zoomed.clone(),
            right_click: state.right_click.iter().cloned().collect(),
        }
    }

    /// The projects whose worktrees a client folded away; every client
    /// hears it.
    pub fn set_collapsed(&self, context: &ServerContext, groups: Vec<String>) {
        let mut state = self.lock();
        if state.collapsed == groups {
            return;
        }
        state.collapsed = groups.clone();
        self.save(&state);
        Self::send(context, &LayoutEvent::CollapsedChanged { groups });
    }

    /// The sidebar order a client set (it moved an entry); every client
    /// hears it.
    pub fn set_order(&self, context: &ServerContext, order: Vec<String>) {
        let mut state = self.lock();
        // Only top-level entries: a project in a folder or a worktree under
        // its main project is not one (a client with an older list).
        let registry = &state.registry;
        let nested = |id: &str| {
            registry.folders.iter().any(|f| f.project_ids.iter().any(|p| p == id))
                || registry
                    .project(id)
                    .and_then(|p| p.worktree_info.as_ref())
                    .is_some_and(|w| registry.project(&w.parent_project_id).is_some())
        };
        let order: Vec<String> = order.into_iter().filter(|id| !nested(id)).collect();
        if state.order == order {
            return;
        }
        state.order = order.clone();
        self.save(&state);
        Self::send(context, &LayoutEvent::OrderChanged { order });
    }

    /// A client's tree after a local change, made on revision `base`.
    pub fn push(&self, context: &ServerContext, project: SharedProject, base: u64) -> LayoutResponse {
        let mut state = self.lock();
        // A client's tree of a project the registry does not list (removed
        // meanwhile): not taken, the project stays gone.
        if state.registry_ready && !shared::is_own_project(&project.id) && state.registry.project(&project.id).is_none() {
            return LayoutResponse::Error {
                code: "project_not_found".into(),
                message: format!("no project {}", project.id),
            };
        }
        if let Some(current) = state.projects.get(&project.id) {
            if current.same_arrangement(&project) {
                return LayoutResponse::Accepted {
                    revision: current.revision,
                };
            }
            if current.revision != base && state.name_only.get(&project.id) != Some(&base) {
                return LayoutResponse::Stale {
                    project: current.clone(),
                };
            }
        }
        let mut project = project;
        if let Some(tree) = project.layout.as_mut() {
            tree.normalize();
        }
        let revision = self.commit(&mut state, context, project);
        LayoutResponse::Accepted { revision }
    }

    pub fn remove(&self, context: &ServerContext, project_id: &str) {
        let mut state = self.lock();
        self.remove_project(&mut state, context, project_id);
    }

    /// A client's focus (`LayoutRequest::Focus`): where its user is. A
    /// project without a pane (`notmux project focus`) asks every client to
    /// show that project.
    pub fn focus(&self, context: &ServerContext, focus: SharedFocus) {
        let explicit = focus.pane.is_none();
        self.focus_with(context, focus, explicit);
    }

    fn focus_with(&self, context: &ServerContext, focus: SharedFocus, explicit: bool) {
        let mut state = self.lock();
        self.set_focus(&mut state, context, focus, explicit);
    }

    pub fn panes(&self) -> LayoutResponse {
        let state = self.lock();
        let mut panes: Vec<PaneInfo> = state
            .projects
            .values()
            .flat_map(|p| shared::panes_of(p, state.focus.as_ref()))
            .collect();
        for pane in &mut panes {
            pane.zoomed = state.zoomed.get(&pane.project_id) == Some(&pane.pane);
            if state.right_click.contains(&pane.pane) {
                pane.right_click = RightClick::Pane;
            }
        }
        LayoutResponse::Panes {
            panes,
            focus: state.focus.clone(),
        }
    }

    /// The project whose tree shows this pane, with its directory.
    pub fn project_of_pane(&self, pane: &str) -> Option<(String, String)> {
        let state = self.lock();
        state
            .projects
            .values()
            .find(|p| p.layout.as_ref().is_some_and(|t| t.find_pane_path(pane).is_some()))
            .map(|p| (p.id.clone(), p.path.clone()))
    }

    /// The project's directory: its tree's, else its record's.
    pub fn project_path(&self, project_id: &str) -> Option<String> {
        let state = self.lock();
        state
            .projects
            .get(project_id)
            .map(|p| p.path.clone())
            .filter(|p| !p.is_empty())
            .or_else(|| state.registry.project(project_id).map(|p| p.path.clone()))
    }

    /// The agent pane showing this terminal: `(project, slot)`.
    pub fn managed_slot_of(&self, terminal_id: &str) -> Option<(String, String)> {
        let state = self.lock();
        state.projects.values().find_map(|p| {
            let slot = p.layout.as_ref()?.find_terminal_slot_id(terminal_id)?;
            p.managed_runs
                .contains_key(&slot)
                .then(|| (p.id.clone(), slot))
        })
    }

    pub fn has(&self, project_id: &str) -> bool {
        self.lock().projects.contains_key(project_id)
    }

    /// Start a project the server does not have yet with this arrangement
    /// (an app project's saved tree); a known project stays as it is. A
    /// saved tree is old: terminals another project shows now stay there.
    pub fn seed(&self, context: &ServerContext, project: SharedProject) {
        let mut state = self.lock();
        self.seed_locked(&mut state, context, project);
    }

    fn seed_locked(&self, state: &mut State, context: &ServerContext, project: SharedProject) {
        if state.projects.contains_key(&project.id) || state.known.contains(&project.id) {
            return;
        }
        let mut project = project;
        let taken: Vec<String> = project
            .layout
            .as_ref()
            .map(LayoutNode::collect_terminal_ids)
            .unwrap_or_default()
            .into_iter()
            .filter(|t| state.shown_anywhere(t))
            .collect();
        shared::drop_terminals(&mut project, &taken);
        self.commit(state, context, project);
    }

    /// Whether the project's tree shows this pane.
    pub fn shows(&self, project_id: &str, pane: &str) -> bool {
        self.lock()
            .projects
            .get(project_id)
            .and_then(|p| p.layout.as_ref())
            .is_some_and(|t| t.find_pane_path(pane).is_some())
    }

    /// Change one project with `change`; on success it is committed.
    fn mutate<R>(
        &self,
        context: &ServerContext,
        project_id: &str,
        change: impl FnOnce(&mut SharedProject) -> Result<R, OpError>,
    ) -> Result<R, OpError> {
        let mut state = self.lock();
        let mut project = state
            .projects
            .get(project_id)
            .cloned()
            .ok_or_else(|| OpError::new("project_not_found", format!("no project {project_id}")))?;
        let result = change(&mut project)?;
        // Only a real change gets a new revision (a focus on the shown tab
        // changes nothing).
        let unchanged = state
            .projects
            .get(project_id)
            .is_some_and(|current| current.same_arrangement(&project));
        if !unchanged {
            self.commit(&mut state, context, project);
        }
        Ok(result)
    }

    /// Close panes of a project with `change` (it returns the terminals to
    /// kill), all under one lock: a project of its own left without panes
    /// ends, an app project stays without them, and the terminals are
    /// killed before any other request can open a pane in the project or
    /// take one of them over.
    fn close_in(
        &self,
        context: &ServerContext,
        project_id: &str,
        change: impl FnOnce(&mut SharedProject) -> Result<Vec<String>, OpError>,
        kill: &mut impl FnMut(&str),
    ) -> Result<(), OpError> {
        let mut state = self.lock();
        let mut project = state
            .projects
            .get(project_id)
            .cloned()
            .ok_or_else(|| OpError::new("project_not_found", format!("no project {project_id}")))?;
        let terminals = change(&mut project)?;
        if project.layout.is_none() && shared::is_own_project(project_id) {
            self.remove_project(&mut state, context, project_id);
        } else if !state
            .projects
            .get(project_id)
            .is_some_and(|current| current.same_arrangement(&project))
        {
            self.commit(&mut state, context, project);
        }
        for terminal in &terminals {
            kill(terminal);
        }
        Ok(())
    }

    /// Place a run's pane: workers beside their root (notherdr), a `lead`
    /// root as a tab of the focused pane. A project the server does not know
    /// yet is created with the pane alone.
    pub fn place_worker(&self, context: &ServerContext, pane: WorkerPane<'_>, project_path: &str) {
        let leaf = LayoutNode::new_terminal_with_ids(pane.slot_id, pane.terminal_id);
        let mut state = self.lock();
        let focused = state
            .focus
            .as_ref()
            .filter(|f| f.project_id == pane.project_id)
            .and_then(|f| f.pane.clone());
        let mut project = state.projects.get(pane.project_id).cloned().unwrap_or_else(|| SharedProject {
            id: pane.project_id.to_string(),
            name: String::new(),
            path: project_path.to_string(),
            layout: None,
            terminal_names: Default::default(),
            managed_runs: Default::default(),
            revision: 0,
        });
        if project
            .layout
            .as_ref()
            .is_some_and(|t| t.find_path_by_slot_id(pane.slot_id).is_some())
        {
            return;
        }
        project.layout = Some(match project.layout.take() {
            None => leaf,
            Some(mut tree) => {
                // The spawn's own place, else a new root stacks onto the
                // focused pane.
                let stack_onto = pane
                    .at
                    .map(|(target, zone)| (target.to_string(), zone))
                    .or_else(|| {
                        (pane.root.is_none() && pane.focus)
                            .then(|| focused.clone().map(|f| (f, Zone::Stack)))
                            .flatten()
                    })
                    .filter(|(target, _)| tree.find_pane_path(target).is_some());
                match stack_onto {
                    Some((target, zone)) => {
                        let mut placed = tree.clone();
                        if place_beside(&mut placed, &target, leaf.clone(), zone)
                            && placed.find_pane_path(pane.terminal_id).is_some()
                        {
                            placed
                        } else {
                            shared::place_worker(&mut tree, pane.root, pane.previous, leaf);
                            tree
                        }
                    }
                    None => {
                        shared::place_worker(&mut tree, pane.root, pane.previous, leaf);
                        tree
                    }
                }
            }
        });
        project
            .managed_runs
            .insert(pane.slot_id.to_string(), pane.run_id.to_string());
        if !pane.name.trim().is_empty() {
            project
                .terminal_names
                .insert(pane.terminal_id.to_string(), pane.name.to_string());
        }
        self.commit(&mut state, context, project);
        if pane.focus {
            self.set_focus(
                &mut state,
                context,
                SharedFocus {
                    project_id: pane.project_id.to_string(),
                    pane: Some(pane.terminal_id.to_string()),
                },
                false,
            );
        }
    }

    /// Put a new leaf into a project: as a tab of its focused (else first)
    /// pane, or as its only pane. A project the server does not know yet
    /// starts with `name` and `path`. `adopted`: the leaf's terminal ran
    /// before; it must still run (checked under the lock, so a close that
    /// killed it first wins).
    fn put_in(
        &self,
        context: &ServerContext,
        project_id: &str,
        name: Option<String>,
        path: Option<String>,
        leaf: LayoutNode,
        adopted: bool,
    ) -> Result<(), OpError> {
        let mut state = self.lock();
        if adopted
            && let (Some(live), Some(terminal)) = (self.live.get(), leaf.terminal_id())
            && !live(terminal)
        {
            return Err(OpError::new("terminal_not_found", format!("terminal {terminal} does not run")));
        }
        let focused = state
            .focus
            .as_ref()
            .filter(|f| f.project_id == project_id)
            .and_then(|f| f.pane.clone());
        // A listed project without a tree starts one with its record's name
        // and directory.
        let record = state.registry.project(project_id);
        let mut project = state.projects.get(project_id).cloned().unwrap_or_else(|| SharedProject {
            id: project_id.to_string(),
            name: record.map(|r| r.name.clone()).unwrap_or_default(),
            path: record.map(|r| r.path.clone()).unwrap_or_default(),
            layout: None,
            terminal_names: Default::default(),
            managed_runs: Default::default(),
            revision: 0,
        });
        if project.name.is_empty()
            && let Some(name) = name
        {
            project.name = name;
        }
        if project.path.is_empty()
            && let Some(path) = path
        {
            project.path = path;
        }
        project.layout = Some(match project.layout.take() {
            None => leaf,
            Some(mut tree) => {
                let anchor = focused
                    .filter(|f| tree.find_pane_path(f).is_some())
                    .or_else(|| tree.collect_pane_ids().into_iter().next());
                match anchor {
                    Some(anchor) if shared::add_tab(&mut tree, &anchor, leaf.clone()).is_ok() => tree,
                    _ => {
                        shared::place_worker(&mut tree, None, None, leaf);
                        tree
                    }
                }
            }
        });
        self.commit(&mut state, context, project);
        Ok(())
    }

    /// Close a run's pane (a stopped worker, a failed launch); the last
    /// pane of a project stays (as the app keeps it), only its run is
    /// forgotten.
    pub fn remove_slot(&self, context: &ServerContext, project_id: &str, slot_id: &str) {
        let _ = self.mutate(context, project_id, |project| {
            let Some(tree) = project.layout.as_mut() else {
                return Err(OpError::new("pane_not_found", "no layout"));
            };
            let path = tree
                .find_path_by_slot_id(slot_id)
                .ok_or_else(|| OpError::new("pane_not_found", format!("no slot {slot_id}")))?;
            let terminal = tree.get_at_path(&path).and_then(|n| n.terminal_id().map(str::to_string));
            if !path.is_empty() {
                tree.remove_at_path(&path);
                tree.normalize();
                if let Some(id) = &terminal {
                    project.terminal_names.remove(id);
                }
            }
            project.managed_runs.remove(slot_id);
            Ok(())
        });
    }

    /// Carry out an orchestrator / `notmux tui` operation. `spawn_shell`
    /// starts a shell for a split (`(cwd)` → its terminal id); `kill` ends a
    /// closed pane's terminal. Returns a new pane's id.
    pub fn op(
        &self,
        context: &ServerContext,
        op: PaneOp,
        spawn_shell: impl FnOnce(&str) -> Result<String, String>,
        mut kill: impl FnMut(&str),
    ) -> Result<Option<String>, OpError> {
        let project_of = |pane: &str| {
            self.project_of_pane(pane)
                .ok_or_else(|| OpError::new("pane_not_found", format!("no pane {pane}")))
        };
        let same_project = |pane: &str, target: &str| -> Result<String, OpError> {
            let (a, _) = project_of(pane)?;
            let (b, _) = project_of(target)?;
            if a != b {
                return Err(OpError::new("invalid", "panes move only within their project"));
            }
            Ok(a)
        };
        match op {
            PaneOp::Move { pane, target, zone } => {
                let project = same_project(&pane, &target)?;
                self.mutate(context, &project, |p| {
                    let tree = tree_of(p)?;
                    shared::move_pane(tree, &pane, &target, zone)
                })?;
                Ok(None)
            }
            PaneOp::Swap { pane, target } => {
                let project = same_project(&pane, &target)?;
                self.mutate(context, &project, |p| shared::swap(tree_of(p)?, &pane, &target))?;
                Ok(None)
            }
            PaneOp::Resize { pane, side, amount } => {
                let (project, _) = project_of(&pane)?;
                self.mutate(context, &project, |p| shared::resize(tree_of(p)?, &pane, side, amount))?;
                Ok(None)
            }
            PaneOp::Divide { first, second, ratio } => {
                let any = first
                    .first()
                    .ok_or_else(|| OpError::new("invalid", "both sides need a pane"))?;
                let (project, _) = project_of(any)?;
                self.mutate(context, &project, |p| shared::divide(tree_of(p)?, &first, &second, ratio))?;
                Ok(None)
            }
            PaneOp::Tab { pane, cwd, focus } => {
                let (project, path) = project_of(&pane)?;
                let dir = cwd.unwrap_or(path);
                let terminal = spawn_shell(&dir).map_err(|e| OpError::new("spawn_failed", e))?;
                let slot = uuid::Uuid::new_v4().to_string();
                let leaf = LayoutNode::new_terminal_with_ids(slot, terminal.clone());
                if let Err(e) = self.mutate(context, &project, |p| shared::add_tab(tree_of(p)?, &pane, leaf)) {
                    kill(&terminal);
                    return Err(e);
                }
                if focus {
                    self.focus_with(
                        context,
                        SharedFocus {
                            project_id: project,
                            pane: Some(terminal.clone()),
                        },
                        false,
                    );
                }
                Ok(Some(terminal))
            }
            PaneOp::Ratio { pane, ratio } => {
                let (project, _) = project_of(&pane)?;
                self.mutate(context, &project, |p| shared::set_ratio(tree_of(p)?, &pane, ratio))?;
                Ok(None)
            }
            PaneOp::Focus { pane } => {
                let (project, _) = project_of(&pane)?;
                self.mutate(context, &project, |p| shared::reveal(tree_of(p)?, &pane))?;
                // Asked for: every client shows it.
                self.focus_with(
                    context,
                    SharedFocus {
                        project_id: project,
                        pane: Some(pane),
                    },
                    true,
                );
                Ok(None)
            }
            PaneOp::Show { pane } => {
                let (project, _) = project_of(&pane)?;
                self.mutate(context, &project, |p| shared::reveal(tree_of(p)?, &pane))?;
                Ok(None)
            }
            PaneOp::Rename { pane, name } => {
                let (project, _) = project_of(&pane)?;
                let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                self.mutate(context, &project, |p| {
                    let tree = tree_of(p)?;
                    let path = tree
                        .find_pane_path(&pane)
                        .ok_or_else(|| OpError::new("pane_not_found", format!("no pane {pane}")))?;
                    let terminal = tree
                        .get_at_path(&path)
                        .and_then(|n| n.terminal_id().map(str::to_string))
                        .ok_or_else(|| OpError::new("invalid", "only terminal panes have names"))?;
                    match name {
                        Some(name) => p.terminal_names.insert(terminal, name),
                        None => p.terminal_names.remove(&terminal),
                    };
                    Ok(())
                })?;
                Ok(None)
            }
            PaneOp::Zoom { pane, zoom } => {
                let (project, _) = project_of(&pane)?;
                if zoom != Some(false) {
                    // A zoomed pane in a stack shows as its stack's tab.
                    self.mutate(context, &project, |p| shared::reveal(tree_of(p)?, &pane))?;
                }
                self.zoom(context, &project, &pane, zoom)?;
                Ok(None)
            }
            PaneOp::Input { pane, right_click } => {
                self.set_right_click(context, &pane, right_click)?;
                Ok(None)
            }
            PaneOp::Close { pane } => {
                let (project, _) = project_of(&pane)?;
                self.close_in(
                    context,
                    &project,
                    |p| {
                        let tree = tree_of(p)?;
                        let path = tree
                            .find_pane_path(&pane)
                            .ok_or_else(|| OpError::new("pane_not_found", format!("no pane {pane}")))?;
                        // The project's only pane: as in the app, the
                        // project stays without panes (one of its own ends).
                        let leaf = if path.is_empty() {
                            p.layout.take()
                        } else {
                            shared::close(tree, &pane)?
                        };
                        let terminal = leaf.as_ref().and_then(|n| n.terminal_id().map(str::to_string));
                        if let Some(slot) = leaf.as_ref().and_then(|n| n.slot_id()) {
                            p.managed_runs.remove(slot);
                        }
                        if let Some(id) = &terminal {
                            p.terminal_names.remove(id);
                        }
                        Ok(terminal.into_iter().collect())
                    },
                    &mut kill,
                )?;
                Ok(None)
            }
            PaneOp::CloseProject { project } => {
                self.close_in(
                    context,
                    &project,
                    |p| {
                        let terminals = p.layout.take().map(|t| t.collect_terminal_ids()).unwrap_or_default();
                        p.terminal_names.clear();
                        p.managed_runs.clear();
                        Ok(terminals)
                    },
                    &mut kill,
                )?;
                Ok(None)
            }
            PaneOp::RenameProject { project, name } => {
                let name = name.trim().to_string();
                if name.is_empty() {
                    return Err(OpError::new("invalid", "a project needs a name"));
                }
                if !shared::is_own_project(&project) {
                    return self
                        .rename_record(context, &project, &name)
                        .map(|()| None)
                        .map_err(|e| OpError::new("project_not_found", e));
                }
                self.mutate(context, &project, |p| {
                    p.name = name;
                    Ok(())
                })?;
                Ok(None)
            }
            PaneOp::Open {
                project,
                name,
                path,
                cwd,
                focus,
            } => {
                let project = match project {
                    Some(project) => project,
                    // A new pane without a project (the TUI's "new", a new
                    // worktree): a new project, as the app's "Add Project"
                    // makes it, also where one of that directory is listed
                    // (without a directory: the home directory, as a new
                    // terminal starts).
                    None => {
                        let dir = cwd
                            .clone()
                            .or_else(|| path.clone())
                            .or_else(home_dir)
                            .ok_or_else(|| OpError::new("invalid", "no directory for the new project"))?;
                        self.new_project_at(context, name.clone(), &dir)
                    }
                };
                let known_path = self.project_path(&project).filter(|p| !p.is_empty());
                let dir = cwd
                    .or_else(|| known_path.clone())
                    .or_else(|| path.clone())
                    .ok_or_else(|| OpError::new("invalid", format!("no directory for project {project}")))?;
                let terminal = spawn_shell(&dir).map_err(|e| OpError::new("spawn_failed", e))?;
                let leaf = LayoutNode::new_terminal_with_ids(uuid::Uuid::new_v4().to_string(), terminal.clone());
                self.put_in(context, &project, name, path, leaf, false)?;
                if focus {
                    self.focus_with(
                        context,
                        SharedFocus {
                            project_id: project,
                            pane: Some(terminal.clone()),
                        },
                        false,
                    );
                }
                Ok(Some(terminal))
            }
            PaneOp::Adopt {
                project,
                terminal,
                name,
                path,
            } => {
                let project = match project {
                    Some(project) if !self.has(&project) && self.record(&project).is_none() => {
                        return Err(OpError::new("project_not_found", format!("no project {project}")));
                    }
                    Some(project) => project,
                    // Without a project: the project of the terminal's
                    // directory (`path`), else a new one there.
                    None => {
                        let dir = path
                            .clone()
                            .or_else(home_dir)
                            .ok_or_else(|| OpError::new("invalid", "no directory for the new project"))?;
                        self.project_for_dir(context, name.clone(), &dir)
                    }
                };
                if self.shows(&project, &terminal) {
                    return Ok(None);
                }
                let leaf = LayoutNode::new_terminal_with_ids(uuid::Uuid::new_v4().to_string(), terminal);
                self.put_in(context, &project, name, path, leaf, true)?;
                Ok(None)
            }
            PaneOp::Split {
                pane,
                side,
                cwd,
                ratio,
                focus,
            } => {
                let (project, path) = project_of(&pane)?;
                if let Some(r) = ratio
                    && !(r.is_finite() && r > 0.0 && r < 1.0)
                {
                    return Err(OpError::new("invalid", format!("ratio {r} is not between 0 and 1")));
                }
                let dir = cwd.unwrap_or(path);
                let terminal = spawn_shell(&dir).map_err(|e| OpError::new("spawn_failed", e))?;
                let slot = uuid::Uuid::new_v4().to_string();
                let leaf = LayoutNode::new_terminal_with_ids(slot, terminal.clone());
                let placed = self.mutate(context, &project, |p| shared::split(tree_of(p)?, &pane, side, leaf, ratio));
                if let Err(e) = placed {
                    kill(&terminal);
                    return Err(e);
                }
                if focus {
                    self.focus(
                        context,
                        SharedFocus {
                            project_id: project,
                            pane: Some(terminal.clone()),
                        },
                    );
                }
                Ok(Some(terminal))
            }
            PaneOp::Board {
                project,
                pane,
                side,
                ratio,
            } => {
                if let Some(r) = ratio
                    && !(r.is_finite() && r > 0.0 && r < 1.0)
                {
                    return Err(OpError::new("invalid", format!("ratio {r} is not between 0 and 1")));
                }
                // Without a project, the pane's.
                let project = match (project.is_empty(), &pane) {
                    (false, _) => project,
                    (true, Some(pane)) => project_of(pane)?.0,
                    (true, None) => return Err(OpError::new("invalid", "give a project or a pane")),
                };
                let focused = self
                    .lock()
                    .focus
                    .as_ref()
                    .filter(|f| f.project_id == project)
                    .and_then(|f| f.pane.clone());
                let board = self.mutate(context, &project, |p| {
                    let tree = tree_of(p)?;
                    // One board per project: an open one is shown.
                    if let Some(slot) = tree.collect_boards().into_iter().next() {
                        shared::reveal(tree, &slot)?;
                        return Ok(slot);
                    }
                    let anchor = pane
                        .or(focused)
                        .filter(|a| tree.find_pane_path(a).is_some())
                        .or_else(|| tree.collect_pane_ids().into_iter().next())
                        .ok_or_else(|| OpError::new("pane_not_found", "the project has no pane to open the board beside"))?;
                    let leaf = LayoutNode::new_board();
                    let slot = leaf.slot_id().unwrap_or_default().to_string();
                    shared::split(tree, &anchor, side.unwrap_or(Side::Right), leaf, ratio)?;
                    Ok(slot)
                })?;
                self.focus(
                    context,
                    SharedFocus {
                        project_id: project,
                        pane: Some(board.clone()),
                    },
                );
                Ok(Some(board))
            }
            PaneOp::Apply { project, layout } => {
                self.mutate(context, &project, |p| {
                    let mut layout = layout;
                    layout.normalize();
                    let mut old = p.layout.as_ref().map(|t| t.collect_pane_ids()).unwrap_or_default();
                    let mut new = layout.collect_pane_ids();
                    old.sort();
                    new.sort();
                    if old != new {
                        return Err(OpError::new(
                            "invalid",
                            "an applied layout must hold exactly the project's current panes",
                        ));
                    }
                    p.layout = Some(layout);
                    Ok(())
                })?;
                Ok(None)
            }
        }
    }
}

/// A terminal belongs to one project: one shown by several (saved by an
/// older version) stays with an app project before a project of its own,
/// then with the most recently changed one. A project of its own left
/// without panes goes. `true` when something changed.
fn repair_duplicates(state: &mut State) -> bool {
    let mut order: Vec<(bool, std::cmp::Reverse<u64>, String)> = state
        .projects
        .values()
        .map(|p| (shared::is_own_project(&p.id), std::cmp::Reverse(p.revision), p.id.clone()))
        .collect();
    order.sort();
    let mut owned: BTreeSet<String> = BTreeSet::new();
    let mut changed = false;
    for (own, _, id) in order {
        let Some(project) = state.projects.get_mut(&id) else {
            continue;
        };
        // One pane per terminal inside the tree as well.
        changed |= shared::drop_duplicate_leaves(project);
        let terminals = project.layout.as_ref().map(LayoutNode::collect_terminal_ids).unwrap_or_default();
        let (taken, free): (Vec<String>, Vec<String>) = terminals.into_iter().partition(|t| owned.contains(t));
        owned.extend(free);
        if taken.is_empty() {
            continue;
        }
        changed = true;
        if shared::drop_terminals(project, &taken) && own {
            state.projects.remove(&id);
            if state.focus.as_ref().is_some_and(|f| f.project_id == id) {
                state.focus = None;
            }
        }
    }
    changed
}

/// Drop focus, zoom and right-click settings of panes no tree shows (after
/// a repair on load, where no client listens yet).
fn clean_gone_panes(state: &mut State) {
    let zooms: Vec<String> = state
        .zoomed
        .iter()
        .filter(|(project, pane)| !state.shows(project, pane))
        .map(|(project, _)| project.clone())
        .collect();
    for project in zooms {
        state.zoomed.remove(&project);
    }
    let inputs: Vec<String> = state
        .right_click
        .iter()
        .filter(|pane| !state.shown_anywhere(pane))
        .cloned()
        .collect();
    for pane in inputs {
        state.right_click.remove(&pane);
    }
    let stale = state.focus.as_ref().is_some_and(|f| {
        !state.projects.contains_key(&f.project_id) || f.pane.as_ref().is_some_and(|pane| !state.shows(&f.project_id, pane))
    });
    if stale {
        let project_left = state
            .focus
            .as_ref()
            .is_some_and(|f| state.projects.contains_key(&f.project_id));
        if project_left {
            if let Some(focus) = state.focus.as_mut() {
                focus.pane = None;
            }
        } else {
            state.focus = None;
        }
    }
}

fn tree_of(project: &mut SharedProject) -> Result<&mut LayoutNode, OpError> {
    project
        .layout
        .as_mut()
        .ok_or_else(|| OpError::new("pane_not_found", format!("project {} has no panes", project.id)))
}

/// Insert `leaf` at `zone` of `target` (a new pane, not a moved one).
/// False (the tree then holds the leaf anywhere) when it could not go there.
fn place_beside(tree: &mut LayoutNode, target: &str, leaf: LayoutNode, zone: Zone) -> bool {
    let Some(id) = leaf
        .terminal_id()
        .or_else(|| leaf.slot_id())
        .map(str::to_string)
    else {
        return false;
    };
    // Put the leaf anywhere, then move it with the shared drop-zone rules.
    let old = std::mem::replace(tree, LayoutNode::new_terminal());
    *tree = LayoutNode::Split {
        direction: notmux_layout::SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![old, leaf],
    };
    if shared::move_pane(tree, &id, target, zone).is_err() {
        log::warn!("layouts: could not place {id} at {target}");
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn leaf(id: &str) -> LayoutNode {
        LayoutNode::new_terminal_with_ids(format!("slot-{id}"), id)
    }

    fn project(id: &str, tree: LayoutNode) -> SharedProject {
        SharedProject {
            id: id.into(),
            name: id.into(),
            path: "/tmp".into(),
            layout: Some(tree),
            terminal_names: Default::default(),
            managed_runs: Default::default(),
            revision: 0,
        }
    }

    fn row(ids: &[&str]) -> LayoutNode {
        LayoutNode::Split {
            direction: notmux_layout::SplitDirection::Vertical,
            sizes: vec![50.0; ids.len()],
            children: ids.iter().map(|id| leaf(id)).collect(),
        }
    }

    fn revision(response: &LayoutResponse) -> Option<u64> {
        match response {
            LayoutResponse::Accepted { revision } => Some(*revision),
            _ => None,
        }
    }

    #[test]
    fn a_push_on_an_old_revision_is_refused_with_the_current_tree() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        let first = revision(&store.push(&context, project("p", row(&["a", "b"])), 0)).ok_or("not accepted")?;
        // The orchestrator moves a pane: a new revision.
        assert!(store
            .op(
                &context,
                PaneOp::Swap {
                    pane: "a".into(),
                    target: "b".into()
                },
                |_| Err("no".into()),
                |_| {}
            )
            .is_ok());
        // A client still on the first revision is told the current tree.
        match store.push(&context, project("p", row(&["a", "b", "c"])), first) {
            LayoutResponse::Stale { project } => {
                let ids = project.layout.map(|t| t.collect_pane_ids()).unwrap_or_default();
                assert_eq!(ids, vec!["b", "a"]);
                Ok(())
            }
            other => Err(format!("expected stale, got {other:?}")),
        }
    }

    #[test]
    fn an_unchanged_push_keeps_the_revision() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        let first = revision(&store.push(&context, project("p", leaf("a")), 0));
        let again = revision(&store.push(&context, project("p", leaf("a")), 0));
        assert_eq!(first, again);
    }

    #[test]
    fn workers_are_placed_beside_their_root_and_a_lead_stacks_on_the_focus() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("p", leaf("root")), 0);
        let worker = |slot: &'static str, terminal: &'static str, previous: Option<&'static str>| WorkerPane {
            project_id: "p",
            slot_id: slot,
            terminal_id: terminal,
            run_id: "run",
            name: "w",
            root: Some("root"),
            previous,
            focus: false,
            at: None,
        };
        store.place_worker(&context, worker("s1", "w1", None), "/tmp");
        store.place_worker(&context, worker("s2", "w2", Some("w1")), "/tmp");
        store.focus(
            &context,
            SharedFocus {
                project_id: "p".into(),
                pane: Some("root".into()),
            },
        );
        store.place_worker(
            &context,
            WorkerPane {
                project_id: "p",
                slot_id: "s3",
                terminal_id: "lead",
                run_id: "run3",
                name: "",
                root: None,
                previous: None,
                focus: true,
                at: None,
            },
            "/tmp",
        );
        let LayoutResponse::Panes { panes, focus } = store.panes() else {
            return Err("no panes".into());
        };
        let get = |id: &str| panes.iter().find(|p| p.pane == id).ok_or(format!("{id} missing: {panes:?}"));
        let (root, w1, w2, lead) = (get("root")?, get("w1")?, get("w2")?, get("lead")?);
        assert!(root.x == 0.0 && root.height == 1.0);
        assert!(w1.x > 0.0 && w2.y > w1.y);
        assert_eq!((lead.tabs, root.tabs), (2, 2));
        assert!(lead.visible && lead.focused && w1.run_id.as_deref() == Some("run"));
        assert_eq!(focus.and_then(|f| f.pane).as_deref(), Some("lead"));
        Ok(())
    }

    #[test]
    fn a_spawn_with_a_place_stacks_onto_or_goes_beside_its_target() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("p", leaf("root")), 0);
        let worker = |slot: &'static str, terminal: &'static str, at: Option<(&'static str, Zone)>| WorkerPane {
            project_id: "p",
            slot_id: slot,
            terminal_id: terminal,
            run_id: "run",
            name: "w",
            root: Some("root"),
            previous: None,
            focus: false,
            at,
        };
        store.place_worker(&context, worker("s1", "w1", None), "/tmp");
        store.place_worker(&context, worker("s2", "w2", Some(("w1", Zone::Stack))), "/tmp");
        store.place_worker(&context, worker("s3", "w3", Some(("root", Zone::Down))), "/tmp");
        // An unknown target falls back to the place beside the root.
        store.place_worker(&context, worker("s4", "w4", Some(("gone", Zone::Stack))), "/tmp");
        let LayoutResponse::Panes { panes, .. } = store.panes() else {
            return Err("no panes".into());
        };
        let get = |id: &str| panes.iter().find(|p| p.pane == id).ok_or(format!("{id} missing: {panes:?}"));
        let (root, w1, w2, w3, w4) = (get("root")?, get("w1")?, get("w2")?, get("w3")?, get("w4")?);
        assert_eq!((w1.tabs, w2.tabs), (2, 2), "w2 is a tab of w1's stack");
        assert!(w3.x == root.x && w3.y > root.y, "w3 below the root");
        assert!(w4.x > root.x && w4.tabs == 1);
        Ok(())
    }

    #[test]
    fn zoom_follows_the_focus_and_ends_with_its_pane() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        let tree = LayoutNode::Split {
            direction: notmux_layout::SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![leaf("a"), leaf("b")],
        };
        store.push(&context, project("p", tree), 0);
        let zoom = |pane: &str, zoom: Option<bool>| {
            store
                .op(&context, PaneOp::Zoom { pane: pane.into(), zoom }, |_| Err("no shell".into()), |_| {})
                .map_err(|e| e.message)
        };
        let zoomed = |store: &LayoutStore| match store.list() {
            LayoutResponse::Projects { zoomed, .. } => zoomed,
            _ => BTreeMap::new(),
        };
        zoom("a", None)?;
        assert_eq!(zoomed(&store).get("p").map(String::as_str), Some("a"));
        store.focus(
            &context,
            SharedFocus {
                project_id: "p".into(),
                pane: Some("b".into()),
            },
        );
        assert_eq!(zoomed(&store).get("p").map(String::as_str), Some("b"), "the zoom follows the focus");
        zoom("b", None)?;
        assert!(zoomed(&store).is_empty(), "a toggle unzooms");
        zoom("a", Some(true))?;
        store
            .op(&context, PaneOp::Close { pane: "a".into() }, |_| Err("no shell".into()), |_| {})
            .map_err(|e| e.message)?;
        assert!(zoomed(&store).is_empty(), "a closed pane is no longer zoomed");
        assert!(zoom("gone", None).is_err());
        Ok(())
    }

    #[test]
    fn rename_names_terminals_and_input_marks_panes() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("p", leaf("a")), 0);
        let op = |op: PaneOp| {
            store
                .op(&context, op, |_| Err("no shell".into()), |_| {})
                .map_err(|e| e.message)
        };
        let names = |store: &LayoutStore| match store.list() {
            LayoutResponse::Projects { projects, .. } => {
                projects.first().map(|p| p.terminal_names.clone()).unwrap_or_default()
            }
            _ => HashMap::new(),
        };
        op(PaneOp::Rename {
            pane: "a".into(),
            name: Some(" build ".into()),
        })?;
        assert_eq!(names(&store).get("a").map(String::as_str), Some("build"));
        op(PaneOp::Rename { pane: "a".into(), name: None })?;
        assert!(names(&store).is_empty());
        op(PaneOp::Input {
            pane: "a".into(),
            right_click: RightClick::Pane,
        })?;
        let LayoutResponse::Panes { panes, .. } = store.panes() else {
            return Err("no panes".into());
        };
        assert_eq!(panes.first().map(|p| p.right_click), Some(RightClick::Pane));
        op(PaneOp::Input {
            pane: "a".into(),
            right_click: RightClick::Notmux,
        })?;
        assert!(matches!(store.list(), LayoutResponse::Projects { right_click, .. } if right_click.is_empty()));
        Ok(())
    }

    #[test]
    fn a_project_shows_one_board_beside_its_focused_pane() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("p", leaf("a")), 0);
        let open = |store: &LayoutStore| {
            store
                .op(
                    &context,
                    PaneOp::Board {
                        project: "p".into(),
                        pane: None,
                        side: None,
                        ratio: None,
                    },
                    |_| Err("no shell".into()),
                    |_| {},
                )
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no board pane".to_string())
        };
        let board = open(&store)?;
        assert_eq!(open(&store)?, board, "a second open shows the same board");
        let LayoutResponse::Panes { panes, focus } = store.panes() else {
            return Err("no panes".into());
        };
        let shown = panes.iter().find(|p| p.pane == board).ok_or("board missing")?;
        assert_eq!(shown.kind, "board");
        assert!(shown.x > 0.0, "the board opens right of the pane");
        assert_eq!(focus.and_then(|f| f.pane), Some(board.clone()));
        // Closing the board kills nothing.
        let mut killed = false;
        store
            .op(&context, PaneOp::Close { pane: board }, |_| Err("no".into()), |_| killed = true)
            .map_err(|e| e.to_string())?;
        assert!(!killed);
        Ok(())
    }

    #[test]
    fn split_spawns_a_shell_and_close_kills_it() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("p", leaf("a")), 0);
        let new = store.op(
            &context,
            PaneOp::Split {
                pane: "a".into(),
                side: shared::Side::Down,
                cwd: None,
                ratio: None,
                focus: false,
            },
            |cwd| {
                assert_eq!(cwd, "/tmp");
                Ok("n".into())
            },
            |_| {},
        );
        assert_eq!(new, Ok(Some("n".to_string())));
        let mut killed = None;
        assert!(store
            .op(&context, PaneOp::Close { pane: "n".into() }, |_| Err("no".into()), |t| killed = Some(t.to_string()))
            .is_ok());
        assert_eq!(killed.as_deref(), Some("n"));
        // The last pane closes too: an app project stays without panes.
        let mut killed = None;
        let last = store.op(&context, PaneOp::Close { pane: "a".into() }, |_| Err("no".into()), |t| {
            killed = Some(t.to_string())
        });
        assert!(last.is_ok());
        assert_eq!(killed.as_deref(), Some("a"));
        assert!(store.has("p"), "an app project stays");
        assert!(!store.shows("p", "a"));
    }

    /// The tree of each project the store keeps.
    fn trees(store: &LayoutStore) -> BTreeMap<String, Option<LayoutNode>> {
        store.lock().projects.iter().map(|(id, p)| (id.clone(), p.layout.clone())).collect()
    }

    #[test]
    fn the_last_pane_of_a_project_of_its_own_ends_the_project() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("tui:w", row(&["a", "b"])), 0);
        let close = |pane: &str| store.op(&context, PaneOp::Close { pane: pane.into() }, |_| Err("no".into()), |_| {});
        assert!(close("a").is_ok());
        assert!(store.has("tui:w"));
        assert!(close("b").is_ok());
        assert!(!store.has("tui:w"), "a project of its own ends with its last pane");
    }

    #[test]
    fn open_lists_a_new_project_or_adds_a_tab_and_close_project_keeps_it() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        let mut spawned = 0;
        let mut open = |project: Option<&str>, name: Option<&str>, path: Option<&str>| {
            spawned += 1;
            let id = format!("t{spawned}");
            store
                .op(
                    &context,
                    PaneOp::Open {
                        project: project.map(str::to_string),
                        name: name.map(str::to_string),
                        path: path.map(str::to_string),
                        cwd: None,
                        focus: false,
                    },
                    |_| Ok(id.clone()),
                    |_| {},
                )
                .map_err(|e| e.message)
        };
        // Without a project: a new listed project in that directory, named
        // as asked; a second one there is another new project (the TUI's
        // "new" never puts a pane into the shown project).
        assert_eq!(open(None, Some("scratch"), Some("/tmp"))?, Some("t1".to_string()));
        let own = store
            .lock()
            .projects
            .values()
            .find(|p| p.layout.as_ref().is_some_and(|t| t.find_pane_path("t1").is_some()))
            .map(|p| (p.id.clone(), p.name.clone()))
            .ok_or("no project shows t1")?;
        assert!(!shared::is_own_project(&own.0));
        assert_eq!(own.1, "scratch");
        assert_eq!(store.record(&own.0).map(|r| r.path), Some("/tmp".to_string()));
        let listed_before = store.registry().projects.len();
        open(None, None, Some("/tmp/"))?;
        assert_eq!(store.registry().projects.len(), listed_before + 1, "new is a new project");
        assert!(!store.shows(&own.0, "t2"));
        let second = store
            .registry()
            .projects
            .iter()
            .find(|p| p.id != own.0)
            .map(|p| (p.id.clone(), p.name.clone(), p.path.clone()))
            .ok_or("no second project")?;
        assert!(store.shows(&second.0, "t2"));
        assert_eq!((second.1.as_str(), second.2.as_str()), ("tmp", "/tmp"));
        // An app project the server does not know: created with the pane.
        open(Some("app"), Some("App"), Some("/srv/app"))?;
        assert!(store.shows("app", "t3"));
        assert_eq!(store.project_path("app").as_deref(), Some("/srv/app"));
        // A project with panes: the new shell is a tab of its first pane.
        open(Some("app"), None, None)?;
        let tree = trees(&store).remove("app").flatten().ok_or("app has no tree")?;
        assert!(matches!(tree, LayoutNode::Tabs { ref children, .. } if children.len() == 2), "{tree:?}");
        // A project without a directory cannot start a shell.
        assert!(open(Some("nowhere"), None, None).is_err());
        // Close Project: every terminal killed, the project stays, without
        // panes (as in the app).
        let mut killed = Vec::new();
        store
            .op(&context, PaneOp::CloseProject { project: "app".into() }, |_| Err("no".into()), |t| {
                killed.push(t.to_string())
            })
            .map_err(|e| e.message)?;
        killed.sort();
        assert_eq!(killed, vec!["t3", "t4"]);
        assert!(matches!(trees(&store).get("app"), Some(None)), "the app project stays, without panes");
        store
            .op(&context, PaneOp::CloseProject { project: own.0.clone() }, |_| Err("no".into()), |_| {})
            .map_err(|e| e.message)?;
        assert!(store.record(&own.0).is_some(), "a listed project stays as a bookmark");
        Ok(())
    }

    #[test]
    fn former_workspaces_go_into_the_project_of_their_directory() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        let mut listed = project("p", leaf("a"));
        listed.path = "/src/p".into();
        store.add_record(
            &context,
            notmux_state::registry::ProjectRecord::new("p".into(), "p".into(), "/src/p".into()),
            listed.layout.clone(),
        );
        let mut same_dir = project("tui:1", leaf("b"));
        same_dir.path = "/src/p".into();
        same_dir.name = "p 2".into();
        store.push(&context, same_dir, 0);
        let mut elsewhere = project("tui:2", leaf("c"));
        elsewhere.name = "scratch".into();
        elsewhere.path = String::new();
        store.push(&context, elsewhere, 0);
        // `c` runs in /tmp/x (its project names no directory).
        store.fold_own_projects(&context, &|terminal| (terminal == "c").then(|| "/tmp/x".to_string()));
        let trees = trees(&store);
        assert!(trees.keys().all(|id| !shared::is_own_project(id)), "{trees:?}");
        // `b` is a tab in p now; `c` has a project of its own directory.
        assert!(store.shows("p", "a") && store.shows("p", "b"));
        // Named after its directory, as the app's "Add Project".
        let scratch = store.registry().projects.into_iter().find(|r| r.path == "/tmp/x");
        assert_eq!(scratch.as_ref().map(|r| r.name.as_str()), Some("x"));
        assert!(scratch.is_some_and(|r| store.shows(&r.id, "c")));
    }

    #[test]
    fn a_terminal_belongs_to_one_project() -> Result<(), String> {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("tui:w", leaf("a")), 0);
        store.push(&context, project("tui:v", row(&["b", "c"])), 0);
        // The app shows `a` and `b`: the projects of their own let them go.
        store.push(&context, project("app", row(&["a", "b"])), 0);
        assert!(!store.has("tui:w"), "left without panes, it ends");
        assert!(store.shows("tui:v", "c") && !store.shows("tui:v", "b"));
        // Adopt moves a terminal between projects.
        store
            .op(
                &context,
                PaneOp::Adopt {
                    project: Some("app".into()),
                    terminal: "c".into(),
                    name: None,
                    path: None,
                },
                |_| Err("no".into()),
                |_| {},
            )
            .map_err(|e| e.message)?;
        assert!(store.shows("app", "c"));
        assert!(!store.has("tui:v"));
        // Without a project: a listed project of its directory, named as
        // asked.
        store
            .op(
                &context,
                PaneOp::Adopt {
                    project: None,
                    terminal: "z".into(),
                    name: Some("loose".into()),
                    path: Some("/tmp".into()),
                },
                |_| Err("no".into()),
                |_| {},
            )
            .map_err(|e| e.message)?;
        let (id, name) = store
            .lock()
            .projects
            .values()
            .find(|p| p.layout.as_ref().is_some_and(|t| t.find_pane_path("z").is_some()))
            .map(|p| (p.id.clone(), p.name.clone()))
            .ok_or("no project shows z")?;
        assert!(!shared::is_own_project(&id));
        assert_eq!(name, "loose");
        assert_eq!(store.record(&id).map(|r| r.path), Some("/tmp".to_string()));
        Ok(())
    }

    #[test]
    fn a_tree_shows_a_terminal_once_and_focus_leaves_removed_panes() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        // Pushed with `a` twice: one pane is left.
        store.push(&context, project("p", row(&["a", "b", "a"])), 0);
        let ids = trees(&store)
            .remove("p")
            .flatten()
            .map(|t| t.collect_terminal_ids())
            .unwrap_or_default();
        assert_eq!(ids.iter().filter(|id| id.as_str() == "a").count(), 1);
        // The focused pane closes: the project stays focused, without it.
        store.focus(
            &context,
            SharedFocus {
                project_id: "p".into(),
                pane: Some("b".into()),
            },
        );
        assert!(store
            .op(&context, PaneOp::Close { pane: "b".into() }, |_| Err("no".into()), |_| {})
            .is_ok());
        let focus = store.lock().focus.clone();
        assert_eq!(focus.as_ref().map(|f| f.project_id.as_str()), Some("p"));
        assert_eq!(focus.and_then(|f| f.pane), None);
    }

    #[test]
    fn a_saved_tree_does_not_take_terminals_another_project_shows() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("tui:w", leaf("a")), 0);
        store.seed(&context, project("app", row(&["a", "b"])));
        assert!(store.shows("tui:w", "a"), "the running project keeps it");
        assert!(store.shows("app", "b") && !store.shows("app", "a"));
        // A removed project is not started again from its saved tree.
        store.remove(&context, "app");
        store.seed(&context, project("app", row(&["b"])));
        assert!(!store.has("app"));
    }

    #[test]
    fn adopt_takes_only_a_running_terminal() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.set_liveness(|terminal| terminal == "up");
        store.push(&context, project("p", leaf("a")), 0);
        let adopt = |terminal: &str| {
            store.op(
                &context,
                PaneOp::Adopt {
                    project: Some("p".into()),
                    terminal: terminal.into(),
                    name: None,
                    path: None,
                },
                |_| Err("no".into()),
                |_| {},
            )
        };
        assert_eq!(adopt("gone").map_err(|e| e.code), Err("terminal_not_found"));
        assert!(!store.shows("p", "gone"));
        assert!(adopt("up").is_ok());
        assert!(store.shows("p", "up"));
    }

    #[test]
    fn a_repair_on_load_clears_focus_and_zoom_of_panes_it_removed() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("notmux-layouts-{}", uuid::Uuid::new_v4()));
        let file = dir.join("layouts.json");
        let mut state = State::default();
        let mut app = project("app", leaf("a"));
        app.revision = 1;
        let mut own = project("tui:w", row(&["a", "b"]));
        own.revision = 2;
        state.projects.insert("app".into(), app);
        state.projects.insert("tui:w".into(), own);
        state.focus = Some(SharedFocus {
            project_id: "tui:w".into(),
            pane: Some("a".into()),
        });
        state.zoomed.insert("tui:w".into(), "a".into());
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&file, serde_json::to_string(&state).map_err(std::io::Error::other)?)?;
        let store = LayoutStore::open(Some(file));
        assert!(store.shows("app", "a") && !store.shows("tui:w", "a"));
        let state = store.lock();
        assert!(state.zoomed.is_empty(), "the zoom named a removed pane");
        assert_eq!(state.focus.as_ref().map(|f| f.project_id.as_str()), Some("tui:w"));
        assert_eq!(state.focus.as_ref().and_then(|f| f.pane.clone()), None);
        drop(state);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn duplicates_saved_by_an_older_version_are_repaired_on_load() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("notmux-layouts-{}", uuid::Uuid::new_v4()));
        let file = dir.join("layouts.json");
        let mut state = State::default();
        let mut add = |id: &str, tree: LayoutNode, revision: u64| {
            let mut p = project(id, tree);
            p.revision = revision;
            state.projects.insert(id.into(), p);
        };
        add("app", leaf("a"), 1);
        add("tui:dup", leaf("a"), 5);
        add("tui:x", row(&["b", "c"]), 2);
        add("tui:y", leaf("b"), 9);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&file, serde_json::to_string(&state).map_err(std::io::Error::other)?)?;
        let store = LayoutStore::open(Some(file.clone()));
        let trees = trees(&store);
        // The app project keeps `a`; the newer `tui:y` keeps `b`.
        assert!(store.shows("app", "a"));
        assert!(!trees.contains_key("tui:dup"));
        assert!(store.shows("tui:y", "b"));
        assert!(store.shows("tui:x", "c") && !store.shows("tui:x", "b"));
        // Saved repaired.
        let saved: State =
            serde_json::from_str(&std::fs::read_to_string(&file)?).map_err(std::io::Error::other)?;
        assert!(!saved.projects.contains_key("tui:dup"));
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn show_reveals_a_tab_without_moving_the_focus() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        let stack = LayoutNode::Tabs {
            children: vec![leaf("a"), leaf("b")],
            active_tab: 0,
        };
        store.push(&context, project("p", stack), 0);
        store.focus(
            &context,
            SharedFocus {
                project_id: "p".into(),
                pane: Some("a".into()),
            },
        );
        assert_eq!(store.lock().focus.as_ref().and_then(|f| f.pane.clone()).as_deref(), Some("a"));
        // `Show` reveals without moving the focus.
        assert!(store
            .op(&context, PaneOp::Show { pane: "b".into() }, |_| Err("no".into()), |_| {})
            .is_ok());
        assert_eq!(store.lock().focus.as_ref().and_then(|f| f.pane.clone()).as_deref(), Some("a"));
        // The stack shows `b` now.
        let shown = trees(&store).remove("p").flatten();
        assert!(matches!(shown, Some(LayoutNode::Tabs { active_tab: 1, .. })), "{shown:?}");
    }

    #[test]
    fn apply_must_keep_the_same_panes_and_moves_stay_in_their_project() {
        let store = LayoutStore::open(None);
        let context = ServerContext::detached();
        store.push(&context, project("p", row(&["a", "b"])), 0);
        store.push(&context, project("q", leaf("c")), 0);
        let apply = |layout| store.op(&context, PaneOp::Apply { project: "p".into(), layout }, |_| Err("no".into()), |_| {});
        assert!(apply(row(&["b", "a"])).is_ok());
        assert_eq!(apply(row(&["b", "x"])).map_err(|e| e.code), Err("invalid"));
        let cross = store.op(
            &context,
            PaneOp::Move {
                pane: "c".into(),
                target: "a".into(),
                zone: Zone::Left,
            },
            |_| Err("no".into()),
            |_| {},
        );
        assert_eq!(cross.map_err(|e| e.code), Err("invalid"));
    }

    #[test]
    fn the_arrangement_is_saved_and_loaded() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("layouts.json");
        let context = ServerContext::detached();
        {
            let store = LayoutStore::open(Some(file.clone()));
            store.push(&context, project("p", row(&["a", "b"])), 0);
        }
        let store = LayoutStore::open(Some(file));
        assert_eq!(store.project_of_pane("b").map(|(id, _)| id).as_deref(), Some("p"));
        Ok(())
    }
}
