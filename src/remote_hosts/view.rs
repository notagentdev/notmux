//! How a remote host's projects appear in the app: the host server's
//! project list (`Registry`: names, folders, colors, worktrees) and
//! arrangement (`SharedProject`), plus what the host's NotMux app reports
//! where one runs (`StateResponse`: services, git status), with every
//! terminal and slot id prefixed `remote:<connection>:` so they never meet
//! the app's own ids. Pure functions, no GPUI.

use crate::workspace::settings::HooksConfig;
use crate::workspace::state::{FolderData, LayoutNode, ProjectData, WorktreeMetadata};
use notmux_core::api::{ApiServiceInfo, StateResponse};
use notmux_layout::shared::SharedProject;
use notmux_state::registry::{ProjectRecord, Registry};
use notmux_terminal::pty_server::TerminalInfo;
use notmux_workspace::remote_sync::RemoteProjectSnapshot;
use std::collections::{HashMap, HashSet};

/// The project id (after the prefix) of a host's "Terminals" entry: the
/// terminals that belong to no project. Real ids are UUIDs or `dir:<path>`.
pub const LOOSE_TERMINALS_ID: &str = "@terminals";

/// `remote:<connection>:`
pub fn prefix(conn: &str) -> String {
    format!("remote:{conn}:")
}

pub fn prefixed(conn: &str, id: &str) -> String {
    format!("remote:{conn}:{id}")
}

/// The id on the host of an app id of this connection.
pub fn strip<'a>(conn: &str, id: &'a str) -> Option<&'a str> {
    id.strip_prefix("remote:")?.strip_prefix(conn)?.strip_prefix(':')
}

/// The connection id for an SSH host: the host with every character a
/// prefix cannot hold replaced.
pub fn connection_id(host: &str) -> String {
    host.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@') { c } else { '_' })
        .collect()
}

/// The host name of `user@host` (port badges open it in a browser).
pub fn host_name(host: &str) -> String {
    host.rsplit('@').next().unwrap_or(host).to_string()
}

/// Rewrite every terminal and slot id of a tree.
pub fn map_ids(node: &LayoutNode, f: &dyn Fn(&str) -> String) -> LayoutNode {
    match node {
        LayoutNode::Terminal {
            slot_id,
            terminal_id,
            minimized,
            detached,
            shell_type,
            zoom_level,
        } => LayoutNode::Terminal {
            slot_id: f(slot_id),
            terminal_id: terminal_id.as_deref().map(f),
            minimized: *minimized,
            detached: *detached,
            shell_type: shell_type.clone(),
            zoom_level: *zoom_level,
        },
        LayoutNode::Split {
            direction,
            sizes,
            children,
        } => LayoutNode::Split {
            direction: *direction,
            sizes: sizes.clone(),
            children: children.iter().map(|c| map_ids(c, f)).collect(),
        },
        LayoutNode::Tabs { children, active_tab } => LayoutNode::Tabs {
            children: children.iter().map(|c| map_ids(c, f)).collect(),
            active_tab: *active_tab,
        },
        LayoutNode::Editor { slot_id, file_path, diff } => LayoutNode::Editor {
            slot_id: f(slot_id),
            file_path: file_path.clone(),
            diff: *diff,
        },
        LayoutNode::Browser { slot_id, url } => LayoutNode::Browser {
            slot_id: f(slot_id),
            url: url.clone(),
        },
        LayoutNode::Board { slot_id } => LayoutNode::Board { slot_id: f(slot_id) },
    }
}

/// The host's tree as the app shows it.
pub fn prefix_tree(conn: &str, node: &LayoutNode) -> LayoutNode {
    map_ids(node, &|id| prefixed(conn, id))
}

/// The app's tree of a remote project as the host keeps it.
#[cfg(test)]
pub fn strip_tree(conn: &str, node: &LayoutNode) -> LayoutNode {
    map_ids(node, &|id| strip(conn, id).unwrap_or(id).to_string())
}

/// One host's part of the workspace.
#[derive(Default)]
pub struct HostView {
    pub projects: Vec<ProjectData>,
    pub folders: Vec<FolderData>,
    /// Entries for `project_order` (projects and folders).
    pub order: Vec<String>,
    pub snapshots: Vec<(String, RemoteProjectSnapshot)>,
}

fn remote_project(conn: &str, id: &str, name: String, path: String, layout: Option<LayoutNode>) -> ProjectData {
    ProjectData {
        id: prefixed(conn, id),
        name,
        path,
        layout,
        terminal_names: HashMap::new(),
        hidden_terminals: HashMap::new(),
        worktree_info: None,
        worktree_ids: Vec::new(),
        folder_color: Default::default(),
        hooks: HooksConfig::default(),
        is_remote: true,
        connection_id: Some(conn.to_string()),
        service_terminals: HashMap::new(),
        default_shell: None,
        hook_terminals: HashMap::new(),
        pinned_slots: Vec::new(),
        pinned_layout: None,
        managed_runs: Default::default(),
    }
}

/// Terminals of the host that no project shows (and that run or can be
/// restored), as one stack of tabs.
pub fn loose_terminals_tree(conn: &str, projects: &[SharedProject], terminals: &[TerminalInfo]) -> Option<LayoutNode> {
    let shown: HashSet<String> = projects
        .iter()
        .filter_map(|p| p.layout.as_ref())
        .flat_map(|l| l.collect_terminal_ids())
        .collect();
    let mut leaves: Vec<LayoutNode> = terminals
        .iter()
        .filter(|t| (!t.exited || t.dormant) && !shown.contains(&t.terminal_id))
        .map(|t| {
            LayoutNode::new_terminal_with_ids(
                prefixed(conn, &format!("slot-{}", t.terminal_id)),
                prefixed(conn, &t.terminal_id),
            )
        })
        .collect();
    match leaves.len() {
        0 => None,
        1 => leaves.pop(),
        _ => Some(LayoutNode::Tabs {
            children: leaves,
            active_tab: 0,
        }),
    }
}

/// Build one host's projects, folders and order.
/// The project list a host's app reports, with its sidebar order: for a
/// host server older than this app, which keeps no list.
fn registry_of_state(state: &StateResponse) -> (Registry, Vec<String>) {
    let projects = state
        .projects
        .iter()
        .map(|p| {
            let mut record = ProjectRecord::new(p.id.clone(), p.name.clone(), p.path.clone());
            record.folder_color = p.folder_color;
            record.worktree_info = p.worktree_info.as_ref().map(|w| WorktreeMetadata {
                parent_project_id: w.parent_project_id.clone(),
                color_override: w.color_override,
                main_repo_path: String::new(),
                worktree_path: String::new(),
                branch_name: String::new(),
            });
            record.worktree_ids = p.worktree_ids.clone();
            record
        })
        .collect();
    let folders = state
        .folders
        .iter()
        .map(|f| FolderData {
            id: f.id.clone(),
            name: f.name.clone(),
            project_ids: f.project_ids.clone(),
            collapsed: false,
            folder_color: f.folder_color,
        })
        .collect();
    (
        Registry {
            projects,
            folders,
            revision: 0,
            removed: Vec::new(),
        },
        state.project_order.clone(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn host_view(
    conn: &str,
    host: &str,
    projects: &[SharedProject],
    registry: Option<&Registry>,
    order: &[String],
    terminals: &[TerminalInfo],
    state: Option<&StateResponse>,
) -> HostView {
    let mut view = HostView::default();
    // A host server older than this app keeps no list: its app's, where
    // one runs.
    let fallback = registry.is_none().then(|| state.map(registry_of_state)).flatten();
    let (registry, order) = match &fallback {
        Some((list, app_order)) => (Some(list), app_order.as_slice()),
        None => (registry, order),
    };
    let shared: HashMap<&str, &SharedProject> = projects.iter().map(|p| (p.id.as_str(), p)).collect();
    let records: HashMap<&str, &ProjectRecord> = registry
        .map(|r| r.projects.iter().map(|p| (p.id.as_str(), p)).collect())
        .unwrap_or_default();
    // Services and git status of the host's app, where one runs.
    let api: HashMap<&str, &notmux_core::api::ApiProject> = state
        .map(|s| s.projects.iter().map(|p| (p.id.as_str(), p)).collect())
        .unwrap_or_default();

    // The host server's list in its sidebar order (its folders included),
    // then what only has a tree (e.g. `notmux tui` workspaces).
    let mut ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(registry) = registry {
        let folder_ids: HashSet<&str> = registry.folders.iter().map(|f| f.id.as_str()).collect();
        let in_folder = |id: &str| registry.folders.iter().any(|f| f.project_ids.iter().any(|p| p == id));
        let tops: Vec<String> = registry
            .folders
            .iter()
            .map(|f| f.id.clone())
            .chain(
                registry
                    .projects
                    .iter()
                    .filter(|p| p.worktree_info.is_none() && !in_folder(&p.id))
                    .map(|p| p.id.clone()),
            )
            .collect();
        for entry in &notmux_layout::shared::arrange(&tops, order) {
            if let Some(folder) = registry.folders.iter().find(|f| &f.id == entry) {
                let members: Vec<String> = folder
                    .project_ids
                    .iter()
                    .filter(|id| shared.contains_key(id.as_str()) || records.contains_key(id.as_str()))
                    .cloned()
                    .collect();
                for id in &members {
                    if seen.insert(id.clone()) {
                        ids.push(id.clone());
                    }
                }
                view.folders.push(FolderData {
                    id: prefixed(conn, &folder.id),
                    name: folder.name.clone(),
                    project_ids: members.iter().map(|id| prefixed(conn, id)).collect(),
                    collapsed: false,
                    folder_color: folder.folder_color,
                });
                view.order.push(prefixed(conn, &folder.id));
            } else if !folder_ids.contains(entry.as_str())
                && (shared.contains_key(entry.as_str()) || records.contains_key(entry.as_str()))
                && seen.insert(entry.clone())
            {
                ids.push(entry.clone());
                view.order.push(prefixed(conn, entry));
            }
        }
        for p in &registry.projects {
            if seen.insert(p.id.clone()) {
                ids.push(p.id.clone());
                view.order.push(prefixed(conn, &p.id));
            }
        }
    }
    for p in projects {
        if seen.insert(p.id.clone()) {
            ids.push(p.id.clone());
            view.order.push(prefixed(conn, &p.id));
        }
    }

    for id in &ids {
        let server = shared.get(id.as_str()).copied();
        let record = records.get(id.as_str()).copied();
        let app = api.get(id.as_str()).copied();
        let name = record
            .map(|r| r.name.clone())
            .or_else(|| server.map(|s| s.name.clone()))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.clone());
        let path = record
            .map(|r| r.path.clone())
            .or_else(|| server.map(|s| s.path.clone()))
            .unwrap_or_default();
        let layout = server.and_then(|s| s.layout.as_ref()).map(|l| prefix_tree(conn, l));
        let mut project = remote_project(conn, id, name, path, layout);
        if let Some(server) = server {
            project.terminal_names = server
                .terminal_names
                .iter()
                .map(|(k, v)| (prefixed(conn, k), v.clone()))
                .collect();
            project.managed_runs = server
                .managed_runs
                .iter()
                .map(|(slot, run)| (prefixed(conn, slot), run.clone()))
                .collect();
        }
        if let Some(record) = record {
            project.folder_color = record.folder_color;
            project.worktree_info = record.worktree_info.as_ref().map(|wt| WorktreeMetadata {
                parent_project_id: prefixed(conn, &wt.parent_project_id),
                color_override: wt.color_override,
                main_repo_path: String::new(),
                worktree_path: String::new(),
                branch_name: String::new(),
            });
            project.worktree_ids = record.worktree_ids.iter().map(|w| prefixed(conn, w)).collect();
        }
        let services: Vec<ApiServiceInfo> = app
            .map(|a| {
                a.services
                    .iter()
                    .map(|s| {
                        let mut service = s.clone();
                        service.terminal_id = s.terminal_id.as_ref().map(|t| prefixed(conn, t));
                        service
                    })
                    .collect()
            })
            .unwrap_or_default();
        view.snapshots.push((
            project.id.clone(),
            RemoteProjectSnapshot {
                services,
                host: Some(host_name(host)),
                git_status: app.and_then(|a| a.git_status.clone()),
            },
        ));
        view.projects.push(project);
    }

    let loose = remote_project(
        conn,
        LOOSE_TERMINALS_ID,
        "Terminals".to_string(),
        String::new(),
        loose_terminals_tree(conn, projects, terminals),
    );
    view.order.push(loose.id.clone());
    view.projects.push(loose);
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(slot: &str, terminal: &str) -> LayoutNode {
        LayoutNode::new_terminal_with_ids(slot, terminal)
    }

    fn shared(id: &str, terminals: &[&str]) -> SharedProject {
        let leaves: Vec<LayoutNode> = terminals.iter().map(|t| leaf(&format!("s-{t}"), t)).collect();
        SharedProject {
            id: id.into(),
            name: format!("name-{id}"),
            path: format!("/srv/{id}"),
            layout: Some(LayoutNode::Tabs {
                children: leaves,
                active_tab: 0,
            }),
            terminal_names: HashMap::from([(terminals[0].to_string(), "main".to_string())]),
            managed_runs: HashMap::new(),
            revision: 3,
        }
    }

    fn info(id: &str, exited: bool, dormant: bool) -> TerminalInfo {
        TerminalInfo {
            terminal_id: id.into(),
            exited,
            dormant,
            ..Default::default()
        }
    }

    #[test]
    fn ids_round_trip_through_the_prefix() {
        let tree = LayoutNode::Split {
            direction: crate::workspace::state::SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![leaf("s1", "t1"), LayoutNode::Board { slot_id: "b".into() }],
        };
        let shown = prefix_tree("me@box", &tree);
        assert_eq!(shown.collect_terminal_ids(), vec!["remote:me@box:t1".to_string()]);
        assert!(shown.find_pane_path("remote:me@box:b").is_some());
        let back = strip_tree("me@box", &shown);
        assert_eq!(back.collect_terminal_ids(), vec!["t1".to_string()]);
        assert_eq!(back.collect_slot_ids(), vec!["s1".to_string(), "b".to_string()]);
        assert_eq!(strip("me@box", "remote:me@box:x:y"), Some("x:y"));
        assert_eq!(strip("me@box", "remote:me@boxer:x"), None);
    }

    #[test]
    fn connection_ids_hold_no_separator() {
        assert_eq!(connection_id("me@box.lan"), "me@box.lan");
        assert_eq!(connection_id("[::1]:22"), "___1__22");
        assert_eq!(host_name("me@box.lan"), "box.lan");
    }

    #[test]
    fn terminals_in_no_project_form_the_terminals_entry() {
        let projects = vec![shared("p1", &["t1"])];
        let terminals = vec![
            info("t1", false, false),
            info("loose", false, false),
            info("gone", true, false),
            info("restorable", true, true),
        ];
        let tree = loose_terminals_tree("c", &projects, &terminals);
        let ids = tree.map(|t| t.collect_terminal_ids()).unwrap_or_default();
        assert_eq!(ids, vec!["remote:c:loose".to_string(), "remote:c:restorable".to_string()]);
        assert!(loose_terminals_tree("c", &projects, &[info("t1", false, false)]).is_none());
    }

    #[test]
    fn without_the_app_the_servers_projects_show_in_its_order_then_terminals() {
        let projects = vec![shared("p1", &["t1"]), shared("p2", &["t2"])];
        let view = host_view("c", "me@box", &projects, None, &[], &[], None);
        assert_eq!(
            view.order,
            vec!["remote:c:p1".to_string(), "remote:c:p2".to_string(), "remote:c:@terminals".to_string()]
        );
        let p1 = &view.projects[0];
        assert!(p1.is_remote);
        assert_eq!(p1.connection_id.as_deref(), Some("c"));
        assert_eq!(p1.path, "/srv/p1");
        assert_eq!(p1.terminal_names.get("remote:c:t1").map(String::as_str), Some("main"));
        assert_eq!(view.projects[2].name, "Terminals");
        assert!(view.folders.is_empty());
        assert_eq!(view.snapshots[0].1.host.as_deref(), Some("box"));
    }

    #[test]
    fn an_older_host_server_shows_its_apps_folders_and_order() -> Result<(), serde_json::Error> {
        let projects = vec![shared("p1", &["t1"]), shared("p2", &["t2"])];
        let state: StateResponse = serde_json::from_value(serde_json::json!({
            "state_version": 1,
            "projects": [
                {"id": "p2", "name": "two", "path": "/srv/p2", "show_in_overview": true, "layout": null,
                 "terminal_names": {}, "folder_color": "red"},
                {"id": "p1", "name": "one", "path": "/srv/p1", "show_in_overview": true, "layout": null, "terminal_names": {}}
            ],
            "focused_project_id": null,
            "fullscreen_terminal": null,
            "project_order": ["f1", "p1"],
            "folders": [{"id": "f1", "name": "Work", "project_ids": ["p2"]}]
        }))?;
        let view = host_view("c", "box", &projects, None, &[], &[], Some(&state));
        assert_eq!(view.folders.first().map(|f| f.name.as_str()), Some("Work"));
        assert_eq!(view.order.first().map(String::as_str), Some("remote:c:f1"));
        Ok(())
    }

    #[test]
    fn the_servers_list_folders_and_order_come_first() -> Result<(), serde_json::Error> {
        let projects = vec![shared("p1", &["t1"]), shared("p2", &["t2"]), shared("dir:/x", &["t3"])];
        let registry: Registry = serde_json::from_value(serde_json::json!({
            "projects": [
                {"id": "p2", "name": "two", "path": "/srv/p2", "folder_color": "red"},
                {"id": "p1", "name": "one", "path": "/srv/p1"}
            ],
            "folders": [{"id": "f1", "name": "Work", "project_ids": ["p2"]}],
            "revision": 4
        }))?;
        // The host's app runs: its services show.
        let state: StateResponse = serde_json::from_value(serde_json::json!({
            "state_version": 1,
            "projects": [
                {"id": "p2", "name": "two", "path": "/srv/p2", "show_in_overview": true, "layout": null,
                 "terminal_names": {}, "services": [
                    {"name": "web", "status": "running", "terminal_id": "svc", "ports": [], "exit_code": null, "kind": "notmux", "is_extra": false}
                 ]}
            ],
            "focused_project_id": null,
            "fullscreen_terminal": null
        }))?;
        let order = vec!["f1".to_string(), "p1".to_string()];
        let view = host_view("c", "box", &projects, Some(&registry), &order, &[], Some(&state));
        assert_eq!(
            view.order,
            vec![
                "remote:c:f1".to_string(),
                "remote:c:p1".to_string(),
                "remote:c:dir:/x".to_string(),
                "remote:c:@terminals".to_string()
            ]
        );
        assert_eq!(view.folders[0].project_ids, vec!["remote:c:p2".to_string()]);
        let ids: Vec<&str> = view.projects.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["remote:c:p2", "remote:c:p1", "remote:c:dir:/x", "remote:c:@terminals"]);
        assert_eq!(view.projects[0].name, "two");
        assert_eq!(view.projects[0].folder_color, notmux_core::theme::FolderColor::Red);
        let services = &view.snapshots[0].1.services;
        assert_eq!(services[0].terminal_id.as_deref(), Some("remote:c:svc"));
        Ok(())
    }
}
