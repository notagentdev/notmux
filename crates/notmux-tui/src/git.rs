//! Git branch and ahead/behind counts of local directories, refreshed in
//! the background for the sidebar's Spaces panel.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// herdr's `GIT_REMOTE_STATUS_REFRESH_INTERVAL`.
const REFRESH: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitInfo {
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Default)]
struct Shared {
    wanted: Vec<String>,
    known: HashMap<String, Option<GitInfo>>,
}

/// Watches the directories last asked for.
#[derive(Clone)]
pub struct GitWatcher {
    shared: Arc<Mutex<Shared>>,
}

impl GitWatcher {
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let worker = shared.clone();
        let _ = std::thread::Builder::new()
            .name("tui-git".into())
            .spawn(move || loop {
                let wanted = match worker.lock() {
                    Ok(shared) => shared.wanted.clone(),
                    Err(_) => return,
                };
                let results: Vec<(String, Option<GitInfo>)> =
                    wanted.into_iter().map(|dir| {
                        let info = read(&dir);
                        (dir, info)
                    }).collect();
                match worker.lock() {
                    Ok(mut shared) => {
                        for (dir, info) in results {
                            shared.known.insert(dir, info);
                        }
                    }
                    Err(_) => return,
                }
                std::thread::sleep(REFRESH);
            });
        Self { shared }
    }

    /// Set the directories to watch; returns what is known for them.
    pub fn watch(&self, dirs: Vec<String>) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.known.retain(|dir, _| dirs.contains(dir));
            shared.wanted = dirs;
        }
    }

    pub fn get(&self, dir: &str) -> Option<GitInfo> {
        self.shared
            .lock()
            .ok()
            .and_then(|shared| shared.known.get(dir).cloned().flatten())
    }

    /// Whether `dir` was checked and holds no Git checkout (not yet checked:
    /// false).
    pub fn without_repo(&self, dir: &str) -> bool {
        self.shared
            .lock()
            .is_ok_and(|shared| matches!(shared.known.get(dir), Some(None)))
    }
}

fn git(dir: &str, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn read(dir: &str) -> Option<GitInfo> {
    if !Path::new(dir).is_dir() {
        return None;
    }
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch = if branch == "HEAD" {
        git(dir, &["rev-parse", "--short", "HEAD"]).unwrap_or(branch)
    } else {
        branch
    };
    let (ahead, behind) = git(dir, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])
        .and_then(|counts| parse_counts(&counts))
        .unwrap_or((0, 0));
    Some(GitInfo {
        branch,
        ahead,
        behind,
    })
}

fn parse_counts(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split_whitespace();
    let ahead = parts.next()?.parse().ok()?;
    let behind = parts.next()?.parse().ok()?;
    Some((ahead, behind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rev_list_counts_parse() {
        assert_eq!(parse_counts("3\t1"), Some((3, 1)));
        assert_eq!(parse_counts(""), None);
    }

    #[test]
    fn a_missing_directory_has_no_info() {
        assert_eq!(read("/nonexistent/notmux-tui"), None);
    }

    #[test]
    fn only_a_checked_directory_is_without_repo() {
        let watcher = GitWatcher {
            shared: Arc::new(Mutex::new(Shared::default())),
        };
        assert!(!watcher.without_repo("/plain"), "not checked yet");
        if let Ok(mut shared) = watcher.shared.lock() {
            shared.known.insert("/plain".into(), None);
            shared.known.insert("/repo".into(), Some(GitInfo::default()));
        }
        assert!(watcher.without_repo("/plain"));
        assert!(!watcher.without_repo("/repo"));
    }
}
