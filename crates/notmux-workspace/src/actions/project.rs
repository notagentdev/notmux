//! Project management workspace actions
//!
//! Actions for creating, modifying, and deleting projects.

use crate::hooks;
use crate::persistence::HooksConfig;
use crate::state::{LayoutNode, ProjectData, Workspace};
use gpui::*;
use notmux_layout::GRID_MAX_COLS;
use notmux_state::registry::Registry;
use std::collections::HashMap;
use notmux_core::theme::FolderColor;

/// Expand `~` or `~/...` at the start of a path to the user's home directory.
/// Does not expand `~user/...` syntax (other user's home directories).
fn expand_tilde(path: &str) -> String {
    if (path == "~" || path.starts_with("~/"))
        && let Some(home) = dirs::home_dir()
    {
        let rest = &path[1..]; // "" or "/..."
        return format!("{}{}", home.display(), rest);
    }
    path.to_string()
}

impl Workspace {
    /// Add a new project
    /// If `with_terminal` is false, creates a bookmark project without a terminal layout.
    pub fn add_project(
        &mut self,
        name: String,
        path: String,
        with_terminal: bool,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) -> String {
        let path = expand_tilde(&path);

        // Auto-detect WSL UNC paths and set default shell accordingly
        #[cfg(windows)]
        let default_shell =
            notmux_terminal::shell_config::parse_wsl_unc_path(&path).map(|(distro, _)| {
                notmux_terminal::shell_config::ShellType::Wsl {
                    distro: Some(distro),
                }
            });
        #[cfg(not(windows))]
        let default_shell: Option<notmux_terminal::shell_config::ShellType> = None;

        let id = uuid::Uuid::new_v4().to_string();
        let project = ProjectData {
            id: id.clone(),
            name: name.clone(),
            path: path.clone(),            layout: if with_terminal {
                Some(LayoutNode::new_terminal())
            } else {
                None
            },
            terminal_names: HashMap::new(),
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            is_remote: false,
            connection_id: None,
            service_terminals: HashMap::new(),
            default_shell,
            hook_terminals: HashMap::new(),
            pinned_slots: Vec::new(),
            pinned_layout: None,
            managed_runs: Default::default(),
        };
        let project_hooks = project.hooks.clone();
        self.data.projects.push(project);
        self.data.project_order.push(id.clone());
        self.notify_data(cx);

        let folder = self.folder_for_project_or_parent(&id);
        let folder_id = folder.map(|f| f.id.as_str());
        let folder_name = folder.map(|f| f.name.as_str());
        let hook_results = hooks::fire_on_project_open(
            &project_hooks,
            &id,
            &name,
            &path,
            folder_id,
            folder_name,
            global_hooks,
            cx,
        );
        self.register_hook_results(hook_results, cx);
        id
    }

    /// Add a new terminal to a project as the next grid cell: to the right of
    /// the last pane until a row holds `GRID_MAX_COLS`, then in a new row
    /// below.
    pub fn add_terminal(&mut self, project_id: &str, cx: &mut Context<Self>) {
        if let Some(project) = self.project_mut(project_id) {
            match project.layout.as_mut() {
                Some(layout) => layout.append_leaf_grid(LayoutNode::new_terminal(), GRID_MAX_COLS),
                // Project has no layout - create one with a terminal
                None => project.layout = Some(LayoutNode::new_terminal()),
            }
            self.notify_data(cx);
        }

        // Focus the newly created terminal (terminal_id: None)
        let new_path = self
            .project(project_id)
            .and_then(|p| p.layout.as_ref())
            .and_then(|l| l.find_uninitialized_terminal_path());
        if let Some(path) = new_path {
            self.set_focused_terminal(project_id.to_string(), path, cx);
        }
    }

    /// Add a new terminal running a specific command to a project
    pub fn add_terminal_with_command(
        &mut self,
        project_id: &str,
        command: &str,
        env_vars: &HashMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(project) = self.project_mut(project_id) {
            let new_node = LayoutNode::new_terminal_with_command(command, env_vars);
            match project.layout.as_mut() {
                Some(layout) => layout.append_leaf_grid(new_node, GRID_MAX_COLS),
                None => project.layout = Some(new_node),
            }
            self.notify_data(cx);
        }
    }

    /// Rename a project
    pub fn rename_project(&mut self, project_id: &str, new_name: String, cx: &mut Context<Self>) {
        self.with_project(project_id, cx, |project| {
            project.name = new_name;
            true
        });
    }

    /// Rename a project's directory path and update the project name to match
    pub fn rename_project_directory(
        &mut self,
        project_id: &str,
        new_path: String,
        new_name: String,
        cx: &mut Context<Self>,
    ) {
        self.with_project(project_id, cx, |project| {
            project.path = new_path;
            project.name = new_name;
            true
        });
    }

    /// Set the folder color for a project (also propagates to worktree children without overrides)
    pub fn set_folder_color(
        &mut self,
        project_id: &str,
        color: FolderColor,
        cx: &mut Context<Self>,
    ) {
        let is_worktree = self
            .project(project_id)
            .and_then(|p| p.worktree_info.as_ref())
            .is_some();

        if is_worktree {
            self.set_worktree_color_override(project_id, Some(color), cx);
        } else {
            // Collect child IDs from the parent's worktree_ids to avoid a full scan
            let child_ids: Vec<String> = self
                .project(project_id)
                .map(|p| p.worktree_ids.clone())
                .unwrap_or_default();

            // Batch all mutations with a single notify
            let mut changed = false;
            if let Some(project) = self.project_mut(project_id) {
                project.folder_color = color;
                changed = true;
            }
            for child_id in &child_ids {
                if let Some(child) = self.project_mut(child_id) {
                    let has_override = child
                        .worktree_info
                        .as_ref()
                        .and_then(|wt| wt.color_override)
                        .is_some();
                    if !has_override {
                        child.folder_color = color;
                    }
                }
            }
            if changed {
                self.notify_data(cx);
            }
        }
    }

    /// Set or clear the color override for a worktree project
    pub fn set_worktree_color_override(
        &mut self,
        project_id: &str,
        color: Option<FolderColor>,
        cx: &mut Context<Self>,
    ) {
        self.with_project(project_id, cx, |project| {
            if let Some(ref mut wt) = project.worktree_info {
                wt.color_override = color;
                true
            } else {
                false
            }
        });
    }

    /// Delete a project
    pub fn delete_project(
        &mut self,
        project_id: &str,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) {
        self.remove_project_inner(project_id, Some(global_hooks), cx);
    }

    /// Remove a project the session server removed (another client deleted
    /// it): as `delete_project`, without its hooks (the server ran them).
    pub fn forget_project(&mut self, project_id: &str, cx: &mut Context<Self>) {
        self.remove_project_inner(project_id, None, cx);
    }

    fn remove_project_inner(
        &mut self,
        project_id: &str,
        global_hooks: Option<&HooksConfig>,
        cx: &mut Context<Self>,
    ) {
        // Capture project info before removal for the hook
        let folder = self.folder_for_project_or_parent(project_id);
        let hook_folder_id = folder.map(|f| f.id.clone());
        let hook_folder_name = folder.map(|f| f.name.clone());
        let hook_info = self.project(project_id).map(|p| {
            (
                p.hooks.clone(),
                p.id.clone(),
                p.name.clone(),
                p.path.clone(),
            )
        });

        // Collect orphaned worktree children (if deleting a parent)
        let orphaned_worktrees: Vec<String> = self
            .project(project_id)
            .map(|p| p.worktree_ids.clone())
            .unwrap_or_default();

        // Resolve focus BEFORE the removal so no state ever points at the
        // deleted project. Fullscreen on it is cleared without restore — the
        // saved stack entry may hold the overview (None) or a stale focus,
        // which would override the refocus below and drop the user into the
        // all-projects view.
        if self.focus_manager.fullscreen_project_id() == Some(project_id) {
            self.focus_manager.clear_fullscreen_without_restore();
        }
        let next_project_id = self.first_project_id_in_order_excluding(project_id);
        let terminal_focus_in_deleted = self
            .focus_manager
            .focused_terminal_state()
            .is_some_and(|f| f.project_id == project_id);
        if self.focus_manager.focused_project_id().map(|s| s.as_str()) == Some(project_id) {
            // Zoomed into the deleted project: zoom onto the first remaining one
            self.focus_manager
                .set_focused_project_id(next_project_id.clone());
            if let Some(ref pid) = next_project_id {
                self.focus_first_terminal_in(pid);
            }
        } else if terminal_focus_in_deleted && !self.data.pinned_view_active {
            // Overview / other view mode: keep it, but move the terminal focus
            // (git and files panels follow it) to the first remaining project
            if let Some(ref pid) = next_project_id {
                self.focus_first_terminal_in(pid);
            }
        }
        self.persist_focus_state();

        // Queue every terminal of the project for PTY/registry cleanup — layout
        // panes, hook terminals and service terminals alike. The app layer
        // drains this queue and reaps them; otherwise the PTYs (and their
        // pending notifications) outlive the project.
        if let Some(project) = self.project(project_id) {
            let path = project.path.clone();
            let mut cleanup = Vec::new();
            if let Some(ref layout) = project.layout {
                for tid in layout.collect_terminal_ids() {
                    cleanup.push(crate::state::TerminalCleanup {
                        slot_id: layout.find_terminal_slot_id(&tid),
                        terminal_id: tid,
                        project_path: path.clone(),
                    });
                }
            }
            for tid in project
                .hook_terminals
                .keys()
                .chain(project.service_terminals.values())
            {
                cleanup.push(crate::state::TerminalCleanup {
                    terminal_id: tid.clone(),
                    project_path: path.clone(),
                    slot_id: None,
                });
            }
            self.pending_terminal_cleanup.extend(cleanup);
        }

        // Remove from parent's worktree_ids (if deleting a worktree child)
        for parent in &mut self.data.projects {
            parent.worktree_ids.retain(|id| id != project_id);
        }

        // Remove from projects list
        self.data.projects.retain(|p| p.id != project_id);
        // Remove from project order
        self.data.project_order.retain(|id| id != project_id);
        // Remove from any folder's project_ids
        for folder in &mut self.data.folders {
            folder.project_ids.retain(|id| id != project_id);
        }

        // Re-home orphaned worktrees to project_order
        for wt_id in orphaned_worktrees {
            if self.data.projects.iter().any(|p| p.id == wt_id)
                && !self.data.project_order.contains(&wt_id)
            {
                self.data.project_order.push(wt_id);
            }
        }

        // Remove from widths
        self.data.project_widths.remove(project_id);
        // Clear closing state
        self.lifecycle.finish_closing(project_id);
        // Pinned view: refocus a still-visible pinned project (or leave the
        // view if the deleted project held the last pins)
        self.refocus_pinned_view(project_id, cx);
        self.notify_data(cx);

        if let (Some(global_hooks), Some((project_hooks, id, name, path))) = (global_hooks, hook_info) {
            hooks::fire_on_project_close(
                &project_hooks,
                &id,
                &name,
                &path,
                hook_folder_id.as_deref(),
                hook_folder_name.as_deref(),
                global_hooks,
                cx,
            );
        }
    }

    /// Show the session server's project list: its projects and folders
    /// replace the app's local ones, in its order (remote projects stay). A
    /// project it no longer lists goes without its hooks (the server
    /// removed it and ran them); a new one comes without panes (the
    /// server's tree of it follows). `false` when nothing changed.
    pub fn apply_shared_registry(&mut self, registry: &Registry, cx: &mut Context<Self>) -> bool {
        if Registry::of(&self.data).same_content(registry) {
            return false;
        }
        let gone: Vec<String> = self
            .data
            .projects
            .iter()
            .filter(|p| !p.is_remote && registry.project(&p.id).is_none())
            .map(|p| p.id.clone())
            .collect();
        for id in &gone {
            self.forget_project(id, cx);
        }
        let (remote, local): (Vec<ProjectData>, Vec<ProjectData>) =
            std::mem::take(&mut self.data.projects).into_iter().partition(|p| p.is_remote);
        let mut local: HashMap<String, ProjectData> = local.into_iter().map(|p| (p.id.clone(), p)).collect();
        let mut projects: Vec<ProjectData> = registry
            .projects
            .iter()
            .map(|record| {
                let mut project = local.remove(&record.id).unwrap_or_else(|| record.to_project());
                record.apply_to(&mut project);
                project
            })
            .collect();
        projects.extend(remote);
        self.data.projects = projects;
        let remote_folders: Vec<_> = self
            .data
            .folders
            .iter()
            .filter(|f| f.id.starts_with("remote:"))
            .cloned()
            .collect();
        self.data.folders = registry.folders.iter().cloned().chain(remote_folders).collect();
        // The sidebar order holds the top-level entries: folders and the
        // projects no folder holds, main projects and worktrees whose main
        // project is gone. Entries that are no longer top-level leave it,
        // new ones join at its end (the server's order arranges them).
        let data = &self.data;
        let in_folder = |id: &str| data.folders.iter().any(|f| f.project_ids.iter().any(|p| p == id));
        let top_project = |p: &ProjectData| {
            !p.is_remote
                && !in_folder(&p.id)
                && p.worktree_info
                    .as_ref()
                    .is_none_or(|w| !data.projects.iter().any(|main| main.id == w.parent_project_id))
        };
        let is_top = |id: &str| {
            data.folders.iter().any(|f| f.id == id) || data.projects.iter().any(|p| p.id == id && top_project(p))
        };
        let mut order: Vec<String> = data
            .project_order
            .iter()
            .filter(|id| id.starts_with("remote:") || data.projects.iter().any(|p| p.is_remote && p.id == **id) || is_top(id))
            .cloned()
            .collect();
        let new_tops: Vec<String> = data
            .folders
            .iter()
            .map(|f| f.id.clone())
            .chain(data.projects.iter().filter(|p| top_project(p)).map(|p| p.id.clone()))
            .filter(|id| !order.contains(id))
            .collect();
        order.extend(new_tops);
        self.data.project_order = order;
        self.notify_data(cx);
        true
    }

    /// First project in `project_order` (folders resolve to their first
    /// contained project), falling back to any project.
    pub(crate) fn first_project_id_in_order(&self) -> Option<String> {
        self.first_project_id_in_order_excluding("")
    }

    /// First project in `project_order` that is not `excluded` (folders
    /// resolve to their first contained project), falling back to any other
    /// project. Used to pick the refocus target before a deletion.
    pub(crate) fn first_project_id_in_order_excluding(&self, excluded: &str) -> Option<String> {
        let exists = |id: &str| id != excluded && self.data.projects.iter().any(|p| p.id == id);
        self.data
            .project_order
            .iter()
            .find_map(|id| {
                if let Some(folder) = self.data.folders.iter().find(|f| f.id == *id) {
                    folder
                        .project_ids
                        .iter()
                        .find(|pid| exists(pid))
                        .cloned()
                } else if exists(id) {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .or_else(|| {
                self.data
                    .projects
                    .iter()
                    .find(|p| p.id != excluded)
                    .map(|p| p.id.clone())
            })
    }

    /// Whether an id of `project_order` is a top-level sidebar entry: a
    /// folder or a main project (not a worktree).
    fn is_top_level_entry(&self, id: &str) -> bool {
        self.data.folders.iter().any(|f| f.id == id)
            || self
                .data
                .projects
                .iter()
                .any(|p| p.id == id && p.worktree_info.is_none())
    }

    /// The top-level sidebar entries (folders and main projects) in order,
    /// as the session server keeps them for every client.
    pub fn sidebar_order(&self) -> Vec<String> {
        self.data
            .project_order
            .iter()
            .filter(|id| self.is_top_level_entry(id))
            .cloned()
            .collect()
    }

    /// Arrange the top-level sidebar entries in the session server's
    /// `order` (another client moved one); worktrees stay right after their
    /// main project. Entries the order does not name keep their place after
    /// the named ones. `false` when nothing changed.
    pub fn apply_shared_order(&mut self, order: &[String], cx: &mut Context<Self>) -> bool {
        let tops = self.sidebar_order();
        let arranged = notmux_layout::shared::arrange(&tops, order);
        if arranged == tops {
            return false;
        }
        let parent_of = |id: &str| {
            self.data
                .projects
                .iter()
                .find(|p| p.id == id)
                .and_then(|p| p.worktree_info.as_ref())
                .map(|w| w.parent_project_id.clone())
        };
        let mut placed: Vec<String> = Vec::new();
        for top in &arranged {
            placed.push(top.clone());
            for id in &self.data.project_order {
                if parent_of(id).as_deref() == Some(top.as_str()) {
                    placed.push(id.clone());
                }
            }
        }
        // Worktrees whose main project is not listed keep coming last.
        for id in &self.data.project_order {
            if !placed.contains(id) {
                placed.push(id.clone());
            }
        }
        self.data.project_order = placed;
        self.notify_data(cx);
        true
    }

    /// Move a project to a new position in the top-level order.
    /// Also removes the project from any folder it may be in.
    /// Worktree children are moved along with their parent.
    pub fn move_project(&mut self, project_id: &str, new_index: usize, cx: &mut Context<Self>) {
        // Remove from any folder first
        for folder in &mut self.data.folders {
            folder.project_ids.retain(|id| id != project_id);
        }

        // Collect worktree children IDs that should move with this project
        let wt_child_ids = self.worktree_child_ids(project_id);

        // Remove parent and its worktree children from project_order
        let removed: Vec<String> = {
            let ids_to_remove: std::collections::HashSet<&str> = std::iter::once(project_id)
                .chain(wt_child_ids.iter().map(|s| s.as_str()))
                .collect();
            let mut removed = Vec::new();
            self.data.project_order.retain(|id| {
                if ids_to_remove.contains(id.as_str()) {
                    removed.push(id.clone());
                    false
                } else {
                    true
                }
            });
            removed
        };

        // Insert at new position (parent first, then children in original relative order)
        let target = new_index.min(self.data.project_order.len());
        let mut to_insert: Vec<String> = Vec::with_capacity(removed.len() + 1);
        // Parent first (always insert, even if it wasn't in project_order before)
        to_insert.push(project_id.to_string());
        // Then worktree children in their original order
        for id in &removed {
            if id != project_id {
                to_insert.push(id.clone());
            }
        }
        for (offset, id) in to_insert.into_iter().enumerate() {
            let insert_at = (target + offset).min(self.data.project_order.len());
            self.data.project_order.insert(insert_at, id);
        }

        self.notify_data(cx);
    }

    /// Reorder a worktree within its parent's worktree_ids list
    pub fn reorder_worktree(
        &mut self,
        parent_id: &str,
        worktree_id: &str,
        new_index: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(parent) = self.data.projects.iter_mut().find(|p| p.id == parent_id)
            && let Some(current_index) = parent.worktree_ids.iter().position(|id| id == worktree_id)
        {
            let id = parent.worktree_ids.remove(current_index);
            let target = if new_index > current_index {
                new_index.saturating_sub(1)
            } else {
                new_index
            };
            let target = target.min(parent.worktree_ids.len());
            parent.worktree_ids.insert(target, id);
            self.notify_data(cx);
        }
    }

    /// Update project column widths
    pub fn update_project_widths(&mut self, widths: HashMap<String, f32>, cx: &mut Context<Self>) {
        self.data.project_widths = widths;
        self.notify_data(cx);
    }

    /// Update service panel height for a project
    pub fn update_service_panel_height(
        &mut self,
        project_id: &str,
        height: f32,
        cx: &mut Context<Self>,
    ) {
        self.data
            .service_panel_heights
            .insert(project_id.to_string(), height);
        self.notify_data(cx);
    }

    /// Update hook panel height for a project
    pub fn update_hook_panel_height(
        &mut self,
        project_id: &str,
        height: f32,
        cx: &mut Context<Self>,
    ) {
        self.data
            .hook_panel_heights
            .insert(project_id.to_string(), height);
        self.notify_data(cx);
    }

    /// Get project width or default equal distribution
    pub fn get_project_width(&self, project_id: &str, visible_count: usize) -> f32 {
        self.data
            .project_widths
            .get(project_id)
            .copied()
            .unwrap_or_else(|| 100.0 / visible_count as f32)
    }

    /// Create a worktree project from an existing project.
    /// `repo_path` is the git repository root to create the worktree from.
    /// Returns the new project ID on success.
    ///
    /// This is a synchronous/blocking operation (calls `git worktree add`).
    /// For non-blocking creation, use `register_worktree_project` after
    /// creating the git worktree on a background thread.
    #[allow(clippy::too_many_arguments)]
    pub fn create_worktree_project(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        repo_path: &std::path::Path,
        worktree_path: &str,
        project_path: &str,
        create_branch: bool,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        // Create the git worktree at the repo-level target path
        let target = std::path::PathBuf::from(worktree_path);
        notmux_git::create_worktree(repo_path, branch, &target, create_branch)?;

        // Register in workspace state
        self.register_worktree_project(
            parent_project_id,
            branch,
            repo_path,
            worktree_path,
            project_path,
            global_hooks,
            cx,
        )
    }

    /// Register a worktree project in workspace state.
    /// When `fire_hooks` is true the worktree must already exist on disk
    /// (hooks may cd into the project path). Pass `false` to defer hooks
    /// and call `fire_worktree_hooks` after the directory is ready.
    /// Returns the new project ID on success.
    #[allow(clippy::too_many_arguments)]
    pub fn register_worktree_project(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        repo_path: &std::path::Path,
        worktree_path: &str,
        project_path: &str,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        self.register_worktree_project_inner(
            parent_project_id,
            branch,
            repo_path,
            worktree_path,
            project_path,
            true,
            global_hooks,
            cx,
        )
    }

    /// Same as `register_worktree_project` but defers on_worktree_create hooks.
    /// Call `fire_worktree_hooks` once the worktree directory exists on disk.
    #[allow(clippy::too_many_arguments)]
    pub fn register_worktree_project_deferred_hooks(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        repo_path: &std::path::Path,
        worktree_path: &str,
        project_path: &str,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        self.register_worktree_project_inner(
            parent_project_id,
            branch,
            repo_path,
            worktree_path,
            project_path,
            false,
            global_hooks,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn register_worktree_project_inner(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        _repo_path: &std::path::Path,
        _worktree_path: &str,
        project_path: &str,
        fire_hooks: bool,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        // Get parent project info
        let parent = self
            .project(parent_project_id)
            .ok_or_else(|| "Parent project not found".to_string())?;

        let parent_layout = parent.layout.clone();
        let parent_hooks = parent.hooks.clone();
        let parent_color = parent.folder_color;

        // Create new project with cloned layout (or new terminal if parent has no layout)
        let id = uuid::Uuid::new_v4().to_string();
        let project_name = branch.to_string();

        let new_layout = parent_layout.as_ref().map(|l| l.clone_structure());

        let project = ProjectData {
            id: id.clone(),
            name: project_name,
            path: project_path.to_string(),            // When hooks are deferred the worktree directory doesn't exist yet.
            // Use None so no terminals are spawned until creation finishes.
            layout: if fire_hooks { new_layout } else { None },
            terminal_names: HashMap::new(),
            hidden_terminals: HashMap::new(),
            worktree_info: Some(crate::state::WorktreeMetadata {
                parent_project_id: parent_project_id.to_string(),
                color_override: None,
                main_repo_path: String::new(),
                worktree_path: String::new(),
                branch_name: String::new(),
            }),
            worktree_ids: Vec::new(),
            folder_color: parent_color,
            hooks: parent_hooks,
            is_remote: false,
            connection_id: None,
            service_terminals: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned_slots: Vec::new(),
            pinned_layout: None,
            managed_runs: Default::default(),
        };

        let new_project_hooks = project.hooks.clone();
        let new_project_name = project.name.clone();
        self.data.projects.push(project);

        // Add to parent's worktree_ids (not project_order)
        if let Some(parent) = self
            .data
            .projects
            .iter_mut()
            .find(|p| p.id == parent_project_id)
        {
            parent.worktree_ids.push(id.clone());
        }

        self.notify_data(cx);

        if fire_hooks {
            let folder = self.folder_for_project_or_parent(&id);
            let folder_id = folder.map(|f| f.id.as_str());
            let folder_name = folder.map(|f| f.name.as_str());
            let hook_results = hooks::fire_on_worktree_create(
                &new_project_hooks,
                &id,
                &new_project_name,
                project_path,
                branch,
                folder_id,
                folder_name,
                global_hooks,
                cx,
            );
            self.register_hook_results(hook_results, cx);
        }

        Ok(id)
    }

    /// Finalize a deferred worktree: set the layout from the parent and fire hooks.
    /// Called once the worktree directory exists on disk.
    pub fn fire_worktree_hooks(
        &mut self,
        project_id: &str,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project(project_id) else {
            return;
        };
        let hooks_config = project.hooks.clone();
        let name = project.name.clone();
        let path = project.path.clone();
        // Read branch from git at runtime, falling back to project name
        let branch = notmux_git::repository::get_current_branch(std::path::Path::new(&path))
            .unwrap_or_else(|| name.clone());

        // If layout is still None (deferred creation), clone it from the parent
        if project.layout.is_none() {
            let parent_layout = project
                .worktree_info
                .as_ref()
                .and_then(|wt| self.project(&wt.parent_project_id))
                .and_then(|p| p.layout.as_ref())
                .map(|l| l.clone_structure());
            let layout = parent_layout.or_else(|| Some(crate::state::LayoutNode::new_terminal()));
            if let Some(p) = self.data.projects.iter_mut().find(|p| p.id == project_id) {
                p.layout = layout;
            }
        }

        let folder = self.folder_for_project_or_parent(project_id);
        let folder_id = folder.map(|f| f.id.as_str());
        let folder_name = folder.map(|f| f.name.as_str());
        let hook_results = hooks::fire_on_worktree_create(
            &hooks_config,
            project_id,
            &name,
            &path,
            &branch,
            folder_id,
            folder_name,
            global_hooks,
            cx,
        );
        self.register_hook_results(hook_results, cx);
    }

    /// Add a worktree project discovered by the periodic sync watcher.
    /// Does NOT fire hooks (the worktree was created outside NotMux).
    /// Returns the new project ID, or None if already tracked.
    pub fn add_discovered_worktree(
        &mut self,
        wt_path: &str,
        branch: &str,
        parent_id: &str,
    ) -> Option<String> {
        // For monorepo projects, resolve the subdirectory offset so the
        // project path points to the right place inside the worktree.
        let parent_path = self
            .project(parent_id)
            .map(|p| p.path.clone())
            .unwrap_or_default();
        let (_git_root, subdir) =
            notmux_git::resolve_git_root_and_subdir(std::path::Path::new(&parent_path));
        let project_path = notmux_git::repository::project_path_in_worktree(wt_path, &subdir);

        if self
            .data
            .projects
            .iter()
            .any(|p| p.path == project_path || p.path == wt_path)
        {
            return None;
        }

        let dir_name = std::path::Path::new(wt_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("worktree");
        let project_name = format!("{} ({})", dir_name, branch);
        let id = uuid::Uuid::new_v4().to_string();

        let project = ProjectData {
            id: id.clone(),
            name: project_name,
            path: project_path,            layout: Some(LayoutNode::new_terminal()),
            terminal_names: HashMap::new(),
            hidden_terminals: HashMap::new(),
            worktree_info: Some(crate::state::WorktreeMetadata {
                parent_project_id: parent_id.to_string(),
                color_override: None,
                main_repo_path: String::new(),
                worktree_path: String::new(),
                branch_name: String::new(),
            }),
            worktree_ids: Vec::new(),
            default_shell: None,
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            is_remote: false,
            connection_id: None,
            service_terminals: HashMap::new(),
            hook_terminals: HashMap::new(),
            pinned_slots: Vec::new(),
            pinned_layout: None,
            managed_runs: Default::default(),
        };

        // Insert after parent in project_order
        self.data.projects.push(project);
        if let Some(parent_index) = self
            .data
            .project_order
            .iter()
            .position(|pid| pid == parent_id)
        {
            self.data.project_order.insert(parent_index + 1, id.clone());
        } else {
            self.data.project_order.push(id.clone());
        }
        // Note: caller is responsible for calling notify_data
        Some(id)
    }

    /// Add a worktree project ID to its parent's worktree_ids list (deduped).
    /// Also removes the worktree from project_order since it lives under its parent now.
    pub fn add_to_worktree_ids(&mut self, parent_id: &str, worktree_id: &str) {
        if let Some(parent) = self.data.projects.iter_mut().find(|p| p.id == parent_id)
            && !parent.worktree_ids.iter().any(|id| id == worktree_id)
        {
            parent.worktree_ids.push(worktree_id.to_string());
        }
        // Worktrees in worktree_ids don't belong in project_order
        self.data.project_order.retain(|id| id != worktree_id);
        // Also remove from any folder's project_ids
        for folder in &mut self.data.folders {
            folder.project_ids.retain(|id| id != worktree_id);
        }
    }

    /// Remove a stale worktree project whose directory no longer exists.
    /// Does NOT fire hooks or call git worktree remove (the directory is already gone).
    pub fn remove_stale_worktree(&mut self, project_id: &str) {
        // Skip projects that are being actively managed (hook running, being created, etc.)
        if self.lifecycle.is_closing(project_id) || self.lifecycle.is_creating(project_id) {
            return;
        }

        // Only remove if it's actually a worktree project
        let is_worktree = self
            .data
            .projects
            .iter()
            .any(|p| p.id == project_id && p.worktree_info.is_some());
        if !is_worktree {
            return;
        }

        self.data.projects.retain(|p| p.id != project_id);
        self.data.project_order.retain(|id| id != project_id);
        for folder in &mut self.data.folders {
            folder.project_ids.retain(|id| id != project_id);
        }
        self.data.project_widths.remove(project_id);
        // Note: caller is responsible for calling notify_data
    }

    /// Gather the data needed for quick worktree creation without blocking.
    /// Returns (parent_path, main_repo_path) or None if parent not found.
    pub fn prepare_quick_create(
        &self,
        parent_project_id: &str,
    ) -> Option<(String, Option<String>)> {
        let parent = self.project(parent_project_id)?;
        let main_repo = self.worktree_parent_path(parent_project_id);
        Some((parent.path.clone(), main_repo))
    }

    /// Remove a worktree project and its git worktree
    pub fn remove_worktree_project(
        &mut self,
        project_id: &str,
        force: bool,
        global_hooks: &HooksConfig,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let project = self
            .project(project_id)
            .ok_or_else(|| "Project not found".to_string())?;

        // Ensure it's a worktree project
        if project.worktree_info.is_none() {
            return Err("Not a worktree project".to_string());
        }

        // Capture info before removal for the hook
        let folder = self.folder_for_project_or_parent(project_id);
        let hook_folder_id = folder.map(|f| f.id.clone());
        let hook_folder_name = folder.map(|f| f.name.clone());
        let project_hooks = project.hooks.clone();
        let project_name = project.name.clone();
        let project_path = project.path.clone();
        // For monorepos the project path is a subdirectory inside the worktree checkout.
        // Resolve the actual worktree root via git so `git worktree remove` gets the right path.
        let project_pathbuf = std::path::PathBuf::from(&project_path);
        let worktree_path = notmux_git::get_repo_root(&project_pathbuf).unwrap_or(project_pathbuf);

        // Resolve branch BEFORE removal (git worktree remove deletes the checkout)
        let branch = notmux_git::get_current_branch(&worktree_path).unwrap_or_default();

        // Fire on_worktree_close hook BEFORE removal so the hook has a valid CWD
        hooks::fire_on_worktree_close(
            &project_hooks,
            project_id,
            &project_name,
            &project_path,
            &branch,
            hook_folder_id.as_deref(),
            hook_folder_name.as_deref(),
            global_hooks,
            cx,
        );

        // Remove the git worktree
        notmux_git::remove_worktree(&worktree_path, force)?;

        // Delete the project from workspace (this also fires on_project_close)
        self.delete_project(project_id, global_hooks, cx);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::expand_tilde;
    use crate::settings::HooksConfig;
    use crate::state::*;
    use std::collections::HashMap;
    use notmux_core::theme::FolderColor;

    fn make_project(id: &str) -> ProjectData {
        ProjectData {
            id: id.to_string(),
            name: format!("Project {}", id),
            path: "/tmp/test".to_string(),            layout: Some(LayoutNode::new_terminal()),
            terminal_names: HashMap::new(),
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            is_remote: false,
            connection_id: None,
            service_terminals: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned_slots: Vec::new(),
            pinned_layout: None,
            managed_runs: Default::default(),
        }
    }

    fn make_workspace_data() -> WorkspaceData {
        WorkspaceData {
            version: 1,
            projects: vec![],
            project_order: vec![],
            project_widths: HashMap::new(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: vec![],
            focused_project_id: None,
            focus_project_individual: false,
            focused_terminal: None,
            pinned_view_active: false,
            pinned_arrangement: None,
        }
    }

    fn simulate_delete_project(data: &mut WorkspaceData, project_id: &str) {
        data.projects.retain(|p| p.id != project_id);
        data.project_order.retain(|id| id != project_id);
        for folder in &mut data.folders {
            folder.project_ids.retain(|id| id != project_id);
        }
        data.project_widths.remove(project_id);
    }

    #[test]
    fn test_delete_project_removes_from_folders() {
        let mut data = make_workspace_data();
        data.projects = vec![make_project("p1"), make_project("p2")];
        data.project_order = vec!["f1".to_string()];
        data.folders = vec![FolderData {
            id: "f1".to_string(),
            name: "Folder".to_string(),
            project_ids: vec!["p1".to_string(), "p2".to_string()],
            collapsed: false,
            folder_color: FolderColor::default(),
        }];

        simulate_delete_project(&mut data, "p1");

        assert_eq!(data.folders[0].project_ids, vec!["p2".to_string()]);
    }

    #[test]
    fn test_get_project_width() {
        let ws = Workspace::new(make_workspace_data());
        // Default: equal distribution
        assert_eq!(ws.get_project_width("p1", 4), 25.0);
    }

    #[test]
    fn test_get_project_width_custom() {
        let mut data = make_workspace_data();
        data.project_widths.insert("p1".to_string(), 60.0);
        let ws = Workspace::new(data);
        assert_eq!(ws.get_project_width("p1", 2), 60.0);
    }

    #[test]
    fn test_expand_tilde_with_subpath() {
        let home = dirs::home_dir().unwrap();
        let result = expand_tilde("~/Developer/project");
        assert_eq!(result, format!("{}/Developer/project", home.display()));
    }

    #[test]
    fn test_expand_tilde_home_only() {
        let home = dirs::home_dir().unwrap();
        let result = expand_tilde("~");
        assert_eq!(result, format!("{}", home.display()));
    }

    #[test]
    fn test_expand_tilde_absolute_path_unchanged() {
        let result = expand_tilde("/usr/local/bin");
        assert_eq!(result, "/usr/local/bin");
    }

    #[test]
    fn test_expand_tilde_relative_path_unchanged() {
        let result = expand_tilde("some/relative/path");
        assert_eq!(result, "some/relative/path");
    }

    #[test]
    fn test_expand_tilde_other_user_unchanged() {
        let result = expand_tilde("~otheruser/path");
        assert_eq!(result, "~otheruser/path");
    }

    /// The server's list wins: a project it no longer lists goes, a new one
    /// comes in its order, a renamed one keeps its panes.
    #[gpui::test]
    fn the_servers_project_list_replaces_the_local_one(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use notmux_state::registry::{ProjectRecord, Registry};
        let mut data = make_workspace_data();
        data.projects = vec![make_project("a"), make_project("b")];
        data.project_order = vec!["a".into(), "b".into()];
        let workspace = cx.new(|_cx| Workspace::new(data));
        workspace.update(cx, |ws: &mut Workspace, cx| {
            let renamed = ProjectRecord::new("a".into(), "renamed".into(), "/tmp/test".into());
            let registry = Registry {
                projects: vec![ProjectRecord::new("c".into(), "new".into(), "/tmp/new".into()), renamed],
                folders: Vec::new(),
                revision: 7,
                removed: Vec::new(),
            };
            assert!(ws.apply_shared_registry(&registry, cx));
            let ids: Vec<&str> = ws.data().projects.iter().map(|p| p.id.as_str()).collect();
            assert_eq!(ids, vec!["c", "a"]);
            assert_eq!(ws.project("a").map(|p| p.name.as_str()), Some("renamed"));
            assert!(ws.project("a").is_some_and(|p| p.layout.is_some()));
            assert!(ws.project("b").is_none());
            assert_eq!(ws.data().project_order, vec!["a".to_string(), "c".to_string()]);
            // The same list again changes nothing.
            assert!(!ws.apply_shared_registry(&registry, cx));
            // A project the server moved into a folder leaves the top level.
            let mut folded = registry.clone();
            folded.folders.push(FolderData {
                id: "f".into(),
                name: "F".into(),
                project_ids: vec!["a".into()],
                collapsed: false,
                folder_color: FolderColor::default(),
            });
            assert!(ws.apply_shared_registry(&folded, cx));
            assert_eq!(ws.data().project_order, vec!["c".to_string(), "f".to_string()]);
        });
    }
}

#[cfg(test)]
mod gpui_tests {
    use crate::settings::HooksConfig;
    use crate::state::{LayoutNode, ProjectData, Workspace, WorkspaceData};
    use gpui::AppContext as _;
    use std::collections::HashMap;
    use notmux_core::theme::FolderColor;

    fn make_workspace_data() -> WorkspaceData {
        WorkspaceData {
            version: 1,
            projects: vec![],
            project_order: vec![],
            project_widths: HashMap::new(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: vec![],
            focused_project_id: None,
            focus_project_individual: false,
            focused_terminal: None,
            pinned_view_active: false,
            pinned_arrangement: None,
        }
    }

    fn make_project(id: &str) -> ProjectData {
        ProjectData {
            id: id.to_string(),
            name: format!("Project {}", id),
            path: "/tmp/test".to_string(),            layout: Some(LayoutNode::new_terminal()),
            terminal_names: HashMap::new(),
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            is_remote: false,
            connection_id: None,
            service_terminals: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned_slots: Vec::new(),
            pinned_layout: None,
            managed_runs: Default::default(),
        }
    }

    #[gpui::test]
    fn test_add_project_gpui(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_cx| Workspace::new(make_workspace_data()));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.add_project(
                "Test".to_string(),
                "/tmp/test".to_string(),
                true,
                &HooksConfig::default(),
                cx,
            );
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            assert_eq!(ws.data().projects.len(), 1);
            assert_eq!(ws.data().projects[0].name, "Test");
            assert!(ws.data().projects[0].layout.is_some());
            assert_eq!(ws.data().project_order.len(), 1);
            assert_eq!(ws.data().project_order[0], ws.data().projects[0].id);
            assert!(ws.data_version() > 0);
        });
    }

    #[gpui::test]
    fn test_add_bookmark_project_gpui(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_cx| Workspace::new(make_workspace_data()));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.add_project(
                "Bookmark".to_string(),
                "/tmp/bm".to_string(),
                false,
                &HooksConfig::default(),
                cx,
            );
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            assert!(ws.data().projects[0].layout.is_none());
        });
    }

    #[gpui::test]
    fn test_delete_project_gpui(cx: &mut gpui::TestAppContext) {
        let mut data = make_workspace_data();
        data.projects = vec![make_project("p1"), make_project("p2")];
        data.project_order = vec!["p1".to_string(), "p2".to_string()];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.delete_project("p1", &HooksConfig::default(), cx);
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            assert_eq!(ws.data().projects.len(), 1);
            assert_eq!(ws.data().projects[0].id, "p2");
            assert!(!ws.data().project_order.contains(&"p1".to_string()));
        });
    }

    #[gpui::test]
    fn test_move_project_gpui(cx: &mut gpui::TestAppContext) {
        let mut data = make_workspace_data();
        data.projects = vec![make_project("p1"), make_project("p2"), make_project("p3")];
        data.project_order = vec!["p1".to_string(), "p2".to_string(), "p3".to_string()];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.move_project("p3", 0, cx);
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            assert_eq!(ws.data().project_order, vec!["p3", "p1", "p2"]);
        });
    }

    fn make_worktree_project(id: &str, parent_id: &str) -> ProjectData {
        let mut p = make_project(id);
        p.worktree_info = Some(crate::state::WorktreeMetadata {
            parent_project_id: parent_id.to_string(),
            color_override: None,
            main_repo_path: "/tmp/repo".to_string(),
            worktree_path: format!("/tmp/worktrees/{}", id),
            branch_name: String::new(),
        });
        p
    }

    #[gpui::test]
    fn test_delete_worktree_removes_from_parent_worktree_ids(cx: &mut gpui::TestAppContext) {
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string(), "wt2".to_string()];
        let mut data = make_workspace_data();
        data.projects = vec![
            parent,
            make_worktree_project("wt1", "parent"),
            make_worktree_project("wt2", "parent"),
        ];
        data.project_order = vec!["parent".to_string()];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.delete_project("wt1", &HooksConfig::default(), cx);
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            let parent = ws.project("parent").unwrap();
            assert_eq!(parent.worktree_ids, vec!["wt2".to_string()]);
            assert!(!ws.data().project_order.contains(&"wt1".to_string()));
        });
    }

    #[gpui::test]
    fn test_delete_parent_rehomes_orphaned_worktrees(cx: &mut gpui::TestAppContext) {
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string(), "wt2".to_string()];
        let mut data = make_workspace_data();
        data.projects = vec![
            parent,
            make_worktree_project("wt1", "parent"),
            make_worktree_project("wt2", "parent"),
        ];
        data.project_order = vec!["parent".to_string()];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.delete_project("parent", &HooksConfig::default(), cx);
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            // Orphaned worktrees should be added to project_order
            assert!(ws.data().project_order.contains(&"wt1".to_string()));
            assert!(ws.data().project_order.contains(&"wt2".to_string()));
            assert!(!ws.data().project_order.contains(&"parent".to_string()));
        });
    }

    #[gpui::test]
    fn test_reorder_worktree(cx: &mut gpui::TestAppContext) {
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string(), "wt2".to_string(), "wt3".to_string()];
        let mut data = make_workspace_data();
        data.projects = vec![
            parent,
            make_worktree_project("wt1", "parent"),
            make_worktree_project("wt2", "parent"),
            make_worktree_project("wt3", "parent"),
        ];
        data.project_order = vec!["parent".to_string()];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.reorder_worktree("parent", "wt3", 0, cx);
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            let parent = ws.project("parent").unwrap();
            assert_eq!(parent.worktree_ids, vec!["wt3", "wt1", "wt2"]);
        });
    }

    #[gpui::test]
    fn test_add_terminal_gpui(cx: &mut gpui::TestAppContext) {
        let mut data = make_workspace_data();
        data.projects = vec![make_project("p1")];
        data.project_order = vec!["p1".to_string()];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.add_terminal("p1", cx);
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
            match layout {
                LayoutNode::Split { children, .. } => {
                    assert_eq!(children.len(), 2);
                }
                _ => panic!("Expected split after add_terminal"),
            }
        });
    }

    #[test]
    fn test_remove_stale_worktree_skips_closing_project() {
        let mut data = make_workspace_data();
        let wt = make_worktree_project("wt1", "parent");
        data.projects = vec![make_project("parent"), wt];
        data.project_order = vec!["parent".to_string()];
        let mut ws = Workspace::new(data);
        ws.lifecycle.mark_closing("wt1");

        ws.remove_stale_worktree("wt1");

        assert!(
            ws.project("wt1").is_some(),
            "closing project should not be removed"
        );
    }

    #[test]
    fn test_remove_stale_worktree_skips_creating_project() {
        let mut data = make_workspace_data();
        let wt = make_worktree_project("wt1", "parent");
        data.projects = vec![make_project("parent"), wt];
        data.project_order = vec!["parent".to_string()];
        let mut ws = Workspace::new(data);
        ws.lifecycle.mark_creating("wt1");

        ws.remove_stale_worktree("wt1");

        assert!(
            ws.project("wt1").is_some(),
            "creating project should not be removed"
        );
    }

    #[test]
    fn test_remove_stale_worktree_succeeds_when_not_managed() {
        let mut data = make_workspace_data();
        let wt = make_worktree_project("wt1", "parent");
        data.projects = vec![make_project("parent"), wt];
        data.project_order = vec!["parent".to_string()];
        let mut ws = Workspace::new(data);

        ws.remove_stale_worktree("wt1");

        assert!(
            ws.project("wt1").is_none(),
            "unmanaged stale worktree should be removed"
        );
    }
}
