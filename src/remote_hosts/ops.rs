//! What an action on a remote project becomes. Pane changes go to the
//! host's session server as its layout operations (`PaneOp`, as `notmux
//! tui` and `notmux pane` send them), so the host's app and every other
//! client see the same arrangement; visual state (split sizes, minimized,
//! fullscreen, active tab, focus) stays in this app, as before; the rest is
//! forwarded to the host (`ProjectRequest::Action`). Pure, no GPUI.

use super::view::strip;
use crate::remote::types::ActionRequest;
use crate::workspace::state::{LayoutNode, SplitDirection};
use notmux_layout::shared::{PaneOp, Side, Zone};

#[derive(Debug)]
pub enum Step {
    /// A layout operation for the host's server.
    Op(PaneOp),
    /// Close the project's last pane: the server keeps no empty tree for
    /// an operation, so the terminal is killed and the empty tree pushed.
    CloseLast { pane: String },
    /// A shell in a project without panes: spawned, then its tree pushed.
    FirstTerminal,
    /// A pane name, pushed with the project.
    Rename { terminal_id: String, name: String },
}

#[derive(Debug)]
pub enum Plan {
    Steps(Vec<Step>),
    /// Executed on this app's workspace.
    Local,
    /// Sent to the host as it is.
    Forward,
}

/// The host's id of the pane shown at `path` (a stack: its shown tab; a
/// split: its first pane).
pub fn pane_at(conn: &str, tree: &LayoutNode, path: &[usize]) -> Option<String> {
    let mut node = tree.get_at_path(path)?;
    loop {
        match node {
            LayoutNode::Tabs { children, active_tab } => {
                node = children.get(*active_tab).or_else(|| children.first())?;
            }
            LayoutNode::Split { children, .. } => node = children.first()?,
            leaf => {
                let id = leaf.terminal_id().or_else(|| leaf.slot_id())?;
                return Some(strip(conn, id).unwrap_or(id).to_string());
            }
        }
    }
}

/// The host's id of an app terminal or slot id.
fn host_id(conn: &str, id: &str) -> String {
    strip(conn, id).unwrap_or(id).to_string()
}

fn zone_of(zone: &str) -> Result<Zone, String> {
    match zone {
        "top" => Ok(Zone::Up),
        "bottom" => Ok(Zone::Down),
        "left" => Ok(Zone::Left),
        "right" => Ok(Zone::Right),
        "center" => Ok(Zone::Stack),
        other => Err(format!("invalid drop zone: {other}")),
    }
}

/// The host ids of a stack's tabs (a lone pane: itself).
fn stack_panes(conn: &str, tree: &LayoutNode, path: &[usize]) -> Option<Vec<String>> {
    match tree.get_at_path(path)? {
        LayoutNode::Tabs { children, .. } => (0..children.len())
            .map(|i| {
                let mut child = path.to_vec();
                child.push(i);
                pane_at(conn, tree, &child)
            })
            .collect(),
        _ => pane_at(conn, tree, path).map(|p| vec![p]),
    }
}

/// Put `pane` at `index` of the stack whose tabs are `tabs` (the pane may
/// be one of them): moving onto a tab inserts after it, so the first place
/// takes a move and a swap.
fn place_in_stack(pane: &str, tabs: &[String], index: usize) -> Vec<Step> {
    let others: Vec<&String> = tabs.iter().filter(|t| t.as_str() != pane).collect();
    let Some(first) = others.first() else {
        return Vec::new();
    };
    if index == 0 {
        return vec![
            Step::Op(PaneOp::Move {
                pane: pane.to_string(),
                target: (*first).clone(),
                zone: Zone::Stack,
            }),
            Step::Op(PaneOp::Swap {
                pane: pane.to_string(),
                target: (*first).clone(),
            }),
        ];
    }
    let before = others.get(index - 1).or(others.last()).copied().unwrap_or(first);
    vec![Step::Op(PaneOp::Move {
        pane: pane.to_string(),
        target: before.clone(),
        zone: Zone::Stack,
    })]
}

/// Plan an action on the remote project whose app tree is `tree`.
pub fn plan(conn: &str, action: &ActionRequest, tree: Option<&LayoutNode>) -> Result<Plan, String> {
    let missing = || "the pane is not in the project".to_string();
    match action {
        ActionRequest::UpdateSplitSizes { .. }
        | ActionRequest::ToggleMinimized { .. }
        | ActionRequest::SetFullscreen { .. }
        | ActionRequest::SetActiveTab { .. }
        | ActionRequest::FocusTerminal { .. } => Ok(Plan::Local),
        ActionRequest::CreateTerminal { .. } => {
            let last = tree.and_then(|t| t.collect_pane_ids().into_iter().last());
            Ok(Plan::Steps(vec![match last {
                // The app appends new terminals to the right.
                Some(pane) => Step::Op(PaneOp::Split {
                    pane: host_id(conn, &pane),
                    side: Side::Right,
                    cwd: None,
                    ratio: None,
                    focus: false,
                }),
                None => Step::FirstTerminal,
            }]))
        }
        ActionRequest::SplitTerminal { path, direction, .. } => {
            let pane = tree.and_then(|t| pane_at(conn, t, path)).ok_or_else(missing)?;
            let side = match direction {
                SplitDirection::Vertical => Side::Right,
                SplitDirection::Horizontal => Side::Down,
            };
            Ok(Plan::Steps(vec![Step::Op(PaneOp::Split {
                pane,
                side,
                cwd: None,
                ratio: None,
                focus: false,
            })]))
        }
        ActionRequest::AddTab { path, .. } => {
            let pane = tree.and_then(|t| pane_at(conn, t, path)).ok_or_else(missing)?;
            Ok(Plan::Steps(vec![Step::Op(PaneOp::Tab {
                pane,
                cwd: None,
                focus: false,
            })]))
        }
        ActionRequest::CloseTerminal { terminal_id, .. } => close(conn, tree, std::slice::from_ref(terminal_id)),
        ActionRequest::CloseTerminals { terminal_ids, .. } => close(conn, tree, terminal_ids),
        ActionRequest::MovePaneTo {
            project_id,
            terminal_id,
            target_project_id,
            target_terminal_id,
            zone,
        } => {
            if project_id != target_project_id {
                return Err("panes move only within their project".to_string());
            }
            Ok(Plan::Steps(vec![Step::Op(PaneOp::Move {
                pane: host_id(conn, terminal_id),
                target: host_id(conn, target_terminal_id),
                zone: zone_of(zone)?,
            })]))
        }
        ActionRequest::MoveTerminalToTabGroup {
            project_id,
            terminal_id,
            target_path,
            position,
            target_project_id,
        } => {
            if target_project_id.as_ref().is_some_and(|t| t != project_id) {
                return Err("panes move only within their project".to_string());
            }
            let tree = tree.ok_or_else(missing)?;
            let tabs = stack_panes(conn, tree, target_path).ok_or_else(missing)?;
            let pane = host_id(conn, terminal_id);
            // No position: after the last tab.
            Ok(Plan::Steps(place_in_stack(&pane, &tabs, position.unwrap_or(tabs.len()))))
        }
        ActionRequest::MoveTab {
            path,
            from_index,
            to_index,
            ..
        } => {
            let tree = tree.ok_or_else(missing)?;
            let tabs = stack_panes(conn, tree, path).ok_or_else(missing)?;
            let pane = tabs.get(*from_index).cloned().ok_or_else(missing)?;
            if from_index == to_index {
                return Ok(Plan::Steps(Vec::new()));
            }
            // `to_index` counts the tabs with the pane in its old place.
            let mut index = *to_index;
            if to_index > from_index {
                index = index.min(tabs.len().saturating_sub(1));
            }
            Ok(Plan::Steps(place_in_stack(&pane, &tabs, index)))
        }
        ActionRequest::RenameTerminal { terminal_id, name, .. } => Ok(Plan::Steps(vec![Step::Rename {
            terminal_id: host_id(conn, terminal_id),
            name: name.clone(),
        }])),
        _ => Ok(Plan::Forward),
    }
}

fn close(conn: &str, tree: Option<&LayoutNode>, ids: &[String]) -> Result<Plan, String> {
    let panes: Vec<String> = tree.map(|t| t.collect_pane_ids()).unwrap_or_default();
    let closing: Vec<&String> = ids.iter().filter(|id| panes.contains(id)).collect();
    if closing.is_empty() {
        return Err("the pane is not in the project".to_string());
    }
    let all = closing.len() == panes.len();
    let mut steps: Vec<Step> = Vec::new();
    for (i, id) in closing.iter().enumerate() {
        let pane = host_id(conn, id);
        steps.push(if all && i + 1 == closing.len() {
            Step::CloseLast { pane }
        } else {
            Step::Op(PaneOp::Close { pane })
        });
    }
    Ok(Plan::Steps(steps))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_hosts::view::prefix_tree;

    fn leaf(id: &str) -> LayoutNode {
        LayoutNode::new_terminal_with_ids(format!("s-{id}"), id)
    }

    /// `a | [b c d]` as the app shows it.
    fn tree() -> LayoutNode {
        prefix_tree(
            "c",
            &LayoutNode::Split {
                direction: SplitDirection::Vertical,
                sizes: vec![50.0, 50.0],
                children: vec![
                    leaf("a"),
                    LayoutNode::Tabs {
                        children: vec![leaf("b"), leaf("c"), leaf("d")],
                        active_tab: 1,
                    },
                ],
            },
        )
    }

    fn ops(plan: Result<Plan, String>) -> Vec<String> {
        match plan {
            Ok(Plan::Steps(steps)) => steps.iter().map(|s| format!("{s:?}")).collect(),
            other => vec![format!("{other:?}")],
        }
    }

    #[test]
    fn splits_and_tabs_address_the_shown_pane() {
        let t = tree();
        assert_eq!(pane_at("c", &t, &[1]).as_deref(), Some("c"));
        assert_eq!(pane_at("c", &t, &[]).as_deref(), Some("a"));
        let split = plan(
            "c",
            &ActionRequest::SplitTerminal {
                project_id: "remote:c:p".into(),
                path: vec![1],
                direction: SplitDirection::Horizontal,
            },
            Some(&t),
        );
        assert_eq!(
            ops(split),
            vec![r#"Op(Split { pane: "c", side: Down, cwd: None, ratio: None, focus: false })"#]
        );
        let tab = plan(
            "c",
            &ActionRequest::AddTab {
                project_id: "remote:c:p".into(),
                path: vec![0],
                in_group: false,
            },
            Some(&t),
        );
        assert_eq!(ops(tab), vec![r#"Op(Tab { pane: "a", cwd: None, focus: false })"#]);
    }

    #[test]
    fn a_new_terminal_goes_right_of_the_last_pane_or_starts_the_tree() {
        let t = tree();
        let create = ActionRequest::CreateTerminal {
            project_id: "remote:c:p".into(),
        };
        assert_eq!(
            ops(plan("c", &create, Some(&t))),
            vec![r#"Op(Split { pane: "d", side: Right, cwd: None, ratio: None, focus: false })"#]
        );
        assert_eq!(ops(plan("c", &create, None)), vec!["FirstTerminal"]);
    }

    #[test]
    fn closing_every_pane_ends_with_the_last_one_killed() {
        let t = prefix_tree("c", &LayoutNode::Tabs {
            children: vec![leaf("a"), leaf("b")],
            active_tab: 0,
        });
        let one = ActionRequest::CloseTerminal {
            project_id: "remote:c:p".into(),
            terminal_id: "remote:c:a".into(),
        };
        assert_eq!(ops(plan("c", &one, Some(&t))), vec![r#"Op(Close { pane: "a" })"#]);
        let all = ActionRequest::CloseTerminals {
            project_id: "remote:c:p".into(),
            terminal_ids: vec!["remote:c:a".into(), "remote:c:b".into()],
        };
        assert_eq!(
            ops(plan("c", &all, Some(&t))),
            vec![r#"Op(Close { pane: "a" })"#, r#"CloseLast { pane: "b" }"#]
        );
        let unknown = ActionRequest::CloseTerminal {
            project_id: "remote:c:p".into(),
            terminal_id: "remote:c:zzz".into(),
        };
        assert!(plan("c", &unknown, Some(&t)).is_err());
    }

    #[test]
    fn tab_reordering_becomes_moves_and_swaps() {
        let t = tree();
        let to_front = ActionRequest::MoveTab {
            project_id: "remote:c:p".into(),
            path: vec![1],
            from_index: 2,
            to_index: 0,
        };
        assert_eq!(
            ops(plan("c", &to_front, Some(&t))),
            vec![
                r#"Op(Move { pane: "d", target: "b", zone: Stack })"#,
                r#"Op(Swap { pane: "d", target: "b" })"#
            ]
        );
        let to_back = ActionRequest::MoveTab {
            project_id: "remote:c:p".into(),
            path: vec![1],
            from_index: 0,
            to_index: 2,
        };
        assert_eq!(
            ops(plan("c", &to_back, Some(&t))),
            vec![r#"Op(Move { pane: "b", target: "d", zone: Stack })"#]
        );
        let middle = ActionRequest::MoveTab {
            project_id: "remote:c:p".into(),
            path: vec![1],
            from_index: 2,
            to_index: 1,
        };
        assert_eq!(
            ops(plan("c", &middle, Some(&t))),
            vec![r#"Op(Move { pane: "d", target: "b", zone: Stack })"#]
        );
    }

    #[test]
    fn moves_stay_in_the_project_and_visual_actions_stay_here() {
        let t = tree();
        let across = ActionRequest::MovePaneTo {
            project_id: "remote:c:p".into(),
            terminal_id: "remote:c:a".into(),
            target_project_id: "remote:c:q".into(),
            target_terminal_id: "remote:c:x".into(),
            zone: "left".into(),
        };
        assert!(plan("c", &across, Some(&t)).is_err());
        let beside = ActionRequest::MovePaneTo {
            project_id: "remote:c:p".into(),
            terminal_id: "remote:c:a".into(),
            target_project_id: "remote:c:p".into(),
            target_terminal_id: "remote:c:c".into(),
            zone: "bottom".into(),
        };
        assert_eq!(
            ops(plan("c", &beside, Some(&t))),
            vec![r#"Op(Move { pane: "a", target: "c", zone: Down })"#]
        );
        let focus = ActionRequest::FocusTerminal {
            project_id: "remote:c:p".into(),
            terminal_id: "remote:c:a".into(),
        };
        assert!(matches!(plan("c", &focus, Some(&t)), Ok(Plan::Local)));
        let color = ActionRequest::StartService {
            project_id: "remote:c:p".into(),
            service_name: "web".into(),
        };
        assert!(matches!(plan("c", &color, Some(&t)), Ok(Plan::Forward)));
    }
}
