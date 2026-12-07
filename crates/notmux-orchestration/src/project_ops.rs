//! The project list's changes the session server carries out
//! (`notmux_state::registry::ProjectOp`) for `notmux tui`, the CLI and apps
//! on other machines: as the app does them, with the app's hooks, and
//! whether or not the app runs. Hooks run headlessly here (the app shows
//! hook terminals in its service panel; the server has none).

use crate::layouts::LayoutStore;
use notmux_config::settings::WorktreeConfig;
use notmux_layout::LayoutNode;
use notmux_layout::shared::PaneOp;
use notmux_state::WorktreeMetadata;
use notmux_state::registry::{ProjectOp, ProjectRecord, RegistryResponse};
use notmux_terminal::pty_server::host::ServerContext;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// How the server starts and ends terminals for these changes.
pub struct Terminals<'a> {
    /// A shell in this directory; its terminal id.
    pub shell: &'a dyn Fn(&str) -> Result<String, String>,
    /// This command in this directory with this environment; its terminal
    /// id.
    pub command: &'a dyn Fn(&str, &str, &HashMap<String, String>) -> Result<String, String>,
    pub kill: &'a dyn Fn(&str),
}

fn error(code: &str, message: impl Into<String>) -> RegistryResponse {
    RegistryResponse::Error {
        code: code.to_string(),
        message: message.into(),
    }
}

fn done(project: Option<String>) -> RegistryResponse {
    RegistryResponse::Done { project }
}

/// `~` or `~/…` at the start of a path as the home directory (as the app's
/// "Add Project").
fn expand_tilde(path: &str) -> String {
    if (path == "~" || path.starts_with("~/"))
        && let Some(home) = std::env::var_os("HOME")
    {
        return format!("{}{}", PathBuf::from(home).display(), &path[1..]);
    }
    path.to_string()
}

/// Carry out `op` with the app's settings (global hooks, worktree options).
pub fn execute(store: &LayoutStore, context: &ServerContext, op: ProjectOp, terminals: &Terminals<'_>) -> RegistryResponse {
    let settings = notmux_config::settings::load_settings();
    run(store, context, op, &settings.hooks, &settings.worktree, terminals)
}

fn run(
    store: &LayoutStore,
    context: &ServerContext,
    op: ProjectOp,
    global_hooks: &notmux_state::HooksConfig,
    worktree: &WorktreeConfig,
    terminals: &Terminals<'_>,
) -> RegistryResponse {
    if !store.registry_ready() {
        return error("unavailable", "the server has no project list yet");
    }
    match op {
        ProjectOp::Add { path, name } => add(store, context, &path, name, global_hooks, terminals),
        ProjectOp::Delete { project } => match delete(store, context, &project, global_hooks, terminals) {
            Ok(()) => done(None),
            Err(e) => error("project_not_found", e),
        },
        ProjectOp::Rename { project, name } => {
            let name = name.trim();
            if name.is_empty() {
                return error("invalid", "a project needs a name");
            }
            match store.rename_record(context, &project, name) {
                Ok(()) => done(None),
                Err(e) => error("project_not_found", e),
            }
        }
        ProjectOp::CreateWorktree { project, branch } => {
            match create_worktree(store, context, &project, branch.trim(), global_hooks, worktree, terminals) {
                Ok(id) => done(Some(id)),
                Err(e) => error("failed", e),
            }
        }
        ProjectOp::CloseWorktree { project, merge } => {
            match close_worktree(store, context, &project, merge, global_hooks, worktree, terminals) {
                Ok(()) => done(None),
                Err(e) => error("failed", e),
            }
        }
        ProjectOp::RemoveWorktree { project, force } => {
            match remove_worktree(store, context, &project, force, global_hooks, terminals) {
                Ok(()) => done(None),
                Err(e) => error("failed", e),
            }
        }
        ProjectOp::RenameDirectory { project, name } => match rename_directory(store, context, &project, &name) {
            Ok(()) => done(None),
            Err(e) => error("failed", e),
        },
        ProjectOp::CreateFolder { name } => {
            let id = uuid::Uuid::new_v4().to_string();
            let folder = notmux_state::FolderData {
                id: id.clone(),
                name,
                project_ids: Vec::new(),
                collapsed: false,
                folder_color: Default::default(),
            };
            let result = store.change_registry(context, |registry, order| {
                registry.folders.push(folder);
                order.push(id.clone());
                Ok(true)
            });
            match result {
                Ok(()) => done(Some(id)),
                Err(e) => error("failed", e),
            }
        }
        other => match store.change_registry(context, |registry, order| arrange(registry, order, other)) {
            Ok(()) => done(None),
            Err(e) => error("not_found", e),
        },
    }
}

/// The app's folder, color and move actions on the registry and the
/// sidebar order (`notmux_workspace`'s folder and project actions).
fn arrange(registry: &mut notmux_state::registry::Registry, order: &mut Vec<String>, op: ProjectOp) -> Result<bool, String> {
    let folder_index = |registry: &notmux_state::registry::Registry, id: &str| {
        registry
            .folders
            .iter()
            .position(|f| f.id == id)
            .ok_or_else(|| format!("no folder {id}"))
    };
    let has_project = |registry: &notmux_state::registry::Registry, id: &str| {
        if registry.project(id).is_some() {
            Ok(())
        } else {
            Err(format!("no project {id}"))
        }
    };
    // `index` after taking the item from `current` (a later place shifts
    // down by one), as the app moves items.
    let target = |current: usize, index: usize, len: usize| {
        let t = if index > current { index.saturating_sub(1) } else { index };
        t.min(len)
    };
    match op {
        ProjectOp::SetColor { project, color } => {
            let record = registry.project(&project).ok_or_else(|| format!("no project {project}"))?;
            if record.worktree_info.is_some() {
                if let Some(wt) = registry
                    .projects
                    .iter_mut()
                    .find(|p| p.id == project)
                    .and_then(|p| p.worktree_info.as_mut())
                {
                    wt.color_override = Some(color);
                }
            } else {
                let children = record.worktree_ids.clone();
                for p in registry.projects.iter_mut() {
                    if p.id == project {
                        p.folder_color = color;
                    } else if children.contains(&p.id)
                        && p.worktree_info.as_ref().is_some_and(|w| w.color_override.is_none())
                    {
                        p.folder_color = color;
                    }
                }
            }
        }
        ProjectOp::DeleteFolder { folder } => {
            let at = folder_index(registry, &folder)?;
            let removed = registry.folders.remove(at);
            if let Some(pos) = order.iter().position(|id| *id == folder) {
                order.remove(pos);
                for (i, pid) in removed.project_ids.into_iter().enumerate() {
                    order.insert(pos + i, pid);
                }
            }
        }
        ProjectOp::RenameFolder { folder, name } => {
            let at = folder_index(registry, &folder)?;
            registry.folders[at].name = name;
        }
        ProjectOp::SetFolderColor { folder, color } => {
            let at = folder_index(registry, &folder)?;
            registry.folders[at].folder_color = color;
        }
        ProjectOp::MoveToFolder {
            project,
            folder,
            position,
        } => {
            has_project(registry, &project)?;
            let at = folder_index(registry, &folder)?;
            for f in &mut registry.folders {
                f.project_ids.retain(|id| *id != project);
            }
            order.retain(|id| *id != project);
            let ids = &mut registry.folders[at].project_ids;
            let pos = position.unwrap_or(ids.len()).min(ids.len());
            ids.insert(pos, project);
        }
        ProjectOp::MoveOutOfFolder { project, index } => {
            has_project(registry, &project)?;
            for f in &mut registry.folders {
                f.project_ids.retain(|id| *id != project);
            }
            order.retain(|id| *id != project);
            let at = index.min(order.len());
            order.insert(at, project);
        }
        ProjectOp::ReorderInFolder { folder, project, index } => {
            let at = folder_index(registry, &folder)?;
            let ids = &mut registry.folders[at].project_ids;
            let current = ids
                .iter()
                .position(|id| *id == project)
                .ok_or_else(|| format!("{project} is not in folder {folder}"))?;
            let id = ids.remove(current);
            let to = target(current, index, ids.len());
            ids.insert(to, id);
        }
        other => return Err(format!("not an arrangement: {other:?}")),
    }
    Ok(true)
}

/// The app's "Rename Directory…": the project's directory gets `name`
/// (beside it), the project its new path and name.
fn rename_directory(store: &LayoutStore, context: &ServerContext, project_id: &str, name: &str) -> Result<(), String> {
    let name = name.trim();
    crate::path_actions::validate_leaf_name(name)?;
    let record = store.record(project_id).ok_or_else(|| format!("no project {project_id}"))?;
    let old = PathBuf::from(&record.path);
    let parent = old.parent().ok_or("cannot determine parent directory")?;
    let new = parent.join(name);
    if new.exists() {
        return Err(format!("'{name}' already exists"));
    }
    std::fs::rename(&old, &new).map_err(|e| format!("Failed to rename: {e}"))?;
    let new_path = new.to_string_lossy().to_string();
    store.change_registry(context, |registry, _| {
        let p = registry
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or_else(|| format!("no project {project_id}"))?;
        p.path = new_path;
        p.name = name.to_string();
        Ok(true)
    })
}

/// The app's "Add Project" (its `AddProject` action): the directory as a
/// project with one shell, then its on_project_open hook.
fn add(
    store: &LayoutStore,
    context: &ServerContext,
    path: &str,
    name: Option<String>,
    global_hooks: &notmux_state::HooksConfig,
    terminals: &Terminals<'_>,
) -> RegistryResponse {
    let path = expand_tilde(path.trim());
    if !Path::new(&path).is_dir() {
        return error("invalid", format!("{path} is not a directory"));
    }
    let name = name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .or_else(|| Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| path.clone());
    let id = uuid::Uuid::new_v4().to_string();
    #[allow(unused_mut)]
    let mut record = ProjectRecord::new(id.clone(), name.clone(), path.clone());
    #[cfg(windows)]
    {
        record.default_shell = notmux_terminal::shell_config::parse_wsl_unc_path(&path).map(|(distro, _)| {
            notmux_terminal::shell_config::ShellType::Wsl { distro: Some(distro) }
        });
    }
    let shell = match (terminals.shell)(&path) {
        Ok(shell) => shell,
        Err(e) => return error("spawn_failed", e),
    };
    let tree = LayoutNode::new_terminal_with_ids(uuid::Uuid::new_v4().to_string(), shell);
    let hooks = record.hooks.clone();
    store.add_record(context, record, Some(tree));
    notmux_hooks::fire_on_project_open_in(&hooks, &id, &name, &path, None, None, global_hooks, None, None);
    done(Some(id))
}

/// The app's "Delete Project": the project leaves NotMux, its terminals
/// end, then its on_project_close hook runs. The files stay.
fn delete(
    store: &LayoutStore,
    context: &ServerContext,
    project_id: &str,
    global_hooks: &notmux_state::HooksConfig,
    terminals: &Terminals<'_>,
) -> Result<(), String> {
    let folder = store.folder_of(project_id);
    let (record, ended) = store
        .delete_record(context, project_id)
        .ok_or_else(|| format!("no project {project_id}"))?;
    for terminal in &ended {
        (terminals.kill)(terminal);
    }
    notmux_hooks::fire_on_project_close_in(
        &record.hooks,
        &record.id,
        &record.name,
        &record.path,
        folder.as_ref().map(|f| f.0.as_str()),
        folder.as_ref().map(|f| f.1.as_str()),
        global_hooks,
        None,
    );
    Ok(())
}

/// Start a shell for every terminal pane of `tree` that has none (a copied
/// structure); `false` when one did not start (the started ones end).
fn start_shells(tree: &mut LayoutNode, cwd: &str, terminals: &Terminals<'_>) -> bool {
    let mut started: Vec<String> = Vec::new();
    while let Some(path) = tree.find_uninitialized_terminal_path() {
        let shell = match (terminals.shell)(cwd) {
            Ok(shell) => shell,
            Err(e) => {
                log::warn!("registry: no shell for a new worktree pane: {e}");
                for terminal in &started {
                    (terminals.kill)(terminal);
                }
                return false;
            }
        };
        if let Some(LayoutNode::Terminal { terminal_id, .. }) = tree.get_at_path_mut(&path) {
            *terminal_id = Some(shell.clone());
        }
        started.push(shell);
    }
    true
}

/// The app's "Create Worktree…": a git worktree of the main project on
/// `branch` (created when the repository has none) at the worktree
/// settings' place, as a project under the main project with a copy of its
/// panes; then its on_worktree_create hook.
fn create_worktree(
    store: &LayoutStore,
    context: &ServerContext,
    project_id: &str,
    branch: &str,
    global_hooks: &notmux_state::HooksConfig,
    settings: &WorktreeConfig,
    terminals: &Terminals<'_>,
) -> Result<String, String> {
    notmux_git::validate_git_ref(branch)?;
    let main_id = store.main_project_of(project_id);
    let main = store.record(&main_id).ok_or_else(|| format!("no project {project_id}"))?;
    let main_path = Path::new(&main.path);
    if !notmux_git::is_git_repo(main_path) {
        return Err(format!("{} is not in a git repository", main.name));
    }
    let (git_root, subdir) = notmux_git::resolve_git_root_and_subdir(main_path);
    let (worktree_path, project_path) =
        notmux_git::compute_target_paths(&git_root, &subdir, &settings.path_template, branch);
    let create_branch = !notmux_git::list_branches(main_path).iter().any(|b| b == branch);
    notmux_git::create_worktree(&git_root, branch, Path::new(&worktree_path), create_branch)?;

    let id = uuid::Uuid::new_v4().to_string();
    let mut record = ProjectRecord::new(id.clone(), branch.to_string(), project_path.clone());
    record.worktree_info = Some(WorktreeMetadata {
        parent_project_id: main_id,
        color_override: None,
        main_repo_path: String::new(),
        worktree_path: String::new(),
        branch_name: String::new(),
    });
    record.folder_color = main.folder_color;
    record.hooks = main.hooks.clone();
    let mut tree = store.tree(&main.id).map(|t| t.clone_structure());
    if let Some(t) = tree.as_mut()
        && !start_shells(t, &project_path, terminals)
    {
        tree = None;
    }
    let folder = store.folder_of(&main.id);
    let hooks = record.hooks.clone();
    store.add_record(context, record, tree);
    notmux_hooks::fire_on_worktree_create_in(
        &hooks,
        &id,
        branch,
        &project_path,
        branch,
        folder.as_ref().map(|f| f.0.as_str()),
        folder.as_ref().map(|f| f.1.as_str()),
        global_hooks,
        None,
        None,
    );
    Ok(id)
}

/// Put terminals running hook commands (a hook's `terminal:` actions) into
/// the project as panes.
fn open_hook_terminals(
    store: &LayoutStore,
    context: &ServerContext,
    project_id: &str,
    cwd: &str,
    actions: Vec<(String, HashMap<String, String>)>,
    terminals: &Terminals<'_>,
) {
    for (command, env) in actions {
        match (terminals.command)(cwd, &command, &env) {
            Ok(terminal) => {
                let adopt = PaneOp::Adopt {
                    project: Some(project_id.to_string()),
                    terminal: terminal.clone(),
                    name: None,
                    path: None,
                };
                if let Err(e) = store.op(context, adopt, |_| Err("no shell here".into()), |_| {}) {
                    log::warn!("registry: hook terminal not placed: {}", e.message);
                    (terminals.kill)(&terminal);
                }
            }
            Err(e) => log::warn!("registry: hook terminal did not start: {e}"),
        }
    }
}

/// The app's "Close Worktree" (`merge`: "Merge & Close") as its close
/// dialog runs it, with the worktree settings' options: with merge, stash
/// (if dirty), fetch, pre_merge, rebase onto the default branch, merge,
/// post_merge, push and branch deletion; then before_remove, the removal
/// of the worktree and its project, and worktree_removed.
fn close_worktree(
    store: &LayoutStore,
    context: &ServerContext,
    project_id: &str,
    merge: bool,
    global_hooks: &notmux_state::HooksConfig,
    settings: &WorktreeConfig,
    terminals: &Terminals<'_>,
) -> Result<(), String> {
    let record = store.record(project_id).ok_or_else(|| format!("no project {project_id}"))?;
    let parent = record
        .worktree_info
        .as_ref()
        .map(|w| w.parent_project_id.clone())
        .ok_or_else(|| format!("{} is not a worktree", record.name))?;
    let main_repo_path = store.record(&parent).map(|p| p.path).unwrap_or_default();
    let path = PathBuf::from(&record.path);
    let branch = notmux_git::get_current_branch(&path);
    let default_branch = notmux_git::get_default_branch(Path::new(&main_repo_path));
    let is_dirty = notmux_git::has_uncommitted_changes(&path);
    let stash = settings.default_stash;
    if merge && ((is_dirty && !stash) || branch.is_none() || default_branch.is_none()) {
        return Err(if is_dirty && !stash {
            "the worktree has uncommitted changes and stashing is off".to_string()
        } else {
            "no branch or default branch to merge".to_string()
        });
    }
    let branch = branch.unwrap_or_default();
    let default_branch = default_branch.unwrap_or_default();
    let folder = store.folder_of(project_id);
    let folder_id = folder.as_ref().map(|f| f.0.as_str());
    let folder_name = folder.as_ref().map(|f| f.1.as_str());
    let hooks = &record.hooks;
    let (id, name, project_path) = (record.id.as_str(), record.name.as_str(), record.path.as_str());

    let mut did_stash = false;
    let pop_stash = |did_stash: bool| {
        if did_stash {
            let _ = notmux_git::stash_pop(&path);
        }
    };
    if merge {
        if stash && is_dirty {
            notmux_git::stash_changes(&path).map_err(|e| format!("Stash failed: {e}"))?;
            did_stash = true;
        }
        if settings.default_fetch
            && let Err(e) = notmux_git::fetch_all(&path)
        {
            pop_stash(did_stash);
            return Err(format!("Fetch failed: {e}"));
        }
        if let Err(e) = notmux_hooks::fire_pre_merge(
            hooks,
            global_hooks,
            id,
            name,
            project_path,
            &branch,
            &default_branch,
            &main_repo_path,
            folder_id,
            folder_name,
            None,
            None,
        ) {
            pop_stash(did_stash);
            return Err(format!("pre_merge hook failed: {e}"));
        }
        if let Err(e) = notmux_git::rebase_onto(&path, &default_branch) {
            let (actions, _) = notmux_hooks::fire_on_rebase_conflict(
                hooks,
                global_hooks,
                id,
                name,
                project_path,
                &branch,
                &default_branch,
                &main_repo_path,
                &e,
                folder_id,
                folder_name,
                None,
                None,
            );
            open_hook_terminals(store, context, id, project_path, actions, terminals);
            pop_stash(did_stash);
            return Err(format!("Rebase failed: {e}"));
        }
        if let Err(e) = notmux_git::merge_branch(Path::new(&main_repo_path), &branch, true) {
            pop_stash(did_stash);
            return Err(format!("Merge failed: {e}"));
        }
        let _ = notmux_hooks::fire_post_merge(
            hooks,
            global_hooks,
            id,
            name,
            project_path,
            &branch,
            &default_branch,
            &main_repo_path,
            folder_id,
            folder_name,
            None,
            None,
        );
        if settings.default_push
            && let Err(e) = notmux_git::push_branch(Path::new(&main_repo_path), &default_branch)
        {
            log::warn!("Push failed (continuing): {e}");
        }
        if settings.default_delete_branch {
            if let Err(e) = notmux_git::delete_local_branch(Path::new(&main_repo_path), &branch) {
                log::warn!("Delete local branch failed (continuing): {e}");
            }
            if let Err(e) = notmux_git::delete_remote_branch(Path::new(&main_repo_path), &branch) {
                log::warn!("Delete remote branch failed (continuing): {e}");
            }
        }
    }

    let force = is_dirty && !did_stash;
    // Without a hook runner the before_remove hook runs headlessly first
    // (as in the app without one).
    notmux_hooks::fire_before_worktree_remove(
        hooks,
        global_hooks,
        id,
        name,
        project_path,
        &branch,
        &main_repo_path,
        folder_id,
        folder_name,
        None,
        None,
    )
    .map_err(|e| format!("before_worktree_remove hook failed: {e}"))?;
    if force {
        // Its terminal actions would end with the project right below.
        let _ = notmux_hooks::fire_on_dirty_worktree_close(
            hooks,
            global_hooks,
            id,
            name,
            project_path,
            &branch,
            folder_id,
            folder_name,
            None,
            None,
        );
    }

    remove_worktree(store, context, project_id, force, global_hooks, terminals)?;
    let _ = notmux_hooks::fire_worktree_removed(
        hooks,
        global_hooks,
        id,
        name,
        project_path,
        &branch,
        &main_repo_path,
        folder_id,
        folder_name,
        None,
        None,
    );
    Ok(())
}

/// The app's `remove_worktree_project`: on_worktree_close while the
/// directory exists, `git worktree remove` (`force`: also with uncommitted
/// changes; else git refuses and nothing is removed), then the project.
fn remove_worktree(
    store: &LayoutStore,
    context: &ServerContext,
    project_id: &str,
    force: bool,
    global_hooks: &notmux_state::HooksConfig,
    terminals: &Terminals<'_>,
) -> Result<(), String> {
    let record = store.record(project_id).ok_or_else(|| format!("no project {project_id}"))?;
    if record.worktree_info.is_none() {
        return Err(format!("{} is not a worktree", record.name));
    }
    let folder = store.folder_of(project_id);
    let path = PathBuf::from(&record.path);
    let worktree_root = notmux_git::get_repo_root(&path).unwrap_or_else(|| path.clone());
    let branch = notmux_git::get_current_branch(&worktree_root).unwrap_or_default();
    notmux_hooks::fire_on_worktree_close_in(
        &record.hooks,
        &record.id,
        &record.name,
        &record.path,
        &branch,
        folder.as_ref().map(|f| f.0.as_str()),
        folder.as_ref().map(|f| f.1.as_str()),
        global_hooks,
        None,
    );
    notmux_git::remove_worktree(&worktree_root, force).map_err(|e| format!("Failed to remove worktree: {e}"))?;
    delete(store, context, project_id, global_hooks, terminals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn add_and_delete_need_no_app() -> Result<(), String> {
        let context = ServerContext::detached();
        let store = LayoutStore::open(None);
        let empty: notmux_state::WorkspaceData = serde_json::from_str(r#"{"projects": [], "project_order": []}"#)
            .map_err(|e| e.to_string())?;
        store.import_workspace(&context, &empty);
        let killed = RefCell::new(Vec::new());
        let shell = |_: &str| Ok("t-new".to_string());
        let command = |_: &str, _: &str, _: &HashMap<String, String>| Err("unused".to_string());
        let kill = |t: &str| killed.borrow_mut().push(t.to_string());
        let terminals = Terminals {
            shell: &shell,
            command: &command,
            kill: &kill,
        };
        let dir = std::env::temp_dir().to_string_lossy().to_string();
        // No hooks: the user's settings stay out of the test.
        let hooks = notmux_state::HooksConfig::default();
        let worktree = WorktreeConfig::default();
        let run = |op| run(&store, &context, op, &hooks, &worktree, &terminals);
        let RegistryResponse::Done { project: Some(id) } = run(ProjectOp::Add {
            path: dir,
            name: Some("tmp".into()),
        }) else {
            return Err("add answered no project".into());
        };
        assert_eq!(store.record(&id).map(|r| r.name), Some("tmp".to_string()));
        assert_eq!(store.tree(&id).map(|t| t.collect_terminal_ids()), Some(vec!["t-new".to_string()]));
        assert!(matches!(
            run(ProjectOp::Delete { project: id.clone() }),
            RegistryResponse::Done { project: None }
        ));
        assert!(store.record(&id).is_none());
        assert_eq!(*killed.borrow(), vec!["t-new".to_string()]);
        assert!(matches!(run(ProjectOp::Delete { project: id }), RegistryResponse::Error { .. }));
        Ok(())
    }

    #[test]
    fn folders_colors_and_moves_follow_the_app() -> Result<(), String> {
        use notmux_core::theme::FolderColor;
        let context = ServerContext::detached();
        let store = LayoutStore::open(None);
        let data: notmux_state::WorkspaceData = serde_json::from_str(
            r#"{"projects": [
                {"id": "a", "name": "a", "path": "/a", "worktree_ids": ["w"]},
                {"id": "w", "name": "w", "path": "/w", "worktree_info": {"parent_project_id": "a"}},
                {"id": "b", "name": "b", "path": "/b"},
                {"id": "c", "name": "c", "path": "/c"}
            ], "project_order": ["a", "b", "c"]}"#,
        )
        .map_err(|e| e.to_string())?;
        store.import_workspace(&context, &data);
        let unused_shell = |_: &str| Err("unused".to_string());
        let unused_command = |_: &str, _: &str, _: &HashMap<String, String>| Err("unused".to_string());
        let no_kill = |_: &str| {};
        let terminals = Terminals {
            shell: &unused_shell,
            command: &unused_command,
            kill: &no_kill,
        };
        let hooks = notmux_state::HooksConfig::default();
        let worktree = WorktreeConfig::default();
        let run = |op| run(&store, &context, op, &hooks, &worktree, &terminals);
        let RegistryResponse::Done { project: Some(folder) } = run(ProjectOp::CreateFolder { name: "F".into() }) else {
            return Err("no folder".into());
        };
        let order = || store.list_order();
        assert_eq!(order(), vec!["a", "b", "c", folder.as_str()]);
        for project in ["b", "c"] {
            run(ProjectOp::MoveToFolder {
                project: project.into(),
                folder: folder.clone(),
                position: None,
            });
        }
        assert_eq!(order(), vec!["a", folder.as_str()]);
        run(ProjectOp::ReorderInFolder {
            folder: folder.clone(),
            project: "c".into(),
            index: 0,
        });
        let members = |store: &LayoutStore| store.registry().folders.first().map(|f| f.project_ids.clone());
        assert_eq!(members(&store), Some(vec!["c".to_string(), "b".to_string()]));
        // A main project's color reaches its worktree without its own.
        run(ProjectOp::SetColor {
            project: "a".into(),
            color: FolderColor::Red,
        });
        assert_eq!(store.record("w").map(|w| w.folder_color), Some(FolderColor::Red));
        // A deleted folder's projects take its place.
        run(ProjectOp::DeleteFolder { folder: folder.clone() });
        assert_eq!(order(), vec!["a", "c", "b"]);
        assert!(matches!(
            run(ProjectOp::RenameFolder { folder, name: "x".into() }),
            RegistryResponse::Error { .. }
        ));
        Ok(())
    }
}
