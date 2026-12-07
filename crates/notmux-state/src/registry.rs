//! The project list as the session server keeps it for every client (the
//! registry): projects with their folders. The server owns it, saves it and
//! changes it; the app, `notmux tui` and the CLI show it and ask for
//! changes. A project's pane tree, pane names and agent runs are the
//! server's arrangement (`notmux_layout::shared::SharedProject`); the app's
//! pinned view stays in the app.

use crate::hooks_config::HooksConfig;
use crate::workspace_data::{FolderData, HookTerminalEntry, ProjectData, WorkspaceData, WorktreeMetadata};
use notmux_core::theme::FolderColor;
use notmux_terminal::shell_config::ShellType;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The `kind` of a server extension request carrying a [`RegistryRequest`].
pub const REQUEST_KIND: &str = "registry";

/// A project of the registry: everything of the app's [`ProjectData`] but
/// its arrangement and the app's pinned view.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: String,
    pub name: String,
    /// The project's directory.
    pub path: String,
    #[serde(default)]
    pub hidden_terminals: HashMap<String, bool>,
    /// Set for a worktree project: its main project.
    #[serde(default)]
    pub worktree_info: Option<WorktreeMetadata>,
    /// A main project's worktree projects, in order.
    #[serde(default)]
    pub worktree_ids: Vec<String>,
    #[serde(default)]
    pub folder_color: FolderColor,
    #[serde(default)]
    pub hooks: HooksConfig,
    /// Service terminals by service name.
    #[serde(default)]
    pub service_terminals: HashMap<String, String>,
    #[serde(default)]
    pub default_shell: Option<ShellType>,
    /// Hook terminals by terminal id.
    #[serde(default)]
    pub hook_terminals: HashMap<String, HookTerminalEntry>,
}

impl ProjectRecord {
    /// The record of an app project.
    pub fn of(project: &ProjectData) -> Self {
        Self {
            id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            hidden_terminals: project.hidden_terminals.clone(),
            worktree_info: project.worktree_info.clone(),
            worktree_ids: project.worktree_ids.clone(),
            folder_color: project.folder_color,
            hooks: project.hooks.clone(),
            service_terminals: project.service_terminals.clone(),
            default_shell: project.default_shell.clone(),
            hook_terminals: project.hook_terminals.clone(),
        }
    }

    /// A new project with this name in this directory.
    pub fn new(id: String, name: String, path: String) -> Self {
        Self {
            id,
            name,
            path,
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            service_terminals: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
        }
    }

    /// Write this record into an app project; its arrangement and pinned
    /// view stay.
    pub fn apply_to(&self, project: &mut ProjectData) {
        project.name = self.name.clone();
        project.path = self.path.clone();
        project.hidden_terminals = self.hidden_terminals.clone();
        project.worktree_info = self.worktree_info.clone();
        project.worktree_ids = self.worktree_ids.clone();
        project.folder_color = self.folder_color;
        project.hooks = self.hooks.clone();
        project.service_terminals = self.service_terminals.clone();
        project.default_shell = self.default_shell.clone();
        project.hook_terminals = self.hook_terminals.clone();
    }

    /// An app project of this record, without panes.
    pub fn to_project(&self) -> ProjectData {
        let mut project = ProjectData {
            id: self.id.clone(),
            name: String::new(),
            path: String::new(),
            layout: None,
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
            managed_runs: HashMap::new(),
        };
        self.apply_to(&mut project);
        project
    }

    /// Every terminal the record names besides its panes (services, hooks).
    pub fn other_terminals(&self) -> Vec<String> {
        self.hook_terminals
            .keys()
            .chain(self.service_terminals.values())
            .cloned()
            .collect()
    }
}

/// The projects and folders, under the server's revision.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    pub projects: Vec<ProjectRecord>,
    #[serde(default)]
    pub folders: Vec<FolderData>,
    /// Raised by the server on every change.
    #[serde(default)]
    pub revision: u64,
    /// The projects the server removed (their ids): a client that comes
    /// back with one of them drops it; a project it has that is neither
    /// listed nor here it made while away, and sends it.
    #[serde(default)]
    pub removed: Vec<String>,
}

impl Registry {
    /// The app's local projects and folders (remote ones are the app's
    /// view of another machine).
    pub fn of(data: &WorkspaceData) -> Self {
        Self {
            projects: data.projects.iter().filter(|p| !p.is_remote).map(ProjectRecord::of).collect(),
            folders: data
                .folders
                .iter()
                .filter(|f| !f.id.starts_with("remote:"))
                .cloned()
                .collect(),
            revision: 0,
            removed: Vec::new(),
        }
    }

    /// Whether the projects and folders equal `other`'s, revisions aside.
    pub fn same_content(&self, other: &Registry) -> bool {
        serde_json::to_value(&self.projects).ok() == serde_json::to_value(&other.projects).ok()
            && serde_json::to_value(&self.folders).ok() == serde_json::to_value(&other.folders).ok()
    }

    pub fn project(&self, id: &str) -> Option<&ProjectRecord> {
        self.projects.iter().find(|p| p.id == id)
    }

    /// The folder holding the project, or else its main project (a
    /// worktree sits in its main project's folder).
    pub fn folder_of(&self, project_id: &str) -> Option<&FolderData> {
        let holds = |id: &str| self.folders.iter().find(|f| f.project_ids.iter().any(|p| p == id));
        holds(project_id).or_else(|| {
            let parent = self.project(project_id)?.worktree_info.as_ref()?;
            holds(&parent.parent_project_id)
        })
    }

    /// A client's list `mine`, made on `base`, laid onto this newer list of
    /// the server: the projects and folders the client added, changed or
    /// removed since `base` are taken as it has them; everything else stays
    /// as the server has it (another client's change since `base`).
    pub fn rebased(&self, base: &Registry, mine: &Registry) -> Registry {
        fn json<T: Serialize>(value: &T) -> Option<serde_json::Value> {
            serde_json::to_value(value).ok()
        }
        let mut merged = self.clone();
        for record in &mine.projects {
            let changed = base.project(&record.id).is_none_or(|b| json(b) != json(record));
            if changed {
                match merged.projects.iter_mut().find(|p| p.id == record.id) {
                    Some(p) => *p = record.clone(),
                    None => merged.projects.push(record.clone()),
                }
            }
        }
        for old in &base.projects {
            if mine.project(&old.id).is_none() {
                merged.projects.retain(|p| p.id != old.id);
            }
        }
        let folder = |list: &Registry, id: &str| list.folders.iter().find(|f| f.id == id).cloned();
        for f in &mine.folders {
            let changed = folder(base, &f.id).is_none_or(|b| json(&b) != json(f));
            if changed {
                match merged.folders.iter_mut().find(|m| m.id == f.id) {
                    Some(m) => *m = f.clone(),
                    None => merged.folders.push(f.clone()),
                }
            }
        }
        for old in &base.folders {
            if folder(mine, &old.id).is_none() {
                merged.folders.retain(|m| m.id != old.id);
            }
        }
        merged.revision = self.revision;
        merged
    }

    /// The project's main project: a worktree's parent, else itself.
    pub fn main_project_of<'a>(&'a self, project_id: &'a str) -> &'a str {
        self.project(project_id)
            .and_then(|p| p.worktree_info.as_ref())
            .map_or(project_id, |w| w.parent_project_id.as_str())
    }
}

/// Body of a server extension request.
#[derive(Debug, Serialize, Deserialize)]
pub struct RegistryEnvelope {
    /// [`REQUEST_KIND`].
    pub kind: String,
    pub request: RegistryRequest,
}

impl RegistryEnvelope {
    pub fn new(request: RegistryRequest) -> Self {
        Self {
            kind: REQUEST_KIND.to_string(),
            request,
        }
    }
}

/// What a client asks the server about the project list.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RegistryRequest {
    /// The registry.
    Get,
    /// The app's projects and folders after a local change, made on the
    /// server's revision `base`. Refused (`Stale`) when the registry
    /// changed since.
    Push { registry: Registry, base: u64 },
    /// A change the server carries out (`notmux tui`, the CLI).
    Op { op: ProjectOp },
}

/// A change of the project list the server carries out, with the app's
/// hooks, and without the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ProjectOp {
    /// Add the directory as a project (`name`: default its directory's
    /// name). Answers the new project's id.
    Add {
        path: String,
        #[serde(default)]
        name: Option<String>,
    },
    /// Remove the project from NotMux and kill its terminals (the files
    /// stay), as the app's "Delete Project" (a worktree's checkout stays
    /// too; `CloseWorktree` removes it).
    Delete { project: String },
    Rename { project: String, name: String },
    /// A git worktree of the project on `branch` (created when the
    /// repository has none), as a new project under it. Answers its id.
    CreateWorktree { project: String, branch: String },
    /// The app's "Close Worktree"; `merge`: its "Merge & Close".
    CloseWorktree {
        project: String,
        #[serde(default)]
        merge: bool,
    },
    /// The app's `RemoveWorktreeProject`: on_worktree_close, `git worktree
    /// remove` (`force`: also with uncommitted changes, else git refuses),
    /// then the project goes.
    RemoveWorktree {
        project: String,
        #[serde(default)]
        force: bool,
    },
    /// A project's color (a main project's worktrees without their own
    /// follow; a worktree's is its own).
    SetColor { project: String, color: FolderColor },
    /// Rename the project's directory (and the project after it).
    RenameDirectory { project: String, name: String },
    /// A new folder at the end of the sidebar. Answers its id.
    CreateFolder { name: String },
    /// Remove a folder; its projects take its place in the sidebar.
    DeleteFolder { folder: String },
    RenameFolder { folder: String, name: String },
    SetFolderColor { folder: String, color: FolderColor },
    /// Put a project into a folder at `position` (default: last).
    MoveToFolder {
        project: String,
        folder: String,
        #[serde(default)]
        position: Option<usize>,
    },
    /// Take a project out of its folder to the top level at `index`.
    MoveOutOfFolder { project: String, index: usize },
    /// Move a project inside its folder to `index`.
    ReorderInFolder { folder: String, project: String, index: usize },
}

/// The server's answer to a [`RegistryRequest`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RegistryResponse {
    Registry { registry: Registry },
    Accepted { revision: u64 },
    /// The push was made on an older revision: this is the current one.
    Stale { registry: Registry },
    /// The operation was carried out; `project`: a new project (or
    /// folder).
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    Error { code: String, message: String },
}

/// What the server tells every client.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RegistryEvent {
    RegistryChanged { registry: Registry },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str, parent: Option<&str>) -> ProjectData {
        let mut record = ProjectRecord::new(id.into(), id.into(), format!("/src/{id}"));
        record.worktree_info = parent.map(|p| WorktreeMetadata {
            parent_project_id: p.into(),
            color_override: None,
            main_repo_path: String::new(),
            worktree_path: String::new(),
            branch_name: String::new(),
        });
        record.to_project()
    }

    #[test]
    fn a_record_keeps_the_app_projects_arrangement_and_pinned_view() {
        let mut app = project("p", None);
        app.layout = Some(notmux_layout::LayoutNode::new_terminal());
        app.pinned_slots = vec!["s".into()];
        let mut record = ProjectRecord::of(&app);
        record.name = "renamed".into();
        record.apply_to(&mut app);
        assert_eq!(app.name, "renamed");
        assert!(app.layout.is_some());
        assert_eq!(app.pinned_slots, vec!["s".to_string()]);
    }

    #[test]
    fn a_worktree_sits_in_its_main_projects_folder() {
        let registry = Registry {
            projects: vec![
                ProjectRecord::of(&project("main", None)),
                ProjectRecord::of(&project("wt", Some("main"))),
            ],
            folders: vec![FolderData {
                id: "f".into(),
                name: "Work".into(),
                project_ids: vec!["main".into()],
                collapsed: false,
                folder_color: FolderColor::default(),
            }],
            revision: 3,
            removed: Vec::new(),
        };
        assert_eq!(registry.folder_of("wt").map(|f| f.id.as_str()), Some("f"));
        assert_eq!(registry.main_project_of("wt"), "main");
        assert_eq!(registry.main_project_of("main"), "main");
        let mut same = registry.clone();
        same.revision = 9;
        assert!(registry.same_content(&same));
    }

    #[test]
    fn a_stale_clients_own_changes_go_onto_the_newer_list() {
        let base = Registry {
            projects: vec![
                ProjectRecord::of(&project("a", None)),
                ProjectRecord::of(&project("b", None)),
                ProjectRecord::of(&project("c", None)),
            ],
            folders: Vec::new(),
            revision: 4,
            removed: Vec::new(),
        };
        // The client renamed a, removed c, added d.
        let mut mine = base.clone();
        mine.projects[0].name = "a-mine".into();
        mine.projects.retain(|p| p.id != "c");
        mine.projects.push(ProjectRecord::of(&project("d", None)));
        // Meanwhile another client renamed b and added e.
        let mut server = base.clone();
        server.projects[1].name = "b-theirs".into();
        server.projects.push(ProjectRecord::of(&project("e", None)));
        server.revision = 6;
        let merged = server.rebased(&base, &mine);
        let names: Vec<&str> = merged.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["a-mine", "b-theirs", "e", "d"]);
        assert_eq!(merged.revision, 6);
    }

    #[test]
    fn requests_and_events_roundtrip() -> Result<(), serde_json::Error> {
        let body = serde_json::to_string(&RegistryEnvelope::new(RegistryRequest::Op {
            op: ProjectOp::Delete { project: "p".into() },
        }))?;
        let back: RegistryEnvelope = serde_json::from_str(&body)?;
        assert_eq!(back.kind, REQUEST_KIND);
        assert!(matches!(back.request, RegistryRequest::Op { op: ProjectOp::Delete { project } } if project == "p"));
        let event = serde_json::to_string(&RegistryEvent::RegistryChanged {
            registry: Registry::default(),
        })?;
        assert!(event.starts_with(r#"{"event":"registry_changed""#));
        Ok(())
    }
}
