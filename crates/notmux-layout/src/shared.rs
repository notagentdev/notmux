//! The pane arrangement the session server keeps for every client.
//!
//! The server holds each project's tree (`LayoutNode`, the app's format) and
//! tells every client about each change; the app and `notmux tui` show the
//! server's trees. The app sends a project's whole tree after a local change
//! (with the revision it started from); `notmux tui` and the orchestrator
//! (`notmux pane …`) send operations, which the server applies with the
//! functions of this module, so every client arranges panes by the same
//! rules: the app's drop zones (the middle of a pane stacks onto it, an edge
//! puts the pane beside it).
//!
//! Panes are addressed like the app's tab drag: terminals by terminal id,
//! editors and browsers by slot id.

use crate::{LayoutNode, SplitDirection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// The `kind` of a server extension request carrying a [`LayoutRequest`].
pub const REQUEST_KIND: &str = "layout";

/// Smallest share a pane keeps in a split when resized (percent).
const MIN_SHARE: f32 = 5.0;

/// The default step of [`resize`]: 5 % of the split.
pub const DEFAULT_RESIZE_STEP: f32 = 0.05;

/// Id prefix of a project of its own (a `notmux tui` workspace, not one of
/// the app's projects); the server names them (`PaneOp::Open`).
pub const OWN_PROJECT_PREFIX: &str = "tui:";

/// Whether the project is one of its own (see [`OWN_PROJECT_PREFIX`]): it
/// ends with its last pane, while an app project stays without panes.
pub fn is_own_project(project_id: &str) -> bool {
    project_id.starts_with(OWN_PROJECT_PREFIX)
}

/// One project's arrangement as the server keeps it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharedProject {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// The project's directory.
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub layout: Option<LayoutNode>,
    /// Pane names by terminal id (the app's `terminal_names`).
    #[serde(default)]
    pub terminal_names: HashMap<String, String>,
    /// Agent runs by slot id (the app's `managed_runs`): these panes adopt
    /// the run's terminal and are never respawned as shells.
    #[serde(default)]
    pub managed_runs: HashMap<String, String>,
    /// Raised by the server on every change.
    #[serde(default)]
    pub revision: u64,
}

impl SharedProject {
    /// Whether the arrangement (tree, names, runs) equals `other`'s,
    /// revisions aside.
    pub fn same_arrangement(&self, other: &SharedProject) -> bool {
        self.terminal_names == other.terminal_names
            && self.managed_runs == other.managed_runs
            && self.name == other.name
            && self.path == other.path
            && serde_json::to_value(&self.layout).ok() == serde_json::to_value(&other.layout).ok()
    }
}

/// The focused pane, shared by every client (as in herdr).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFocus {
    pub project_id: String,
    #[serde(default)]
    pub pane: Option<String>,
}

/// Where a moved pane goes relative to its target (the app's drop zones).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    /// Onto the target, as a tab of its stack.
    Stack,
    Left,
    Right,
    Up,
    Down,
}

/// Who handles a right click on a pane ([`PaneOp::Input`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RightClick {
    /// NotMux's context menu (the default).
    Notmux,
    /// The program in the pane, when it reads the mouse.
    Pane,
}

/// A side of a pane: where a split puts the new pane, which edge a resize
/// moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Side {
    fn direction(self) -> SplitDirection {
        match self {
            Side::Left | Side::Right => SplitDirection::Vertical,
            Side::Up | Side::Down => SplitDirection::Horizontal,
        }
    }

    /// The side comes after the pane in its split (right, down).
    fn after(self) -> bool {
        matches!(self, Side::Right | Side::Down)
    }
}

/// An arrangement operation (`notmux pane …`, `notmux tui`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PaneOp {
    /// Move `pane` onto or beside `target` (same project).
    Move { pane: String, target: String, zone: Zone },
    /// Exchange two panes' places (same project).
    Swap { pane: String, target: String },
    /// A new shell beside `pane`; `ratio` is the new pane's share (0–1).
    Split {
        pane: String,
        side: Side,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ratio: Option<f32>,
        #[serde(default)]
        focus: bool,
    },
    /// A new shell as a tab of `pane`'s stack.
    Tab {
        pane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default)]
        focus: bool,
    },
    /// Set the separator between two groups of panes side by side in one
    /// split: `first` gets `ratio` (0–1) of the space both groups hold (a
    /// client's two-way split over the server's split of several).
    Divide {
        first: Vec<String>,
        second: Vec<String>,
        ratio: f32,
    },
    /// Move the pane's edge on `side` outward by `amount` (share of the
    /// split, 0–1; default [`DEFAULT_RESIZE_STEP`]).
    Resize {
        pane: String,
        side: Side,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        amount: Option<f32>,
    },
    /// Give the pane `ratio` (0–1) of its split.
    Ratio { pane: String, ratio: f32 },
    /// Close the pane; a terminal is killed.
    Close { pane: String },
    /// Show the pane (its tab) and focus it, in every client.
    Focus { pane: String },
    /// Name a terminal pane (the app's "Rename"); `None` clears the name.
    Rename {
        pane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Zoom the pane over its project (the app's fullscreen terminal, the
    /// TUI's zoom) and focus it; `Some(false)` unzooms, `None` toggles.
    Zoom {
        pane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zoom: Option<bool>,
    },
    /// Who gets right clicks on the pane: NotMux's menu, or the program in
    /// it (vim, htop, … with mouse reporting).
    Input { pane: String, right_click: RightClick },
    /// Replace a project's whole tree (`notmux layout apply`).
    Apply { project: String, layout: LayoutNode },
    /// Show the project's kanban board: focus its board pane, or open one
    /// beside `pane` (default: the project's focused or first pane) on
    /// `side` (default right) with `ratio` of the space.
    Board {
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        side: Option<Side>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ratio: Option<f32>,
    },
    /// A new shell in a project: a tab of its focused (else first) pane, or
    /// its only pane when it has none. Without `project`, a new listed
    /// project named `name` (else after its directory) in `cwd` (else
    /// `path`); an app project the server does not know yet starts with
    /// `name` and `path` as well. `cwd`: the
    /// shell's directory (default: the project's). Returns the terminal.
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default)]
        focus: bool,
    },
    /// Close every pane of a project and kill its terminals: an app project
    /// stays without panes, a project of its own goes.
    CloseProject { project: String },
    /// Name a project of its own (the app names its projects).
    RenameProject { project: String, name: String },
    /// Show the pane (its tab in every stack above it) without moving the
    /// focus.
    Show { pane: String },
    /// Put a running terminal into `project` as a tab of its focused (else
    /// first) pane, or as its only pane; a terminal belongs to one project,
    /// so another project showing it lets it go. Without `project`, a new
    /// project of its own named `name` in `path`.
    Adopt {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        terminal: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

/// What a client asks the server (body of an extension request, wrapped in
/// a [`LayoutEnvelope`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayoutRequest {
    /// Every project's arrangement and the focus.
    List,
    /// A client's arrangement of one project after a local change, made on
    /// the server's revision `base`. Refused (`Stale`) when the project
    /// changed since.
    Push { project: SharedProject, base: u64 },
    /// The project was deleted in a client.
    Remove { project_id: String },
    /// A client moved the focus.
    Focus { focus: SharedFocus },
    /// Every pane with its place (`notmux pane list`, `notmux pane layout`).
    Panes,
    Op { op: PaneOp },
    /// The order of the sidebar's top-level entries (project and folder
    /// ids, the app's `project_order`) after a client moved one.
    Order { order: Vec<String> },
    /// The projects whose worktrees are folded away in the sidebar (main
    /// project ids) after a client folded or unfolded one.
    Collapsed { groups: Vec<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayoutEnvelope {
    /// [`REQUEST_KIND`].
    pub kind: String,
    pub request: LayoutRequest,
}

impl LayoutEnvelope {
    pub fn new(request: LayoutRequest) -> Self {
        Self {
            kind: REQUEST_KIND.to_string(),
            request,
        }
    }
}

/// The server's answer to a [`LayoutRequest`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayoutResponse {
    Projects {
        projects: Vec<SharedProject>,
        #[serde(default)]
        focus: Option<SharedFocus>,
        /// The sidebar order (`LayoutRequest::Order`); empty until a client
        /// set one.
        #[serde(default)]
        order: Vec<String>,
        /// The projects whose worktrees are folded away
        /// (`LayoutRequest::Collapsed`).
        #[serde(default)]
        collapsed: Vec<String>,
        /// The zoomed pane of each project that has one ([`PaneOp::Zoom`]).
        #[serde(default)]
        zoomed: BTreeMap<String, String>,
        /// The panes whose right clicks go to their program
        /// ([`PaneOp::Input`]).
        #[serde(default)]
        right_click: Vec<String>,
    },
    Accepted { revision: u64 },
    /// The push was made on an older revision: this is the current one.
    Stale { project: SharedProject },
    Panes {
        panes: Vec<PaneInfo>,
        #[serde(default)]
        focus: Option<SharedFocus>,
    },
    /// The operation was carried out; `pane` is a new pane (split).
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane: Option<String>,
    },
    Error { code: String, message: String },
}

/// What the server tells every client.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LayoutEvent {
    LayoutChanged { project: SharedProject },
    LayoutRemoved { project_id: String },
    /// The focus moved. `explicit`: someone asked for this pane or project
    /// to be shown (`notmux pane focus`, `notmux project focus`), so every
    /// client shows it; otherwise a client only reports where its user is,
    /// and the others keep showing what they show (herdr's per-client
    /// location).
    LayoutFocus {
        focus: SharedFocus,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        explicit: bool,
    },
    /// The sidebar order changed.
    OrderChanged { order: Vec<String> },
    /// The projects whose worktrees are folded away changed.
    CollapsedChanged { groups: Vec<String> },
    /// A pane was zoomed or unzoomed: the zoomed pane of each project.
    ZoomChanged { zoomed: BTreeMap<String, String> },
    /// The panes whose right clicks go to their program changed.
    RightClickChanged { panes: Vec<String> },
}

/// `ids` (a sidebar's top-level entries in its order) arranged by the
/// server's `order`: the ids it names first, in its order, then the others
/// as they were. Ids the server names but `ids` lacks are skipped.
pub fn arrange(ids: &[String], order: &[String]) -> Vec<String> {
    let mut out: Vec<String> = order.iter().filter(|id| ids.contains(id)).cloned().collect();
    out.extend(ids.iter().filter(|id| !order.contains(id)).cloned());
    out
}

/// `order` with `id` moved before `before` (to the end with `None`).
/// `None` when nothing moves (unknown ids, the same place).
pub fn move_before(order: &[String], id: &str, before: Option<&str>) -> Option<Vec<String>> {
    if before == Some(id) || !order.iter().any(|o| o == id) {
        return None;
    }
    let mut out: Vec<String> = order.iter().filter(|o| *o != id).cloned().collect();
    let at = match before {
        Some(target) => out.iter().position(|o| o == target)?,
        None => out.len(),
    };
    out.insert(at, id.to_string());
    (out != order).then_some(out)
}

/// A pane with its place, for the orchestrator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneInfo {
    /// Terminal id (editors, browsers, terminals without one: slot id).
    pub pane: String,
    pub project_id: String,
    pub project_name: String,
    pub slot_id: String,
    /// terminal, editor, browser or board.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Shown (the active tab of every stack above it).
    pub visible: bool,
    pub focused: bool,
    /// Index in its stack and the stack's size (1 when not stacked).
    pub tab: usize,
    pub tabs: usize,
    /// Place in the project's area, as shares 0–1 (top-left origin).
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Zoomed over its project ([`PaneOp::Zoom`]).
    #[serde(default)]
    pub zoomed: bool,
    /// Who gets its right clicks ([`PaneOp::Input`]).
    #[serde(default = "default_right_click")]
    pub right_click: RightClick,
}

fn default_right_click() -> RightClick {
    RightClick::Notmux
}

/// Why an operation could not be carried out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpError {
    pub code: &'static str,
    pub message: String,
}

impl OpError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

fn path_of(tree: &LayoutNode, pane: &str) -> Result<Vec<usize>, OpError> {
    tree.find_pane_path(pane)
        .ok_or_else(|| OpError::new("pane_not_found", format!("no pane {pane}")))
}

/// Move `pane` onto (`Zone::Stack`) or beside `target`, as the app's tab
/// drag does. Beside itself: a pane of a stack (the shown tab, dragged to
/// its own pane's edge) leaves the stack and goes beside it.
pub fn move_pane(tree: &mut LayoutNode, pane: &str, target: &str, zone: Zone) -> Result<(), OpError> {
    if pane == target {
        return pull_out_of_stack(tree, pane, zone);
    }
    let source_path = path_of(tree, pane)?;
    path_of(tree, target)?;
    if source_path.is_empty() {
        return Err(OpError::new("invalid", "the only pane cannot move"));
    }
    let source = tree
        .remove_at_path(&source_path)
        .ok_or_else(|| OpError::new("pane_not_found", format!("no pane {pane}")))?;
    let target_path = path_of(tree, target)?;
    insert_at_zone(tree, source, &target_path, zone);
    tree.normalize();
    Ok(())
}

/// Take `pane` out of the stack it is a tab of and put it at `zone` of
/// what is left of that stack.
fn pull_out_of_stack(tree: &mut LayoutNode, pane: &str, zone: Zone) -> Result<(), OpError> {
    let refused = || OpError::new("invalid", "a pane cannot move onto itself");
    if zone == Zone::Stack {
        return Err(refused());
    }
    let source_path = path_of(tree, pane)?;
    let Some((_, stack_path)) = source_path.split_last() else {
        return Err(refused());
    };
    let stack_path = stack_path.to_vec();
    if !matches!(tree.get_at_path(&stack_path), Some(LayoutNode::Tabs { children, .. }) if children.len() > 1) {
        return Err(refused());
    }
    let source = tree
        .remove_at_path(&source_path)
        .ok_or_else(|| OpError::new("pane_not_found", format!("no pane {pane}")))?;
    insert_at_zone(tree, source, &stack_path, zone);
    tree.normalize();
    Ok(())
}

/// Insert `node` relative to the node at `target_path` (the app's
/// `insert_node_at_drop_zone`): stacking onto a pane in a stack joins that
/// stack after it; otherwise the target is wrapped.
fn insert_at_zone(tree: &mut LayoutNode, node: LayoutNode, target_path: &[usize], zone: Zone) {
    if zone == Zone::Stack
        && let Some((index, parent)) = target_path.split_last()
        && let Some(LayoutNode::Tabs {
            children,
            active_tab,
        }) = tree.get_at_path_mut(parent)
    {
        let at = index + 1;
        children.insert(at, node);
        *active_tab = at;
        return;
    }
    let target_path = stack_or_pane(tree, target_path);
    let Some(target) = tree.get_at_path_mut(&target_path) else {
        return;
    };
    let old = std::mem::replace(target, LayoutNode::new_terminal());
    *target = match zone {
        Zone::Stack => LayoutNode::Tabs {
            children: vec![old, node],
            active_tab: 1,
        },
        Zone::Up => split_of(SplitDirection::Horizontal, node, old, 50.0),
        Zone::Down => split_of(SplitDirection::Horizontal, old, node, 50.0),
        Zone::Left => split_of(SplitDirection::Vertical, node, old, 50.0),
        Zone::Right => split_of(SplitDirection::Vertical, old, node, 50.0),
    };
}

/// The path a split beside the pane at `path` goes to: its whole stack
/// when it is a tab (a tab holds one pane), else the pane itself.
fn stack_or_pane(tree: &LayoutNode, path: &[usize]) -> Vec<usize> {
    match path.split_last() {
        Some((_, parent)) if matches!(tree.get_at_path(parent), Some(LayoutNode::Tabs { .. })) => parent.to_vec(),
        _ => path.to_vec(),
    }
}

fn split_of(direction: SplitDirection, first: LayoutNode, second: LayoutNode, first_share: f32) -> LayoutNode {
    LayoutNode::Split {
        direction,
        sizes: vec![first_share, 100.0 - first_share],
        children: vec![first, second],
    }
}

/// Exchange the places of two panes.
pub fn swap(tree: &mut LayoutNode, pane: &str, target: &str) -> Result<(), OpError> {
    if pane == target {
        return Err(OpError::new("invalid", "a pane cannot swap with itself"));
    }
    let a = path_of(tree, pane)?;
    let b = path_of(tree, target)?;
    let first = tree.get_at_path(&a).cloned();
    let second = tree.get_at_path(&b).cloned();
    let (Some(first), Some(second)) = (first, second) else {
        return Err(OpError::new("pane_not_found", "pane vanished"));
    };
    if let Some(node) = tree.get_at_path_mut(&a) {
        *node = second;
    }
    if let Some(node) = tree.get_at_path_mut(&b) {
        *node = first;
    }
    Ok(())
}

/// Put `leaf` beside `pane` on `side`; `ratio` is the new pane's share.
pub fn split(tree: &mut LayoutNode, pane: &str, side: Side, leaf: LayoutNode, ratio: Option<f32>) -> Result<(), OpError> {
    let share = match ratio {
        Some(r) if r.is_finite() && r > 0.0 && r < 1.0 => r * 100.0,
        Some(r) => return Err(OpError::new("invalid", format!("ratio {r} is not between 0 and 1"))),
        None => 50.0,
    };
    let path = stack_or_pane(tree, &path_of(tree, pane)?);
    let Some(target) = tree.get_at_path_mut(&path) else {
        return Err(OpError::new("pane_not_found", format!("no pane {pane}")));
    };
    let old = std::mem::replace(target, LayoutNode::new_terminal());
    *target = if side.after() {
        split_of(side.direction(), old, leaf, 100.0 - share)
    } else {
        split_of(side.direction(), leaf, old, share)
    };
    tree.normalize();
    Ok(())
}

/// Put `leaf` as a tab of `pane`'s stack (a stack of two when `pane` is
/// alone), shown.
pub fn add_tab(tree: &mut LayoutNode, pane: &str, leaf: LayoutNode) -> Result<(), OpError> {
    let path = path_of(tree, pane)?;
    insert_at_zone(tree, leaf, &path, Zone::Stack);
    tree.normalize();
    Ok(())
}

/// Give the panes of `first` `ratio` of the space they share with the panes
/// of `second` in their common split; each group keeps its inner
/// proportions.
pub fn divide(tree: &mut LayoutNode, first: &[String], second: &[String], ratio: f32) -> Result<(), OpError> {
    if !ratio.is_finite() || ratio <= 0.0 || ratio >= 1.0 {
        return Err(OpError::new("invalid", format!("ratio {ratio} is not between 0 and 1")));
    }
    if first.is_empty() || second.is_empty() {
        return Err(OpError::new("invalid", "both sides need a pane"));
    }
    let paths: Vec<Vec<usize>> = first
        .iter()
        .chain(second)
        .map(|p| path_of(tree, p))
        .collect::<Result<_, _>>()?;
    // The deepest node above every pane.
    let mut common: Vec<usize> = paths[0].clone();
    for path in &paths[1..] {
        let shared = common.iter().zip(path).take_while(|(a, b)| a == b).count();
        common.truncate(shared);
    }
    let depth = common.len();
    let child = |path: &Vec<usize>| path.get(depth).copied();
    let (a, b) = paths.split_at(first.len());
    let range = |group: &[Vec<usize>]| -> Option<(usize, usize)> {
        let indices: Vec<usize> = group.iter().filter_map(child).collect();
        Some((*indices.iter().min()?, *indices.iter().max()?))
    };
    let (Some((a_lo, a_hi)), Some((b_lo, b_hi))) = (range(a), range(b)) else {
        return Err(OpError::new("invalid", "a pane is the whole split"));
    };
    let (lo1, hi1, lo2, hi2, share) = if a_hi < b_lo {
        (a_lo, a_hi, b_lo, b_hi, ratio)
    } else if b_hi < a_lo {
        (b_lo, b_hi, a_lo, a_hi, 1.0 - ratio)
    } else {
        return Err(OpError::new("invalid", "the two sides overlap"));
    };
    let Some(LayoutNode::Split { sizes, .. }) = tree.get_at_path_mut(&common) else {
        return Err(OpError::new("invalid", "the panes are not side by side in one split"));
    };
    let sum = |lo: usize, hi: usize, sizes: &[f32]| sizes.get(lo..=hi).map(|s| s.iter().sum::<f32>()).unwrap_or(0.0);
    let (s1, s2) = (sum(lo1, hi1, sizes), sum(lo2, hi2, sizes));
    if s1 <= 0.0 || s2 <= 0.0 {
        return Err(OpError::new("invalid", "split sizes are broken"));
    }
    let total = s1 + s2;
    let share = share.clamp(MIN_SHARE / 100.0, 1.0 - MIN_SHARE / 100.0);
    for size in &mut sizes[lo1..=hi1] {
        *size *= share * total / s1;
    }
    for size in &mut sizes[lo2..=hi2] {
        *size *= (1.0 - share) * total / s2;
    }
    Ok(())
}

/// The nearest split above `path` in `direction`: its path and the index of
/// the child leading to `path`.
fn enclosing_split(tree: &LayoutNode, path: &[usize], direction: Option<SplitDirection>) -> Option<(Vec<usize>, usize)> {
    for depth in (0..path.len()).rev() {
        let parent = &path[..depth];
        if let Some(LayoutNode::Split { direction: d, .. }) = tree.get_at_path(parent)
            && direction.is_none_or(|want| *d == want)
        {
            return Some((parent.to_vec(), path[depth]));
        }
    }
    None
}

/// Move the pane's edge on `side` outward by `amount` of its split: the
/// neighbour on that side gives the space.
pub fn resize(tree: &mut LayoutNode, pane: &str, side: Side, amount: Option<f32>) -> Result<(), OpError> {
    let amount = amount.unwrap_or(DEFAULT_RESIZE_STEP);
    if !amount.is_finite() || amount <= 0.0 || amount >= 1.0 {
        return Err(OpError::new("invalid", format!("amount {amount} is not between 0 and 1")));
    }
    let mut path = path_of(tree, pane)?;
    // The nearest split in the side's direction where a neighbour lies on
    // that side.
    loop {
        let Some((parent, index)) = enclosing_split(tree, &path, Some(side.direction())) else {
            return Err(OpError::new("invalid", format!("{pane} has no neighbour on that side")));
        };
        let Some(LayoutNode::Split { sizes, children, .. }) = tree.get_at_path_mut(&parent) else {
            return Err(OpError::new("invalid", "layout changed"));
        };
        let neighbour = if side.after() {
            (index + 1 < children.len()).then_some(index + 1)
        } else {
            index.checked_sub(1)
        };
        let Some(neighbour) = neighbour else {
            path = parent;
            continue;
        };
        let total: f32 = sizes.iter().sum();
        let step = (amount * total).min((sizes[neighbour] - MIN_SHARE * total / 100.0).max(0.0));
        sizes[neighbour] -= step;
        sizes[index] += step;
        return Ok(());
    }
}

/// Give the pane `ratio` of its nearest split; the other children keep their
/// proportions.
pub fn set_ratio(tree: &mut LayoutNode, pane: &str, ratio: f32) -> Result<(), OpError> {
    if !ratio.is_finite() || ratio <= 0.0 || ratio >= 1.0 {
        return Err(OpError::new("invalid", format!("ratio {ratio} is not between 0 and 1")));
    }
    let path = path_of(tree, pane)?;
    let Some((parent, index)) = enclosing_split(tree, &path, None) else {
        return Err(OpError::new("invalid", format!("{pane} is not in a split")));
    };
    let Some(LayoutNode::Split { sizes, .. }) = tree.get_at_path_mut(&parent) else {
        return Err(OpError::new("invalid", "layout changed"));
    };
    let total: f32 = sizes.iter().sum();
    let others: f32 = total - sizes[index];
    let want = ratio * total;
    for (i, size) in sizes.iter_mut().enumerate() {
        if i == index {
            *size = want;
        } else if others > 0.0 {
            *size = *size / others * (total - want);
        }
    }
    Ok(())
}

/// Remove the pane. `Ok(None)`: it was the only one (no tree left);
/// otherwise the removed leaf.
pub fn close(tree: &mut LayoutNode, pane: &str) -> Result<Option<LayoutNode>, OpError> {
    let path = path_of(tree, pane)?;
    if path.is_empty() {
        return Ok(None);
    }
    let removed = tree.remove_at_path(&path);
    tree.normalize();
    Ok(removed)
}

/// Take `terminals` out of the project's tree, with their names and agent
/// runs. `true` when the project has no pane left (no tree).
pub fn drop_terminals(project: &mut SharedProject, terminals: &[String]) -> bool {
    for id in terminals {
        let Some(tree) = project.layout.as_mut() else {
            break;
        };
        if tree.find_pane_path(id).is_none() {
            continue;
        }
        if let Some(slot) = tree.find_terminal_slot_id(id) {
            project.managed_runs.remove(&slot);
        }
        project.terminal_names.remove(id);
        if let Ok(None) = close(tree, id) {
            project.layout = None;
        }
    }
    project.layout.is_none()
}

/// Remove further leaves of a terminal the tree shows more than once (its
/// name and agent run stay with the one left). `true` when one was removed.
pub fn drop_duplicate_leaves(project: &mut SharedProject) -> bool {
    let mut changed = false;
    while let Some(tree) = project.layout.as_mut() {
        let mut seen = std::collections::HashSet::new();
        let Some(twice) = tree.collect_terminal_ids().into_iter().find(|id| !seen.insert(id.clone())) else {
            break;
        };
        // `close` takes the first leaf with the id; another one stays. The
        // removed leaf's agent run goes unless the kept one has its slot.
        match close(tree, &twice) {
            Ok(Some(removed)) => {
                changed = true;
                if let Some(slot) = removed.slot_id()
                    && tree.find_path_by_slot_id(slot).is_none()
                {
                    project.managed_runs.remove(slot);
                }
            }
            _ => break,
        }
    }
    changed
}

/// Make the pane the shown tab of every stack above it.
pub fn reveal(tree: &mut LayoutNode, pane: &str) -> Result<(), OpError> {
    let path = path_of(tree, pane)?;
    tree.activate_tabs_along_path(&path);
    Ok(())
}

/// Place an orchestrated worker's leaf, as notherdr does: the first worker
/// of a root splits the root to the right, a later one goes below the
/// previous worker. Without the root in this tree, the leaf goes to the
/// right of the whole tree.
pub fn place_worker(tree: &mut LayoutNode, root: Option<&str>, previous: Option<&str>, leaf: LayoutNode) {
    let anchor = previous
        .filter(|p| tree.find_pane_path(p).is_some())
        .map(|p| (p.to_string(), Side::Down))
        .or_else(|| {
            root.filter(|r| tree.find_pane_path(r).is_some())
                .map(|r| (r.to_string(), Side::Right))
        });
    match anchor {
        Some((pane, side)) => {
            // Beside the anchor's whole stack, not inside it.
            let target = tree.find_pane_path(&pane).map(|path| stack_or_pane(tree, &path));
            if let Some(path) = target
                && let Some(node) = tree.get_at_path_mut(&path)
            {
                let old = std::mem::replace(node, LayoutNode::new_terminal());
                *node = if side.after() {
                    split_of(side.direction(), old, leaf, 50.0)
                } else {
                    split_of(side.direction(), leaf, old, 50.0)
                };
            }
        }
        None => {
            let old = std::mem::replace(tree, LayoutNode::new_terminal());
            *tree = split_of(SplitDirection::Vertical, old, leaf, 50.0);
        }
    }
    tree.normalize();
}

/// Every pane of `project` with its place.
pub fn panes_of(project: &SharedProject, focus: Option<&SharedFocus>) -> Vec<PaneInfo> {
    let mut out = Vec::new();
    if let Some(tree) = &project.layout {
        let focused = focus
            .filter(|f| f.project_id == project.id)
            .and_then(|f| f.pane.as_deref());
        collect(tree, project, focused, Rect::FULL, true, (0, 1), &mut out);
    }
    out
}

#[derive(Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    const FULL: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
}

fn collect(
    node: &LayoutNode,
    project: &SharedProject,
    focused: Option<&str>,
    rect: Rect,
    visible: bool,
    tab: (usize, usize),
    out: &mut Vec<PaneInfo>,
) {
    match node {
        LayoutNode::Split {
            direction,
            sizes,
            children,
        } => {
            let total: f32 = sizes.iter().sum();
            let mut offset = 0.0;
            for (i, child) in children.iter().enumerate() {
                let share = match sizes.get(i) {
                    Some(size) if total > 0.0 => size / total,
                    _ => 1.0 / children.len().max(1) as f32,
                };
                let part = match direction {
                    SplitDirection::Vertical => Rect {
                        x: rect.x + offset * rect.w,
                        y: rect.y,
                        w: share * rect.w,
                        h: rect.h,
                    },
                    SplitDirection::Horizontal => Rect {
                        x: rect.x,
                        y: rect.y + offset * rect.h,
                        w: rect.w,
                        h: share * rect.h,
                    },
                };
                offset += share;
                collect(child, project, focused, part, visible, (0, 1), out);
            }
        }
        LayoutNode::Tabs {
            children,
            active_tab,
        } => {
            for (i, child) in children.iter().enumerate() {
                collect(child, project, focused, rect, visible && i == *active_tab, (i, children.len()), out);
            }
        }
        leaf => {
            let slot_id = leaf.slot_id().unwrap_or_default().to_string();
            let (kind, terminal_id) = match leaf {
                LayoutNode::Terminal { terminal_id, .. } => ("terminal", terminal_id.clone()),
                LayoutNode::Editor { .. } => ("editor", None),
                LayoutNode::Board { .. } => ("board", None),
                _ => ("browser", None),
            };
            let pane = terminal_id.clone().unwrap_or_else(|| slot_id.clone());
            out.push(PaneInfo {
                focused: focused == Some(pane.as_str()),
                name: terminal_id
                    .as_ref()
                    .and_then(|id| project.terminal_names.get(id).cloned()),
                run_id: project.managed_runs.get(&slot_id).cloned(),
                pane,
                project_id: project.id.clone(),
                project_name: project.name.clone(),
                slot_id,
                kind: kind.to_string(),
                visible,
                tab: tab.0,
                tabs: tab.1,
                x: rect.x,
                y: rect.y,
                width: rect.w,
                height: rect.h,
                zoomed: false,
                right_click: RightClick::Notmux,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_server_order_arranges_known_ids_and_keeps_new_ones_after() {
        let local = ids(&["a", "b", "c", "new"]);
        assert_eq!(arrange(&local, &ids(&["c", "gone", "a", "b"])), ids(&["c", "a", "b", "new"]));
        assert_eq!(arrange(&local, &[]), local);
    }

    #[test]
    fn moving_an_entry_puts_it_before_its_target_or_last() {
        let order = ids(&["a", "b", "c"]);
        assert_eq!(move_before(&order, "c", Some("a")), Some(ids(&["c", "a", "b"])));
        assert_eq!(move_before(&order, "a", Some("c")), Some(ids(&["b", "a", "c"])));
        assert_eq!(move_before(&order, "a", None), Some(ids(&["b", "c", "a"])));
        // Nothing moves: onto itself, before its successor, unknown ids.
        assert_eq!(move_before(&order, "a", Some("a")), None);
        assert_eq!(move_before(&order, "a", Some("b")), None);
        assert_eq!(move_before(&order, "x", Some("a")), None);
        assert_eq!(move_before(&order, "a", Some("x")), None);
    }

    fn leaf(id: &str) -> LayoutNode {
        LayoutNode::new_terminal_with_ids(format!("slot-{id}"), id)
    }

    fn row(ids: &[&str]) -> LayoutNode {
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![100.0 / ids.len() as f32; ids.len()],
            children: ids.iter().map(|id| leaf(id)).collect(),
        }
    }

    fn project(tree: LayoutNode) -> SharedProject {
        SharedProject {
            id: "p".into(),
            name: "proj".into(),
            path: "/tmp".into(),
            layout: Some(tree),
            terminal_names: HashMap::new(),
            managed_runs: HashMap::new(),
            revision: 0,
        }
    }

    fn places(tree: &LayoutNode) -> Vec<(String, f32, f32, f32, f32, bool)> {
        panes_of(&project(tree.clone()), None)
            .into_iter()
            .map(|p| (p.pane, p.x, p.y, p.width, p.height, p.visible))
            .collect()
    }

    fn close_to(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.001
    }

    #[test]
    fn moving_beside_a_pane_splits_it_like_the_app_drop_zones() -> Result<(), OpError> {
        let mut tree = row(&["a", "b", "c"]);
        move_pane(&mut tree, "c", "a", Zone::Down)?;
        // a and c share the first column, a above c.
        let p = places(&tree);
        assert_eq!(p.len(), 3);
        let a = p.iter().find(|x| x.0 == "a").ok_or(OpError::new("t", "a"))?;
        let c = p.iter().find(|x| x.0 == "c").ok_or(OpError::new("t", "c"))?;
        assert!(close_to(a.1, c.1) && a.2 < c.2);
        Ok(())
    }

    #[test]
    fn moving_onto_a_pane_stacks_it_and_joins_an_existing_stack() -> Result<(), OpError> {
        let mut tree = row(&["a", "b", "c"]);
        move_pane(&mut tree, "b", "a", Zone::Stack)?;
        move_pane(&mut tree, "c", "a", Zone::Stack)?;
        let infos = panes_of(&project(tree.clone()), None);
        // One stack of three (no nested stacks), the moved pane shown.
        assert!(infos.iter().all(|p| p.tabs == 3));
        let shown: Vec<_> = infos.iter().filter(|p| p.visible).map(|p| p.pane.as_str()).collect();
        assert_eq!(shown, vec!["c"]);
        assert!(matches!(tree, LayoutNode::Tabs { .. }));
        Ok(())
    }

    #[test]
    fn the_shown_tab_dragged_to_its_own_edge_leaves_the_stack() -> Result<(), OpError> {
        // A stack of a and b beside c; b (shown) dragged to the right edge
        // of its own pane.
        let mut tree = LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![
                LayoutNode::Tabs {
                    children: vec![leaf("a"), leaf("b")],
                    active_tab: 1,
                },
                leaf("c"),
            ],
        };
        move_pane(&mut tree, "b", "b", Zone::Right)?;
        let p = places(&tree);
        assert_eq!(p.len(), 3);
        // No stack is left; all three are shown, a | b | c.
        assert!(p.iter().all(|x| x.5), "{p:?}");
        let x_of = |id: &str| p.iter().find(|x| x.0 == id).map(|x| x.1).ok_or(OpError::new("t", "missing"));
        assert!(x_of("a")? < x_of("b")? && x_of("b")? < x_of("c")?);
        // Onto its own centre, or a pane in no stack: nothing moves.
        let before = places(&tree);
        assert_eq!(move_pane(&mut tree, "b", "b", Zone::Stack).map_err(|e| e.code), Err("invalid"));
        assert_eq!(move_pane(&mut tree, "b", "b", Zone::Left).map_err(|e| e.code), Err("invalid"));
        assert_eq!(places(&tree), before);
        Ok(())
    }

    #[test]
    fn a_side_of_a_tab_splits_its_whole_stack() -> Result<(), OpError> {
        // c dropped on the right of b, a tab of the stack a, b: c goes beside
        // the stack, no tab holds a split.
        let stack = || LayoutNode::Tabs {
            children: vec![leaf("a"), leaf("b")],
            active_tab: 1,
        };
        let mut tree = LayoutNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![50.0, 50.0],
            children: vec![stack(), leaf("c")],
        };
        move_pane(&mut tree, "c", "b", Zone::Right)?;
        let LayoutNode::Split { direction, children, .. } = &tree else {
            return Err(OpError::new("t", format!("expected a split, got {tree:?}")));
        };
        assert_eq!(*direction, SplitDirection::Vertical);
        assert!(matches!(children.as_slice(), [LayoutNode::Tabs { children, .. }, _] if children.len() == 2));
        // A split of a tab: beside the stack too.
        let mut tree = stack();
        split(&mut tree, "a", Side::Down, leaf("d"), None)?;
        let LayoutNode::Split { children, .. } = &tree else {
            return Err(OpError::new("t", format!("expected a split, got {tree:?}")));
        };
        assert!(matches!(children.as_slice(), [LayoutNode::Tabs { .. }, LayoutNode::Terminal { .. }]));
        Ok(())
    }

    #[test]
    fn the_only_pane_and_unknown_panes_are_refused() {
        let mut single = leaf("a");
        assert_eq!(move_pane(&mut single, "a", "a", Zone::Left).map_err(|e| e.code), Err("invalid"));
        let mut tree = row(&["a", "b"]);
        assert_eq!(move_pane(&mut tree, "x", "a", Zone::Left).map_err(|e| e.code), Err("pane_not_found"));
        assert_eq!(move_pane(&mut tree, "a", "x", Zone::Left).map_err(|e| e.code), Err("pane_not_found"));
        // A refused move leaves the tree as it was.
        assert_eq!(places(&tree).len(), 2);
    }

    #[test]
    fn swap_exchanges_places() -> Result<(), OpError> {
        let mut tree = row(&["a", "b"]);
        swap(&mut tree, "a", "b")?;
        let p = places(&tree);
        assert_eq!(p[0].0, "b");
        assert_eq!(p[1].0, "a");
        Ok(())
    }

    #[test]
    fn split_puts_the_new_pane_on_the_side_with_its_ratio() -> Result<(), OpError> {
        let mut tree = leaf("a");
        split(&mut tree, "a", Side::Right, leaf("n"), Some(0.3))?;
        let p = places(&tree);
        assert_eq!(p[1].0, "n");
        assert!(close_to(p[1].3, 0.3) && close_to(p[0].3, 0.7));
        split(&mut tree, "a", Side::Up, leaf("u"), None)?;
        let p = places(&tree);
        let u = p.iter().find(|x| x.0 == "u").ok_or(OpError::new("t", "u"))?;
        assert!(close_to(u.2, 0.0) && close_to(u.4, 0.5) && close_to(u.3, 0.7));
        assert!(split(&mut tree, "a", Side::Left, leaf("z"), Some(1.5)).is_err());
        Ok(())
    }

    #[test]
    fn resize_takes_space_from_the_neighbour_on_that_side() -> Result<(), OpError> {
        let mut tree = row(&["a", "b"]);
        resize(&mut tree, "a", Side::Right, Some(0.1))?;
        let p = places(&tree);
        assert!(close_to(p[0].3, 0.6) && close_to(p[1].3, 0.4));
        // No neighbour to the left of the first pane.
        assert!(resize(&mut tree, "a", Side::Left, None).is_err());
        // Up/down: no vertical split.
        assert!(resize(&mut tree, "a", Side::Down, None).is_err());
        Ok(())
    }

    #[test]
    fn resize_climbs_to_the_split_that_has_a_neighbour() -> Result<(), OpError> {
        // [a | (b over c)]: c growing left takes from a.
        let mut tree = row(&["a", "b"]);
        split(&mut tree, "b", Side::Down, leaf("c"), None)?;
        resize(&mut tree, "c", Side::Left, Some(0.1))?;
        let p = places(&tree);
        let a = p.iter().find(|x| x.0 == "a").ok_or(OpError::new("t", "a"))?;
        assert!(close_to(a.3, 0.4));
        Ok(())
    }

    #[test]
    fn ratio_sets_the_share_and_keeps_the_others_proportional() -> Result<(), OpError> {
        let mut tree = row(&["a", "b", "c"]);
        set_ratio(&mut tree, "a", 0.5)?;
        let p = places(&tree);
        assert!(close_to(p[0].3, 0.5) && close_to(p[1].3, 0.25) && close_to(p[2].3, 0.25));
        assert!(set_ratio(&mut leaf("a"), "a", 0.5).is_err());
        Ok(())
    }

    #[test]
    fn divide_sets_the_separator_between_two_groups_of_a_wider_split() -> Result<(), OpError> {
        // A client shows [a | (b | c)] for the server's [a | b | c].
        let mut tree = row(&["a", "b", "c"]);
        divide(&mut tree, &["a".into()], &["b".into(), "c".into()], 0.5)?;
        let p = places(&tree);
        assert!(close_to(p[0].3, 0.5) && close_to(p[1].3, 0.25) && close_to(p[2].3, 0.25));
        // The inner separator: b against c, a untouched.
        divide(&mut tree, &["b".into()], &["c".into()], 0.2)?;
        let p = places(&tree);
        assert!(close_to(p[0].3, 0.5) && close_to(p[1].3, 0.1) && close_to(p[2].3, 0.4));
        assert!(divide(&mut tree, &["a".into()], &["a".into()], 0.5).is_err());
        Ok(())
    }

    #[test]
    fn a_tab_joins_the_pane_stack() -> Result<(), OpError> {
        let mut tree = row(&["a", "b"]);
        add_tab(&mut tree, "a", leaf("n"))?;
        add_tab(&mut tree, "n", leaf("m"))?;
        let infos = panes_of(&project(tree), None);
        let stacked: Vec<_> = infos.iter().filter(|p| p.tabs == 3).map(|p| p.pane.as_str()).collect();
        assert_eq!(stacked, vec!["a", "n", "m"]);
        Ok(())
    }

    #[test]
    fn close_removes_the_pane_and_reports_the_last_one() -> Result<(), OpError> {
        let mut tree = row(&["a", "b"]);
        assert!(close(&mut tree, "a")?.is_some());
        assert_eq!(places(&tree).len(), 1);
        assert!(close(&mut tree, "b")?.is_none());
        Ok(())
    }

    #[test]
    fn workers_go_right_of_the_root_then_below_the_previous_one() -> Result<(), OpError> {
        let mut tree = leaf("root");
        place_worker(&mut tree, Some("root"), None, leaf("w1"));
        place_worker(&mut tree, Some("root"), Some("w1"), leaf("w2"));
        let p = places(&tree);
        let get = |id: &str| {
            p.iter()
                .find(|x| x.0 == id)
                .cloned()
                .ok_or_else(|| OpError::new("missing", id.to_string()))
        };
        let (root, w1, w2) = (get("root")?, get("w1")?, get("w2")?);
        // Root keeps the left half at full height.
        assert!(close_to(root.1, 0.0) && close_to(root.4, 1.0) && close_to(root.3, 0.5));
        assert!(close_to(w1.1, 0.5) && close_to(w2.1, 0.5) && w1.2 < w2.2);
        Ok(())
    }

    #[test]
    fn a_worker_without_its_root_goes_right_of_everything() {
        let mut tree = leaf("a");
        place_worker(&mut tree, Some("gone"), None, leaf("w"));
        let p = places(&tree);
        assert_eq!(p.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["a", "w"]);
    }

    #[test]
    fn a_worker_beside_a_stacked_root_goes_beside_the_whole_stack() -> Result<(), OpError> {
        let mut tree = row(&["root", "b"]);
        move_pane(&mut tree, "b", "root", Zone::Stack)?;
        place_worker(&mut tree, Some("root"), None, leaf("w"));
        let infos = panes_of(&project(tree.clone()), None);
        let w = infos.iter().find(|p| p.pane == "w").ok_or(OpError::new("t", "w"))?;
        assert_eq!(w.tabs, 1);
        assert!(close_to(w.x, 0.5));
        Ok(())
    }

    #[test]
    fn panes_report_names_runs_focus_and_hidden_tabs() -> Result<(), OpError> {
        let mut tree = row(&["a", "b"]);
        move_pane(&mut tree, "b", "a", Zone::Stack)?;
        reveal(&mut tree, "a")?;
        let mut p = project(tree);
        p.terminal_names.insert("a".into(), "main".into());
        p.managed_runs.insert("slot-b".into(), "run-1".into());
        let focus = SharedFocus {
            project_id: "p".into(),
            pane: Some("a".into()),
        };
        let infos = panes_of(&p, Some(&focus));
        let a = infos.iter().find(|x| x.pane == "a").ok_or(OpError::new("t", "a"))?;
        let b = infos.iter().find(|x| x.pane == "b").ok_or(OpError::new("t", "b"))?;
        assert!(a.visible && a.focused && a.name.as_deref() == Some("main"));
        assert!(!b.visible && !b.focused && b.run_id.as_deref() == Some("run-1"));
        Ok(())
    }

    #[test]
    fn requests_round_trip_as_json() -> Result<(), serde_json::Error> {
        let envelope = LayoutEnvelope::new(LayoutRequest::Op {
            op: PaneOp::Move {
                pane: "a".into(),
                target: "b".into(),
                zone: Zone::Stack,
            },
        });
        let text = serde_json::to_string(&envelope)?;
        assert!(text.contains("\"kind\":\"layout\""), "{text}");
        let back: LayoutEnvelope = serde_json::from_str(&text)?;
        assert!(matches!(back.request, LayoutRequest::Op { op: PaneOp::Move { zone: Zone::Stack, .. } }));
        Ok(())
    }
}
