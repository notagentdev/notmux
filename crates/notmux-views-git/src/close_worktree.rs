//! The app's "Close Worktree" as one flow, shared by the close dialog and
//! the `CloseWorktree` action (the TUI's menu, over the session server):
//! with merge, stash (if dirty), fetch, the pre_merge hook, rebase onto the
//! default branch, merge, post_merge, push and branch deletion; then the
//! worktree's before_remove hook and its removal.

use gpui::*;
use notmux_git as git;
use notmux_workspace::hooks;
use notmux_workspace::settings::{HooksConfig, WorktreeConfig};
use notmux_workspace::state::{PendingWorktreeClose, Workspace};
use std::path::PathBuf;

/// What a close does besides removing the worktree.
#[derive(Clone, Copy, Debug)]
pub struct CloseWorktreeOptions {
    pub merge: bool,
    pub stash: bool,
    pub fetch: bool,
    pub push: bool,
    pub delete_branch: bool,
}

impl CloseWorktreeOptions {
    /// The worktree settings' defaults, merging or not.
    pub fn from_settings(config: &WorktreeConfig, merge: bool) -> Self {
        Self {
            merge,
            stash: config.default_stash,
            fetch: config.default_fetch,
            push: config.default_push,
            delete_branch: config.default_delete_branch,
        }
    }
}

/// The step a close is at (the dialog shows it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CloseStep {
    Stashing,
    Fetching,
    Rebasing,
    Merging,
    Pushing,
    DeletingBranch,
    Removing,
}

/// How a close ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CloseOutcome {
    /// The worktree is removed.
    Removed,
    /// The before_remove hook runs in a terminal; the worktree is removed
    /// when it exits.
    AfterHook,
}

/// The worktree as a close sees it, read once before it starts.
#[derive(Clone, Debug)]
pub struct WorktreeCloseInfo {
    pub project_id: String,
    pub project_name: String,
    pub project_path: String,
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    pub main_repo_path: Option<String>,
    pub is_dirty: bool,
    pub unpushed_count: usize,
}

impl WorktreeCloseInfo {
    pub fn read(ws: &Workspace, project_id: &str) -> Self {
        let project = ws.project(project_id);
        let project_name = project.map(|p| p.name.clone()).unwrap_or_default();
        let project_path = project.map(|p| p.path.clone()).unwrap_or_default();
        let main_repo_path = ws.worktree_parent_path(project_id);
        let path = PathBuf::from(&project_path);
        let default_branch = main_repo_path
            .as_ref()
            .and_then(|p| git::get_default_branch(&PathBuf::from(p)));
        Self {
            project_id: project_id.to_string(),
            project_name,
            project_path,
            branch: git::get_current_branch(&path),
            default_branch,
            main_repo_path,
            is_dirty: git::has_uncommitted_changes(&path),
            unpushed_count: git::count_unpushed_commits(&path),
        }
    }

    /// Whether the branch can be merged: clean (or stashed first), on a
    /// branch, with a default branch to merge into.
    pub fn can_merge(&self, stash: bool) -> bool {
        (!self.is_dirty || stash) && self.branch.is_some() && self.default_branch.is_some()
    }
}

/// Close the worktree. `progress` hears each step. A merge that cannot be
/// done (see [`WorktreeCloseInfo::can_merge`]) is refused before anything
/// changes.
pub async fn close_worktree(
    workspace: Entity<Workspace>,
    info: WorktreeCloseInfo,
    options: CloseWorktreeOptions,
    global_hooks: HooksConfig,
    progress: impl Fn(CloseStep, &mut AsyncApp),
    cx: &mut AsyncApp,
) -> Result<CloseOutcome, String> {
    if options.merge && !info.can_merge(options.stash) {
        return Err(if info.is_dirty && !options.stash {
            "the worktree has uncommitted changes and stashing is off".to_string()
        } else {
            "no branch or default branch to merge".to_string()
        });
    }
    let WorktreeCloseInfo {
        project_id,
        project_name,
        project_path,
        branch,
        default_branch,
        main_repo_path,
        is_dirty,
        ..
    } = info;
    let branch = branch.unwrap_or_default();
    let default_branch = default_branch.unwrap_or_default();
    let main_repo_path = main_repo_path.unwrap_or_default();
    let stash_enabled = options.stash && is_dirty;

    let (project_hooks, folder_id, folder_name, monitor, runner) = cx.update(|cx| {
        let ws = workspace.read(cx);
        let project_hooks = ws.project(&project_id).map(|p| p.hooks.clone()).unwrap_or_default();
        let folder = ws.folder_for_project_or_parent(&project_id);
        (
            project_hooks,
            folder.map(|f| f.id.clone()),
            folder.map(|f| f.name.clone()),
            hooks::try_monitor(cx),
            hooks::try_runner(cx),
        )
    });

    let mut did_stash = false;
    // Undo the stash when the merge stops halfway.
    let pop_stash = |did_stash: bool| {
        let pop_path = PathBuf::from(&project_path);
        async move {
            if did_stash {
                let _ = smol::unblock(move || git::stash_pop(&pop_path)).await;
            }
        }
    };

    if options.merge {
        if stash_enabled {
            progress(CloseStep::Stashing, cx);
            let stash_path = PathBuf::from(&project_path);
            smol::unblock(move || git::stash_changes(&stash_path))
                .await
                .map_err(|e| format!("Stash failed: {e}"))?;
            did_stash = true;
        }

        if options.fetch {
            progress(CloseStep::Fetching, cx);
            let fetch_path = PathBuf::from(&project_path);
            if let Err(e) = smol::unblock(move || git::fetch_all(&fetch_path)).await {
                pop_stash(did_stash).await;
                return Err(format!("Fetch failed: {e}"));
            }
        }

        // pre_merge hook (sync): runs headlessly, it blocks the flow.
        let pre_merge_result = smol::unblock({
            let project_hooks = project_hooks.clone();
            let global_hooks = global_hooks.clone();
            let project_id = project_id.clone();
            let project_name = project_name.clone();
            let project_path = project_path.clone();
            let branch = branch.clone();
            let default_branch = default_branch.clone();
            let main_repo_path = main_repo_path.clone();
            let folder_id = folder_id.clone();
            let folder_name = folder_name.clone();
            let monitor = monitor.clone();
            move || {
                hooks::fire_pre_merge(
                    &project_hooks,
                    &global_hooks,
                    &project_id,
                    &project_name,
                    &project_path,
                    &branch,
                    &default_branch,
                    &main_repo_path,
                    folder_id.as_deref(),
                    folder_name.as_deref(),
                    monitor.as_ref(),
                    None,
                )
            }
        })
        .await;
        if let Err(e) = pre_merge_result {
            pop_stash(did_stash).await;
            return Err(format!("pre_merge hook failed: {e}"));
        }

        progress(CloseStep::Rebasing, cx);
        let worktree_path = PathBuf::from(&project_path);
        let rebase_target = default_branch.clone();
        if let Err(e) = smol::unblock(move || git::rebase_onto(&worktree_path, &rebase_target)).await {
            let (terminal_actions, hook_results) = hooks::fire_on_rebase_conflict(
                &project_hooks,
                &global_hooks,
                &project_id,
                &project_name,
                &project_path,
                &branch,
                &default_branch,
                &main_repo_path,
                &e,
                folder_id.as_deref(),
                folder_name.as_deref(),
                monitor.as_ref(),
                runner.as_ref(),
            );
            cx.update(|cx| {
                workspace.update(cx, |ws, cx| {
                    for (cmd, env) in terminal_actions {
                        ws.add_terminal_with_command(&project_id, &cmd, &env, cx);
                    }
                    ws.register_hook_results(hook_results, cx);
                })
            });
            pop_stash(did_stash).await;
            return Err(format!("Rebase failed: {e}"));
        }

        // Merge (with a merge commit) in the main repo.
        progress(CloseStep::Merging, cx);
        let main_path = PathBuf::from(&main_repo_path);
        let merge_branch = branch.clone();
        if let Err(e) = smol::unblock(move || git::merge_branch(&main_path, &merge_branch, true)).await {
            pop_stash(did_stash).await;
            return Err(format!("Merge failed: {e}"));
        }

        // post_merge hook (async).
        let _ = hooks::fire_post_merge(
            &project_hooks,
            &global_hooks,
            &project_id,
            &project_name,
            &project_path,
            &branch,
            &default_branch,
            &main_repo_path,
            folder_id.as_deref(),
            folder_name.as_deref(),
            monitor.as_ref(),
            runner.as_ref(),
        );

        if options.push {
            progress(CloseStep::Pushing, cx);
            let push_path = PathBuf::from(&main_repo_path);
            let push_branch = default_branch.clone();
            if let Err(e) = smol::unblock(move || git::push_branch(&push_path, &push_branch)).await {
                log::warn!("Push failed (continuing): {}", e);
            }
        }

        if options.delete_branch {
            progress(CloseStep::DeletingBranch, cx);
            let del_local_path = PathBuf::from(&main_repo_path);
            let del_local_branch = branch.clone();
            if let Err(e) =
                smol::unblock(move || git::delete_local_branch(&del_local_path, &del_local_branch)).await
            {
                log::warn!("Delete local branch failed (continuing): {}", e);
            }
            let del_remote_path = PathBuf::from(&main_repo_path);
            let del_remote_branch = branch.clone();
            if let Err(e) =
                smol::unblock(move || git::delete_remote_branch(&del_remote_path, &del_remote_branch)).await
            {
                log::warn!("Delete remote branch failed (continuing): {}", e);
            }
        }
    }

    let force_remove = is_dirty && !did_stash;

    // before_worktree_remove hook: with a runner it runs as a visible
    // terminal and the removal waits for it to exit; else it runs headlessly
    // first.
    let has_before_remove_hook =
        project_hooks.worktree.before_remove.is_some() || global_hooks.worktree.before_remove.is_some();

    if has_before_remove_hook && runner.is_some() {
        let started = cx.update(|cx| {
            let hook_results = hooks::fire_before_worktree_remove_async(
                &project_hooks,
                &global_hooks,
                &project_id,
                &project_name,
                &project_path,
                &branch,
                &main_repo_path,
                folder_id.as_deref(),
                folder_name.as_deref(),
                monitor.as_ref(),
                runner.as_ref(),
            );
            let Some(hook_terminal_id) = hook_results.first().map(|r| r.terminal_id.clone()) else {
                return false;
            };
            workspace.update(cx, |ws, cx| {
                ws.register_hook_results(hook_results, cx);
                // The PTY exit handler completes the close.
                ws.register_pending_worktree_close(PendingWorktreeClose {
                    project_id: project_id.clone(),
                    hook_terminal_id,
                    branch: branch.clone(),
                    main_repo_path: main_repo_path.clone(),
                });
            });
            true
        });
        return if started {
            Ok(CloseOutcome::AfterHook)
        } else {
            Err("before_worktree_remove hook failed to start".to_string())
        };
    }

    if has_before_remove_hook {
        let before_remove_result = smol::unblock({
            let project_hooks = project_hooks.clone();
            let global_hooks = global_hooks.clone();
            let project_id = project_id.clone();
            let project_name = project_name.clone();
            let project_path = project_path.clone();
            let branch = branch.clone();
            let main_repo_path = main_repo_path.clone();
            let folder_id = folder_id.clone();
            let folder_name = folder_name.clone();
            let monitor = monitor.clone();
            move || {
                hooks::fire_before_worktree_remove(
                    &project_hooks,
                    &global_hooks,
                    &project_id,
                    &project_name,
                    &project_path,
                    &branch,
                    &main_repo_path,
                    folder_id.as_deref(),
                    folder_name.as_deref(),
                    monitor.as_ref(),
                    None,
                )
            }
        })
        .await;
        if let Err(e) = before_remove_result {
            return Err(format!("before_worktree_remove hook failed: {e}"));
        }
    }

    // A dirty worktree closed without stashing.
    if force_remove {
        let (terminal_actions, hook_results) = hooks::fire_on_dirty_worktree_close(
            &project_hooks,
            &global_hooks,
            &project_id,
            &project_name,
            &project_path,
            &branch,
            folder_id.as_deref(),
            folder_name.as_deref(),
            monitor.as_ref(),
            runner.as_ref(),
        );
        cx.update(|cx| {
            workspace.update(cx, |ws, cx| {
                for (cmd, env) in terminal_actions {
                    ws.add_terminal_with_command(&project_id, &cmd, &env, cx);
                }
                ws.register_hook_results(hook_results, cx);
            })
        });
    }

    progress(CloseStep::Removing, cx);
    cx.update(|cx| {
        workspace
            .update(cx, |ws, cx| ws.remove_worktree_project(&project_id, force_remove, &global_hooks, cx))
            .map_err(|e| format!("Failed to remove worktree: {e}"))?;
        let _ = hooks::fire_worktree_removed(
            &project_hooks,
            &global_hooks,
            &project_id,
            &project_name,
            &project_path,
            &branch,
            &main_repo_path,
            folder_id.as_deref(),
            folder_name.as_deref(),
            monitor.as_ref(),
            runner.as_ref(),
        );
        Ok(CloseOutcome::Removed)
    })
}
