//! `notmux project <verb>` and `notmux worktree <verb>`: NotMux's projects
//! and their worktrees, for the orchestrator and scripts. The session
//! server of this machine keeps the project list and carries out the
//! changes (as for `notmux tui` and the app), whether or not the app runs.
//! Results print as JSON (`{"result": …}`); errors go to stderr as JSON
//! with exit status 1; invalid syntax exits 2.
//!
//! Projects are named by id, by name, or `self` (the project of the
//! terminal this runs in).

use notmux_layout::shared::{LayoutEnvelope, LayoutRequest, LayoutResponse, SharedFocus, SharedProject};
use notmux_state::registry::{ProjectOp, ProjectRecord, Registry, RegistryEnvelope, RegistryRequest, RegistryResponse};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

const PROJECT_USAGE: &str = "\
Usage:
  notmux project list
  notmux project get <project>
  notmux project add <path> [--name NAME] [--focus]
  notmux project focus <project>
  notmux project rename <project> <name>
  notmux project delete <project>          (removes it from NotMux; the files stay)

  <project>: an id, a name, or `self` (the project of this terminal).
  Worktrees are projects too; see `notmux worktree help`.";

const WORKTREE_USAGE: &str = "\
Usage:
  notmux worktree list [--project <project>]
  notmux worktree create --branch NAME [--project <project>] [--focus]
  notmux worktree close <worktree> [--merge]

  create: a git worktree of the project (default: `self`) on the branch,
  created when it does not exist, as a new project beside it.
  close: the app's \"Close Worktree\" (worktree hooks, then the worktree and
  its project are removed); with --merge its \"Merge & Close\" (stash,
  fetch, rebase onto the default branch, merge, push and delete the branch
  as the worktree settings say). Uncommitted changes are lost without
  --merge.
  <project>, <worktree>: an id, a name, or `self`.";

/// Reading and small changes.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Creating and closing worktrees runs git and hooks.
const SLOW_TIMEOUT: Duration = Duration::from_secs(120);

type Failure = (String, String);

fn usage(message: impl Into<String>) -> Failure {
    ("usage".to_string(), message.into())
}

#[derive(Debug, PartialEq)]
struct Args {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

const SWITCHES: &[&str] = &["focus", "help", "json", "merge"];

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

    fn positional(&self, index: usize, what: &str) -> Result<&str, Failure> {
        self.positional
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| usage(format!("missing {what}")))
    }
}

fn server_request(body: String, timeout: Duration) -> Result<String, Failure> {
    let server = super::server_commands::local_server();
    let client = server
        .connect("notmux-project", Box::new(|_| {}))
        .map_err(|e| ("unavailable".to_string(), format!("cannot reach the notmux server: {e:#}")))?;
    client
        .extension(&body, timeout)
        .map_err(|e| ("timeout".to_string(), format!("{e:#}")))
}

fn registry_request(request: RegistryRequest, timeout: Duration) -> Result<RegistryResponse, Failure> {
    let body = serde_json::to_string(&RegistryEnvelope::new(request)).map_err(|e| usage(e.to_string()))?;
    let answer = server_request(body, timeout)?;
    match serde_json::from_str::<RegistryResponse>(&answer) {
        Ok(RegistryResponse::Error { code, message }) => Err((code, message)),
        Ok(response) => Ok(response),
        Err(_) => Err((
            "unavailable".to_string(),
            "the notmux server is older than this command; run `notmux server upgrade`".to_string(),
        )),
    }
}

/// Carry out a project list change; the new project's id, if any.
fn project_op(op: ProjectOp, timeout: Duration) -> Result<Option<String>, Failure> {
    match registry_request(RegistryRequest::Op { op }, timeout)? {
        RegistryResponse::Done { project } => Ok(project),
        other => Err(("unavailable".to_string(), format!("unexpected answer: {other:?}"))),
    }
}

/// The server's project list with every project's tree and the focus.
struct View {
    registry: Registry,
    trees: HashMap<String, SharedProject>,
    focus: Option<SharedFocus>,
}

fn view() -> Result<View, Failure> {
    let registry = match registry_request(RegistryRequest::Get, TIMEOUT)? {
        RegistryResponse::Registry { registry } => registry,
        other => return Err(("unavailable".to_string(), format!("unexpected answer: {other:?}"))),
    };
    let (trees, focus) = match layout_request(LayoutRequest::List)? {
        LayoutResponse::Projects { projects, focus, .. } => {
            (projects.into_iter().map(|p| (p.id.clone(), p)).collect(), focus)
        }
        other => return Err(("unavailable".to_string(), format!("unexpected answer: {other:?}"))),
    };
    Ok(View { registry, trees, focus })
}

fn layout_request(request: LayoutRequest) -> Result<LayoutResponse, Failure> {
    let body = serde_json::to_string(&LayoutEnvelope::new(request)).map_err(|e| usage(e.to_string()))?;
    let answer = server_request(body, TIMEOUT)?;
    match serde_json::from_str::<LayoutResponse>(&answer) {
        Ok(LayoutResponse::Error { code, message }) => Err((code, message)),
        Ok(response) => Ok(response),
        Err(e) => Err(("unavailable".to_string(), format!("unexpected answer: {e}"))),
    }
}

/// The project of the terminal this runs in.
fn own_project(view: &View) -> Result<&ProjectRecord, Failure> {
    let terminal = std::env::var("NOTMUX_TERMINAL_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| usage("`self` needs NOTMUX_TERMINAL_ID (run inside a NotMux terminal)"))?;
    view.registry
        .projects
        .iter()
        .find(|p| layout_terminals(view, &p.id).contains(&terminal))
        .ok_or_else(|| ("project_not_found".to_string(), format!("no project shows terminal {terminal}")))
}

/// The terminals of a project's pane tree.
fn layout_terminals(view: &View, project_id: &str) -> Vec<String> {
    view.trees
        .get(project_id)
        .and_then(|t| t.layout.as_ref())
        .map(|l| l.collect_terminal_ids())
        .unwrap_or_default()
}

/// A project by id, name or `self`.
fn resolve<'a>(view: &'a View, needle: &str) -> Result<&'a ProjectRecord, Failure> {
    if needle == "self" {
        return own_project(view);
    }
    if let Some(p) = view.registry.project(needle) {
        return Ok(p);
    }
    let named: Vec<&ProjectRecord> = view.registry.projects.iter().filter(|p| p.name == needle).collect();
    match named.as_slice() {
        [one] => Ok(one),
        [] => Err(("project_not_found".to_string(), format!("no project {needle}"))),
        _ => Err((
            "ambiguous".to_string(),
            format!("{} projects are named {needle}; use the id", named.len()),
        )),
    }
}

fn project_json(p: &ProjectRecord, view: &View) -> serde_json::Value {
    let parent = p.worktree_info.as_ref().map(|w| w.parent_project_id.clone());
    serde_json::json!({
        "id": p.id,
        "name": p.name,
        "path": p.path,
        "branch": notmux_git::get_current_branch(Path::new(&p.path)),
        "focused": view.focus.as_ref().is_some_and(|f| f.project_id == p.id),
        "worktree_of": parent,
        "worktrees": p.worktree_ids,
        "terminals": layout_terminals(view, &p.id),
    })
}

fn focus_project(id: &str) -> Result<(), Failure> {
    layout_request(LayoutRequest::Focus {
        focus: SharedFocus {
            project_id: id.to_string(),
            pane: None,
        },
    })
    .map(|_| ())
}

fn run_project(verb: &str, a: &Args) -> Result<serde_json::Value, Failure> {
    match verb {
        "list" => {
            let view = view()?;
            let list: Vec<serde_json::Value> = view.registry.projects.iter().map(|p| project_json(p, &view)).collect();
            Ok(serde_json::json!({ "projects": list }))
        }
        "get" => {
            let view = view()?;
            let p = resolve(&view, a.positional(0, "<project>")?)?;
            Ok(serde_json::json!({ "project": project_json(p, &view) }))
        }
        "add" => {
            let raw = a.positional(0, "<path>")?;
            let path = std::fs::canonicalize(raw).map_err(|e| usage(format!("{raw}: {e}")))?;
            if !path.is_dir() {
                return Err(usage(format!("{raw} is not a directory")));
            }
            let path = path.to_string_lossy().to_string();
            let id = project_op(
                ProjectOp::Add {
                    path: path.clone(),
                    name: a.flag("name").map(str::to_string),
                },
                TIMEOUT,
            )?
            .ok_or_else(|| ("failed".to_string(), format!("the server did not add {path}")))?;
            if a.has("focus") {
                focus_project(&id)?;
            }
            let view = view()?;
            let added = resolve(&view, &id)?;
            Ok(serde_json::json!({ "project": project_json(added, &view) }))
        }
        "focus" => {
            let view = view()?;
            let p = resolve(&view, a.positional(0, "<project>")?)?;
            focus_project(&p.id)?;
            Ok(serde_json::json!({ "focused": p.id }))
        }
        "rename" => {
            let view = view()?;
            let p = resolve(&view, a.positional(0, "<project>")?)?;
            let name = a.positional(1, "<name>")?.trim();
            if name.is_empty() {
                return Err(usage("the name is empty"));
            }
            project_op(
                ProjectOp::Rename {
                    project: p.id.clone(),
                    name: name.to_string(),
                },
                TIMEOUT,
            )?;
            Ok(serde_json::json!({ "renamed": p.id, "name": name }))
        }
        "delete" => {
            let view = view()?;
            let p = resolve(&view, a.positional(0, "<project>")?)?;
            if p.worktree_info.is_some() {
                return Err(usage(format!(
                    "{} is a worktree: `notmux worktree close {}` removes it with its hooks",
                    p.name, p.id
                )));
            }
            project_op(ProjectOp::Delete { project: p.id.clone() }, TIMEOUT)?;
            Ok(serde_json::json!({ "deleted": p.id }))
        }
        other => Err(usage(format!("unknown command {other:?}"))),
    }
}

fn run_worktree(verb: &str, a: &Args) -> Result<serde_json::Value, Failure> {
    match verb {
        "list" => {
            let view = view()?;
            let parent = a.flag("project").map(|n| resolve(&view, n)).transpose()?;
            let list: Vec<serde_json::Value> = view
                .registry
                .projects
                .iter()
                .filter(|p| match (&p.worktree_info, parent) {
                    (Some(info), Some(parent)) => info.parent_project_id == parent.id,
                    (Some(_), None) => true,
                    (None, _) => false,
                })
                .map(|p| project_json(p, &view))
                .collect();
            Ok(serde_json::json!({ "worktrees": list }))
        }
        "create" => {
            let branch = a
                .flag("branch")
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .ok_or_else(|| usage("missing --branch"))?
                .to_string();
            let view = view()?;
            let project = resolve(&view, a.flag("project").unwrap_or("self"))?;
            // A worktree's worktree belongs to its main project (the app's
            // menu offers creating only there); the server takes it too.
            let main = match &project.worktree_info {
                Some(info) => resolve(&view, &info.parent_project_id)?,
                None => project,
            };
            let main_id = main.id.clone();
            let create_branch = !notmux_git::list_branches(Path::new(&main.path)).contains(&branch);
            let id = project_op(
                ProjectOp::CreateWorktree {
                    project: main_id.clone(),
                    branch: branch.clone(),
                },
                SLOW_TIMEOUT,
            )?
            .ok_or_else(|| ("failed".to_string(), "the server made no worktree project".to_string()))?;
            if a.has("focus") {
                focus_project(&id)?;
            }
            let after = self::view()?;
            let path = after.registry.project(&id).map(|p| p.path.clone());
            let terminal = layout_terminals(&after, &id).into_iter().next();
            Ok(serde_json::json!({
                "worktree": { "project_id": id, "terminal_id": terminal, "path": path },
                "branch": branch,
                "branch_created": create_branch,
                "project_id": main_id,
            }))
        }
        "close" => {
            let view = view()?;
            let p = resolve(&view, a.positional(0, "<worktree>")?)?;
            if p.worktree_info.is_none() {
                return Err(usage(format!("{} is not a worktree", p.name)));
            }
            let merge = a.has("merge");
            project_op(
                ProjectOp::CloseWorktree {
                    project: p.id.clone(),
                    merge,
                },
                SLOW_TIMEOUT,
            )?;
            Ok(serde_json::json!({ "closed": p.id, "merged": merge, "outcome": { "removed": true } }))
        }
        other => Err(usage(format!("unknown command {other:?}"))),
    }
}

fn main_with(
    args: &[String],
    text: &str,
    verbs: &[&str],
    run: fn(&str, &Args) -> Result<serde_json::Value, Failure>,
) -> i32 {
    let Some(verb) = args.first().map(String::as_str) else {
        eprintln!("{text}");
        return 2;
    };
    let parsed = parse(args.get(1..).unwrap_or_default());
    if verb == "help" || parsed.has("help") {
        println!("{text}");
        return 0;
    }
    if !verbs.contains(&verb) {
        eprintln!("error: unknown command {verb:?}\n{text}");
        return 2;
    }
    match run(verb, &parsed) {
        Ok(result) => {
            println!("{}", serde_json::json!({ "result": result }));
            0
        }
        Err((code, message)) if code == "usage" => {
            eprintln!("error: {message}\n{text}");
            2
        }
        Err((code, message)) => {
            eprintln!("{}", serde_json::json!({ "error": { "code": code, "message": message } }));
            1
        }
    }
}

/// `notmux projects [--json]`: the server's projects (id, name, path; `*`
/// for the focused one).
pub fn cli_projects(args: &[String]) -> i32 {
    let view = match view() {
        Ok(view) => view,
        Err((_, message)) => {
            eprintln!("error: {message}");
            return 1;
        }
    };
    let focused = |id: &str| view.focus.as_ref().is_some_and(|f| f.project_id == id);
    if args.iter().any(|a| a == "--json") {
        let rows: Vec<serde_json::Value> = view
            .registry
            .projects
            .iter()
            .map(|p| serde_json::json!({ "id": p.id, "name": p.name, "path": p.path, "focused": focused(&p.id) }))
            .collect();
        println!("{}", serde_json::json!(rows));
    } else {
        for p in &view.registry.projects {
            println!("{}\t{}\t{}\t{}", p.id, p.name, p.path, if focused(&p.id) { "*" } else { "" });
        }
    }
    0
}

/// `notmux add-project <path> [--name <n>]`: `notmux project add`, with the
/// older command's output (nothing on success; the error and status 1).
pub fn cli_add_project(args: &[String]) -> i32 {
    if args.first().is_none_or(|a| a.starts_with("--")) {
        eprintln!("Usage: notmux add-project <path> [--name <name>]");
        return 1;
    }
    match run_project("add", &parse(args)) {
        Ok(_) => 0,
        Err((_, message)) => {
            eprintln!("{message}");
            1
        }
    }
}

/// `notmux project <verb> …`
pub fn cli_project(args: &[String]) -> i32 {
    main_with(
        args,
        PROJECT_USAGE,
        &["list", "get", "add", "focus", "rename", "delete"],
        run_project,
    )
}

/// `notmux worktree <verb> …`
pub fn cli_worktree(args: &[String]) -> i32 {
    main_with(args, WORKTREE_USAGE, &["list", "create", "close"], run_worktree)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str, name: &str, parent: Option<&str>) -> ProjectRecord {
        let mut p = ProjectRecord::new(id.into(), name.into(), format!("/src/{name}"));
        p.worktree_info = parent.map(|parent| notmux_state::WorktreeMetadata {
            parent_project_id: parent.into(),
            color_override: None,
            main_repo_path: String::new(),
            worktree_path: String::new(),
            branch_name: String::new(),
        });
        p
    }

    fn fixture() -> View {
        View {
            registry: Registry {
                projects: vec![
                    project("p1", "shop", None),
                    project("p2", "api", None),
                    project("p3", "api", None),
                    project("w1", "shop-feature", Some("p1")),
                ],
                folders: Vec::new(),
                revision: 1,
                removed: Vec::new(),
            },
            trees: HashMap::new(),
            focus: Some(SharedFocus {
                project_id: "p1".into(),
                pane: None,
            }),
        }
    }

    #[test]
    fn projects_resolve_by_id_or_unique_name() {
        let v = fixture();
        assert_eq!(resolve(&v, "p2").map(|p| p.id.as_str()), Ok("p2"));
        assert_eq!(resolve(&v, "shop").map(|p| p.id.as_str()), Ok("p1"));
        assert!(matches!(resolve(&v, "api"), Err((code, _)) if code == "ambiguous"));
        assert!(matches!(resolve(&v, "nope"), Err((code, _)) if code == "project_not_found"));
    }

    #[test]
    fn a_project_shows_its_worktree_parent() {
        let v = fixture();
        let json = resolve(&v, "w1").map(|p| project_json(p, &v));
        assert_eq!(json.as_ref().ok().and_then(|j| j["worktree_of"].as_str()), Some("p1"));
        assert_eq!(json.as_ref().ok().and_then(|j| j["focused"].as_bool()), Some(false));
        let shop = resolve(&v, "p1").map(|p| project_json(p, &v));
        assert_eq!(shop.as_ref().ok().and_then(|j| j["focused"].as_bool()), Some(true));
    }

    #[test]
    fn merge_and_focus_are_switches() {
        let a = parse(&["w1".to_string(), "--merge".to_string()]);
        assert!(a.has("merge"));
        assert_eq!(a.positional, vec!["w1".to_string()]);
    }
}
