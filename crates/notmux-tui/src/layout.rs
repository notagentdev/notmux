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
    /// Tabs stacked in one place, like the app's tab groups: a tab is a
    /// pane, or a split the app keeps as one tab; `active` is the one
    /// shown. (Older layouts saved `panes`, one pane per tab.)
    Stack {
        #[serde(alias = "panes", deserialize_with = "stack_tabs")]
        tabs: Vec<Node>,
        active: usize,
    },
}

/// A stack's tabs as saved: nodes, or the panes older versions saved.
fn stack_tabs<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Node>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Node(Node),
        Pane(PaneRef),
    }
    Ok(Vec::<Entry>::deserialize(deserializer)?
        .into_iter()
        .map(|entry| match entry {
            Entry::Node(node) => node,
            Entry::Pane(pane) => Node::leaf(pane),
        })
        .collect())
}

/// One tab of a stack's strip: a pane, or a group (a split kept as one
/// tab, the app's "Tab n"), standing for it by its first pane.
#[derive(Clone, Debug, PartialEq)]
pub struct StripTab {
    pub pane: PaneRef,
    pub group: bool,
}

fn strip_tabs(tabs: &[Node]) -> Vec<StripTab> {
    tabs.iter()
        .filter_map(|tab| {
            tab.panes().into_iter().next().map(|pane| StripTab {
                pane,
                group: !matches!(tab, Node::Pane { .. }),
            })
        })
        .collect()
}

/// Where a dragged pane goes relative to the pane it is dropped on: a side
/// splits, the center stacks (the app's drop zones).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

impl Zone {
    /// The zone of `at` inside `area`: the center third stacks, the rest
    /// splits toward the nearest edge.
    pub fn at(area: Rect, x: u16, y: u16) -> Zone {
        let fx = f32::from(x.saturating_sub(area.x)) / f32::from(area.width.max(1));
        let fy = f32::from(y.saturating_sub(area.y)) / f32::from(area.height.max(1));
        if (0.3..0.7).contains(&fx) && (0.3..0.7).contains(&fy) {
            return Zone::Center;
        }
        let edges = [(fx, Zone::Left), (1.0 - fx, Zone::Right), (fy, Zone::Top), (1.0 - fy, Zone::Bottom)];
        edges
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, z)| z)
            .unwrap_or(Zone::Center)
    }

    /// The part of `area` a drop in this zone covers (for highlighting).
    pub fn rect(self, area: Rect) -> Rect {
        let (hw, hh) = (area.width / 2, area.height / 2);
        match self {
            Zone::Left => Rect::new(area.x, area.y, hw, area.height),
            Zone::Right => Rect::new(area.x + area.width - hw, area.y, hw, area.height),
            Zone::Top => Rect::new(area.x, area.y, area.width, hh),
            Zone::Bottom => Rect::new(area.x, area.y + area.height - hh, area.width, hh),
            Zone::Center => area,
        }
    }
}

/// A leaf as placed: its whole area (tab strip included), its tabs, the
/// one shown and the pane under the strip. A stack showing a group has
/// only its strip here (`shown` is `None`); the group's panes are leaves
/// of their own below it.
#[derive(Clone, Debug, PartialEq)]
pub struct Leaf {
    pub area: Rect,
    pub tabs: Vec<StripTab>,
    pub active: usize,
    pub shown: Option<PaneRef>,
    /// Every pane of the stack: a focus among them marks the strip.
    pub members: Vec<PaneRef>,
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

/// Placed panes (the shown pane of each leaf), the leaves and the
/// separators between them.
#[derive(Default, Debug)]
pub struct Placement {
    pub panes: Vec<(PaneRef, Rect)>,
    pub leaves: Vec<Leaf>,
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
            Node::Stack { tabs, .. } => tabs.iter().for_each(|tab| tab.collect(out)),
            Node::Split { first, second, .. } => {
                first.collect(out);
                second.collect(out);
            }
        }
    }

    pub fn contains(&self, target: &PaneRef) -> bool {
        match self {
            Node::Pane { pane } => pane == target,
            Node::Stack { tabs, .. } => tabs.iter().any(|tab| tab.contains(target)),
            Node::Split { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    /// The strip drawn above `target`: the tabs of the stack it is a tab
    /// of and the shown one; a pane of its own (also a pane of a group)
    /// has a strip of one tab.
    pub fn leaf_of(&self, target: &PaneRef) -> Option<(Vec<StripTab>, usize)> {
        match self {
            Node::Pane { pane } => (pane == target).then(|| {
                let tab = StripTab {
                    pane: pane.clone(),
                    group: false,
                };
                (vec![tab], 0)
            }),
            Node::Stack { tabs, active } => match tabs.iter().find(|tab| tab.contains(target))? {
                Node::Pane { .. } => Some((strip_tabs(tabs), *active)),
                group => group.leaf_of(target),
            },
            Node::Split { first, second, .. } => first.leaf_of(target).or_else(|| second.leaf_of(target)),
        }
    }

    /// The innermost stack holding `target` (as a tab, or in a group that
    /// is one): its tabs and the shown one.
    pub fn stack_of(&self, target: &PaneRef) -> Option<(Vec<StripTab>, usize)> {
        match self {
            Node::Pane { .. } => None,
            Node::Stack { tabs, active } => {
                let tab = tabs.iter().find(|tab| tab.contains(target))?;
                tab.stack_of(target).or_else(|| Some((strip_tabs(tabs), *active)))
            }
            Node::Split { first, second, .. } => first.stack_of(target).or_else(|| second.stack_of(target)),
        }
    }

    /// Whether `target` is on screen: every stack around it shows the tab
    /// it is in.
    pub fn shows(&self, target: &PaneRef) -> bool {
        match self {
            Node::Pane { pane } => pane == target,
            Node::Stack { tabs, active } => tabs.get(*active).is_some_and(|tab| tab.shows(target)),
            Node::Split { first, second, .. } => first.shows(target) || second.shows(target),
        }
    }

    /// Show `target` in its stacks. `false` when it is not in this tree.
    pub fn reveal(&mut self, target: &PaneRef) -> bool {
        match self {
            Node::Pane { pane } => pane == target,
            Node::Stack { tabs, active } => match tabs.iter().position(|tab| tab.contains(target)) {
                Some(i) => {
                    *active = i;
                    tabs[i].reveal(target)
                }
                None => false,
            },
            Node::Split { first, second, .. } => first.reveal(target) || second.reveal(target),
        }
    }

    /// Stack `new` onto the leaf holding `target` and show it.
    pub fn stack_onto(&mut self, target: &PaneRef, new: PaneRef) -> bool {
        match self {
            Node::Pane { pane } if pane == target => {
                *self = Node::Stack {
                    tabs: vec![Node::leaf(pane.clone()), Node::leaf(new)],
                    active: 1,
                };
                true
            }
            Node::Pane { .. } => false,
            Node::Stack { tabs, active } => {
                let Some(i) = tabs.iter().position(|tab| tab.contains(target)) else {
                    return false;
                };
                // A pane of a group: stacked onto that pane, in the group.
                if !matches!(tabs[i], Node::Pane { .. }) {
                    return tabs[i].stack_onto(target, new);
                }
                tabs.push(Node::leaf(new));
                *active = tabs.len() - 1;
                true
            }
            Node::Split { first, second, .. } => {
                first.stack_onto(target, new.clone()) || second.stack_onto(target, new)
            }
        }
    }

    /// Move `target` one place forward or back in its stack.
    pub fn reorder(&mut self, target: &PaneRef, forward: bool) -> bool {
        match self {
            Node::Pane { .. } => false,
            Node::Stack { tabs, active } => {
                let Some(i) = tabs.iter().position(|tab| tab.contains(target)) else {
                    return false;
                };
                if !matches!(tabs[i], Node::Pane { .. }) {
                    return tabs[i].reorder(target, forward);
                }
                let j = if forward { i + 1 } else { i.wrapping_sub(1) };
                if j >= tabs.len() {
                    return false;
                }
                tabs.swap(i, j);
                *active = j;
                true
            }
            Node::Split { first, second, .. } => first.reorder(target, forward) || second.reorder(target, forward),
        }
    }

    /// Split the leaf holding `target`, putting `new` after it. `false`
    /// when the target is not in this tree.
    pub fn split(&mut self, target: &PaneRef, new: PaneRef, vertical: bool) -> bool {
        self.split_at(target, new, vertical, false)
    }

    /// Split the leaf holding `target`; `before`: put `new` first (left or
    /// top).
    pub fn split_at(&mut self, target: &PaneRef, new: PaneRef, vertical: bool, before: bool) -> bool {
        match self {
            Node::Pane { .. } | Node::Stack { .. } if self.contains(target) => {
                let old = std::mem::replace(self, Node::leaf(new.clone()));
                let new = Node::leaf(new);
                let (first, second) = if before { (new, old) } else { (old, new) };
                *self = Node::Split {
                    vertical,
                    ratio: 0.5,
                    first: Box::new(first),
                    second: Box::new(second),
                };
                true
            }
            Node::Pane { .. } | Node::Stack { .. } => false,
            Node::Split { first, second, .. } => {
                first.split_at(target, new.clone(), vertical, before) || second.split_at(target, new, vertical, before)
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
            Node::Stack { tabs, .. } => tabs.iter_mut().for_each(|tab| tab.swap(a, b)),
            Node::Split { first, second, .. } => {
                first.swap(a, b);
                second.swap(a, b);
            }
        }
    }

    /// Move the nearest separator of the right orientation around `target`
    /// by `delta` (positive: right/down). `false` when there is none.
    pub fn resize(&mut self, target: &PaneRef, vertical: bool, delta: f32) -> bool {
        // In a stack: the separators of the group it shows.
        if let Node::Stack { tabs, active } = self {
            return tabs
                .get_mut(*active)
                .is_some_and(|tab| tab.contains(target) && tab.resize(target, vertical, delta));
        }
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

    /// The split at `path` (see [`SplitHandle`]); a stack takes no step,
    /// the path goes on in the group it shows.
    pub fn at_path_mut(&mut self, path: &[bool]) -> Option<&mut Node> {
        if path.is_empty() {
            return Some(self);
        }
        match self {
            Node::Split { first, second, .. } => {
                let (step, rest) = path.split_first()?;
                if *step { second } else { first }.at_path_mut(rest)
            }
            Node::Stack { tabs, active } => tabs.get_mut(*active)?.at_path_mut(path),
            Node::Pane { .. } => None,
        }
    }

    /// The tree without the panes `keep` rejects; splits with one side left
    /// collapse into that side, a stack of one becomes a pane. `None` when
    /// nothing is left.
    pub fn retain(self, keep: &impl Fn(&PaneRef) -> bool) -> Option<Node> {
        match self {
            Node::Pane { pane } => keep(&pane).then_some(Node::Pane { pane }),
            Node::Stack { tabs, active } => {
                let mut kept = Vec::new();
                let mut shown = None;
                for (i, tab) in tabs.into_iter().enumerate() {
                    if let Some(tab) = tab.retain(keep) {
                        if i == active {
                            shown = Some(kept.len());
                        }
                        kept.push(tab);
                    }
                }
                match kept.len() {
                    0 => None,
                    1 => kept.into_iter().next(),
                    n => Some(Node::Stack {
                        tabs: kept,
                        active: shown.unwrap_or(active.min(n - 1)),
                    }),
                }
            }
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
            Node::Pane { pane } => {
                out.panes.push((pane.clone(), area));
                out.leaves.push(Leaf {
                    area,
                    tabs: strip_tabs(std::slice::from_ref(self)),
                    active: 0,
                    shown: Some(pane.clone()),
                    members: vec![pane.clone()],
                });
            }
            Node::Stack { tabs, active } => {
                let active = (*active).min(tabs.len().saturating_sub(1));
                match tabs.get(active) {
                    Some(Node::Pane { pane }) => {
                        out.panes.push((pane.clone(), area));
                        out.leaves.push(Leaf {
                            area,
                            tabs: strip_tabs(tabs),
                            active,
                            shown: Some(pane.clone()),
                            members: self.panes(),
                        });
                    }
                    // A group shown: the stack's strip, the group below it
                    // (its panes with strips of their own), as in the app.
                    Some(group) if area.height >= 3 => {
                        out.leaves.push(Leaf {
                            area: Rect::new(area.x, area.y, area.width, 1),
                            tabs: strip_tabs(tabs),
                            active,
                            shown: None,
                            members: self.panes(),
                        });
                        let below = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
                        group.place_at(below, gap, out, path);
                    }
                    Some(group) => group.place_at(area, gap, out, path),
                    None => {}
                }
            }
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
    /// The NotMux project this workspace shows (its id on the server);
    /// `None` for a workspace of this client only.
    #[serde(default)]
    pub project: Option<String>,
}

impl Workspace {
    /// Not one of the app's projects: a project of its own on the server
    /// (`tui:…`) or a workspace of this client (another machine). The
    /// sidebar lists these below the app's projects.
    pub fn is_own(&self) -> bool {
        self.project
            .as_deref()
            .is_none_or(|key| notmux_layout::shared::is_own_project(crate::projects::raw_id(key)))
    }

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
    /// The sidebar width the user dragged to (notherdr's chrome
    /// preferences); `None` follows `ui.sidebar_width`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
    /// The share of the sidebar the spaces take (0.1–0.9), when dragged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_split: Option<f32>,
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
        let mut layout = match serde_json::from_str::<Layout>(json) {
            Ok(layout) => layout,
            Err(_) => {
                let legacy = serde_json::from_str::<LegacyLayout>(json).ok()?;
                Layout {
                    workspaces: vec![Workspace {
                        name: "1".into(),
                        named: false,
                        active: legacy.active,
                        tabs: legacy.tabs,
                        cwd: None,
                        project: None,
                    }],
                    active: 0,
                    ..Layout::default()
                }
            }
        };
        layout.merge_tabs();
        Some(layout)
    }

    /// One tree per workspace (there is no tab bar): the panes of further
    /// tabs, saved by older versions, are stacked onto the first tab.
    pub fn merge_tabs(&mut self) {
        for ws in &mut self.workspaces {
            if ws.tabs.len() <= 1 {
                ws.active = 0;
                continue;
            }
            let mut tabs = std::mem::take(&mut ws.tabs).into_iter();
            let Some(mut first) = tabs.next() else {
                continue;
            };
            for tab in tabs {
                for pane in tab.root.panes() {
                    let focus = first.focus.clone();
                    first.root.stack_onto(&focus, pane);
                }
            }
            first.root.reveal(&first.focus);
            ws.tabs = vec![first];
            ws.active = 0;
        }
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
            // A project's workspace stays without panes (the shown project's
            // empty middle); the project mirror decides when it goes.
            if workspace.tabs.is_empty() && workspace.project.is_none() {
                if index < before {
                    removed_before_active += 1;
                }
                continue;
            }
            workspace.active = active_name
                .and_then(|name| workspace.tabs.iter().position(|t| t.name == name))
                .unwrap_or(workspace.active)
                .min(workspace.tabs.len().saturating_sub(1));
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
        let tab = &mut self.workspaces[w].tabs[t];
        tab.focus = pane.clone();
        tab.root.reveal(pane);
        true
    }

    /// `pane` as a new tab of the focused stack in the active workspace (a
    /// new workspace when there is none), shown and focused.
    pub fn add_tab(&mut self, pane: PaneRef) {
        if self.workspaces.is_empty() {
            self.add_workspace(None, pane);
            return;
        }
        let index = self.active.min(self.workspaces.len() - 1);
        let workspace = &mut self.workspaces[index];
        match workspace.tabs.first_mut() {
            Some(tab) => {
                let focus = tab.focus.clone();
                if !tab.root.stack_onto(&focus, pane.clone()) {
                    tab.root = Node::leaf(pane.clone());
                }
                tab.focus = pane;
                tab.zoom = false;
            }
            None => workspace.tabs.push(Tab::new("1".into(), pane)),
        }
        workspace.active = 0;
        self.active = index;
    }

    /// Move `pane` next to `target` (`zone` a side: split) or into its
    /// stack (`Center`), keeping its name; it ends focused.
    pub fn move_pane(&mut self, pane: &PaneRef, target: &PaneRef, zone: Zone) -> bool {
        // Onto the edge of its own pane (the shown tab of a stack): it
        // leaves the stack and goes beside the rest of it.
        let mate;
        let target = if pane == target {
            let Some((w, t)) = self.locate(pane).filter(|_| zone != Zone::Center) else {
                return false;
            };
            mate = self.workspaces[w].tabs[t]
                .root
                .leaf_of(pane)
                .and_then(|(tabs, _)| tabs.into_iter().map(|tab| tab.pane).find(|p| p != pane));
            match &mate {
                Some(mate) => mate,
                None => return false,
            }
        } else {
            target
        };
        if self.locate(target).is_none() || self.locate(pane).is_none() {
            return false;
        }
        let name = self.pane_names.get(&pane.key()).cloned();
        self.remove_pane(pane);
        let Some((w, t)) = self.locate(target) else {
            return false;
        };
        let tab = &mut self.workspaces[w].tabs[t];
        let moved = match zone {
            Zone::Center => tab.root.stack_onto(target, pane.clone()),
            Zone::Left => tab.root.split_at(target, pane.clone(), true, true),
            Zone::Right => tab.root.split_at(target, pane.clone(), true, false),
            Zone::Top => tab.root.split_at(target, pane.clone(), false, true),
            Zone::Bottom => tab.root.split_at(target, pane.clone(), false, false),
        };
        if moved {
            tab.focus = pane.clone();
            tab.zoom = false;
            self.active = w;
            self.workspaces[w].active = t;
        }
        if let Some(name) = name {
            self.pane_names.insert(pane.key(), name);
        }
        moved
    }

    /// The tabs of the stack around the focused pane and the shown index;
    /// a pane in no stack is a stack of one.
    pub fn focused_stack(&self) -> Option<(Vec<StripTab>, usize)> {
        let tab = self.active_tab()?;
        tab.root.stack_of(&tab.focus).or_else(|| tab.root.leaf_of(&tab.focus))
    }

    pub fn add_workspace(&mut self, cwd: Option<String>, pane: PaneRef) {
        let name = self.next_workspace_name(cwd.as_deref());
        self.workspaces.push(Workspace {
            name,
            named: false,
            tabs: vec![Tab::new("1".into(), pane)],
            active: 0,
            cwd,
            project: None,
        });
        self.active = self.workspaces.len() - 1;
    }

    /// The workspace showing NotMux project `id`.
    pub fn project_workspace(&self, id: &str) -> Option<usize> {
        self.workspaces.iter().position(|w| w.project.as_deref() == Some(id))
    }

    /// A workspace for a NotMux project with the given tabs (not focused).
    pub fn add_project_workspace(&mut self, id: &str, name: &str, cwd: &str, tabs: Vec<Tab>) -> usize {
        self.workspaces.push(Workspace {
            name: name.to_string(),
            named: true,
            tabs,
            active: 0,
            cwd: Some(cwd.to_string()),
            project: Some(id.to_string()),
        });
        self.workspaces.len() - 1
    }

    /// The directory's name, or "1", "2", …; made unique.
    pub fn next_workspace_name(&self, cwd: Option<&str>) -> String {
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

    fn pane_tabs(ids: &[&str]) -> Vec<StripTab> {
        ids.iter()
            .map(|id| StripTab {
                pane: pane(id),
                group: false,
            })
            .collect()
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
    fn retaining_drops_empty_workspaces_and_moves_focus() {
        let mut layout = Layout::default();
        layout.add_workspace(None, pane("a"));
        if let Some(tab) = layout.active_tab_mut() {
            tab.root.split(&pane("a"), pane("c"), true);
        }
        layout.add_workspace(Some("/src/app".into()), pane("d"));
        assert_eq!(layout.workspaces[1].name, "app");
        layout.active = 0;
        layout.remove_pane(&pane("a"));
        assert_eq!(layout.focused(), Some(&pane("c")));
        layout.active = 1;
        layout.remove_pane(&pane("c"));
        assert_eq!(layout.workspaces.len(), 1);
        assert_eq!(layout.active, 0);
        assert_eq!(layout.focused(), Some(&pane("d")));
    }

    #[test]
    fn new_tabs_stack_onto_the_focused_pane() {
        let mut layout = Layout::default();
        layout.add_workspace(None, pane("a"));
        layout.add_tab(pane("b"));
        assert_eq!(layout.workspaces[0].tabs.len(), 1);
        assert_eq!(layout.focused_stack(), Some((pane_tabs(&["a", "b"]), 1)));
        // Focusing a stacked pane shows it.
        layout.focus(&pane("a"));
        assert_eq!(layout.focused_stack(), Some((pane_tabs(&["a", "b"]), 0)));
        // Removing down to one pane turns the stack back into a pane.
        layout.remove_pane(&pane("b"));
        assert_eq!(layout.active_tab().map(|t| t.root.clone()), Some(Node::leaf(pane("a"))));
        assert_eq!(layout.close_workspace(0), vec![pane("a")]);
    }

    #[test]
    fn panes_move_by_drop_zone() -> Result<(), String> {
        let mut layout = Layout::default();
        layout.add_workspace(None, pane("a"));
        if let Some(tab) = layout.active_tab_mut() {
            tab.root.split(&pane("a"), pane("b"), true);
        }
        layout.pane_names.insert(pane("b").key(), "logs".into());
        // b onto a: one stack, name kept, b shown.
        assert!(layout.move_pane(&pane("b"), &pane("a"), Zone::Center));
        assert_eq!(layout.focused_stack(), Some((pane_tabs(&["a", "b"]), 1)));
        assert_eq!(layout.pane_name(&pane("b")), Some("logs"));
        // b to the top of a: a stacked split with b first.
        assert!(layout.move_pane(&pane("b"), &pane("a"), Zone::Top));
        match layout.active_tab().map(|t| &t.root) {
            Some(Node::Split { vertical, first, .. }) => {
                assert!(!vertical);
                assert_eq!(first.panes(), vec![pane("b")]);
            }
            _ => return Err("expected a split".into()),
        }
        assert!(!layout.move_pane(&pane("a"), &pane("a"), Zone::Left));
        // b stacked onto a again, then dragged to the right edge of its own
        // pane: it leaves the stack, a | b.
        assert!(layout.move_pane(&pane("b"), &pane("a"), Zone::Center));
        assert!(!layout.move_pane(&pane("b"), &pane("b"), Zone::Center));
        assert!(layout.move_pane(&pane("b"), &pane("b"), Zone::Right));
        match layout.active_tab().map(|t| &t.root) {
            Some(Node::Split {
                vertical, first, second, ..
            }) => {
                assert!(vertical);
                assert_eq!((first.panes(), second.panes()), (vec![pane("a")], vec![pane("b")]));
            }
            _ => return Err("expected a split".into()),
        }
        Ok(())
    }

    #[test]
    fn zones_follow_the_pointer() {
        let area = Rect::new(0, 0, 100, 40);
        assert_eq!(Zone::at(area, 50, 20), Zone::Center);
        assert_eq!(Zone::at(area, 2, 20), Zone::Left);
        assert_eq!(Zone::at(area, 98, 20), Zone::Right);
        assert_eq!(Zone::at(area, 50, 1), Zone::Top);
        assert_eq!(Zone::at(area, 50, 39), Zone::Bottom);
        assert_eq!(Zone::Right.rect(area), Rect::new(50, 0, 50, 40));
    }

    #[test]
    fn older_layouts_with_several_tabs_become_one_tree() -> Result<(), String> {
        let mut layout = Layout::default();
        layout.add_workspace(None, pane("a"));
        layout.workspaces[0].tabs.push(Tab::new("2".into(), pane("b")));
        let json = serde_json::to_string(&layout).map_err(|e| e.to_string())?;
        let back = Layout::from_json(&json).ok_or("not parsed")?;
        assert_eq!(back.workspaces[0].tabs.len(), 1);
        assert_eq!(back.all_panes(), vec![pane("a"), pane("b")]);
        Ok(())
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

    #[test]
    fn stacks_saved_as_panes_load_as_pane_tabs() -> Result<(), String> {
        let json = r#"{"kind":"stack","panes":[{"host":"local","id":"a"},{"host":"local","id":"b"}],"active":1}"#;
        let node: Node = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let tabs = vec![Node::leaf(pane("a")), Node::leaf(pane("b"))];
        assert_eq!(node, Node::Stack { tabs, active: 1 });
        Ok(())
    }

    /// A stack of the pane `a` and the group `b | c`, the group shown.
    fn stack_with_group() -> Node {
        let group = Node::Split {
            vertical: true,
            ratio: 0.5,
            first: Box::new(Node::leaf(pane("b"))),
            second: Box::new(Node::leaf(pane("c"))),
        };
        Node::Stack {
            tabs: vec![Node::leaf(pane("a")), group],
            active: 1,
        }
    }

    #[test]
    fn a_group_in_a_stack_shows_as_its_split_below_the_strip() {
        let root = stack_with_group();
        let mut placement = Placement::default();
        root.place(Rect::new(0, 0, 40, 10), 1, &mut placement);
        // The stack's strip: a pane tab and the group's tab, the group shown.
        let strip = &placement.leaves[0];
        assert_eq!(strip.area, Rect::new(0, 0, 40, 1));
        assert_eq!(strip.shown, None);
        assert_eq!(strip.active, 1);
        let groups: Vec<bool> = strip.tabs.iter().map(|t| t.group).collect();
        assert_eq!(groups, vec![false, true]);
        assert_eq!(strip.tabs[1].pane, pane("b"));
        // Below it the split's panes, side by side, each a leaf of its own.
        let placed: Vec<(PaneRef, Rect)> = placement.panes.clone();
        assert_eq!(
            placed,
            vec![(pane("b"), Rect::new(0, 1, 20, 9)), (pane("c"), Rect::new(21, 1, 19, 9))]
        );
        assert_eq!(placement.leaves.len(), 3);
        assert_eq!(placement.splits.len(), 1);
    }

    #[test]
    fn panes_of_a_group_are_found_shown_and_revealed() -> Result<(), String> {
        let mut root = stack_with_group();
        assert!(root.shows(&pane("c")));
        assert!(!root.shows(&pane("a")));
        // A pane of the group has a strip of its own; its stack is the outer one.
        let (own, _) = root.leaf_of(&pane("c")).ok_or("no leaf")?;
        assert_eq!(own.len(), 1);
        let (stack, active) = root.stack_of(&pane("c")).ok_or("no stack")?;
        assert_eq!((stack.len(), active), (2, 1));
        // Showing `a` hides the group.
        assert!(root.reveal(&pane("a")));
        assert!(root.shows(&pane("a")) && !root.shows(&pane("b")));
        // The split of the group is reached through the stack by its path.
        assert!(root.reveal(&pane("b")));
        assert!(matches!(root.at_path_mut(&[]), Some(Node::Stack { .. })));
        assert!(matches!(root.at_path_mut(&[false]), Some(Node::Pane { .. })));
        Ok(())
    }

    #[test]
    fn a_group_losing_a_pane_stays_a_tab() {
        let root = stack_with_group();
        let kept = root.retain(&|p| *p != pane("c"));
        let tabs = vec![Node::leaf(pane("a")), Node::leaf(pane("b"))];
        assert_eq!(kept, Some(Node::Stack { tabs, active: 1 }));
        let only_group = stack_with_group().retain(&|p| *p != pane("a"));
        assert!(matches!(only_group, Some(Node::Split { .. })));
    }
}
