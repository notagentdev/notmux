//! The project list in the server's store (`notmux_state::registry`): the
//! projects and folders every client shows. The server took them from the
//! app's saved workspace once; since then it keeps them. The app pushes
//! its local changes on the revision it knows; `notmux tui` and the CLI ask
//! for changes the server carries out (`crate::project_ops`). Every change
//! reaches every client as a `registry_changed` event.

use super::{LayoutStore, State};
use notmux_layout::LayoutNode;
use notmux_layout::shared::{LayoutEvent, SharedProject};
use notmux_state::WorkspaceData;
use notmux_state::registry::{ProjectRecord, Registry, RegistryEvent, RegistryResponse};
use notmux_terminal::pty_server::host::ServerContext;

/// How many removed projects the registry remembers.
const MAX_REMOVED: usize = 1000;

/// The sidebar's top-level entries of `order` (the app's `project_order`):
/// folders and main projects.
fn top_level(registry: &Registry, order: &[String]) -> Vec<String> {
    order
        .iter()
        .filter(|id| {
            registry.folders.iter().any(|f| &f.id == *id)
                || registry.project(id).is_some_and(|p| p.worktree_info.is_none())
        })
        .cloned()
        .collect()
}

impl LayoutStore {
    /// Whether the registry holds the app's projects yet.
    pub fn registry_ready(&self) -> bool {
        self.lock().registry_ready
    }

    /// Take the app's projects, folders, sidebar order and trees from its
    /// saved workspace: once, when the server keeps no project list yet.
    pub fn import_workspace(&self, context: &ServerContext, data: &WorkspaceData) {
        let mut state = self.lock();
        if state.registry_ready {
            return;
        }
        // Projects the server made before (a pane without a project) stay.
        let made = std::mem::take(&mut state.registry.projects);
        state.registry = Registry::of(data);
        for record in made {
            if state.registry.project(&record.id).is_none() {
                state.registry.projects.push(record);
            }
        }
        if state.order.is_empty() {
            state.order = top_level(&state.registry, &data.project_order);
        }
        for p in data.projects.iter().filter(|p| !p.is_remote) {
            let tree = SharedProject {
                id: p.id.clone(),
                name: p.name.clone(),
                path: p.path.clone(),
                layout: p.layout.clone(),
                terminal_names: p.terminal_names.clone(),
                managed_runs: p.managed_runs.clone(),
                revision: 0,
            };
            self.seed_locked(&mut state, context, tree);
        }
        state.registry_ready = true;
        log::info!(
            "registry: took {} projects and {} folders from the app's workspace",
            state.registry.projects.len(),
            state.registry.folders.len()
        );
        self.commit_registry(&mut state, context);
        let order = state.order.clone();
        Self::send(context, &LayoutEvent::OrderChanged { order });
    }

    /// Note a removed project (a client coming back with it drops it). The
    /// most recent [`MAX_REMOVED`] are kept.
    fn note_removed(state: &mut State, project_id: &str) {
        let removed = &mut state.registry.removed;
        removed.retain(|id| id != project_id);
        removed.push(project_id.to_string());
        let excess = removed.len().saturating_sub(MAX_REMOVED);
        removed.drain(..excess);
    }

    /// Store the registry under a new revision and tell every client.
    fn commit_registry(&self, state: &mut State, context: &ServerContext) {
        state.revision += 1;
        state.registry.revision = state.revision;
        self.save(state);
        let event = RegistryEvent::RegistryChanged {
            registry: state.registry.clone(),
        };
        match serde_json::to_string(&event) {
            Ok(body) => context.broadcast(body),
            Err(e) => log::error!("registry: cannot encode event: {e}"),
        }
    }

    /// The trees carry their project's name and directory.
    fn name_trees(&self, state: &mut State, context: &ServerContext) {
        let renamed: Vec<SharedProject> = state
            .registry
            .projects
            .iter()
            .filter_map(|record| {
                let tree = state.projects.get(&record.id)?;
                (tree.name != record.name || tree.path != record.path).then(|| {
                    let mut tree = tree.clone();
                    tree.name = record.name.clone();
                    tree.path = record.path.clone();
                    tree
                })
            })
            .collect();
        for tree in renamed {
            let (id, before) = (tree.id.clone(), tree.revision);
            self.commit(state, context, tree);
            // Only its name or directory changed: a client's tree made on
            // the revision before is not stale.
            state.name_only.insert(id, before);
        }
    }

    pub fn registry(&self) -> Registry {
        self.lock().registry.clone()
    }

    /// The sidebar's top-level entries in order.
    pub fn list_order(&self) -> Vec<String> {
        self.lock().order.clone()
    }

    pub fn record(&self, project_id: &str) -> Option<ProjectRecord> {
        self.lock().registry.project(project_id).cloned()
    }

    /// The project's main project (a worktree's), else the project.
    pub fn main_project_of(&self, project_id: &str) -> String {
        self.lock().registry.main_project_of(project_id).to_string()
    }

    /// The folder holding the project (or its main project): `(id, name)`.
    pub fn folder_of(&self, project_id: &str) -> Option<(String, String)> {
        self.lock()
            .registry
            .folder_of(project_id)
            .map(|f| (f.id.clone(), f.name.clone()))
    }

    /// A project's tree, if it has one.
    pub fn tree(&self, project_id: &str) -> Option<LayoutNode> {
        self.lock().projects.get(project_id).and_then(|p| p.layout.clone())
    }

    /// The app's projects and folders after a local change, made on
    /// revision `base`. A project it removed loses its tree (the app ends
    /// its terminals itself).
    pub fn push_registry(&self, context: &ServerContext, registry: Registry, base: u64) -> RegistryResponse {
        let mut state = self.lock();
        if state.registry.same_content(&registry) {
            return RegistryResponse::Accepted {
                revision: state.registry.revision,
            };
        }
        if state.registry_ready && state.registry.revision != base {
            return RegistryResponse::Stale {
                registry: state.registry.clone(),
            };
        }
        // The first list (the server keeps none yet): the app's, with the
        // projects the server made meanwhile (a pane without a project).
        let seeding = !state.registry_ready;
        let mut registry = registry;
        if seeding {
            for record in &state.registry.projects {
                if registry.project(&record.id).is_none() {
                    registry.projects.push(record.clone());
                }
            }
        }
        let removed: Vec<String> = state
            .registry
            .projects
            .iter()
            .filter(|old| registry.project(&old.id).is_none())
            .map(|old| old.id.clone())
            .collect();
        state.registry.projects = registry.projects;
        state.registry.folders = registry.folders;
        state.registry_ready = true;
        for id in &removed {
            Self::note_removed(&mut state, id);
            self.remove_project(&mut state, context, id);
        }
        self.name_trees(&mut state, context);
        self.commit_registry(&mut state, context);
        RegistryResponse::Accepted {
            revision: state.registry.revision,
        }
    }

    /// Add a project with its tree (if any): a main project at the end of
    /// the sidebar order, a worktree under its main project.
    pub fn add_record(&self, context: &ServerContext, record: ProjectRecord, tree: Option<LayoutNode>) {
        let mut state = self.lock();
        self.add_record_locked(&mut state, context, record, tree);
    }

    fn add_record_locked(&self, state: &mut State, context: &ServerContext, record: ProjectRecord, tree: Option<LayoutNode>) {
        let id = record.id.clone();
        let shared = SharedProject {
            id: id.clone(),
            name: record.name.clone(),
            path: record.path.clone(),
            layout: tree,
            terminal_names: Default::default(),
            managed_runs: Default::default(),
            revision: 0,
        };
        let parent = record.worktree_info.as_ref().map(|w| w.parent_project_id.clone());
        state.registry.removed.retain(|r| *r != id);
        state.registry.projects.push(record);
        let order_changed = match parent {
            Some(parent) => {
                if let Some(main) = state.registry.projects.iter_mut().find(|p| p.id == parent)
                    && !main.worktree_ids.contains(&id)
                {
                    main.worktree_ids.push(id.clone());
                }
                false
            }
            None => {
                state.order.push(id.clone());
                true
            }
        };
        self.commit_registry(state, context);
        if order_changed {
            let order = state.order.clone();
            Self::send(context, &LayoutEvent::OrderChanged { order });
        }
        if shared.layout.is_some() {
            self.commit(state, context, shared);
        }
    }

    /// Remove a project: its record, its tree, its place in the order, its
    /// folder and its main project; its worktrees become top-level entries
    /// (as in the app). Returns the record and every terminal it had
    /// (panes, services, hooks), for the caller to end.
    pub fn delete_record(&self, context: &ServerContext, project_id: &str) -> Option<(ProjectRecord, Vec<String>)> {
        let mut state = self.lock();
        let at = state.registry.projects.iter().position(|p| p.id == project_id)?;
        let record = state.registry.projects.remove(at);
        Self::note_removed(&mut state, project_id);
        for p in &mut state.registry.projects {
            p.worktree_ids.retain(|w| w != project_id);
        }
        for f in &mut state.registry.folders {
            f.project_ids.retain(|p| p != project_id);
        }
        let before = state.order.clone();
        state.order.retain(|o| o != project_id);
        for wt in &record.worktree_ids {
            if state.registry.project(wt).is_some() && !state.order.contains(wt) {
                state.order.push(wt.clone());
            }
        }
        let mut terminals = state
            .projects
            .get(project_id)
            .and_then(|p| p.layout.as_ref())
            .map(LayoutNode::collect_terminal_ids)
            .unwrap_or_default();
        terminals.extend(record.other_terminals());
        self.remove_project(&mut state, context, project_id);
        self.commit_registry(&mut state, context);
        if state.order != before {
            let order = state.order.clone();
            Self::send(context, &LayoutEvent::OrderChanged { order });
        }
        Some((record, terminals))
    }

    /// The project for a terminal put in without a project (a running
    /// shell attached, a former workspace): the listed project of `dir`,
    /// else a new one there, as the app's "Add Project" makes it (named
    /// `name`, else after the directory).
    pub fn project_for_dir(&self, context: &ServerContext, name: Option<String>, dir: &str) -> String {
        self.list_project(context, name, dir, true)
    }

    /// A new project in `dir` (the TUI's "new", a new worktree), even when
    /// one of that directory is listed: named `name`, else after the
    /// directory, as the app's "Add Project" names it.
    pub fn new_project_at(&self, context: &ServerContext, name: Option<String>, dir: &str) -> String {
        self.list_project(context, name, dir, false)
    }

    fn list_project(&self, context: &ServerContext, name: Option<String>, dir: &str, reuse: bool) -> String {
        let dir = match dir.trim_end_matches('/') {
            "" => "/",
            trimmed => trimmed,
        };
        // Looked up and made under one lock: two panes for one directory at
        // once get one project.
        let record = {
            let mut state = self.lock();
            let existing = state
                .registry
                .projects
                .iter()
                .filter(|_| reuse)
                .find(|p| p.path.trim_end_matches('/') == dir.trim_end_matches('/'))
                .map(|p| p.id.clone());
            if let Some(id) = existing {
                return id;
            }
            let name = name
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .or_else(|| std::path::Path::new(dir).file_name().map(|n| n.to_string_lossy().to_string()))
                .unwrap_or_else(|| dir.to_string());
            let record = ProjectRecord::new(uuid::Uuid::new_v4().to_string(), name, dir.to_string());
            self.add_record_locked(&mut state, context, record.clone(), None);
            record
        };
        let id = record.id.clone();
        if let Some(hook) = self.on_new_project.get() {
            hook(&record);
        }
        id
    }

    /// The projects of their own (`tui:`, the TUI's former workspaces)
    /// become listed projects: each goes into the project of its directory
    /// (else a new one there, named after it); its terminals keep running.
    /// `cwd_of` names a terminal's directory, for a project without one.
    pub fn fold_own_projects(&self, context: &ServerContext, cwd_of: &dyn Fn(&str) -> Option<String>) {
        let own: Vec<SharedProject> = self
            .lock()
            .projects
            .values()
            .filter(|p| notmux_layout::shared::is_own_project(&p.id))
            .cloned()
            .collect();
        for project in own {
            let terminals = project
                .layout
                .as_ref()
                .map(LayoutNode::collect_terminal_ids)
                .unwrap_or_default();
            let dir = Some(project.path.clone())
                .filter(|p| !p.is_empty())
                .or_else(|| terminals.first().and_then(|t| cwd_of(t)))
                .or_else(super::home_dir);
            let Some(dir) = dir else {
                continue;
            };
            // A new project is named after its directory (the app's "Add
            // Project"), not after the workspace ("sota2 2").
            let target = self.project_for_dir(context, None, &dir);
            self.move_tree(context, &project, &target);
            log::info!("registry: workspace {} ({}) is now project {target}", project.name, project.id);
        }
    }

    /// Put the panes of `source` into project `to`: its whole tree when
    /// `to` has none, else every terminal as a tab of `to`'s first pane.
    /// `source` lets them go (and ends, a project of its own).
    fn move_tree(&self, context: &ServerContext, source: &SharedProject, to: &str) {
        let mut state = self.lock();
        let record = state.registry.project(to).cloned();
        let mut target = state.projects.get(to).cloned().unwrap_or_else(|| SharedProject {
            id: to.to_string(),
            name: String::new(),
            path: String::new(),
            layout: None,
            terminal_names: Default::default(),
            managed_runs: Default::default(),
            revision: 0,
        });
        if let Some(record) = record {
            target.name = record.name;
            target.path = record.path;
        }
        match (target.layout.take(), source.layout.clone()) {
            (tree, None) => target.layout = tree,
            (None, Some(tree)) => target.layout = Some(tree),
            (Some(mut tree), Some(from)) => {
                for terminal in from.collect_terminal_ids() {
                    let leaf = from.find_pane_path(&terminal).and_then(|path| from.get_at_path(&path).cloned());
                    let anchor = tree.collect_pane_ids().into_iter().next();
                    if let (Some(leaf), Some(anchor)) = (leaf, anchor)
                        && notmux_layout::shared::add_tab(&mut tree, &anchor, leaf.clone()).is_err()
                    {
                        notmux_layout::shared::place_worker(&mut tree, None, None, leaf);
                    }
                }
                target.layout = Some(tree);
            }
        }
        target.terminal_names.extend(source.terminal_names.clone());
        target.managed_runs.extend(source.managed_runs.clone());
        // Committing it takes its terminals from `source`, which then ends.
        self.commit(&mut state, context, target);
        if state.projects.contains_key(&source.id) {
            self.remove_project(&mut state, context, &source.id);
        }
    }

    /// Change the registry and the sidebar order with `change` (it says
    /// whether anything changed); every client hears a change.
    pub fn change_registry(
        &self,
        context: &ServerContext,
        change: impl FnOnce(&mut Registry, &mut Vec<String>) -> Result<bool, String>,
    ) -> Result<(), String> {
        let mut state = self.lock();
        let mut registry = state.registry.clone();
        let mut order = state.order.clone();
        if !change(&mut registry, &mut order)? {
            return Ok(());
        }
        let order_changed = order != state.order;
        state.registry.projects = registry.projects;
        state.registry.folders = registry.folders;
        state.order = order;
        self.name_trees(&mut state, context);
        self.commit_registry(&mut state, context);
        if order_changed {
            let order = state.order.clone();
            Self::send(context, &LayoutEvent::OrderChanged { order });
        }
        Ok(())
    }

    /// Name a listed project (and its tree).
    pub fn rename_record(&self, context: &ServerContext, project_id: &str, name: &str) -> Result<(), String> {
        let mut state = self.lock();
        let record = state
            .registry
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or_else(|| format!("no project {project_id}"))?;
        if record.name == name {
            return Ok(());
        }
        record.name = name.to_string();
        self.name_trees(&mut state, context);
        self.commit_registry(&mut state, context);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notmux_state::registry::RegistryResponse;

    fn workspace() -> Result<WorkspaceData, serde_json::Error> {
        serde_json::from_str(
            r#"{
              "version": 1,
              "projects": [
                {"id": "p1", "name": "app", "path": "/src/app",
                 "layout": {"type": "terminal", "terminal_id": "t1"}, "worktree_ids": ["w1"]},
                {"id": "w1", "name": "feat", "path": "/src/feat",
                 "layout": {"type": "terminal", "terminal_id": "t2"},
                 "worktree_info": {"parent_project_id": "p1"}},
                {"id": "p2", "name": "docs", "path": "/src/docs"}
              ],
              "project_order": ["f1", "p1"],
              "folders": [{"id": "f1", "name": "Work", "project_ids": ["p2"]}]
            }"#,
        )
    }

    #[test]
    fn the_app_workspace_is_taken_once_with_its_order_and_trees() -> Result<(), serde_json::Error> {
        let context = ServerContext::detached();
        let store = LayoutStore::open(None);
        store.import_workspace(&context, &workspace()?);
        assert!(store.registry_ready());
        assert_eq!(store.registry().projects.len(), 3);
        assert_eq!(store.lock().order, vec!["f1".to_string(), "p1".to_string()]);
        assert!(store.tree("p1").is_some());
        assert_eq!(store.folder_of("p2").map(|f| f.1), Some("Work".to_string()));
        // A second import changes nothing.
        let mut other = workspace()?;
        other.projects.clear();
        store.import_workspace(&context, &other);
        assert_eq!(store.registry().projects.len(), 3);
        Ok(())
    }

    #[test]
    fn a_deleted_project_leaves_its_tree_order_and_main_project() -> Result<(), serde_json::Error> {
        let context = ServerContext::detached();
        let store = LayoutStore::open(None);
        store.import_workspace(&context, &workspace()?);
        let Some((record, terminals)) = store.delete_record(&context, "p1") else {
            return Err(serde::de::Error::custom("p1 is listed"));
        };
        assert_eq!(record.name, "app");
        assert_eq!(terminals, vec!["t1".to_string()]);
        assert!(store.record("p1").is_none());
        assert!(store.tree("p1").is_none());
        // Remembered as removed (a client coming back with it drops it).
        assert_eq!(store.registry().removed, vec!["p1".to_string()]);
        // Its worktree is a top-level entry now.
        assert_eq!(store.lock().order, vec!["f1".to_string(), "w1".to_string()]);
        // The app's old tree of it is not taken back.
        let stale = SharedProject {
            id: "p1".into(),
            name: "app".into(),
            path: "/src/app".into(),
            layout: Some(LayoutNode::new_terminal_with_ids("s".to_string(), "t1".to_string())),
            terminal_names: Default::default(),
            managed_runs: Default::default(),
            revision: 0,
        };
        assert!(matches!(
            store.push(&context, stale, 0),
            notmux_layout::shared::LayoutResponse::Error { .. }
        ));
        Ok(())
    }

    #[test]
    fn a_push_on_an_old_registry_revision_is_refused() -> Result<(), serde_json::Error> {
        let context = ServerContext::detached();
        let store = LayoutStore::open(None);
        store.import_workspace(&context, &workspace()?);
        let current = store.registry();
        let mut renamed = current.clone();
        if let Some(p) = renamed.projects.iter_mut().find(|p| p.id == "p2") {
            p.name = "handbook".into();
        }
        let RegistryResponse::Accepted { revision } = store.push_registry(&context, renamed.clone(), current.revision) else {
            return Err(serde::de::Error::custom("a push on the current revision is taken"));
        };
        assert!(revision > current.revision);
        assert_eq!(store.record("p2").map(|p| p.name), Some("handbook".to_string()));
        // Made on the revision before: refused with the current list.
        let mut late = current.clone();
        late.projects.retain(|p| p.id != "p2");
        assert!(matches!(
            store.push_registry(&context, late, current.revision),
            RegistryResponse::Stale { .. }
        ));
        // A rename reaches the tree.
        store
            .rename_record(&context, "p1", "renamed")
            .map_err(serde::de::Error::custom)?;
        assert_eq!(store.lock().projects.get("p1").map(|p| p.name.clone()), Some("renamed".to_string()));
        Ok(())
    }

    #[test]
    fn a_rename_does_not_make_a_tree_push_on_the_revision_before_stale() -> Result<(), serde_json::Error> {
        let context = ServerContext::detached();
        let store = LayoutStore::open(None);
        store.import_workspace(&context, &workspace()?);
        let Some(before) = store.lock().projects.get("p1").cloned() else {
            return Err(serde::de::Error::custom("p1 has a tree"));
        };
        store
            .rename_record(&context, "p1", "renamed")
            .map_err(serde::de::Error::custom)?;
        // The app renamed it and split a pane on the revision it knew.
        let mut split = before.clone();
        split.name = "renamed".into();
        split.layout = Some(LayoutNode::new_terminal_with_ids("s2".to_string(), "t9".to_string()));
        assert!(matches!(
            store.push(&context, split, before.revision),
            notmux_layout::shared::LayoutResponse::Accepted { .. }
        ));
        // A push on an older revision after another change is still stale.
        let mut late = before.clone();
        late.layout = None;
        assert!(matches!(
            store.push(&context, late, before.revision),
            notmux_layout::shared::LayoutResponse::Stale { .. }
        ));
        Ok(())
    }

    #[test]
    fn an_added_worktree_goes_under_its_main_project() -> Result<(), serde_json::Error> {
        let context = ServerContext::detached();
        let store = LayoutStore::open(None);
        store.import_workspace(&context, &workspace()?);
        let mut record = ProjectRecord::new("w2".into(), "fix".into(), "/src/fix".into());
        record.worktree_info = store.record("w1").and_then(|w| w.worktree_info);
        store.add_record(&context, record, None);
        assert_eq!(
            store.record("p1").map(|p| p.worktree_ids),
            Some(vec!["w1".to_string(), "w2".to_string()])
        );
        assert_eq!(store.lock().order, vec!["f1".to_string(), "p1".to_string()]);
        store.add_record(&context, ProjectRecord::new("p3".into(), "new".into(), "/src/new".into()), None);
        assert_eq!(store.lock().order.last().map(String::as_str), Some("p3"));
        Ok(())
    }
}
