//! `notmux pane <verb>` and `notmux layout <verb>`: arrange panes through the
//! session server, which keeps every project's tree and shows each change in
//! every client (the app, `notmux tui`) — notherdr's `pane` / `layout`
//! commands for the orchestrator. Results print as JSON (`{"result": …}`);
//! errors go to stderr as JSON with exit status 1; invalid syntax exits 2.
//!
//! Panes are addressed by terminal id (editors and browsers by slot id);
//! `self` is the terminal this runs in.

use notmux_layout::LayoutNode;
use notmux_layout::shared::{
    LayoutEnvelope, LayoutRequest, LayoutResponse, PaneInfo, PaneOp, RightClick, Side, SharedProject, Zone,
};
use std::time::Duration;

const USAGE: &str = "\
Usage:
  notmux pane list [--project ID]
  notmux pane get <pane>
  notmux pane layout [<pane>] [--project ID]
  notmux pane move <pane> --target <pane> --zone stack|left|right|up|down [--focus]
  notmux pane swap <pane> <other>
  notmux pane split <pane> --side right|down|left|up [--cwd DIR] [--ratio 0-1] [--focus]
  notmux pane tab <pane> [--cwd DIR] [--focus]          (a new shell stacked onto the pane)
  notmux pane resize <pane> --side right|down|left|up [--amount 0-1]
  notmux pane ratio <pane> <0-1>
  notmux pane focus <pane>
  notmux pane close <pane>
  notmux pane current                         (the pane this runs in)
  notmux pane neighbor <pane> --side right|down|left|up
  notmux pane edges <pane>                    (per side: at the project's edge, else the neighbor)
  notmux pane rename <pane> <name> | --clear
  notmux pane process-info <pane>             (pid, command, cwd, foreground program, agent)
  notmux pane zoom <pane> [--on|--off]        (toggles without a flag; the app shows it fullscreen)
  notmux pane input <pane> --right-click notmux|pane
                                  (right clicks to NotMux's menu or to the program in the pane)
  notmux pane board [<pane>] [--project ID] [--side right|down|left|up] [--ratio 0-1]
                                  (show the project's kanban board; opens one beside the pane)
  notmux layout export [<pane>] [--project ID]
  notmux layout apply --project ID [--file PATH]     (the tree as JSON; stdin without --file)

  <pane>: a terminal id (editors, browsers: slot id), or `self`.
  move: `stack` puts the pane onto the target as a tab of its stack; the
  other zones put it beside the target. Panes move within their project.
  Places in `list` and `layout` are shares 0-1 of the project's area.";

const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq)]
struct Args {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

const SWITCHES: &[&str] = &["focus", "help", "json", "clear", "on", "off"];

fn parse(args: &[String]) -> Args {
    let mut out = Args {
        positional: Vec::new(),
        flags: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(flag) = a.strip_prefix("--") {
            if let Some((k, v)) = flag.split_once('=') {
                out.flags.push((k.to_string(), Some(v.to_string())));
            } else if !SWITCHES.contains(&flag) && i + 1 < args.len() {
                out.flags.push((flag.to_string(), Some(args[i + 1].clone())));
                i += 1;
            } else {
                out.flags.push((flag.to_string(), None));
            }
        } else {
            out.positional.push(a.clone());
        }
        i += 1;
    }
    out
}

impl Args {
    fn flag(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.as_deref())
    }

    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == name)
    }

    fn pane(&self, index: usize) -> Result<String, String> {
        let raw = self
            .positional
            .get(index)
            .ok_or_else(|| "missing <pane>".to_string())?;
        resolve_self(raw)
    }
}

fn resolve_self(raw: &str) -> Result<String, String> {
    if raw == "self" {
        return std::env::var("NOTMUX_TERMINAL_ID")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "`self` needs NOTMUX_TERMINAL_ID (run inside a NotMux terminal)".to_string());
    }
    Ok(raw.to_string())
}

fn zone(value: Option<&str>) -> Result<Zone, String> {
    match value {
        Some("stack") => Ok(Zone::Stack),
        Some("left") => Ok(Zone::Left),
        Some("right") => Ok(Zone::Right),
        Some("up") => Ok(Zone::Up),
        Some("down") => Ok(Zone::Down),
        Some(other) => Err(format!("unknown zone {other:?}")),
        None => Err("missing --zone".into()),
    }
}

fn side(value: Option<&str>) -> Result<Side, String> {
    match value {
        Some("left") => Ok(Side::Left),
        Some("right") => Ok(Side::Right),
        Some("up") => Ok(Side::Up),
        Some("down") => Ok(Side::Down),
        Some(other) => Err(format!("unknown side {other:?}")),
        None => Err("missing --side".into()),
    }
}

fn number(value: Option<&str>, name: &str) -> Result<Option<f32>, String> {
    value
        .map(|v| v.parse::<f32>().map_err(|_| format!("{name} must be a number, not {v:?}")))
        .transpose()
}

/// What a pane verb asks the server; `Local` verbs are answered from a
/// listing.
#[derive(Debug)]
enum Plan {
    Op(PaneOp),
    List { project: Option<String> },
    Get { pane: String },
    Layout { pane: Option<String>, project: Option<String> },
    Apply { project: String, file: Option<String> },
    Neighbor { pane: String, side: Side },
    Edges { pane: String },
    ProcessInfo { pane: String },
}

fn plan(verb: &str, a: &Args) -> Result<Plan, String> {
    Ok(match verb {
        "list" => Plan::List {
            project: a.flag("project").map(str::to_string),
        },
        "get" => Plan::Get { pane: a.pane(0)? },
        "layout" | "export" => Plan::Layout {
            pane: a.positional.first().map(|p| resolve_self(p)).transpose()?,
            project: a.flag("project").map(str::to_string),
        },
        "move" => {
            let target = resolve_self(a.flag("target").ok_or("missing --target")?)?;
            Plan::Op(PaneOp::Move {
                pane: a.pane(0)?,
                target,
                zone: zone(a.flag("zone"))?,
            })
        }
        "swap" => Plan::Op(PaneOp::Swap {
            pane: a.pane(0)?,
            target: a.pane(1)?,
        }),
        "split" => Plan::Op(PaneOp::Split {
            pane: a.pane(0)?,
            side: side(a.flag("side"))?,
            cwd: a.flag("cwd").map(str::to_string),
            ratio: number(a.flag("ratio"), "--ratio")?,
            focus: a.has("focus"),
        }),
        "tab" => Plan::Op(PaneOp::Tab {
            pane: a.pane(0)?,
            cwd: a.flag("cwd").map(str::to_string),
            focus: a.has("focus"),
        }),
        "resize" => Plan::Op(PaneOp::Resize {
            pane: a.pane(0)?,
            side: side(a.flag("side"))?,
            amount: number(a.flag("amount"), "--amount")?,
        }),
        "ratio" => Plan::Op(PaneOp::Ratio {
            pane: a.pane(0)?,
            ratio: number(a.positional.get(1).map(String::as_str), "ratio")?.ok_or("missing ratio")?,
        }),
        "focus" => Plan::Op(PaneOp::Focus { pane: a.pane(0)? }),
        "close" => Plan::Op(PaneOp::Close { pane: a.pane(0)? }),
        "current" => Plan::Get {
            pane: resolve_self("self")?,
        },
        "neighbor" => Plan::Neighbor {
            pane: a.pane(0)?,
            side: side(a.flag("side"))?,
        },
        "edges" => Plan::Edges { pane: a.pane(0)? },
        "process-info" => Plan::ProcessInfo { pane: a.pane(0)? },
        "rename" => {
            let name = match (a.has("clear"), a.positional.get(1)) {
                (true, None) => None,
                (false, Some(name)) if !name.trim().is_empty() => Some(name.trim().to_string()),
                (false, Some(_)) => return Err("the name is empty; --clear drops a name".into()),
                (true, Some(_)) => return Err("give a name or --clear, not both".into()),
                (false, None) => return Err("missing <name> (or --clear)".into()),
            };
            Plan::Op(PaneOp::Rename { pane: a.pane(0)?, name })
        }
        "zoom" => {
            let zoom = match (a.has("on"), a.has("off")) {
                (true, true) => return Err("--on or --off, not both".into()),
                (true, false) => Some(true),
                (false, true) => Some(false),
                (false, false) => None,
            };
            Plan::Op(PaneOp::Zoom { pane: a.pane(0)?, zoom })
        }
        "input" => {
            let right_click = match a.flag("right-click") {
                Some("notmux") => RightClick::Notmux,
                Some("pane") => RightClick::Pane,
                Some(other) => return Err(format!("unknown --right-click {other:?} (notmux or pane)")),
                None => return Err("missing --right-click notmux|pane".into()),
            };
            Plan::Op(PaneOp::Input { pane: a.pane(0)?, right_click })
        }
        "board" => {
            // The project by name, else the project of the pane (`self` by
            // default).
            let project = a.flag("project").map(str::to_string);
            let pane = match (a.positional.first(), &project) {
                (Some(raw), _) => Some(resolve_self(raw)?),
                (None, None) => Some(resolve_self("self")?),
                (None, Some(_)) => None,
            };
            Plan::Op(PaneOp::Board {
                project: project.unwrap_or_default(),
                pane,
                side: a.flag("side").map(|s| side(Some(s))).transpose()?,
                ratio: number(a.flag("ratio"), "--ratio")?,
            })
        }
        "apply" => Plan::Apply {
            project: a.flag("project").ok_or("missing --project")?.to_string(),
            file: a.flag("file").map(str::to_string),
        },
        other => return Err(format!("unknown command {other:?}")),
    })
}

fn ask(request: LayoutRequest) -> Result<LayoutResponse, (String, String)> {
    let body = serde_json::to_string(&LayoutEnvelope::new(request)).map_err(|e| ("usage".to_string(), e.to_string()))?;
    let server = super::server_commands::local_server();
    let client = server
        .connect("notmux-pane", Box::new(|_| {}))
        .map_err(|e| ("unavailable".to_string(), format!("cannot reach the notmux server: {e:#}")))?;
    let answer = client
        .extension(&body, TIMEOUT)
        .map_err(|e| ("timeout".to_string(), format!("{e:#}")))?;
    match serde_json::from_str::<LayoutResponse>(&answer) {
        Ok(LayoutResponse::Error { code, message }) => Err((code, message)),
        Ok(response) => Ok(response),
        Err(e) => Err(("unavailable".to_string(), format!("unexpected answer: {e}"))),
    }
}

fn print_error(code: &str, message: &str) -> i32 {
    eprintln!("{}", serde_json::json!({ "error": { "code": code, "message": message } }));
    1
}

fn print_result(result: serde_json::Value) -> i32 {
    println!("{}", serde_json::json!({ "result": result }));
    0
}

fn panes() -> Result<Vec<PaneInfo>, (String, String)> {
    match ask(LayoutRequest::Panes)? {
        LayoutResponse::Panes { panes, .. } => Ok(panes),
        _ => Err(("unavailable".into(), "unexpected answer from the server".into())),
    }
}

fn projects() -> Result<Vec<SharedProject>, (String, String)> {
    match ask(LayoutRequest::List)? {
        LayoutResponse::Projects { projects, .. } => Ok(projects),
        _ => Err(("unavailable".into(), "unexpected answer from the server".into())),
    }
}

/// The project a pane belongs to, or the given one.
fn project_of(pane: Option<&str>, project: Option<&str>) -> Result<String, (String, String)> {
    if let Some(project) = project {
        return Ok(project.to_string());
    }
    let pane = pane.ok_or(("usage".to_string(), "give a <pane> or --project".to_string()))?;
    panes()?
        .into_iter()
        .find(|p| p.pane == pane)
        .map(|p| p.project_id)
        .ok_or(("pane_not_found".to_string(), format!("no pane {pane}")))
}

fn run(plan: Plan) -> Result<serde_json::Value, (String, String)> {
    match plan {
        Plan::Op(op) => match ask(LayoutRequest::Op { op })? {
            LayoutResponse::Done { pane } => Ok(serde_json::json!({ "pane": pane })),
            _ => Err(("unavailable".into(), "unexpected answer from the server".into())),
        },
        Plan::List { project } => {
            let list: Vec<PaneInfo> = panes()?
                .into_iter()
                .filter(|p| project.as_deref().is_none_or(|id| p.project_id == id))
                .collect();
            Ok(serde_json::json!({ "panes": json(&list) }))
        }
        Plan::Get { pane } => panes()?
            .into_iter()
            .find(|p| p.pane == pane)
            .map(|p| serde_json::json!({ "pane": json(&p) }))
            .ok_or(("pane_not_found".to_string(), format!("no pane {pane}"))),
        Plan::Neighbor { pane, side } => {
            let list = panes()?;
            let found = list
                .iter()
                .find(|p| p.pane == pane)
                .ok_or(("pane_not_found".to_string(), format!("no pane {pane}")))?;
            Ok(serde_json::json!({ "neighbor": neighbor(&list, found, side).map(|p| json(p)) }))
        }
        Plan::Edges { pane } => {
            let list = panes()?;
            let found = list
                .iter()
                .find(|p| p.pane == pane)
                .ok_or(("pane_not_found".to_string(), format!("no pane {pane}")))?;
            let mut edges = serde_json::Map::new();
            for (name, side) in [("left", Side::Left), ("right", Side::Right), ("up", Side::Up), ("down", Side::Down)] {
                edges.insert(
                    name.to_string(),
                    serde_json::json!({
                        "edge": at_edge(found, side),
                        "neighbor": neighbor(&list, found, side).map(|p| p.pane.clone()),
                    }),
                );
            }
            Ok(serde_json::json!({ "pane": pane, "edges": edges }))
        }
        Plan::ProcessInfo { pane } => {
            let server = super::server_commands::local_server();
            let client = server
                .connect("notmux-pane", Box::new(|_| {}))
                .map_err(|e| ("unavailable".to_string(), format!("cannot reach the notmux server: {e:#}")))?;
            let list = client
                .list()
                .map_err(|e| ("unavailable".to_string(), format!("{e:#}")))?;
            let info = list
                .into_iter()
                .find(|t| t.terminal_id == pane)
                .ok_or(("pane_not_found".to_string(), format!("no terminal {pane} (only terminal panes run processes)")))?;
            Ok(serde_json::json!({
                "pane": pane,
                "pid": info.pid,
                "command": info.command,
                "argv": info.argv,
                "cwd": info.cwd,
                "foreground": info.foreground,
                "foreground_pid": info.foreground_pid,
                "at_prompt": info.foreground_pid.is_some() && info.foreground_pid == info.pid,
                "agent": info.agent_kind,
                "agent_state": info.agent_state,
                "managed": info.managed,
                "exited": info.exited,
                "exit_code": info.exit_code,
                "cols": info.size.cols,
                "rows": info.size.rows,
                "clients": info.clients,
            }))
        }
        Plan::Layout { pane, project } => {
            let id = project_of(pane.as_deref(), project.as_deref())?;
            let project = projects()?
                .into_iter()
                .find(|p| p.id == id)
                .ok_or(("project_not_found".to_string(), format!("no project {id}")))?;
            let list: Vec<PaneInfo> = panes()?.into_iter().filter(|p| p.project_id == id).collect();
            Ok(serde_json::json!({
                "project_id": project.id,
                "project_name": project.name,
                "revision": project.revision,
                "layout": json(&project.layout),
                "panes": json(&list),
            }))
        }
        Plan::Apply { project, file } => {
            let text = match file {
                Some(path) => std::fs::read_to_string(&path).map_err(|e| ("usage".to_string(), format!("{path}: {e}")))?,
                None => {
                    let mut text = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                        .map_err(|e| ("usage".to_string(), format!("stdin: {e}")))?;
                    text
                }
            };
            // Accept the tree itself or what `layout export` printed.
            let value: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| ("usage".to_string(), format!("not JSON: {e}")))?;
            let tree = value
                .get("result")
                .and_then(|r| r.get("layout"))
                .cloned()
                .unwrap_or(value);
            let layout: LayoutNode =
                serde_json::from_value(tree).map_err(|e| ("usage".to_string(), format!("not a layout: {e}")))?;
            match ask(LayoutRequest::Op {
                op: PaneOp::Apply { project, layout },
            })? {
                LayoutResponse::Done { .. } => Ok(serde_json::json!({ "applied": true })),
                _ => Err(("unavailable".into(), "unexpected answer from the server".into())),
            }
        }
    }
}

/// Shares closer than this are the same line.
const EPSILON: f32 = 0.001;

/// Whether the pane's side lies on the project's edge.
fn at_edge(p: &PaneInfo, side: Side) -> bool {
    match side {
        Side::Left => p.x <= EPSILON,
        Side::Up => p.y <= EPSILON,
        Side::Right => p.x + p.width >= 1.0 - EPSILON,
        Side::Down => p.y + p.height >= 1.0 - EPSILON,
    }
}

/// The shown pane of the same project across `side` of `pane`: the one
/// sharing the longest stretch of that edge (ties: the first, top-left).
fn neighbor<'a>(panes: &'a [PaneInfo], pane: &PaneInfo, side: Side) -> Option<&'a PaneInfo> {
    let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| (a1.min(b1) - a0.max(b0)).max(0.0);
    panes
        .iter()
        .filter(|q| q.visible && q.project_id == pane.project_id && q.pane != pane.pane)
        .filter_map(|q| {
            let (touches, shared) = match side {
                Side::Right => (
                    (q.x - (pane.x + pane.width)).abs() < EPSILON,
                    overlap(pane.y, pane.y + pane.height, q.y, q.y + q.height),
                ),
                Side::Left => (
                    ((q.x + q.width) - pane.x).abs() < EPSILON,
                    overlap(pane.y, pane.y + pane.height, q.y, q.y + q.height),
                ),
                Side::Down => (
                    (q.y - (pane.y + pane.height)).abs() < EPSILON,
                    overlap(pane.x, pane.x + pane.width, q.x, q.x + q.width),
                ),
                Side::Up => (
                    ((q.y + q.height) - pane.y).abs() < EPSILON,
                    overlap(pane.x, pane.x + pane.width, q.x, q.x + q.width),
                ),
            };
            (touches && shared > EPSILON).then_some((q, shared))
        })
        .fold(None, |best: Option<(&PaneInfo, f32)>, (q, shared)| match best {
            Some((_, s)) if s >= shared - EPSILON => best,
            _ => Some((q, shared)),
        })
        .map(|(q, _)| q)
}

fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

fn main_with(verb: Option<&str>, args: &[String], usage_verbs: &[&str]) -> i32 {
    let Some(verb) = verb else {
        eprintln!("{USAGE}");
        return 2;
    };
    let parsed = parse(args);
    if verb == "help" || parsed.has("help") {
        println!("{USAGE}");
        return 0;
    }
    if !usage_verbs.contains(&verb) {
        eprintln!("error: unknown command {verb:?}\n{USAGE}");
        return 2;
    }
    let plan = match plan(verb, &parsed) {
        Ok(plan) => plan,
        Err(e) => {
            eprintln!("error: {e}\n{USAGE}");
            return 2;
        }
    };
    match run(plan) {
        Ok(result) => print_result(result),
        Err((code, message)) if code == "usage" => {
            eprintln!("error: {message}\n{USAGE}");
            2
        }
        Err((code, message)) => print_error(&code, &message),
    }
}

/// `notmux pane <verb> …`
pub fn cli_pane(args: &[String]) -> i32 {
    main_with(
        args.first().map(String::as_str),
        args.get(1..).unwrap_or_default(),
        &[
            "list", "get", "layout", "move", "swap", "split", "tab", "resize", "ratio", "focus", "close", "board",
            "current", "neighbor", "edges", "rename", "process-info", "zoom", "input",
        ],
    )
}

/// `notmux layout <verb> …`
pub fn cli_layout(args: &[String]) -> i32 {
    main_with(args.first().map(String::as_str), args.get(1..).unwrap_or_default(), &["export", "apply"])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Args {
        parse(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn move_needs_a_target_and_a_known_zone() {
        let a = args(&["w1", "--target", "root", "--zone", "stack"]);
        assert!(matches!(
            plan("move", &a),
            Ok(Plan::Op(PaneOp::Move { ref pane, ref target, zone: Zone::Stack })) if pane == "w1" && target == "root"
        ));
        assert!(plan("move", &args(&["w1", "--zone", "left"])).is_err());
        assert!(plan("move", &args(&["w1", "--target", "r", "--zone", "middle"])).is_err());
    }

    #[test]
    fn split_reads_side_ratio_cwd_and_focus() {
        let a = args(&["p", "--side", "down", "--ratio", "0.3", "--cwd", "/tmp", "--focus"]);
        assert!(matches!(
            plan("split", &a),
            Ok(Plan::Op(PaneOp::Split { ref pane, side: Side::Down, ref cwd, ratio: Some(r), focus: true }))
                if pane == "p" && cwd.as_deref() == Some("/tmp") && r == 0.3
        ));
        assert!(plan("split", &args(&["p", "--side", "down", "--ratio", "x"])).is_err());
        assert!(plan("split", &args(&["p"])).is_err());
    }

    fn place(pane: &str, x: f32, y: f32, width: f32, height: f32) -> PaneInfo {
        PaneInfo {
            pane: pane.into(),
            project_id: "p".into(),
            project_name: "p".into(),
            slot_id: pane.into(),
            kind: "terminal".into(),
            name: None,
            run_id: None,
            visible: true,
            focused: false,
            tab: 0,
            tabs: 1,
            x,
            y,
            width,
            height,
            zoomed: false,
            right_click: RightClick::Notmux,
        }
    }

    /// a | b over c (b and c right of a, stacked).
    fn grid() -> Vec<PaneInfo> {
        vec![
            place("a", 0.0, 0.0, 0.5, 1.0),
            place("b", 0.5, 0.0, 0.5, 0.3),
            place("c", 0.5, 0.3, 0.5, 0.7),
        ]
    }

    #[test]
    fn the_neighbor_shares_the_longest_stretch_of_the_edge() {
        let g = grid();
        assert_eq!(neighbor(&g, &g[0], Side::Right).map(|p| p.pane.as_str()), Some("c"));
        assert_eq!(neighbor(&g, &g[1], Side::Down).map(|p| p.pane.as_str()), Some("c"));
        assert_eq!(neighbor(&g, &g[2], Side::Up).map(|p| p.pane.as_str()), Some("b"));
        assert_eq!(neighbor(&g, &g[1], Side::Left).map(|p| p.pane.as_str()), Some("a"));
        assert_eq!(neighbor(&g, &g[0], Side::Left), None);
    }

    #[test]
    fn hidden_tabs_and_other_projects_are_no_neighbors() {
        let mut g = grid();
        g[2].visible = false;
        g[1].project_id = "q".into();
        assert_eq!(neighbor(&g, &g[0], Side::Right), None);
    }

    #[test]
    fn edges_are_the_projects_borders() {
        let g = grid();
        assert!(at_edge(&g[0], Side::Left) && at_edge(&g[0], Side::Up) && at_edge(&g[0], Side::Down));
        assert!(!at_edge(&g[0], Side::Right));
        assert!(at_edge(&g[1], Side::Up) && !at_edge(&g[1], Side::Down));
    }

    #[test]
    fn rename_zoom_and_input_read_their_flags() {
        assert!(matches!(
            plan("rename", &args(&["p", "build"])),
            Ok(Plan::Op(PaneOp::Rename { name: Some(ref n), .. })) if n == "build"
        ));
        assert!(matches!(plan("rename", &args(&["p", "--clear"])), Ok(Plan::Op(PaneOp::Rename { name: None, .. }))));
        assert!(plan("rename", &args(&["p"])).is_err());
        assert!(matches!(plan("zoom", &args(&["p"])), Ok(Plan::Op(PaneOp::Zoom { zoom: None, .. }))));
        assert!(matches!(plan("zoom", &args(&["p", "--off"])), Ok(Plan::Op(PaneOp::Zoom { zoom: Some(false), .. }))));
        assert!(plan("zoom", &args(&["p", "--on", "--off"])).is_err());
        assert!(matches!(
            plan("input", &args(&["p", "--right-click", "pane"])),
            Ok(Plan::Op(PaneOp::Input { right_click: RightClick::Pane, .. }))
        ));
        assert!(plan("input", &args(&["p", "--right-click", "herdr"])).is_err());
    }

    #[test]
    fn ratio_swap_and_unknown_verbs() {
        assert!(matches!(plan("ratio", &args(&["p", "0.5"])), Ok(Plan::Op(PaneOp::Ratio { ratio, .. })) if ratio == 0.5));
        assert!(plan("ratio", &args(&["p"])).is_err());
        assert!(matches!(plan("swap", &args(&["a", "b"])), Ok(Plan::Op(PaneOp::Swap { .. }))));
        assert!(plan("swap", &args(&["a"])).is_err());
        assert!(plan("teleport", &args(&[])).is_err());
    }
}
