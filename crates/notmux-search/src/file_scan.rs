//! The file list of a project, as the file search dialog shows it.

use ignore::WalkBuilder;
use std::path::PathBuf;

/// Maximum number of files to scan
const MAX_FILES: usize = 10000;

/// A file entry in the search list
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FileEntry {
    /// Full path to the file
    pub path: PathBuf,
    /// Path relative to project root
    pub relative_path: String,
    /// Just the filename
    pub filename: String,
}

/// Scan files in the project directory using the `ignore` crate.
pub fn scan_files(project_path: &PathBuf, show_ignored: bool, show_hidden: bool) -> Vec<FileEntry> {
    let mut files = Vec::new();

    let mut walk_builder = WalkBuilder::new(project_path);
    walk_builder
        .hidden(!show_hidden)
        .git_ignore(!show_ignored)
        .git_global(!show_ignored)
        .git_exclude(!show_ignored)
        .max_depth(Some(15));

    // Always ignore common non-source directories even without .gitignore
    let mut override_builder = ignore::overrides::OverrideBuilder::new(project_path);
    for pattern in crate::content_search::ALWAYS_IGNORE {
        let _ = override_builder.add(pattern);
    }
    if let Ok(overrides) = override_builder.build() {
        walk_builder.overrides(overrides);
    }

    let walker = walk_builder.build();

    for entry in walker.flatten() {
        if files.len() >= MAX_FILES {
            break;
        }

        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let filename = match path.file_name().and_then(|n| n.to_str()) {
            Some(name) => name.to_string(),
            None => continue,
        };

        let relative_path = path
            .strip_prefix(project_path)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| filename.clone());

        files.push(FileEntry {
            path: path.to_path_buf(),
            relative_path,
            filename,
        });
    }

    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    files
}
