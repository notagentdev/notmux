//! GitProvider trait and implementations for local and remote git operations.

use std::path::Path;
use notmux_git::{
    CommitLogEntry, DiffMode, DiffResult, FileDiffSummary, FileStatusRefresh, StashEntry,
    WorkingTreeStatus,
};

/// Provides git data from either local git commands or a remote server.
pub trait GitProvider: Send + Sync + 'static {
    fn is_git_repo(&self) -> bool;
    fn get_diff(&self, mode: DiffMode, ignore_whitespace: bool) -> Result<DiffResult, String>;
    fn get_diff_for_file(
        &self,
        mode: DiffMode,
        ignore_whitespace: bool,
        file_path: &str,
    ) -> Result<DiffResult, String> {
        let mut result = self.get_diff(mode, ignore_whitespace)?;
        result.files.retain(|file| file.display_name() == file_path);
        Ok(result)
    }
    fn get_file_contents(
        &self,
        file_path: &str,
        mode: DiffMode,
    ) -> (Option<String>, Option<String>);
    fn get_diff_file_summary(&self) -> Vec<FileDiffSummary>;
    /// One page of the commit log (`skip`/`count`), newest first. Pages are
    /// appended by callers — a page fetch must never refetch the prefix.
    fn get_commit_log(
        &self,
        skip: usize,
        count: usize,
        branch: Option<&str>,
    ) -> Vec<CommitLogEntry>;
    fn list_branches(&self) -> Vec<String>;

    /// Local filesystem root of this repo, if the provider is local.
    /// Remote providers return `None` — callers should fall back to a full
    /// refresh when no local root is available.
    fn local_repo_root(&self) -> Option<&Path> {
        None
    }

    /// Per-file status refresh. Default implementation returns an empty
    /// vec (forces callers to treat as "no info" and fall back to full
    /// refresh). Local provider overrides with `git status -- <paths>`.
    fn get_file_statuses(&self, _rel_paths: &[String]) -> Vec<FileStatusRefresh> {
        Vec::new()
    }

    // ── Commit-tab operations ─────────────────────────────────────

    /// Get full working tree status (files + branch + ahead/behind).
    fn get_working_tree_status(&self) -> WorkingTreeStatus;
    /// Stage a single file.
    fn stage_file(&self, file_path: &str) -> Result<(), String>;
    /// Unstage a single file.
    fn unstage_file(&self, file_path: &str) -> Result<(), String>;
    /// Stage a single hunk (working-tree hunk → index). `hunk_index` matches
    /// the order of the file's parsed diff hunks. Default: unsupported.
    fn stage_hunk(&self, _file_path: &str, _hunk_index: usize) -> Result<(), String> {
        Err("hunk staging not supported here".to_string())
    }
    /// Unstage a single hunk (index hunk → working tree). Default: unsupported.
    fn unstage_hunk(&self, _file_path: &str, _hunk_index: usize) -> Result<(), String> {
        Err("hunk staging not supported here".to_string())
    }
    /// Stage all changes.
    fn stage_all(&self) -> Result<(), String>;
    /// Unstage all changes.
    fn unstage_all(&self) -> Result<(), String>;
    /// Discard changes in a file (tracked: restore, untracked: delete).
    fn discard_file(&self, file_path: &str, is_untracked: bool) -> Result<(), String>;
    /// Create a commit with the given message.
    fn commit(&self, message: &str, amend: bool, signoff: bool) -> Result<(), String>;
    /// Undo the last commit, keep changes staged.
    fn uncommit(&self) -> Result<(), String>;
    /// Fetch from upstream.
    fn fetch(&self) -> Result<(), String>;
    /// Pull from upstream.
    fn pull(&self) -> Result<(), String>;
    /// Push current branch to upstream.
    fn push(&self) -> Result<(), String>;

    // ── Stash + bulk-discard operations ───────────────────────────

    /// Stash all changes including untracked files.
    fn stash_all(&self) -> Result<(), String>;
    /// Pop the most recent stash entry.
    fn stash_pop(&self) -> Result<(), String>;
    /// List all stash entries (most-recent first).
    fn stash_list(&self) -> Result<Vec<StashEntry>, String>;
    /// Apply a specific stash entry without dropping it.
    fn stash_apply(&self, index: usize) -> Result<(), String>;
    /// Drop a specific stash entry.
    fn stash_drop(&self, index: usize) -> Result<(), String>;
    /// Show the patch text of a specific stash entry.
    fn stash_show_patch(&self, index: usize) -> Result<String, String>;
    /// Discard all changes to tracked files (untracked files are kept).
    fn discard_all_tracked(&self) -> Result<(), String>;
}

/// Local git provider — wraps existing git functions.
pub struct LocalGitProvider {
    path: String,
}

impl LocalGitProvider {
    pub fn new(path: String) -> Self {
        Self { path }
    }
}

impl GitProvider for LocalGitProvider {
    fn is_git_repo(&self) -> bool {
        notmux_git::is_git_repo(std::path::Path::new(&self.path))
    }

    fn get_diff(&self, mode: DiffMode, ignore_whitespace: bool) -> Result<DiffResult, String> {
        notmux_git::get_diff_with_options(std::path::Path::new(&self.path), mode, ignore_whitespace)
    }

    fn get_diff_for_file(
        &self,
        mode: DiffMode,
        ignore_whitespace: bool,
        file_path: &str,
    ) -> Result<DiffResult, String> {
        notmux_git::get_diff_for_file_with_options(
            std::path::Path::new(&self.path),
            mode,
            ignore_whitespace,
            file_path,
        )
    }

    fn get_file_contents(
        &self,
        file_path: &str,
        mode: DiffMode,
    ) -> (Option<String>, Option<String>) {
        notmux_git::get_file_contents_for_diff(std::path::Path::new(&self.path), file_path, mode)
    }

    fn get_diff_file_summary(&self) -> Vec<FileDiffSummary> {
        notmux_git::get_diff_file_summary(std::path::Path::new(&self.path))
    }

    fn get_commit_log(
        &self,
        skip: usize,
        count: usize,
        branch: Option<&str>,
    ) -> Vec<CommitLogEntry> {
        notmux_git::get_commit_log(std::path::Path::new(&self.path), skip, count, branch)
    }

    fn list_branches(&self) -> Vec<String> {
        notmux_git::list_branches(std::path::Path::new(&self.path))
    }

    fn get_working_tree_status(&self) -> WorkingTreeStatus {
        notmux_git::get_working_tree_status(std::path::Path::new(&self.path))
    }

    fn local_repo_root(&self) -> Option<&Path> {
        Some(Path::new(&self.path))
    }

    fn get_file_statuses(&self, rel_paths: &[String]) -> Vec<FileStatusRefresh> {
        notmux_git::get_file_statuses(std::path::Path::new(&self.path), rel_paths)
    }

    fn stage_file(&self, file_path: &str) -> Result<(), String> {
        notmux_git::stage_file(std::path::Path::new(&self.path), file_path)
    }

    fn unstage_file(&self, file_path: &str) -> Result<(), String> {
        notmux_git::unstage_file(std::path::Path::new(&self.path), file_path)
    }

    fn stage_hunk(&self, file_path: &str, hunk_index: usize) -> Result<(), String> {
        notmux_git::apply_hunk(std::path::Path::new(&self.path), file_path, hunk_index, false)
    }

    fn unstage_hunk(&self, file_path: &str, hunk_index: usize) -> Result<(), String> {
        notmux_git::apply_hunk(std::path::Path::new(&self.path), file_path, hunk_index, true)
    }

    fn stage_all(&self) -> Result<(), String> {
        notmux_git::stage_all(std::path::Path::new(&self.path))
    }

    fn unstage_all(&self) -> Result<(), String> {
        notmux_git::unstage_all(std::path::Path::new(&self.path))
    }

    fn discard_file(&self, file_path: &str, is_untracked: bool) -> Result<(), String> {
        notmux_git::discard_file(std::path::Path::new(&self.path), file_path, is_untracked)
    }

    fn commit(&self, message: &str, amend: bool, signoff: bool) -> Result<(), String> {
        notmux_git::commit(std::path::Path::new(&self.path), message, amend, signoff)
    }

    fn uncommit(&self) -> Result<(), String> {
        notmux_git::uncommit(std::path::Path::new(&self.path))
    }

    fn fetch(&self) -> Result<(), String> {
        notmux_git::fetch_all(std::path::Path::new(&self.path))
    }

    fn pull(&self) -> Result<(), String> {
        notmux_git::pull(std::path::Path::new(&self.path))
    }

    fn push(&self) -> Result<(), String> {
        let path = std::path::Path::new(&self.path);
        let branch = notmux_git::get_current_branch(path)
            .ok_or_else(|| "No current branch (detached HEAD?)".to_string())?;
        notmux_git::push_branch(path, &branch)
    }

    fn stash_all(&self) -> Result<(), String> {
        notmux_git::stash_all_including_untracked(std::path::Path::new(&self.path))
    }

    fn stash_pop(&self) -> Result<(), String> {
        notmux_git::stash_pop(std::path::Path::new(&self.path))
    }

    fn stash_list(&self) -> Result<Vec<StashEntry>, String> {
        notmux_git::stash_list(std::path::Path::new(&self.path))
    }

    fn stash_apply(&self, index: usize) -> Result<(), String> {
        notmux_git::stash_apply(std::path::Path::new(&self.path), index)
    }

    fn stash_drop(&self, index: usize) -> Result<(), String> {
        notmux_git::stash_drop(std::path::Path::new(&self.path), index)
    }

    fn stash_show_patch(&self, index: usize) -> Result<String, String> {
        notmux_git::stash_show_patch(std::path::Path::new(&self.path), index)
    }

    fn discard_all_tracked(&self) -> Result<(), String> {
        notmux_git::discard_all_tracked(std::path::Path::new(&self.path))
    }
}

/// Remote git provider — a project on another machine, reached through
/// that machine's session server (`ssh <host> notmux server bridge`).
pub struct RemoteGitProvider {
    transport: std::sync::Arc<dyn notmux_core::remote_project::ActionTransport>,
    project_id: String,
}

impl RemoteGitProvider {
    pub fn new(
        transport: std::sync::Arc<dyn notmux_core::remote_project::ActionTransport>,
        project_id: String,
    ) -> Self {
        Self {
            transport,
            project_id,
        }
    }

    fn post_action(
        &self,
        action: notmux_core::api::ActionRequest,
    ) -> Result<Option<serde_json::Value>, String> {
        self.transport.post_action(action)
    }
}

impl GitProvider for RemoteGitProvider {
    fn is_git_repo(&self) -> bool {
        true
    }

    fn get_diff(&self, mode: DiffMode, ignore_whitespace: bool) -> Result<DiffResult, String> {
        let action = notmux_core::api::ActionRequest::GitDiff {
            project_id: self.project_id.clone(),
            mode,
            ignore_whitespace,
            file_path: None,
        };
        let result = self.post_action(action)?;
        match result {
            Some(value) => serde_json::from_value(value)
                .map_err(|e| format!("Failed to deserialize DiffResult: {}", e)),
            None => Ok(DiffResult::default()),
        }
    }

    fn get_diff_for_file(
        &self,
        mode: DiffMode,
        ignore_whitespace: bool,
        file_path: &str,
    ) -> Result<DiffResult, String> {
        let action = notmux_core::api::ActionRequest::GitDiff {
            project_id: self.project_id.clone(),
            mode,
            ignore_whitespace,
            file_path: Some(file_path.to_string()),
        };
        let result = self.post_action(action)?;
        match result {
            Some(value) => serde_json::from_value(value)
                .map_err(|e| format!("Failed to deserialize DiffResult: {}", e)),
            None => Ok(DiffResult::default()),
        }
    }

    fn get_file_contents(
        &self,
        file_path: &str,
        mode: DiffMode,
    ) -> (Option<String>, Option<String>) {
        let action = notmux_core::api::ActionRequest::GitFileContents {
            project_id: self.project_id.clone(),
            file_path: file_path.to_string(),
            mode,
        };
        match self.post_action(action) {
            Ok(Some(value)) => {
                let old = value
                    .get("old_content")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let new = value
                    .get("new_content")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                (old, new)
            }
            _ => (None, None),
        }
    }

    fn get_diff_file_summary(&self) -> Vec<FileDiffSummary> {
        let action = notmux_core::api::ActionRequest::GitDiffSummary {
            project_id: self.project_id.clone(),
        };
        match self.post_action(action) {
            Ok(Some(value)) => serde_json::from_value(value).unwrap_or_else(|e| {
                log::warn!("Failed to deserialize diff summary: {}", e);
                Vec::new()
            }),
            _ => Vec::new(),
        }
    }

    fn get_commit_log(
        &self,
        skip: usize,
        count: usize,
        branch: Option<&str>,
    ) -> Vec<CommitLogEntry> {
        let action = notmux_core::api::ActionRequest::GitCommitLog {
            project_id: self.project_id.clone(),
            skip,
            count,
            branch: branch.map(String::from),
        };
        match self.post_action(action) {
            Ok(Some(value)) => serde_json::from_value(value).unwrap_or_else(|e| {
                log::warn!("Failed to deserialize commit log: {}", e);
                Vec::new()
            }),
            _ => Vec::new(),
        }
    }

    fn list_branches(&self) -> Vec<String> {
        let action = notmux_core::api::ActionRequest::GitListBranches {
            project_id: self.project_id.clone(),
        };
        match self.post_action(action) {
            Ok(Some(value)) => serde_json::from_value(value).unwrap_or_else(|e| {
                log::warn!("Failed to deserialize branch list: {}", e);
                Vec::new()
            }),
            _ => Vec::new(),
        }
    }

    fn get_working_tree_status(&self) -> WorkingTreeStatus {
        let action = notmux_core::api::ActionRequest::GitWorkingTreeStatus {
            project_id: self.project_id.clone(),
        };
        match self.post_action(action) {
            Ok(Some(value)) => serde_json::from_value(value).unwrap_or_else(|e| {
                log::warn!("Failed to deserialize working tree status: {}", e);
                WorkingTreeStatus::default()
            }),
            _ => WorkingTreeStatus::default(),
        }
    }

    fn stage_file(&self, file_path: &str) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitStageFile {
            project_id: self.project_id.clone(),
            file_path: file_path.to_string(),
        };
        self.post_action(action).map(|_| ())
    }

    fn unstage_file(&self, file_path: &str) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitUnstageFile {
            project_id: self.project_id.clone(),
            file_path: file_path.to_string(),
        };
        self.post_action(action).map(|_| ())
    }

    fn stage_all(&self) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitStageAll {
            project_id: self.project_id.clone(),
        };
        self.post_action(action).map(|_| ())
    }

    fn unstage_all(&self) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitUnstageAll {
            project_id: self.project_id.clone(),
        };
        self.post_action(action).map(|_| ())
    }

    fn discard_file(&self, file_path: &str, is_untracked: bool) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitDiscardFile {
            project_id: self.project_id.clone(),
            file_path: file_path.to_string(),
            is_untracked,
        };
        self.post_action(action).map(|_| ())
    }

    fn commit(&self, message: &str, amend: bool, signoff: bool) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitCommit {
            project_id: self.project_id.clone(),
            message: message.to_string(),
            amend,
            signoff,
        };
        self.post_action(action).map(|_| ())
    }

    fn uncommit(&self) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitUncommit {
            project_id: self.project_id.clone(),
        };
        self.post_action(action).map(|_| ())
    }

    fn fetch(&self) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitFetch {
            project_id: self.project_id.clone(),
        };
        self.post_action(action).map(|_| ())
    }

    fn pull(&self) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitPull {
            project_id: self.project_id.clone(),
        };
        self.post_action(action).map(|_| ())
    }

    fn push(&self) -> Result<(), String> {
        let action = notmux_core::api::ActionRequest::GitPush {
            project_id: self.project_id.clone(),
        };
        self.post_action(action).map(|_| ())
    }

    fn stash_all(&self) -> Result<(), String> {
        Err("Stash operations are not supported on remote repositories yet".into())
    }

    fn stash_pop(&self) -> Result<(), String> {
        Err("Stash operations are not supported on remote repositories yet".into())
    }

    fn stash_list(&self) -> Result<Vec<StashEntry>, String> {
        Err("Stash operations are not supported on remote repositories yet".into())
    }

    fn stash_apply(&self, _index: usize) -> Result<(), String> {
        Err("Stash operations are not supported on remote repositories yet".into())
    }

    fn stash_drop(&self, _index: usize) -> Result<(), String> {
        Err("Stash operations are not supported on remote repositories yet".into())
    }

    fn stash_show_patch(&self, _index: usize) -> Result<String, String> {
        Err("Stash operations are not supported on remote repositories yet".into())
    }

    fn discard_all_tracked(&self) -> Result<(), String> {
        Err("Discard-all is not supported on remote repositories yet".into())
    }
}
