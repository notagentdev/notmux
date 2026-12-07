//! The app's "Add Project" dialog (`src/views/overlays/add_project_dialog.rs`)
//! inside the terminal, drawn like the settings dialog, with a small open
//! dialog in place of the app's Browse: the target (when there are several
//! machines), the name, the path, a search and the folders of the path
//! (`..` first). `↑↓` select a folder, `↵`/`→` or a double click open it,
//! `←` goes up; the search finds folders below the path. Without a selected
//! folder `↵ add` lets the machine's server make the project with a
//! terminal; `esc` drops the selection, then closes.

use super::*;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A field of the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AddField {
    Target,
    Name,
    Path,
    Search,
}

/// A row of the folder list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FolderEntry {
    /// The folder's name, or its path below the searched folder.
    pub(crate) label: String,
    pub(crate) path: String,
    /// The `..` row.
    pub(crate) parent: bool,
}

/// The open dialog.
#[derive(Clone, Debug)]
pub(crate) struct AddProject {
    /// The machines a project can go to (indices into the machines).
    pub(crate) targets: Vec<usize>,
    /// Which of them is this machine (folders are browsed there only).
    pub(crate) local_targets: Vec<bool>,
    /// The selected one (index into `targets`).
    pub(crate) target: usize,
    pub(crate) name: TextField,
    pub(crate) path: TextField,
    pub(crate) search: TextField,
    pub(crate) field: AddField,
    /// The name follows the path's folder (as the app's Browse sets it)
    /// until the user types a name.
    pub(crate) name_typed: bool,
    pub(crate) entries: Vec<FolderEntry>,
    /// The selected folder; none: `↵` adds the project.
    pub(crate) selected: Option<usize>,
    /// The last click on a folder, for the double click.
    pub(crate) last_click: Option<(usize, Instant)>,
}

/// A search looks this deep below the folder, through at most this many
/// folders, and shows at most this many.
const SEARCH_DEPTH: usize = 4;
const SEARCH_FOLDERS: usize = 3000;
const SEARCH_RESULTS: usize = 200;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// `~` at the start as the home directory (the app's `expand_path`).
pub(crate) fn expand_path(path: &str, home: Option<&Path>) -> String {
    match (path.strip_prefix('~'), home) {
        (Some(rest), Some(home)) => format!("{}{rest}", home.display()),
        _ => path.to_string(),
    }
}

/// The folder a path names, the app's name for a project picked there.
pub(crate) fn folder_name(path: &str) -> String {
    Path::new(path.trim_end_matches('/'))
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Project".to_string())
}

/// The folders in `dir` (names starting with `prefix`, case-insensitive;
/// hidden ones only after a dot), sorted by name.
fn subfolders(dir: &Path, prefix: &str) -> Vec<(String, PathBuf)> {
    let prefix = prefix.to_lowercase();
    let mut folders: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().is_dir())
                .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
                .filter(|(name, _)| !name.starts_with('.') || prefix.starts_with('.'))
                .filter(|(name, _)| name.to_lowercase().starts_with(&prefix))
                .collect()
        })
        .unwrap_or_default();
    folders.sort_by_key(|(name, _)| name.to_lowercase());
    folders
}

/// The list for a typed path: a folder shows its folders, anything else
/// its parent's folders starting with its last part (as the app completes
/// it). `..` first where there is a parent.
pub(crate) fn list_for(path: &str, home: Option<&Path>) -> Vec<FolderEntry> {
    let expanded = expand_path(path, home);
    let as_path = PathBuf::from(&expanded);
    let (dir, prefix) = if as_path.is_dir() {
        (as_path, String::new())
    } else {
        let parent = as_path.parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let prefix = as_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        (parent, prefix)
    };
    let mut entries = Vec::new();
    if let Some(parent) = dir.parent() {
        entries.push(FolderEntry {
            label: "..".to_string(),
            path: parent.to_string_lossy().into_owned(),
            parent: true,
        });
    }
    entries.extend(subfolders(&dir, &prefix).into_iter().map(|(name, path)| FolderEntry {
        label: name,
        path: path.to_string_lossy().into_owned(),
        parent: false,
    }));
    entries
}

/// Folders below `dir` whose name holds `query` (case-insensitive; hidden
/// ones only for a query starting with a dot), nearest first, labelled by
/// their path below `dir`.
pub(crate) fn search_below(dir: &Path, query: &str) -> Vec<FolderEntry> {
    let query = query.to_lowercase();
    let hidden = query.starts_with('.');
    let mut found = Vec::new();
    let mut queue = VecDeque::from([(dir.to_path_buf(), 0usize)]);
    let mut scanned = 0;
    while let Some((folder, depth)) = queue.pop_front() {
        if scanned >= SEARCH_FOLDERS || found.len() >= SEARCH_RESULTS {
            break;
        }
        scanned += 1;
        for (name, path) in subfolders(&folder, if hidden { "." } else { "" }) {
            if hidden || !name.starts_with('.') {
                if name.to_lowercase().contains(&query) && found.len() < SEARCH_RESULTS {
                    let label = path.strip_prefix(dir).map(|p| p.to_string_lossy().into_owned()).unwrap_or(name);
                    found.push(FolderEntry {
                        label,
                        path: path.to_string_lossy().into_owned(),
                        parent: false,
                    });
                }
                if depth + 1 < SEARCH_DEPTH {
                    queue.push_back((path, depth + 1));
                }
            }
        }
    }
    found
}

impl AddProject {
    /// Browsing is for a path on this machine only, as the app's Browse.
    fn local_target(&self) -> bool {
        self.local_targets.get(self.target).copied().unwrap_or(false)
    }

    /// The list for the path, or the search below it.
    fn refresh(&mut self) {
        self.entries = if !self.local_target() {
            Vec::new()
        } else if self.search.is_empty() {
            list_for(&self.path.text(), home().as_deref())
        } else {
            let dir = PathBuf::from(expand_path(&self.path.text(), home().as_deref()));
            search_below(&dir, &self.search.text())
        };
        self.selected = None;
    }

    fn set_path(&mut self, path: &str) {
        self.path = TextField::with_text(path);
        self.path_changed();
    }

    fn path_changed(&mut self) {
        if !self.name_typed {
            self.name = TextField::with_text(&folder_name(&self.path.text()));
        }
        self.refresh();
    }

    /// Open the selected folder: it becomes the path, the search ends.
    fn open_selected(&mut self) {
        let Some(entry) = self.selected.and_then(|i| self.entries.get(i)).cloned() else {
            return;
        };
        if entry.parent {
            return self.go_up();
        }
        self.search.clear();
        self.set_path(&entry.path);
        // Keep going down with the keys: its first folder is selected; a
        // folder without folders selects nothing, so `↵` adds it.
        self.selected = self.entries.iter().position(|e| !e.parent);
    }

    /// Up to the folder above the path; the folder we came from is selected.
    fn go_up(&mut self) {
        let expanded = expand_path(&self.path.text(), home().as_deref());
        let trimmed = expanded.trim_end_matches('/').to_string();
        let current = PathBuf::from(if trimmed.is_empty() { "/" } else { &trimmed });
        if let Some(parent) = current.parent() {
            self.search.clear();
            self.set_path(&parent.to_string_lossy());
            self.selected = self.entries.iter().position(|e| Path::new(&e.path) == current);
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let n = self.entries.len();
        if n == 0 {
            return;
        }
        let next = match self.selected {
            None if delta > 0 => 0,
            None => n - 1,
            Some(i) => (i as isize + delta).clamp(0, n as isize - 1) as usize,
        };
        self.selected = Some(next);
    }

    fn fields(&self) -> Vec<AddField> {
        let mut fields = Vec::new();
        if self.targets.len() > 1 {
            fields.push(AddField::Target);
        }
        fields.extend([AddField::Name, AddField::Path, AddField::Search]);
        fields
    }

    fn move_field(&mut self, delta: isize) {
        let fields = self.fields();
        let current = fields.iter().position(|f| *f == self.field).unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(fields.len() as isize) as usize;
        if let Some(field) = fields.get(next) {
            self.field = *field;
        }
    }

    fn select_target(&mut self, target: usize) {
        if target < self.targets.len() {
            self.target = target;
            self.refresh();
        }
    }
}

impl App {
    /// "new": the app's "Add Project", for the machine shown, its path the
    /// directory a new terminal starts in and its name that folder's.
    pub(super) fn open_add_project(&mut self) {
        let index = self.current_machine();
        let local = Some(index) == self.local_index();
        let path = self
            .new_terminal_cwd(index)
            .or_else(|| local.then(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned())).flatten())
            .unwrap_or_default();
        let targets: Vec<usize> = (0..self.machines.len()).collect();
        let target = targets.iter().position(|i| *i == index).unwrap_or(0);
        let local_targets = self.machines.iter().map(|m| m.origin == Origin::Local).collect();
        let mut dialog = AddProject {
            targets,
            local_targets,
            target,
            name: TextField::with_text(&folder_name(&path)),
            path: TextField::with_text(&path),
            search: TextField::default(),
            field: AddField::Search,
            name_typed: false,
            entries: Vec::new(),
            selected: None,
            last_click: None,
        };
        dialog.refresh();
        self.mode = Mode::AddProject(dialog);
    }

    /// The app's `add_project`: nothing without a name and a path.
    fn add_project_confirmed(&mut self, dialog: AddProject) {
        let name = dialog.name.text().trim().to_string();
        let path = dialog.path.text().trim().to_string();
        let Some(index) = dialog.targets.get(dialog.target).copied() else {
            return;
        };
        if name.is_empty() || path.is_empty() {
            self.mode = Mode::AddProject(dialog);
            return;
        }
        self.mode = Mode::Terminal;
        let local = self.machines.get(index).is_some_and(|m| m.origin == Origin::Local);
        let path = if local { expand_path(&path, home().as_deref()) } else { path };
        if self.served(index) {
            self.open_in(index, None, Some(name), None, Some(path), false);
            return;
        }
        // A machine whose server keeps no arrangement (older than this
        // client): a workspace of this client, named as asked.
        let before = self.layout.workspaces.len();
        self.new_workspace_in(index, Some(path));
        if self.layout.workspaces.len() != before
            && let Some(ws) = self.layout.workspaces.get_mut(self.layout.active)
        {
            ws.name = name;
            ws.named = true;
        }
    }

    pub(super) fn add_project_key(&mut self, key: KeyEvent, mut dialog: AddProject) {
        let chosen = dialog.selected.is_some();
        match key.code {
            KeyCode::Esc if chosen => dialog.selected = None,
            KeyCode::Esc => {
                self.mode = Mode::Terminal;
                return;
            }
            KeyCode::Enter | KeyCode::Right if chosen => dialog.open_selected(),
            KeyCode::Left if chosen => dialog.go_up(),
            KeyCode::Enter => return self.add_project_confirmed(dialog),
            KeyCode::Up => dialog.move_selection(-1),
            KeyCode::Down => dialog.move_selection(1),
            KeyCode::PageUp => dialog.move_selection(-10),
            KeyCode::PageDown => dialog.move_selection(10),
            KeyCode::Tab => dialog.move_field(1),
            KeyCode::BackTab => dialog.move_field(-1),
            KeyCode::Left | KeyCode::Right if dialog.field == AddField::Target => {
                let n = dialog.targets.len().max(1) as isize;
                let delta = if key.code == KeyCode::Left { -1 } else { 1 };
                let next = (dialog.target as isize + delta).rem_euclid(n) as usize;
                dialog.select_target(next);
            }
            _ => match dialog.field {
                AddField::Target => {}
                AddField::Name => {
                    if dialog.name.handle(&key) == Edit::Changed {
                        dialog.name_typed = true;
                    }
                }
                AddField::Path => {
                    if dialog.path.handle(&key) == Edit::Changed {
                        dialog.path_changed();
                    }
                }
                AddField::Search => {
                    if dialog.search.handle(&key) == Edit::Changed {
                        dialog.refresh();
                    }
                }
            },
        }
        self.mode = Mode::AddProject(dialog);
    }

    pub(super) fn add_project_paste(&mut self, text: &str, mut dialog: AddProject) {
        match dialog.field {
            AddField::Target => {}
            AddField::Name => {
                dialog.name.insert_str(text);
                dialog.name_typed = true;
            }
            AddField::Path => {
                dialog.path.insert_str(text);
                dialog.path_changed();
            }
            AddField::Search => {
                dialog.search.insert_str(text);
                dialog.refresh();
            }
        }
        self.mode = Mode::AddProject(dialog);
    }

    /// A press while the dialog is open: a field takes the focus, a target
    /// is picked, a folder is selected (a second click opens it), the
    /// buttons add or close, a press outside the dialog closes it (as the
    /// app's backdrop).
    pub(super) fn add_project_mouse(&mut self, at: Position, mut dialog: AddProject) {
        match self.hit_at(at) {
            Some(Hit::AddProjectField(field)) => dialog.field = field,
            Some(Hit::AddProjectTarget(target)) => {
                dialog.field = AddField::Target;
                dialog.select_target(target);
            }
            Some(Hit::AddProjectEntry(index)) => {
                let now = Instant::now();
                let double = dialog
                    .last_click
                    .is_some_and(|(last, at)| last == index && now.duration_since(at) <= DOUBLE_CLICK);
                dialog.selected = Some(index);
                if double {
                    dialog.last_click = None;
                    dialog.open_selected();
                } else {
                    dialog.last_click = Some((index, now));
                }
            }
            Some(Hit::AddProjectAdd) => {
                if dialog.selected.is_some() {
                    dialog.open_selected();
                } else {
                    return self.add_project_confirmed(dialog);
                }
            }
            Some(Hit::AddProjectPanel) => {}
            _ => {
                self.mode = Mode::Terminal;
                return;
            }
        }
        self.mode = Mode::AddProject(dialog);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::io::Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("notmux-add-project-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        // The canonical path: macOS's temp directory is behind a link.
        std::fs::canonicalize(&dir)
    }

    /// A dialog for this machine only.
    fn dialog(path: &str) -> AddProject {
        AddProject {
            targets: vec![0],
            local_targets: vec![true],
            target: 0,
            name: TextField::default(),
            path: TextField::with_text(path),
            search: TextField::default(),
            field: AddField::Search,
            name_typed: false,
            entries: Vec::new(),
            selected: None,
            last_click: None,
        }
    }

    fn labels(entries: &[FolderEntry]) -> Vec<String> {
        entries.iter().map(|e| e.label.clone()).collect()
    }

    #[test]
    fn folder_name_is_the_last_part() {
        assert_eq!(folder_name("/Users/dev/projects/notmux-main"), "notmux-main");
        assert_eq!(folder_name("/Users/dev/projects/notmux-main/"), "notmux-main");
        assert_eq!(folder_name("/"), "Project");
    }

    #[test]
    fn a_tilde_is_the_home_directory() {
        let home = Path::new("/Users/dev");
        assert_eq!(expand_path("~/projects", Some(home)), "/Users/dev/projects");
        assert_eq!(expand_path("/tmp", Some(home)), "/tmp");
        assert_eq!(expand_path("~/x", None), "~/x");
    }

    #[test]
    fn a_folder_lists_its_folders_after_the_parent() -> std::io::Result<()> {
        let dir = temp_dir("list")?;
        std::fs::create_dir(dir.join("beta"))?;
        std::fs::create_dir(dir.join("Alpha"))?;
        std::fs::create_dir(dir.join(".hidden"))?;
        std::fs::write(dir.join("file.txt"), "")?;
        let entries = list_for(&dir.display().to_string(), None);
        assert_eq!(labels(&entries), vec!["..", "Alpha", "beta"]);
        assert!(entries.first().is_some_and(|e| e.parent));
        // A typed part: the parent's folders starting with it.
        let typed = list_for(&format!("{}/a", dir.display()), None);
        assert_eq!(labels(&typed), vec!["..", "Alpha"]);
        let dot = list_for(&format!("{}/.h", dir.display()), None);
        assert_eq!(labels(&dot), vec!["..", ".hidden"]);
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_search_finds_folders_below_nearest_first() -> std::io::Result<()> {
        let dir = temp_dir("search")?;
        std::fs::create_dir_all(dir.join("work/notmux-main/src"))?;
        std::fs::create_dir_all(dir.join("notmux-old"))?;
        std::fs::create_dir_all(dir.join(".cache/notmux-cache"))?;
        let found = search_below(&dir, "NOTMUX");
        assert_eq!(labels(&found), vec!["notmux-old", "work/notmux-main"]);
        assert!(found.iter().all(|e| !e.parent));
        assert_eq!(labels(&search_below(&dir, ".cache")), vec![".cache"]);
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn opening_and_going_up_move_the_path_and_the_name() -> std::io::Result<()> {
        let dir = temp_dir("open")?;
        std::fs::create_dir_all(dir.join("proj/inner"))?;
        std::fs::create_dir_all(dir.join("leaf"))?;
        let mut dialog = dialog(&dir.display().to_string());
        dialog.refresh();
        dialog.selected = dialog.entries.iter().position(|e| e.label == "proj");
        dialog.open_selected();
        assert_eq!(dialog.path.text(), dir.join("proj").display().to_string());
        assert_eq!(dialog.name.text(), "proj");
        // Its first folder is selected, to keep going down.
        assert_eq!(dialog.selected.and_then(|i| dialog.entries.get(i)).map(|e| e.label.as_str()), Some("inner"));
        // Up: the folder we came from is selected.
        dialog.go_up();
        assert_eq!(dialog.path.text(), dir.display().to_string());
        assert_eq!(dialog.selected.and_then(|i| dialog.entries.get(i)).map(|e| e.label.as_str()), Some("proj"));
        // The `..` row goes up as well.
        dialog.set_path(&dir.join("proj").display().to_string());
        dialog.selected = Some(0);
        dialog.open_selected();
        assert_eq!(dialog.path.text(), dir.display().to_string());
        // A folder without folders selects nothing: `↵` adds it.
        dialog.selected = dialog.entries.iter().position(|e| e.label == "leaf");
        dialog.open_selected();
        assert_eq!(dialog.selected, None);
        // Off this machine the list stays empty.
        dialog.local_targets = vec![false];
        dialog.refresh();
        assert!(dialog.entries.is_empty());
        // A typed name stays.
        dialog.name = TextField::with_text("mine");
        dialog.name_typed = true;
        dialog.set_path(&dir.join("proj").display().to_string());
        assert_eq!(dialog.name.text(), "mine");
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn the_selection_starts_at_either_end_and_stays_in_the_list() {
        let mut dialog = dialog("/");
        dialog.entries = vec![
            FolderEntry { label: "a".into(), path: "/a".into(), parent: false },
            FolderEntry { label: "b".into(), path: "/b".into(), parent: false },
            FolderEntry { label: "c".into(), path: "/c".into(), parent: false },
        ];
        dialog.move_selection(1);
        assert_eq!(dialog.selected, Some(0));
        dialog.move_selection(10);
        assert_eq!(dialog.selected, Some(2));
        dialog.selected = None;
        dialog.move_selection(-1);
        assert_eq!(dialog.selected, Some(2));
        dialog.move_selection(-10);
        assert_eq!(dialog.selected, Some(0));
    }

    #[test]
    fn fields_skip_the_target_with_one_machine() {
        let mut dialog = dialog("/");
        dialog.targets = vec![0];
        dialog.field = AddField::Name;
        assert_eq!(dialog.fields(), vec![AddField::Name, AddField::Path, AddField::Search]);
        dialog.move_field(1);
        assert_eq!(dialog.field, AddField::Path);
        dialog.move_field(2);
        assert_eq!(dialog.field, AddField::Name);
        dialog.targets = vec![0, 1];
        dialog.move_field(-1);
        assert_eq!(dialog.field, AddField::Target);
    }
}
