//! `notmux project <verb>` and `notmux worktree <verb>`: the NotMux app's
//! projects and their worktrees, for the orchestrator and scripts. The
//! requests go through the session server to the app of this machine (as
//! `notmux tui` sends them), so they work wherever the app is connected to
//! its server. Results print as JSON (`{"result": …}`); errors go to stderr
//! as JSON with exit status 1; invalid syntax exits 2.
//!
//! Projects are named by id, by name, or `self` (the project of the
//! terminal this runs in).

use notmux_core::api::{ActionRequest, ApiProject, StateResponse};
use notmux_core::remote_project::{ProjectEnvelope, ProjectRequest, ProjectResponse};
use notmux_layout::shared::{LayoutEnvelope, LayoutRequest, LayoutResponse, SharedFocus};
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

fn app_request(request: ProjectRequest, timeout: Duration) -> Result<Option<serde_json::Value>, Failure> {
    let body = serde_json::to_string(&ProjectEnvelope::new(request)).map_err(|e| usage(e.to_string()))?;
    let answer = server_request(body, timeout)?;
    serde_json::from_str::<ProjectResponse>(&answer)
        .map_err(|e| ("unavailable".to_string(), format!("unexpected answer: {e}")))?
        .into_result()
        .map_err(|message| ("failed".to_string(), message))
}

fn action(action: ActionRequest, timeout: Duration) -> Result<Option<serde_json::Value>, Failure> {
    app_request(ProjectRequest::Action { action }, timeout)
}

fn state() -> Result<StateResponse, Failure> {
    let value = app_request(ProjectRequest::State, TIMEOUT)?
        .ok_or_else(|| ("unavailable".to_string(), "the app sent no state".to_string()))?;
    serde_json::from_value(value).map_err(|e| ("unavailable".to_string(), format!("unexpected state: {e}")))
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
fn own_project(state: &StateResponse) -> Result<&ApiProject, Failure> {
    let terminal = std::env::var("NOTMUX_TERMINAL_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| usage("`self` needs NOTMUX_TERMINAL_ID (run inside a NotMux terminal)"))?;
    state
        .projects
        .iter()
        .find(|p| layout_terminals(p).contains(&terminal))
        .ok_or_else(|| ("project_not_found".to_string(), format!("no project shows terminal {terminal}")))
}

/// The terminals of a project's pane tree.
fn layout_terminals(p: &ApiProject) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(layout) = p.layout.as_ref().and_then(|l| serde_json::to_value(l).ok()) {
        collect_terminals(&layout, &mut ids);
    }
    ids
}

/// A project by id, name or `self`.
fn resolve<'a>(state: &'a StateResponse, needle: &str) -> Result<&'a ApiProject, Failure> {
    if needle == "self" {
        return own_project(state);
    }
    if let Some(p) = state.projects.iter().find(|p| p.id == needle) {
        return Ok(p);
    }
    let named: Vec<&ApiProject> = state.projects.iter().filter(|p| p.name == needle).collect();
    match named.as_slice() {
        [one] => Ok(one),
        [] => Err(("project_not_found".to_string(), format!("no project {needle}"))),
        _ => Err((
            "ambiguous".to_string(),
            format!("{} projects are named {needle}; use the id", named.len()),
        )),
    }
}

fn project_json(p: &ApiProject, state: &StateResponse) -> serde_json::Value {
    let parent = p.worktree_info.as_ref().map(|w| w.parent_project_id.clone());
    serde_json::json!({
        "id": p.id,
        "name": p.name,
        "path": p.path,
        "branch": p.git_status.as_ref().and_then(|g| g.branch.clone()),
        "focused": state.focused_project_id.as_deref() == Some(p.id.as_str()),
        "worktree_of": parent,
        "worktrees": p.worktree_ids,
        "terminals": layout_terminals(p),
    })
}

fn collect_terminals(node: &serde_json::Value, out: &mut Vec<String>) {
    match node {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(id)) = map.get("terminal_id") {
                out.push(id.clone());
            }
            for value in map.values() {
                collect_terminals(value, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_terminals(item, out);
            }
        }
        _ => {}
    }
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
            let state = state()?;
            let list: Vec<serde_json::Value> = state.projects.iter().map(|p| project_json(p, &state)).collect();
            Ok(serde_json::json!({ "projects": list }))
        }
        "get" => {
            let state = state()?;
            let p = resolve(&state, a.positional(0, "<project>")?)?;
            Ok(serde_json::json!({ "project": project_json(p, &state) }))
        }
        "add" => {
            let raw = a.positional(0, "<path>")?;
            let path = std::fs::canonicalize(raw).map_err(|e| usage(format!("{raw}: {e}")))?;
            if !path.is_dir() {
                return Err(usage(format!("{raw} is not a directory")));
            }
            let path = path.to_string_lossy().to_string();
            let name = match a.flag("name") {
                Some(name) => name.to_string(),
                None => Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone()),
            };
            action(
                ActionRequest::AddProject {
                    name: name.clone(),
                    path: path.clone(),
                },
                TIMEOUT,
            )?;
            // The app answers without the new id: find it by its path.
            let state = state()?;
            let added = state
                .projects
                .iter()
                .rev()
                .find(|p| p.path == path)
                .ok_or_else(|| ("failed".to_string(), format!("the app did not add {path}")))?;
            if a.has("focus") {
                focus_project(&added.id)?;
            }
            Ok(serde_json::json!({ "project": project_json(added, &state) }))
        }
        "focus" => {
            let state = state()?;
            let p = resolve(&state, a.positional(0, "<project>")?)?;
            focus_project(&p.id)?;
            Ok(serde_json::json!({ "focused": p.id }))
        }
        "rename" => {
            let state = state()?;
            let p = resolve(&state, a.positional(0, "<project>")?)?;
            let name = a.positional(1, "<name>")?.trim();
            if name.is_empty() {
                return Err(usage("the name is empty"));
            }
            action(
                ActionRequest::RenameProject {
                    project_id: p.id.clone(),
                    name: name.to_string(),
                },
                TIMEOUT,
            )?;
            Ok(serde_json::json!({ "renamed": p.id, "name": name }))
        }
        "delete" => {
            let state = state()?;
            let p = resolve(&state, a.positional(0, "<project>")?)?;
            if p.worktree_info.is_some() {
                return Err(usage(format!(
                    "{} is a worktree: `notmux worktree close {}` removes it with its hooks",
                    p.name, p.id
                )));
            }
            action(
                ActionRequest::DeleteProject {
                    project_id: p.id.clone(),
                },
                TIMEOUT,
            )?;
            Ok(serde_json::json!({ "deleted": p.id }))
        }
        other => Err(usage(format!("unknown command {other:?}"))),
    }
}

fn run_worktree(verb: &str, a: &Args) -> Result<serde_json::Value, Failure> {
    match verb {
        "list" => {
            let state = state()?;
            let parent = a.flag("project").map(|n| resolve(&state, n)).transpose()?;
            let list: Vec<serde_json::Value> = state
                .projects
                .iter()
                .filter(|p| match (&p.worktree_info, parent) {
                    (Some(info), Some(parent)) => info.parent_project_id == parent.id,
                    (Some(_), None) => true,
                    (None, _) => false,
                })
                .map(|p| project_json(p, &state))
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
            let state = state()?;
            let project = resolve(&state, a.flag("project").unwrap_or("self"))?;
            // A worktree's worktree belongs to its main project (the app's
            // menu offers creating only there).
            let main = match &project.worktree_info {
                Some(info) => resolve(&state, &info.parent_project_id)?,
                None => project,
            };
            let create_branch = !notmux_git::list_branches(Path::new(&main.path)).contains(&branch);
            let value = action(
                ActionRequest::CreateWorktree {
                    project_id: main.id.clone(),
                    branch: branch.clone(),
                    create_branch,
                },
                SLOW_TIMEOUT,
            )?
            .unwrap_or(serde_json::Value::Null);
            if a.has("focus")
                && let Some(id) = value.get("project_id").and_then(|v| v.as_str())
            {
                focus_project(id)?;
            }
            Ok(serde_json::json!({
                "worktree": value,
                "branch": branch,
                "branch_created": create_branch,
                "project_id": main.id,
            }))
        }
        "close" => {
            let state = state()?;
            let p = resolve(&state, a.positional(0, "<worktree>")?)?;
            if p.worktree_info.is_none() {
                return Err(usage(format!("{} is not a worktree", p.name)));
            }
            let merge = a.has("merge");
            let value = action(
                ActionRequest::CloseWorktree {
                    project_id: p.id.clone(),
                    merge,
                },
                SLOW_TIMEOUT,
            )?;
            Ok(serde_json::json!({ "closed": p.id, "merged": merge, "outcome": value }))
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

    fn project(id: &str, name: &str, parent: Option<&str>) -> serde_json::Value {
        let mut p = serde_json::json!({
            "id": id,
            "name": name,
            "path": format!("/src/{name}"),
            "show_in_overview": true,
            "layout": null,
            "terminal_names": {},
        });
        if let Some(parent) = parent {
            p["worktree_info"] = serde_json::json!({ "parent_project_id": parent });
        }
        p
    }

    fn state() -> Result<StateResponse, String> {
        let value = serde_json::json!({
            "state_version": 1,
            "projects": [
                project("p1", "shop", None),
                project("p2", "api", None),
                project("p3", "api", None),
                project("w1", "shop-feature", Some("p1")),
            ],
            "focused_project_id": "p1",
            "fullscreen_terminal": null,
        });
        serde_json::from_value(value).map_err(|e| format!("state fixture: {e}"))
    }

    #[test]
    fn projects_resolve_by_id_or_unique_name() -> Result<(), String> {
        let s = state()?;
        assert_eq!(resolve(&s, "p2").map(|p| p.id.as_str()), Ok("p2"));
        assert_eq!(resolve(&s, "shop").map(|p| p.id.as_str()), Ok("p1"));
        assert!(matches!(resolve(&s, "api"), Err((code, _)) if code == "ambiguous"));
        assert!(matches!(resolve(&s, "nope"), Err((code, _)) if code == "project_not_found"));
        Ok(())
    }

    #[test]
    fn a_project_shows_its_worktree_parent() -> Result<(), String> {
        let s = state()?;
        let json = resolve(&s, "w1").map(|p| project_json(p, &s));
        assert_eq!(json.as_ref().ok().and_then(|j| j["worktree_of"].as_str()), Some("p1"));
        assert_eq!(json.as_ref().ok().and_then(|j| j["focused"].as_bool()), Some(false));
        Ok(())
    }

    #[test]
    fn merge_and_focus_are_switches() {
        let a = parse(&["w1".to_string(), "--merge".to_string()]);
        assert!(a.has("merge"));
        assert_eq!(a.positional, vec!["w1".to_string()]);
    }
}
