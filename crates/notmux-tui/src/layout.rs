//! Workspaces of tabs of split panes. The layout is plain data: it is saved
//! on the server (as an opaque client layout) and restored on the next
//! attach.

use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A terminal on one of the connected machines.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PaneRef {
    pub host: String,
    pub id: String,
}

impl PaneRef {
    /// Key for maps saved as JSON objects.
    pub fn key(&self) -> String {
        format!("{}/{}", self.host, self.id)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Pane {
        pane: PaneRef,
    },
    /// `vertical`: side by side (split right); otherwise stacked.
    Split {
        vertical: bool,
        ratio: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    /// Whether moving this way crosses vertical separators.
    pub fn horizontal(self) -> bool {
        matches!(self, Direction::Left | Direction::Right)
    }
}

/// A split's separator, where it sits and the split's whole area, so a
/// mouse drag can set the ratio. `path`: `false` = first child, `true` =
/// second, from the root.
#[derive(Clone, Debug, PartialEq)]
pub struct SplitHandle {
    pub separator: Rect,
    pub area: Rect,
    pub vertical: bool,
    pub path: Vec<bool>,
}

/// Placed panes and the separators between them.
#[derive(Default, Debug)]
pub struct Placement {
    pub panes: Vec<(PaneRef, Rect)>,
    pub splits: Vec<SplitHandle>,
}

/// Ratio bounds for splits.
const MIN_RATIO: f32 = 0.1;
const MAX_RATIO: f32 = 0.9;

impl Node {
    pub fn leaf(pane: PaneRef) -> Self {
        Node::Pane { pane }
    }

    pub fn panes(&self) -> Vec<PaneRef> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<PaneRef>) {
        match self {
            Node::Pane { pane } => out.push(pane.clone()),
            Node::Split { first, second, .. } => {
                first.collect(out);
                second.collect(out);
            }
        }
    }

    pub fn contains(&self, target: &PaneRef) -> bool {
        match self {
            Node::Pane { pane } => pane == target,
            Node::Split { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    /// Split the pane `target`, putting `new` after it. `false` when the
    /// target is not in this tree.
    pub fn split(&mut self, target: &PaneRef, new: PaneRef, vertical: bool) -> bool {
        match self {
            Node::Pane { pane } if pane == target => {
                let old = Node::leaf(pane.clone());
                *self = Node::Split {
                    vertical,
                    ratio: 0.5,
                    first: Box::new(old),
                    second: Box::new(Node::leaf(new)),
                };
                true
            }
            Node::Pane { .. } => false,
            Node::Split { first, second, .. } => {
                first.split(target, new.clone(), vertical) || second.split(target, new, vertical)
            }
        }
    }

    /// Exchange the places of two panes of this tree.
    pub fn swap(&mut self, a: &PaneRef, b: &PaneRef) {
        match self {
            Node::Pane { pane } => {
                if pane == a {
                    *pane = b.clone();
                } else if pane == b {
                    *pane = a.clone();
                }
            }
            Node::Split { first, second, .. } => {
                first.swap(a, b);
                second.swap(a, b);
            }
        }
    }

    /// Move the nearest separator of the right orientation around `target`
    /// by `delta` (positive: right/down). `false` when there is none.
    pub fn resize(&mut self, target: &PaneRef, vertical: bool, delta: f32) -> bool {
        let Node::Split {
            vertical: own,
            ratio,
            first,
            second,
        } = self
        else {
            return false;
        };
        let child = if first.contains(target) {
            first
        } else if second.contains(target) {
            second
        } else {
            return false;
        };
        if child.resize(target, vertical, delta) {
            return true;
        }
        if *own != vertical {
            return false;
        }
        *ratio = (*ratio + delta).clamp(MIN_RATIO, MAX_RATIO);
        true
    }

    /// The split at `path` (see [`SplitHandle`]).
    pub fn at_path_mut(&mut self, path: &[bool]) -> Option<&mut Node> {
        let Some((step, rest)) = path.split_first() else {
            return Some(self);
        };
        match self {
            Node::Split { first, second, .. } => {
                if *step { second } else { first }.at_path_mut(rest)
            }
            Node::Pane { .. } => None,
        }
    }

    /// The tree without the panes `keep` rejects; splits with one side left
    /// collapse into that side. `None` when nothing is left.
    pub fn retain(self, keep: &impl Fn(&PaneRef) -> bool) -> Option<Node> {
        match self {
            Node::Pane { pane } => keep(&pane).then_some(Node::Pane { pane }),
            Node::Split {
                vertical,
                ratio,
                first,
                second,
            } => match (first.retain(keep), second.retain(keep)) {
                (Some(a), Some(b)) => Some(Node::Split {
                    vertical,
                    ratio,
                    first: Box::new(a),
                    second: Box::new(b),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
        }
    }

    /// Place the panes in `area` with `gap` cells (0 or 1) between
    /// siblings. Without a gap, the separator handle covers the two
    /// touching edges (where bordered panes draw their frames).
    pub fn place(&self, area: Rect, gap: u16, out: &mut Placement) {
        self.place_at(area, gap.min(1), out, &mut Vec::new());
    }

    fn place_at(&self, area: Rect, gap: u16, out: &mut Placement, path: &mut Vec<bool>) {
        match self {
            Node::Pane { pane } => out.panes.push((pane.clone(), area)),
            Node::Split {
                vertical,
                ratio,
                first,
                second,
            } => {
                let total = if *vertical { area.width } else { area.height };
                if total < 2 + gap {
                    // No room to split: the first side takes it all.
                    path.push(false);
                    first.place_at(area, gap, out, path);
                    path.pop();
                    return;
                }
                let a = split_point(total, gap, *ratio);
                let b = total - a - gap;
                // The handle: the separator cell, or both touching edges.
                let (handle_start, handle_len) = if gap == 1 { (a, 1) } else { (a - 1, 2) };
                let (first_area, separator, second_area) = if *vertical {
                    (
                        Rect::new(area.x, area.y, a, area.height),
                        Rect::new(area.x + handle_start, area.y, handle_len, area.height),
                        Rect::new(area.x + a + gap, area.y, b, area.height),
                    )
                } else {
                    (
                        Rect::new(area.x, area.y, area.width, a),
                        Rect::new(area.x, area.y + handle_start, area.width, handle_len),
                        Rect::new(area.x, area.y + a + gap, area.width, b),
                    )
                };
                out.splits.push(SplitHandle {
                    separator,
                    area,
                    vertical: *vertical,
                    path: path.clone(),
                });
                path.push(false);
                first.place_at(first_area, gap, out, path);
                path.pop();
                path.push(true);
                second.place_at(second_area, gap, out, path);
                path.pop();
            }
        }
    }
}

/// Cells of the first side of a split of `total` cells with `gap`
/// separator cells.
fn split_point(total: u16, gap: u16, ratio: f32) -> u16 {
    let ratio = ratio.clamp(MIN_RATIO, MAX_RATIO);
    let usable = total - gap;
    ((f32::from(usable) * ratio).round() as u16).clamp(1, usable - 1)
}

/// The ratio that puts a split's boundary at `position` (a column for a
/// vertical split, a row otherwise) inside the split's `area`.
pub fn ratio_at(area: Rect, vertical: bool, position: u16) -> f32 {
    let (start, total) = if vertical {
        (area.x, area.width)
    } else {
        (area.y, area.height)
    };
    if total < 2 {
        return 0.5;
    }
    let offset = position.saturating_sub(start).min(total);
    (f32::from(offset) / f32::from(total)).clamp(MIN_RATIO, MAX_RATIO)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub name: String,
    /// The user gave the name; otherwise it follows the focused program.
    #[serde(default)]
    pub named: bool,
    pub root: Node,
    pub focus: PaneRef,
    #[serde(default)]
    pub zoom: bool,
}

impl Tab {
    fn new(name: String, pane: PaneRef) -> Self {
        Self {
            name,
            named: false,
            root: Node::leaf(pane.clone()),
            focus: pane,
            zoom: false,
        }
    }
}

/// A project container: one per repository, task or investigation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub name: String,
    #[serde(default)]
    pub named: bool,
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub active: usize,
    /// The directory the workspace was created in; new terminals start
    /// there when no focused terminal has one.
    #[serde(default)]
    pub cwd: Option<String>,
}

impl Workspace {
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn panes(&self) -> Vec<PaneRef> {
        self.tabs.iter().flat_map(|t| t.root.panes()).collect()
    }

    /// A tab name not used in this workspace yet: "1", "2", …
    pub fn next_tab_name(&self) -> String {
        (1..)
            .map(|n: usize| n.to_string())
            .find(|name| self.tabs.iter().all(|t| &t.name != name))
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub workspaces: Vec<Workspace>,
    #[serde(default)]
    pub active: usize,
    /// Names the user gave panes, by [`PaneRef::key`].
    #[serde(default)]
    pub pane_names: BTreeMap<String, String>,
}

/// The layout before workspaces existed: one list of tabs.
#[derive(Deserialize)]
struct LegacyLayout {
    tabs: Vec<Tab>,
    #[serde(default)]
    active: usize,
}

impl Layout {
    /// Parse a saved layout, also one saved before workspaces existed.
    pub fn from_json(json: &str) -> Option<Layout> {
        if let Ok(layout) = serde_json::from_str::<Layout>(json) {
            return Some(layout);
        }
        let legacy = serde_json::from_str::<LegacyLayout>(json).ok()?;
        Some(Layout {
            workspaces: vec![Workspace {
                name: "1".into(),
                named: false,
                active: legacy.active,
                tabs: legacy.tabs,
                cwd: None,
            }],
            active: 0,
            pane_names: BTreeMap::new(),
        })
    }

    pub fn workspace(&self) -> Option<&Workspace> {
        self.workspaces.get(self.active)
    }

    pub fn workspace_mut(&mut self) -> Option<&mut Workspace> {
        self.workspaces.get_mut(self.active)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.workspace().and_then(Workspace::active_tab)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let workspace = self.workspace_mut()?;
        workspace.tabs.get_mut(workspace.active)
    }

    pub fn focused(&self) -> Option<&PaneRef> {
        self.active_tab().map(|t| &t.focus)
    }

    /// Workspace and tab of a pane.
    pub fn locate(&self, pane: &PaneRef) -> Option<(usize, usize)> {
        self.workspaces.iter().enumerate().find_map(|(w, workspace)| {
            workspace
                .tabs
                .iter()
                .position(|t| t.root.contains(pane))
                .map(|t| (w, t))
        })
    }

    pub fn all_panes(&self) -> Vec<PaneRef> {
        self.workspaces.iter().flat_map(Workspace::panes).collect()
    }

    /// Keep only the panes `keep` accepts; empty tabs and workspaces
    /// disappear and focus moves to a remaining pane.
    pub fn retain(&mut self, keep: impl Fn(&PaneRef) -> bool) {
        let before = self.active;
        let mut removed_before_active = 0;
        let workspaces = std::mem::take(&mut self.workspaces);
        for (index, mut workspace) in workspaces.into_iter().enumerate() {
            let active_name = workspace.active_tab().map(|t| t.name.clone());
            let tabs = std::mem::take(&mut workspace.tabs);
            for mut tab in tabs {
                let Some(root) = tab.root.retain(&keep) else {
                    continue;
                };
                if !root.contains(&tab.focus) {
                    if let Some(first) = root.panes().into_iter().next() {
                        tab.focus = first;
                    }
                    tab.zoom = false;
                }
                tab.root = root;
                workspace.tabs.push(tab);
            }
            if workspace.tabs.is_empty() {
                if index < before {
                    removed_before_active += 1;
                }
                continue;
            }
            workspace.active = active_name
                .and_then(|name| workspace.tabs.iter().position(|t| t.name == name))
                .unwrap_or(workspace.active)
                .min(workspace.tabs.len() - 1);
            self.workspaces.push(workspace);
        }
        self.active = before
            .saturating_sub(removed_before_active)
            .min(self.workspaces.len().saturating_sub(1));
        let panes = self.all_panes();
        self.pane_names
            .retain(|key, _| panes.iter().any(|p| &p.key() == key));
    }

    pub fn remove_pane(&mut self, pane: &PaneRef) {
        self.retain(|p| p != pane);
    }

    /// Make `pane` focused, switching to its workspace and tab.
    pub fn focus(&mut self, pane: &PaneRef) -> bool {
        let Some((w, t)) = self.locate(pane) else {
            return false;
        };
        self.active = w;
        self.workspaces[w].active = t;
        self.workspaces[w].tabs[t].focus = pane.clone();
        true
    }

    /// A new tab with `pane` in the active workspace (a new workspace when
    /// there is none).
    pub fn add_tab(&mut self, pane: PaneRef) {
        if self.workspaces.is_empty() {
            self.add_workspace(None, pane);
            return;
        }
        let index = self.active.min(self.workspaces.len() - 1);
        let workspace = &mut self.workspaces[index];
        let name = workspace.next_tab_name();
        workspace.tabs.push(Tab::new(name, pane));
        workspace.active = workspace.tabs.len() - 1;
        self.active = index;
    }

    pub fn add_workspace(&mut self, cwd: Option<String>, pane: PaneRef) {
        let name = self.next_workspace_name(cwd.as_deref());
        self.workspaces.push(Workspace {
            name,
            named: false,
            tabs: vec![Tab::new("1".into(), pane)],
            active: 0,
            cwd,
        });
        self.active = self.workspaces.len() - 1;
    }

    /// The directory's name, or "1", "2", …; made unique.
    fn next_workspace_name(&self, cwd: Option<&str>) -> String {
        let base = cwd
            .and_then(|c| std::path::Path::new(c).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty());
        let taken = |name: &str| self.workspaces.iter().any(|w| w.name == name);
        match base {
            Some(base) if !taken(&base) => base,
            Some(base) => (2..)
                .map(|n: usize| format!("{base} {n}"))
                .find(|name| !taken(name))
                .unwrap_or(base),
            None => (1..)
                .map(|n: usize| n.to_string())
                .find(|name| !taken(name))
                .unwrap_or_default(),
        }
    }

    /// The panes of a tab, removed with it.
    pub fn close_tab(&mut self, workspace: usize, tab: usize) -> Vec<PaneRef> {
        let Some(panes) = self
            .workspaces
            .get(workspace)
            .and_then(|w| w.tabs.get(tab))
            .map(|t| t.root.panes())
        else {
            return Vec::new();
        };
        self.retain(|p| !panes.contains(p));
        panes
    }

    /// The panes of a workspace, removed with it.
    pub fn close_workspace(&mut self, workspace: usize) -> Vec<PaneRef> {
        let Some(panes) = self.workspaces.get(workspace).map(Workspace::panes) else {
            return Vec::new();
        };
        self.retain(|p| !panes.contains(p));
        panes
    }

    /// The next (or previous) pane of the active tab, in tree order.
    pub fn cycle_pane(&self, forward: bool) -> Option<PaneRef> {
        let tab = self.active_tab()?;
        let panes = tab.root.panes();
        let pos = panes.iter().position(|p| *p == tab.focus)?;
        let next = if forward {
            (pos + 1) % panes.len()
        } else {
            (pos + panes.len() - 1) % panes.len()
        };
        panes.get(next).cloned()
    }

    pub fn pane_name(&self, pane: &PaneRef) -> Option<&str> {
        self.pane_names.get(&pane.key()).map(String::as_str)
    }
}

/// The pane next to `from` in `direction`: overlapping on the other axis,
/// nearest first.
pub fn neighbor(placed: &[(PaneRef, Rect)], from: &PaneRef, direction: Direction) -> Option<PaneRef> {
    let (_, origin) = placed.iter().find(|(p, _)| p == from)?;
    let overlaps = |a0: u16, a1: u16, b0: u16, b1: u16| a0 < b1 && b0 < a1;
    placed
        .iter()
        .filter(|(p, _)| p != from)
        .filter_map(|(p, r)| {
            let distance = match direction {
                Direction::Left if r.right() <= origin.x => {
                    overlaps(r.y, r.bottom(), origin.y, origin.bottom()).then(|| origin.x - r.right())
                }
                Direction::Right if r.x >= origin.right() => {
                    overlaps(r.y, r.bottom(), origin.y, origin.bottom()).then(|| r.x - origin.right())
                }
                Direction::Up if r.bottom() <= origin.y => {
                    overlaps(r.x, r.right(), origin.x, origin.right()).then(|| origin.y - r.bottom())
                }
                Direction::Down if r.y >= origin.bottom() => {
                    overlaps(r.x, r.right(), origin.x, origin.right()).then(|| r.y - origin.bottom())
                }
                _ => None,
            }?;
            Some((distance, p.clone()))
        })
        .min_by_key(|(d, _)| *d)
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str) -> PaneRef {
        PaneRef {
            host: "local".into(),
            id: id.into(),
        }
    }

    #[test]
    fn splitting_and_removing_collapses_the_tree() -> Result<(), String> {
        let mut root = Node::leaf(pane("a"));
        assert!(root.split(&pane("a"), pane("b"), true));
        assert!(root.split(&pane("b"), pane("c"), false));
        assert_eq!(root.panes(), vec![pane("a"), pane("b"), pane("c")]);
        let root = root.retain(&|p| p.id != "b").ok_or("tree vanished")?;
        assert_eq!(root.panes(), vec![pane("a"), pane("c")]);
        assert!(root.retain(&|_| false).is_none());
        Ok(())
    }

    #[test]
    fn placement_fills_the_area_with_separators() {
        let mut root = Node::leaf(pane("a"));
        root.split(&pane("a"), pane("b"), true);
        let mut placement = Placement::default();
        root.place(Rect::new(0, 0, 81, 20), 1, &mut placement);
        let widths: u16 = placement.panes.iter().map(|(_, r)| r.width).sum();
        assert_eq!(widths + 1, 81);
        assert_eq!(placement.splits.len(), 1);
        assert_eq!(placement.panes[1].1.x, placement.panes[0].1.right() + 1);

        // Without a gap the panes touch and the handle covers both edges.
        let mut touching = Placement::default();
        root.place(Rect::new(0, 0, 80, 20), 0, &mut touching);
        assert_eq!(touching.panes[0].1.width + touching.panes[1].1.width, 80);
        assert_eq!(touching.panes[1].1.x, touching.panes[0].1.right());
        assert_eq!(touching.splits[0].separator.width, 2);
        assert_eq!(touching.splits[0].separator.x + 1, touching.panes[1].1.x);
    }

    #[test]
    fn neighbors_follow_geometry() {
        let mut root = Node::leaf(pane("a"));
        root.split(&pane("a"), pane("b"), true);
        root.split(&pane("b"), pane("c"), false);
        let mut placement = Placement::default();
        root.place(Rect::new(0, 0, 80, 20), 0, &mut placement);
        let placed = &placement.panes;
        assert_eq!(neighbor(placed, &pane("a"), Direction::Right), Some(pane("b")));
        assert_eq!(neighbor(placed, &pane("b"), Direction::Down), Some(pane("c")));
        assert_eq!(neighbor(placed, &pane("c"), Direction::Left), Some(pane("a")));
        assert_eq!(neighbor(placed, &pane("a"), Direction::Left), None);
    }

    #[test]
    fn swapping_exchanges_two_panes() {
        let mut root = Node::leaf(pane("a"));
        root.split(&pane("a"), pane("b"), true);
        root.split(&pane("b"), pane("c"), false);
        root.swap(&pane("a"), &pane("c"));
        assert_eq!(root.panes(), vec![pane("c"), pane("b"), pane("a")]);
    }

    #[test]
    fn resizing_moves_the_nearest_matching_separator() -> Result<(), String> {
        // a | (b / c): resizing c horizontally moves the outer separator,
        // vertically the inner one.
        let mut root = Node::leaf(pane("a"));
        root.split(&pane("a"), pane("b"), true);
        root.split(&pane("b"), pane("c"), false);
        assert!(root.resize(&pane("c"), true, 0.1));
        assert!(root.resize(&pane("c"), false, -0.2));
        let Node::Split { ratio, second, .. } = &root else {
            return Err("not a split".into());
        };
        assert!((ratio - 0.6).abs() < 1e-6);
        let Node::Split { ratio: inner, .. } = second.as_ref() else {
            return Err("inner not a split".into());
        };
        assert!((inner - 0.3).abs() < 1e-6);
        // Clamped, and a single pane has nothing to resize.
        assert!(root.resize(&pane("a"), true, 5.0));
        assert!(!Node::leaf(pane("x")).resize(&pane("x"), true, 0.1));
        Ok(())
    }

    #[test]
    fn handles_lead_back_to_their_split() -> Result<(), String> {
        let mut root = Node::leaf(pane("a"));
        root.split(&pane("a"), pane("b"), true);
        root.split(&pane("b"), pane("c"), false);
        let mut placement = Placement::default();
        root.place(Rect::new(0, 0, 81, 21), 1, &mut placement);
        let inner = placement
            .splits
            .iter()
            .find(|s| !s.vertical)
            .ok_or("no inner split")?;
        assert_eq!(inner.path, vec![true]);
        let ratio = ratio_at(inner.area, false, inner.area.y + 5);
        match root.at_path_mut(&inner.path) {
            Some(Node::Split { ratio: r, .. }) => *r = ratio,
            _ => return Err("path does not lead to a split".into()),
        }
        let mut again = Placement::default();
        root.place(Rect::new(0, 0, 81, 21), 1, &mut again);
        let b = again.panes.iter().find(|(p, _)| *p == pane("b")).ok_or("b gone")?;
        assert_eq!(b.1.height, 5);
        Ok(())
    }

    #[test]
    fn retaining_drops_empty_tabs_and_workspaces_and_moves_focus() {
        let mut layout = Layout::default();
        layout.add_workspace(None, pane("a"));
        layout.add_tab(pane("b"));
        if let Some(tab) = layout.active_tab_mut() {
            tab.root.split(&pane("b"), pane("c"), true);
        }
        layout.add_workspace(Some("/src/app".into()), pane("d"));
        assert_eq!(layout.workspaces[1].name, "app");
        layout.active = 0;
        layout.remove_pane(&pane("a"));
        assert_eq!(layout.workspaces[0].tabs.len(), 1);
        layout.remove_pane(&pane("b"));
        assert_eq!(layout.focused(), Some(&pane("c")));
        layout.active = 1;
        layout.remove_pane(&pane("c"));
        assert_eq!(layout.workspaces.len(), 1);
        assert_eq!(layout.active, 0);
        assert_eq!(layout.focused(), Some(&pane("d")));
    }

    #[test]
    fn closing_a_tab_or_workspace_returns_its_panes() {
        let mut layout = Layout::default();
        layout.add_workspace(None, pane("a"));
        layout.add_tab(pane("b"));
        layout.add_workspace(None, pane("c"));
        assert_eq!(layout.workspaces[1].name, "2");
        assert_eq!(layout.close_tab(0, 1), vec![pane("b")]);
        assert_eq!(layout.close_workspace(1), vec![pane("c")]);
        assert_eq!(layout.all_panes(), vec![pane("a")]);
    }

    #[test]
    fn workspace_names_follow_the_directory_and_stay_unique() {
        let mut layout = Layout::default();
        layout.add_workspace(Some("/x/app".into()), pane("a"));
        layout.add_workspace(Some("/y/app".into()), pane("b"));
        assert_eq!(layout.workspaces[1].name, "app 2");
    }

    #[test]
    fn a_legacy_layout_becomes_one_workspace() -> Result<(), String> {
        let json = r#"{"tabs":[{"name":"1","root":{"kind":"pane","pane":{"host":"local","id":"a"}},
            "focus":{"host":"local","id":"a"}}],"active":0}"#;
        let layout = Layout::from_json(json).ok_or("not parsed")?;
        assert_eq!(layout.workspaces.len(), 1);
        assert_eq!(layout.focused(), Some(&pane("a")));
        Ok(())
    }

    #[test]
    fn layouts_roundtrip_through_json() -> Result<(), String> {
        let mut layout = Layout::default();
        layout.add_workspace(Some("/src".into()), pane("a"));
        if let Some(tab) = layout.active_tab_mut() {
            tab.root.split(&pane("a"), pane("b"), false);
        }
        layout.pane_names.insert(pane("b").key(), "logs".into());
        let json = serde_json::to_string(&layout).map_err(|e| e.to_string())?;
        assert_eq!(Layout::from_json(&json), Some(layout));
        Ok(())
    }
}
