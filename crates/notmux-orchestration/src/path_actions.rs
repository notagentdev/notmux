//! Actions that only need a project's directory: git and files.
//!
//! Executed by the app for its own projects (`execute_action`) and by the
//! session server for clients on other machines (`notmux server bridge`
//! over SSH), which see the server's projects but not its filesystem.

use notmux_core::api::ActionRequest;
use std::path::Path;

/// The JSON of an answer.
fn json<T: serde::Serialize>(value: T) -> Result<Option<serde_json::Value>, String> {
    serde_json::to_value(value)
        .map(Some)
        .map_err(|e| format!("cannot encode the answer: {e}"))
}

fn done(result: Result<(), String>) -> Result<Option<serde_json::Value>, String> {
    result.map(|()| None)
}

/// Execute a git or file action (see
/// `notmux_core::remote_project::server_action_project`) in the project at
/// `project_path`. Other actions are refused.
pub fn execute(action: ActionRequest, project_path: &str) -> Result<Option<serde_json::Value>, String> {
    let path = Path::new(project_path);
    match action {
        ActionRequest::GitStatus { .. } => json(notmux_git::get_git_status(path)),
        ActionRequest::GitDiffSummary { .. } => json(notmux_git::get_diff_file_summary(path)),
        ActionRequest::GitDiff {
            mode,
            ignore_whitespace,
            file_path,
            ..
        } => {
            let diff = match file_path {
                Some(file_path) => {
                    notmux_git::get_diff_for_file_with_options(path, mode, ignore_whitespace, &file_path)
                }
                None => notmux_git::get_diff_with_options(path, mode, ignore_whitespace),
            };
            json(diff?)
        }
        ActionRequest::GitBranches { .. } => json(notmux_git::get_available_branches_for_worktree(path)),
        ActionRequest::GitFileContents { file_path, mode, .. } => {
            let (old, new) = notmux_git::get_file_contents_for_diff(path, &file_path, mode);
            Ok(Some(serde_json::json!({
                "old_content": old,
                "new_content": new,
            })))
        }
        ActionRequest::GitCommitLog {
            skip, count, branch, ..
        } => json(notmux_git::get_commit_log(path, skip, count, branch.as_deref())),
        ActionRequest::GitListBranches { .. } => json(notmux_git::list_branches(path)),
        ActionRequest::GitWorkingTreeStatus { .. } => json(notmux_git::get_working_tree_status(path)),
        ActionRequest::GitStageFile { file_path, .. } => done(notmux_git::stage_file(path, &file_path)),
        ActionRequest::GitUnstageFile { file_path, .. } => done(notmux_git::unstage_file(path, &file_path)),
        ActionRequest::GitStageAll { .. } => done(notmux_git::stage_all(path)),
        ActionRequest::GitUnstageAll { .. } => done(notmux_git::unstage_all(path)),
        ActionRequest::GitDiscardFile {
            file_path,
            is_untracked,
            ..
        } => done(notmux_git::discard_file(path, &file_path, is_untracked)),
        ActionRequest::GitCommit {
            message,
            amend,
            signoff,
            ..
        } => done(notmux_git::commit(path, &message, amend, signoff)),
        ActionRequest::GitUncommit { .. } => done(notmux_git::uncommit(path)),
        ActionRequest::GitFetch { .. } => done(notmux_git::fetch_all(path)),
        ActionRequest::GitPull { .. } => done(notmux_git::pull(path)),
        ActionRequest::GitPush { .. } => match notmux_git::get_current_branch(path) {
            Some(branch) => done(notmux_git::push_branch(path, &branch)),
            None => Err("No current branch (detached HEAD?)".to_string()),
        },
        ActionRequest::ListFiles {
            show_ignored,
            show_hidden,
            ..
        } => {
            let root = path
                .canonicalize()
                .map_err(|e| format!("Cannot resolve project path: {}", e))?;
            json(notmux_search::file_scan::scan_files(
                &root,
                show_ignored,
                show_hidden,
            ))
        }
        ActionRequest::ReadFile { relative_path, .. } => {
            let canonical = resolve_project_file(project_path, &relative_path)?;
            let content =
                std::fs::read_to_string(&canonical).map_err(|e| format!("Cannot read file: {}", e))?;
            Ok(Some(serde_json::json!({ "content": content })))
        }
        ActionRequest::FileSize { relative_path, .. } => {
            let canonical = resolve_project_file(project_path, &relative_path)?;
            let meta = std::fs::metadata(&canonical).map_err(|e| format!("Cannot read file: {}", e))?;
            Ok(Some(serde_json::json!({ "size": meta.len() })))
        }
        ActionRequest::SearchContent {
            query,
            case_sensitive,
            mode,
            max_results,
            file_glob,
            context_lines,
            ..
        } => {
            if let Some(ref glob) = file_glob
                && (glob.contains("..") || glob.starts_with('/'))
            {
                return Err("file_glob must not contain '..' or start with '/'".to_string());
            }
            let root = path
                .canonicalize()
                .map_err(|e| format!("Cannot resolve project path: {}", e))?;
            let search_mode = match mode.as_str() {
                "regex" => notmux_search::content_search::SearchMode::Regex,
                "fuzzy" => notmux_search::content_search::SearchMode::Fuzzy,
                _ => notmux_search::content_search::SearchMode::Literal,
            };
            let config = notmux_search::content_search::ContentSearchConfig {
                case_sensitive,
                mode: search_mode,
                max_results,
                file_glob,
                context_lines,
                show_ignored: false,
                show_hidden: false,
            };
            let cancelled = std::sync::atomic::AtomicBool::new(false);
            let mut results = Vec::new();
            notmux_search::content_search::search_content(&root, &query, &config, &cancelled, &mut |result| {
                results.push(result)
            });
            json(results)
        }
        ActionRequest::RenameFile {
            relative_path,
            new_name,
            ..
        } => {
            validate_leaf_name(&new_name)?;
            let old_path = resolve_project_file(project_path, &relative_path)?;
            let parent = old_path
                .parent()
                .ok_or_else(|| "cannot rename project root".to_string())?;
            let new_path = parent.join(&new_name);
            if new_path.exists() {
                return Err(format!("target already exists: {}", new_name));
            }
            std::fs::rename(&old_path, &new_path).map_err(|e| format!("Cannot rename: {}", e))?;
            Ok(None)
        }
        ActionRequest::DeleteFile { relative_path, .. } => {
            let target = resolve_project_file(project_path, &relative_path)?;
            let project_root = path
                .canonicalize()
                .map_err(|e| format!("Cannot resolve project path: {}", e))?;
            if target == project_root {
                return Err("cannot delete project root".to_string());
            }
            let result = if target.is_dir() {
                std::fs::remove_dir_all(&target)
            } else {
                std::fs::remove_file(&target)
            };
            result.map_err(|e| format!("Cannot delete: {}", e))?;
            Ok(None)
        }
        ActionRequest::CreateFile { relative_path, .. } => {
            let target = resolve_new_project_file(project_path, &relative_path)?;
            if target.exists() {
                return Err("target already exists".to_string());
            }
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| format!("Cannot create file: {}", e))?;
            Ok(None)
        }
        ActionRequest::CreateDirectory { relative_path, .. } => {
            let target = resolve_new_project_file(project_path, &relative_path)?;
            if target.exists() {
                return Err("target already exists".to_string());
            }
            std::fs::create_dir(&target).map_err(|e| format!("Cannot create directory: {}", e))?;
            Ok(None)
        }
        _ => Err("not a git or file action".to_string()),
    }
}

/// Canonicalize a relative path within a project directory and verify it doesn't
/// escape the project root (path traversal protection).
pub fn resolve_project_file(
    project_path: &str,
    relative_path: &str,
) -> Result<std::path::PathBuf, String> {
    let full_path = std::path::Path::new(project_path).join(relative_path);
    let canonical = full_path
        .canonicalize()
        .map_err(|e| format!("Cannot read file: {}", e))?;
    let project_root = std::path::Path::new(project_path)
        .canonicalize()
        .map_err(|e| format!("Cannot resolve project path: {}", e))?;
    if !canonical.starts_with(&project_root) {
        return Err("path traversal not allowed".to_string());
    }
    Ok(canonical)
}

/// Resolve a new (possibly non-existent) target path inside a project. The parent
/// must exist and canonicalize inside the project root. The leaf filename is then
/// joined back on — so the target itself does not need to exist yet.
pub fn resolve_new_project_file(
    project_path: &str,
    relative_path: &str,
) -> Result<std::path::PathBuf, String> {
    if relative_path.is_empty() {
        return Err("relative_path must not be empty".to_string());
    }
    let full_path = std::path::Path::new(project_path).join(relative_path);
    let parent = full_path
        .parent()
        .ok_or_else(|| "relative_path has no parent".to_string())?;
    let file_name = full_path
        .file_name()
        .ok_or_else(|| "relative_path has no file name".to_string())?;
    let parent_canonical = parent
        .canonicalize()
        .map_err(|e| format!("Cannot resolve parent directory: {}", e))?;
    let project_root = std::path::Path::new(project_path)
        .canonicalize()
        .map_err(|e| format!("Cannot resolve project path: {}", e))?;
    if !parent_canonical.starts_with(&project_root) {
        return Err("path traversal not allowed".to_string());
    }
    Ok(parent_canonical.join(file_name))
}

/// Reject names that would escape a directory or traverse paths.
pub fn validate_leaf_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("name must not be empty".to_string());
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err("name must not contain path separators".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod path_guard_tests {
    use super::{resolve_new_project_file, resolve_project_file, validate_leaf_name};
    use std::fs;

    fn mktmp() -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "notmux-exec-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn resolve_project_file_rejects_traversal() {
        let root = mktmp();
        let outside = root.parent().unwrap().join("outside.txt");
        fs::write(&outside, "x").unwrap();
        let root_str = root.to_str().unwrap();
        let rel = format!("../{}", outside.file_name().unwrap().to_string_lossy());
        let err = resolve_project_file(root_str, &rel).unwrap_err();
        assert!(err.contains("path traversal"), "got: {}", err);
        fs::remove_file(&outside).ok();
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn resolve_project_file_ok_inside() {
        let root = mktmp();
        let inner = root.join("a.txt");
        fs::write(&inner, "x").unwrap();
        let out = resolve_project_file(root.to_str().unwrap(), "a.txt").unwrap();
        assert!(out.ends_with("a.txt"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn resolve_new_project_file_parent_must_exist_inside_root() {
        let root = mktmp();
        // Parent exists (root), leaf doesn't.
        let out = resolve_new_project_file(root.to_str().unwrap(), "new.txt").unwrap();
        assert_eq!(out, root.canonicalize().unwrap().join("new.txt"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn resolve_new_project_file_rejects_parent_traversal() {
        let root = mktmp();
        let err = resolve_new_project_file(root.to_str().unwrap(), "../evil.txt").unwrap_err();
        assert!(err.contains("path traversal"), "got: {}", err);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn resolve_new_project_file_rejects_missing_parent() {
        let root = mktmp();
        let err = resolve_new_project_file(root.to_str().unwrap(), "nope/new.txt").unwrap_err();
        assert!(err.contains("parent"), "got: {}", err);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn validate_leaf_name_rules() {
        assert!(validate_leaf_name("ok.txt").is_ok());
        assert!(validate_leaf_name("").is_err());
        assert!(validate_leaf_name(".").is_err());
        assert!(validate_leaf_name("..").is_err());
        assert!(validate_leaf_name("a/b").is_err());
        assert!(validate_leaf_name("a\\b").is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> std::io::Result<Self> {
            let dir = std::env::temp_dir().join(format!("notmux-path-actions-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        fn path(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn files_are_created_read_renamed_and_deleted_inside_the_project() -> Result<(), String> {
        let dir = TempDir::new().map_err(|e| e.to_string())?;
        let project = dir.path();
        let p = || "p".to_string();
        execute(
            ActionRequest::CreateFile {
                project_id: p(),
                relative_path: "a.txt".into(),
            },
            &project,
        )?;
        std::fs::write(dir.0.join("a.txt"), "hello").map_err(|e| e.to_string())?;
        let read = execute(
            ActionRequest::ReadFile {
                project_id: p(),
                relative_path: "a.txt".into(),
            },
            &project,
        )?;
        assert_eq!(read, Some(serde_json::json!({ "content": "hello" })));
        let size = execute(
            ActionRequest::FileSize {
                project_id: p(),
                relative_path: "a.txt".into(),
            },
            &project,
        )?;
        assert_eq!(size, Some(serde_json::json!({ "size": 5 })));
        execute(
            ActionRequest::RenameFile {
                project_id: p(),
                relative_path: "a.txt".into(),
                new_name: "b.txt".into(),
            },
            &project,
        )?;
        assert!(dir.0.join("b.txt").exists());
        execute(
            ActionRequest::DeleteFile {
                project_id: p(),
                relative_path: "b.txt".into(),
            },
            &project,
        )?;
        assert!(!dir.0.join("b.txt").exists());
        Ok(())
    }

    #[test]
    fn the_project_root_and_paths_outside_it_are_refused() -> Result<(), String> {
        let dir = TempDir::new().map_err(|e| e.to_string())?;
        let project = dir.path();
        let delete_root = execute(
            ActionRequest::DeleteFile {
                project_id: "p".into(),
                relative_path: ".".into(),
            },
            &project,
        );
        assert!(delete_root.is_err());
        let escape = execute(
            ActionRequest::CreateFile {
                project_id: "p".into(),
                relative_path: "../escape.txt".into(),
            },
            &project,
        );
        assert!(escape.is_err());
        let glob = execute(
            ActionRequest::SearchContent {
                project_id: "p".into(),
                query: "x".into(),
                case_sensitive: false,
                mode: "literal".into(),
                max_results: 10,
                file_glob: Some("../*".into()),
                context_lines: 0,
            },
            &project,
        );
        assert!(glob.is_err());
        Ok(())
    }

    #[test]
    fn actions_of_the_app_are_not_executed_here() {
        let result = execute(
            ActionRequest::RenameProject {
                project_id: "p".into(),
                name: "n".into(),
            },
            "/",
        );
        assert!(result.is_err());
    }
}
