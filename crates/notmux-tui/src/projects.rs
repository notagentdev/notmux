//! The project list for the TUI, as the session server keeps it for every
//! client (`notmux_state::registry`) with each project's tree on the server.
//! The sidebar lists them like the app — folders with their projects,
//! worktrees under their main project — in the server's order.

use crate::layout::{Node, PaneRef, Tab};
use notmux_core::theme::FolderColor;
use notmux_core::types::SplitDirection;
use notmux_layout::LayoutNode;
use notmux_layout::shared::SharedProject;
use notmux_state::registry::{ProjectRecord, Registry};
use std::collections::HashMap;

/// One project as the sidebar shows it.
#[derive(Clone, Debug)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub color: FolderColor,
    /// Worktree projects sit under their main project.
    pub depth: u8,
    /// A worktree's main project.
    pub parent: Option<String>,
    pub worktrees: usize,
    /// Its worktrees are folded away (the session server's, shared with
    /// the app).
    pub collapsed: bool,
    /// The terminals of the app's layout, in layout order.
    pub terminals: Vec<String>,
    /// The terminals of its folded worktrees: their agents' state shows on
    /// this row, as in herdr.
    pub folded_terminals: Vec<String>,
    /// Names the user gave its terminals.
    pub terminal_names: HashMap<String, String>,
    pub layout: Option<LayoutNode>,
    /// The layout serialized, to notice changes.
    layout_json: String,
}

impl Project {
    /// A project the session server keeps that the app does not list (a
    /// `notmux tui` workspace of its own).
    pub fn from_shared(shared: &notmux_layout::shared::SharedProject) -> Self {
        let mut terminals = Vec::new();
        if let Some(layout) = &shared.layout {
            terminal_ids(layout, &mut terminals);
        }
        Self {
            id: shared.id.clone(),
            name: shared.name.clone(),
            path: shared.path.clone(),
            color: FolderColor::default(),
            depth: 0,
            parent: None,
            worktrees: 0,
            collapsed: false,
            terminals,
            folded_terminals: Vec::new(),
            terminal_names: shared.terminal_names.clone(),
            layout: shared.layout.clone(),
            layout_json: serde_json::to_string(&shared.layout).unwrap_or_default(),
        }
    }
}

impl PartialEq for Project {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.path == other.path
            && self.color == other.color
            && self.depth == other.depth
            && self.parent == other.parent
            && self.worktrees == other.worktrees
            && self.collapsed == other.collapsed
            && self.terminals == other.terminals
            && self.folded_terminals == other.folded_terminals
            && self.terminal_names == other.terminal_names
            && self.layout_json == other.layout_json
    }
}

/// A row of the projects list.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Folder { id: String, name: String, color: FolderColor, collapsed: bool },
    Project(Project),
    /// Another machine: its projects follow (as the app shows a remote
    /// host's projects).
    Machine { name: String },
}

/// Separates a machine from a project id in a key (never in a host name or
/// an id).
const KEY_SEPARATOR: char = '\u{1f}';

/// How this client names machine `host`'s project `id` (workspaces,
/// sidebar, menus): the id itself on this machine (`host: None`),
/// `@host␟id` on another, so ids of two machines never meet.
pub fn key(host: Option<&str>, id: &str) -> String {
    match host {
        None => id.to_string(),
        Some(host) => format!("@{host}{KEY_SEPARATOR}{id}"),
    }
}

/// The machine (`None`: this one) and the project id of a key.
pub fn split_key(key: &str) -> (Option<&str>, &str) {
    match key.strip_prefix('@').and_then(|rest| rest.split_once(KEY_SEPARATOR)) {
        Some((host, id)) => (Some(host), id),
        None => (None, key),
    }
}

/// The project id of a key, on its machine.
pub fn raw_id(key: &str) -> &str {
    split_key(key).1
}

/// Another machine's rows as this client names them: every id a key of
/// `host`.
pub fn keyed_rows(rows: &[Row], host: &str) -> Vec<Row> {
    let k = |id: &str| key(Some(host), id);
    rows.iter()
        .map(|row| match row {
            Row::Folder { id, name, color, collapsed } => Row::Folder {
                id: k(id),
                name: name.clone(),
                color: *color,
                collapsed: *collapsed,
            },
            Row::Project(p) => {
                let mut p = p.clone();
                p.id = k(&p.id);
                p.parent = p.parent.as_deref().map(k);
                Row::Project(p)
            }
            Row::Machine { name } => Row::Machine { name: name.clone() },
        })
        .collect()
}

/// The server's project list, trees, sidebar order and folded worktrees,
/// arranged as sidebar rows.
#[derive(Default)]
pub struct Projects {
    registry: Registry,
    /// The server's tree of each project that has one.
    trees: HashMap<String, SharedProject>,
    /// The server's sidebar order.
    order: Vec<String>,
    /// The server's projects with folded worktrees.
    collapsed: Vec<String>,
    pub rows: Vec<Row>,
    /// The top-level entries (project and folder ids) as shown.
    pub top: Vec<String>,
}

fn terminal_ids(node: &LayoutNode, out: &mut Vec<String>) {
    match node {
        LayoutNode::Terminal { terminal_id: Some(id), .. } => out.push(id.clone()),
        LayoutNode::Split { children, .. } | LayoutNode::Tabs { children, .. } => {
            for child in children {
                terminal_ids(child, out);
            }
        }
        _ => {}
    }
}

/// The top-level entries of the registry (folders and the main projects
/// no folder holds) in the server's `order`.
pub fn top_level(registry: &Registry, order: &[String]) -> Vec<String> {
    let in_folder = |id: &str| registry.folders.iter().any(|f| f.project_ids.iter().any(|p| p == id));
    let shown: Vec<String> = registry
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
    notmux_layout::shared::arrange(&shown, order)
}

/// The sidebar rows: the top-level entries in the server's `order`; a
/// folder lists its projects; worktrees follow their main project unless it
/// is in `collapsed`.
pub fn rows(
    registry: &Registry,
    trees: &HashMap<String, SharedProject>,
    order: &[String],
    collapsed: &[String],
) -> Vec<Row> {
    let find = |id: &str| registry.project(id);
    // A project and, under it, its worktrees (folded into its row).
    let add = |out: &mut Vec<Row>, id: &str, depth: u8| {
        let Some(p) = find(id) else {
            return;
        };
        let mut row = project_row(p, trees.get(&p.id), depth);
        let worktrees: Vec<Project> = p
            .worktree_ids
            .iter()
            .filter_map(|wt| find(wt))
            .map(|w| project_row(w, trees.get(&w.id), depth + 1))
            .collect();
        row.collapsed = !worktrees.is_empty() && collapsed.contains(&p.id);
        if row.collapsed {
            row.folded_terminals = worktrees.iter().flat_map(|w| w.terminals.iter().cloned()).collect();
            out.push(Row::Project(row));
        } else {
            out.push(Row::Project(row));
            out.extend(worktrees.into_iter().map(Row::Project));
        }
    };
    let mut out = Vec::new();
    for id in &top_level(registry, order) {
        if let Some(folder) = registry.folders.iter().find(|f| &f.id == id) {
            out.push(Row::Folder {
                id: folder.id.clone(),
                name: folder.name.clone(),
                color: folder.folder_color,
                collapsed: folder.collapsed,
            });
            if !folder.collapsed {
                for pid in &folder.project_ids {
                    add(&mut out, pid, 1);
                }
            }
        } else if find(id).is_some_and(|p| p.worktree_info.is_none()) {
            add(&mut out, id, 0);
        }
    }
    out
}

fn project_row(p: &ProjectRecord, tree: Option<&SharedProject>, depth: u8) -> Project {
    let layout = tree.and_then(|t| t.layout.clone());
    let mut terminals = Vec::new();
    if let Some(layout) = &layout {
        terminal_ids(layout, &mut terminals);
    }
    terminals.retain(|t| !p.hidden_terminals.get(t).copied().unwrap_or(false));
    Project {
        id: p.id.clone(),
        name: p.name.clone(),
        path: p.path.clone(),
        color: p.folder_color,
        depth,
        parent: p.worktree_info.as_ref().map(|w| w.parent_project_id.clone()),
        worktrees: p.worktree_ids.len(),
        collapsed: false,
        terminals,
        folded_terminals: Vec::new(),
        terminal_names: tree.map(|t| t.terminal_names.clone()).unwrap_or_default(),
        layout_json: layout
            .as_ref()
            .and_then(|l| serde_json::to_string(l).ok())
            .unwrap_or_default(),
        layout,
    }
}

impl Projects {
    /// The server's project list; `true` when the rows changed.
    pub fn set_registry(&mut self, registry: Registry) -> bool {
        self.registry = registry;
        self.arrange()
    }

    /// Every tree of the server (a listing); `true` when the rows changed.
    pub fn set_trees(&mut self, trees: &HashMap<String, SharedProject>) -> bool {
        self.trees = trees.clone();
        self.arrange()
    }

    /// A project's new tree; `true` when the rows changed.
    pub fn set_tree(&mut self, tree: &SharedProject) -> bool {
        self.trees.insert(tree.id.clone(), tree.clone());
        self.arrange()
    }

    /// A project's tree is gone; `true` when the rows changed.
    pub fn remove_tree(&mut self, id: &str) -> bool {
        self.trees.remove(id).is_some() && self.arrange()
    }

    /// The server's sidebar order; `true` when the rows changed.
    pub fn set_order(&mut self, order: Vec<String>) -> bool {
        if order == self.order {
            return false;
        }
        self.order = order;
        self.arrange()
    }

    /// The server's projects with folded worktrees; `true` when the rows
    /// changed.
    pub fn set_collapsed(&mut self, collapsed: Vec<String>) -> bool {
        if collapsed == self.collapsed {
            return false;
        }
        self.collapsed = collapsed;
        self.arrange()
    }

    /// The folded worktrees with `id`'s folded or unfolded, sorted as the
    /// app sends them.
    pub fn toggled_collapsed(&self, id: &str) -> Vec<String> {
        let mut collapsed: Vec<String> = self.collapsed.iter().filter(|c| *c != id).cloned().collect();
        if !self.collapsed.iter().any(|c| c == id) {
            collapsed.push(id.to_string());
        }
        collapsed.sort();
        collapsed
    }

    fn arrange(&mut self) -> bool {
        let rows = rows(&self.registry, &self.trees, &self.order, &self.collapsed);
        self.top = top_level(&self.registry, &self.order);
        if rows == self.rows {
            return false;
        }
        self.rows = rows;
        true
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.rows.iter().find_map(|r| match r {
            Row::Project(p) if p.id == id => Some(p),
            _ => None,
        })
    }
}

/// The app's layout of a project as the TUI's tree, keeping only terminals
/// `live` accepts (on the local server): splits keep their direction and
/// sizes, tab groups become stacks (one tab per terminal, the app's active
/// tab shown). One tree, as there is no tab bar above it.
pub fn tabs(layout: &LayoutNode, host: &str, live: &dyn Fn(&str) -> bool) -> Vec<Tab> {
    let Some(root) = convert(layout, host, live) else {
        return Vec::new();
    };
    let focus = match &root {
        Node::Stack { tabs, active } => tabs.get(*active).and_then(|tab| tab.panes().into_iter().next()),
        other => other.panes().into_iter().next(),
    };
    focus
        .map(|focus| Tab {
            name: "1".into(),
            named: false,
            root,
            focus,
            zoom: false,
        })
        .into_iter()
        .collect()
}

fn convert(node: &LayoutNode, host: &str, live: &dyn Fn(&str) -> bool) -> Option<Node> {
    match node {
        LayoutNode::Terminal { terminal_id: Some(id), .. } if live(id) => Some(Node::leaf(PaneRef {
            host: host.to_string(),
            id: id.clone(),
        })),
        // The project's kanban board: a pane addressed by its slot id.
        LayoutNode::Board { slot_id } => Some(Node::leaf(PaneRef {
            host: host.to_string(),
            id: slot_id.clone(),
        })),
        LayoutNode::Tabs { children, active_tab } => {
            // Each tab as it is, a split too (the app shows it in its tab).
            let mut tabs = Vec::new();
            let mut shown = 0;
            for (i, child) in children.iter().enumerate() {
                if let Some(node) = convert(child, host, live) {
                    if i == *active_tab {
                        shown = tabs.len();
                    }
                    tabs.push(node);
                }
            }
            match tabs.len() {
                0 => None,
                1 => tabs.into_iter().next(),
                n => Some(Node::Stack {
                    tabs,
                    active: shown.min(n - 1),
                }),
            }
        }
        LayoutNode::Split { direction, sizes, children } => {
            // Fold n children into nested binary splits with the app's sizes.
            let parts: Vec<(f32, Node)> = children
                .iter()
                .enumerate()
                .filter_map(|(i, c)| convert(c, host, live).map(|n| (sizes.get(i).copied().unwrap_or(1.0).max(0.01), n)))
                .collect();
            // App: Horizontal = stacked, Vertical = side by side.
            let vertical = *direction == SplitDirection::Vertical;
            fold(parts, vertical)
        }
        _ => None,
    }
}

fn fold(mut parts: Vec<(f32, Node)>, vertical: bool) -> Option<Node> {
    if parts.len() <= 1 {
        return parts.pop().map(|(_, n)| n);
    }
    let (first_size, first) = parts.remove(0);
    let rest_size: f32 = parts.iter().map(|(s, _)| *s).sum();
    let second = fold(parts, vertical)?;
    Some(Node::Split {
        vertical,
        ratio: first_size / (first_size + rest_size),
        first: Box::new(first),
        second: Box::new(second),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notmux_state::WorkspaceData;

    /// The registry and trees the server takes from this workspace.
    fn server_view(data: &WorkspaceData) -> (Registry, HashMap<String, SharedProject>) {
        let trees = data
            .projects
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    SharedProject {
                        id: p.id.clone(),
                        name: p.name.clone(),
                        path: p.path.clone(),
                        layout: p.layout.clone(),
                        terminal_names: p.terminal_names.clone(),
                        managed_runs: p.managed_runs.clone(),
                        revision: 0,
                    },
                )
            })
            .collect();
        (Registry::of(data), trees)
    }

    const WORKSPACE: &str = r#"{
      "version": 1,
      "projects": [
        {"id": "p1", "name": "app", "path": "/src/app",
         "layout": {"type": "split", "direction": "vertical", "sizes": [70.0, 30.0], "children": [
            {"type": "terminal", "terminal_id": "t1"},
            {"type": "tabs", "active_tab": 1, "children": [
               {"type": "terminal", "terminal_id": "t2"},
               {"type": "terminal", "terminal_id": "t3"}]}]},
         "terminal_names": {"t1": "server"}, "worktree_ids": ["w1"]},
        {"id": "w1", "name": "app-feat", "path": "/src/app-feat",
         "layout": {"type": "terminal", "terminal_id": "t4"},
         "worktree_info": {"parent_project_id": "p1"}},
        {"id": "p2", "name": "docs", "path": "/src/docs"}
      ],
      "project_order": ["f1", "p1"],
      "folders": [{"id": "f1", "name": "Work", "project_ids": ["p2"]}]
    }"#;

    #[test]
    fn rows_follow_the_app_sidebar_order() -> Result<(), String> {
        let data: WorkspaceData = serde_json::from_str(WORKSPACE).map_err(|e| e.to_string())?;
        let (registry, trees) = server_view(&data);
        let rows = rows(&registry, &trees, &[], &[]);
        assert_eq!(names(&rows), vec!["folder Work", "  docs", "app", "  app-feat"]);
        let Some(Row::Project(app)) = rows.get(2) else {
            return Err("no app row".into());
        };
        assert_eq!(app.terminals, vec!["t1", "t2", "t3"]);
        assert_eq!(app.worktrees, 1);
        Ok(())
    }

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Folder { name, .. } => format!("folder {name}"),
                Row::Project(p) => format!("{}{}", "  ".repeat(usize::from(p.depth)), p.name),
                Row::Machine { name } => format!("machine {name}"),
            })
            .collect()
    }

    /// The server's order arranges the top-level entries; worktrees and a
    /// folder's projects move with their entry.
    #[test]
    fn the_server_order_arranges_the_top_level_entries() -> Result<(), String> {
        let data: WorkspaceData = serde_json::from_str(WORKSPACE).map_err(|e| e.to_string())?;
        let (registry, trees) = server_view(&data);
        let order = vec!["p1".to_string(), "f1".to_string()];
        assert_eq!(top_level(&registry, &order), order);
        assert_eq!(
            names(&rows(&registry, &trees, &order, &[])),
            vec!["app", "  app-feat", "folder Work", "  docs"]
        );
        Ok(())
    }

    /// A folded main project hides its worktrees and carries their
    /// terminals; a project without worktrees never folds.
    #[test]
    fn folded_worktrees_go_into_their_main_project_row() -> Result<(), String> {
        let data: WorkspaceData = serde_json::from_str(WORKSPACE).map_err(|e| e.to_string())?;
        let (registry, trees) = server_view(&data);
        let collapsed = vec!["p1".to_string(), "p2".to_string()];
        let rows = rows(&registry, &trees, &[], &collapsed);
        assert_eq!(names(&rows), vec!["folder Work", "  docs", "app"]);
        let Some(Row::Project(app)) = rows.get(2) else {
            return Err("no app row".into());
        };
        assert!(app.collapsed);
        assert_eq!(app.folded_terminals, vec!["t4"]);
        let Some(Row::Project(docs)) = rows.get(1) else {
            return Err("no docs row".into());
        };
        assert!(!docs.collapsed);
        Ok(())
    }

    #[test]
    fn keys_name_another_machines_projects_apart() -> Result<(), String> {
        assert_eq!(key(None, "p1"), "p1");
        let remote = key(Some("me@box"), "dir:/srv/x");
        assert_eq!(split_key(&remote), (Some("me@box"), "dir:/srv/x"));
        assert_eq!(split_key("tui:1"), (None, "tui:1"));
        assert_eq!(raw_id(&remote), "dir:/srv/x");
        let data: WorkspaceData = serde_json::from_str(WORKSPACE).map_err(|e| e.to_string())?;
        let (registry, trees) = server_view(&data);
        let rows = keyed_rows(&rows(&registry, &trees, &[], &[]), "box");
        let Some(Row::Project(feat)) = rows.get(3) else {
            return Err("no worktree row".into());
        };
        assert_eq!(split_key(&feat.id), (Some("box"), "w1"));
        assert_eq!(feat.parent.as_deref().map(split_key), Some((Some("box"), "p1")));
        Ok(())
    }

    #[test]
    fn toggling_a_group_folds_or_unfolds_it_sorted() {
        let mut projects = Projects {
            collapsed: vec!["b".to_string()],
            ..Projects::default()
        };
        assert_eq!(projects.toggled_collapsed("a"), vec!["a", "b"]);
        assert_eq!(projects.toggled_collapsed("b"), Vec::<String>::new());
        projects.collapsed = Vec::new();
        assert_eq!(projects.toggled_collapsed("a"), vec!["a"]);
    }

    #[test]
    fn the_app_layout_becomes_tabs_with_its_live_terminals() -> Result<(), String> {
        let data: WorkspaceData = serde_json::from_str(WORKSPACE).map_err(|e| e.to_string())?;
        let layout = data.projects[0].layout.clone().ok_or("no layout")?;
        let all = tabs(&layout, "local", &|_| true);
        assert_eq!(all.len(), 1);
        let ids: Vec<String> = all[0].root.panes().into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["t1", "t2", "t3"]);
        match &all[0].root {
            Node::Split { vertical, ratio, second, .. } => {
                assert!(*vertical);
                assert!((ratio - 0.7).abs() < 1e-6);
                // The tab group is a stack showing its active tab (t3).
                assert!(matches!(second.as_ref(), Node::Stack { tabs, active: 1 } if tabs.len() == 2));
            }
            _ => return Err("expected a split".into()),
        }
        // Only t1 on the server: a single pane.
        let some = tabs(&layout, "local", &|id| id == "t1");
        assert_eq!(some[0].root.panes().len(), 1);
        assert!(tabs(&layout, "local", &|_| false).is_empty());
        Ok(())
    }

    #[test]
    fn a_split_kept_as_one_tab_stays_a_split_in_its_tab() -> Result<(), String> {
        let terminal = |id: &str| LayoutNode::Terminal {
            slot_id: id.to_string(),
            terminal_id: Some(id.to_string()),
            minimized: false,
            detached: false,
            shell_type: Default::default(),
            zoom_level: 1.0,
        };
        let layout = LayoutNode::Tabs {
            children: vec![
                terminal("a"),
                LayoutNode::Split {
                    direction: SplitDirection::Vertical,
                    sizes: vec![50.0, 50.0],
                    children: vec![terminal("b"), terminal("c")],
                },
            ],
            active_tab: 1,
        };
        let all = tabs(&layout, "local", &|_| true);
        let root = &all.first().ok_or("no tab")?.root;
        let Node::Stack { tabs, active: 1 } = root else {
            return Err(format!("expected a stack showing its group, got {root:?}"));
        };
        assert!(matches!(tabs.as_slice(), [Node::Pane { .. }, Node::Split { vertical: true, .. }]));
        // The shown group's first pane has the focus.
        assert_eq!(all[0].focus.id, "b");
        Ok(())
    }
}
