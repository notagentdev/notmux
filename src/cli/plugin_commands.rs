//! `notmux plugin …`: install, link and run plugins (herdr's plugin v1;
//! see `notmux_tui::plugins` for the manifest).

use crate::workspace::persistence::config_dir;
use notmux_tui::plugins::{MANIFEST, Manifest, Plugins};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

fn usage() -> i32 {
    eprintln!("Usage: notmux plugin <command>");
    eprintln!("  list                                   Registered plugins");
    eprintln!("  link <dir>                             Register a local plugin directory");
    eprintln!("  unlink <id>                            Unregister, keep the files");
    eprintln!("  install <owner/repo[/subdir]> [--yes]  Clone from GitHub, build, register");
    eprintln!("  update [<id|source>…] [--yes]          Refetch GitHub plugins, rebuild changed ones");
    eprintln!("  uninstall <id|source>                  Unregister an installed plugin");
    eprintln!("  enable <id> | disable <id>");
    eprintln!("  config-dir <id>                        Print the plugin's config directory");
    eprintln!("  action list [--plugin <id>]");
    eprintln!("  action invoke <plugin.id.action>");
    eprintln!("  pane open --plugin <id> --entrypoint <pane>   Start the pane's command in a terminal");
    eprintln!("  log list --plugin <id> [--tail]");
    eprintln!();
    eprintln!("A plugin is a directory with a {MANIFEST} manifest; in `notmux tui` bind its");
    eprintln!("actions and panes with [[keys.command]] type = \"plugin_action\" / \"plugin_pane\".");
    2
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn plugins() -> Plugins {
    Plugins::new(&config_dir())
}

fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn cli_plugin(rest: &[String]) -> i32 {
    let args = rest.get(1..).unwrap_or_default();
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    match rest.first().map(String::as_str) {
        Some("list" | "ls") => list(),
        Some("link") => match positional.first() {
            Some(dir) => link(Path::new(dir.as_str())),
            None => usage(),
        },
        Some("unlink") => match positional.first() {
            Some(id) => match plugins().unregister(id) {
                Ok(r) => {
                    println!("unlinked {} ({} stays)", r.id, r.root.display());
                    0
                }
                Err(e) => fail(e),
            },
            None => usage(),
        },
        Some("install") => match positional.first() {
            Some(source) => install(source, args.iter().any(|a| a == "--yes")),
            None => usage(),
        },
        Some("update") => update(&positional, args.iter().any(|a| a == "--yes")),
        Some("uninstall") => match positional.first() {
            Some(id) => match plugins().unregister(id) {
                Ok(r) => {
                    println!("uninstalled {}", r.id);
                    0
                }
                Err(e) => fail(e),
            },
            None => usage(),
        },
        Some(verb @ ("enable" | "disable")) => match positional.first() {
            Some(id) => set_enabled(id, verb == "enable"),
            None => usage(),
        },
        Some("config-dir") => match positional.first() {
            Some(id) => {
                println!("{}", plugins().config_dir(id).display());
                0
            }
            None => usage(),
        },
        Some("action") => match positional.first().map(|s| s.as_str()) {
            Some("list") => action_list(flag(args, "--plugin")),
            Some("invoke") => match positional.get(1) {
                Some(q) => action_invoke(q),
                None => usage(),
            },
            _ => usage(),
        },
        Some("pane") => match (positional.first().map(|s| s.as_str()), flag(args, "--plugin"), flag(args, "--entrypoint")) {
            (Some("open"), Some(plugin), Some(pane)) => pane_open(plugin, pane),
            _ => usage(),
        },
        Some("log") => match (positional.first().map(|s| s.as_str()), flag(args, "--plugin")) {
            (Some("list"), Some(plugin)) => log_list(plugin, args.iter().any(|a| a == "--tail")),
            _ => usage(),
        },
        _ => usage(),
    }
}

fn fail(message: impl std::fmt::Display) -> i32 {
    eprintln!("{message}");
    1
}

fn list() -> i32 {
    let p = plugins();
    let registered = p.registered();
    if registered.is_empty() {
        println!("no plugins (notmux plugin link <dir> | install <owner/repo>)");
        return 0;
    }
    for r in registered {
        let (version, note) = match Manifest::load(&r.root) {
            Ok((m, problems)) if problems.is_empty() => (m.version, String::new()),
            Ok((m, problems)) => (m.version, format!("  ({})", problems.join("; "))),
            Err(e) => ("?".into(), format!("  ({e})")),
        };
        let state = if r.enabled { "enabled" } else { "disabled" };
        let from = r.source.clone().unwrap_or_else(|| format!("linked {}", r.root.display()));
        println!("{}\t{version}\t{state}\t{from}{note}", r.id);
    }
    0
}

fn link(dir: &Path) -> i32 {
    let dir = match dir.canonicalize() {
        Ok(d) => d,
        Err(e) => return fail(format!("{}: {e}", dir.display())),
    };
    match plugins().register(&dir, None, None, version()) {
        Ok(m) => {
            if let Ok((_, problems)) = Manifest::load(&dir) {
                for p in problems {
                    eprintln!("warning: {p}");
                }
            }
            println!("linked {} {} from {}", m.id, m.version, dir.display());
            0
        }
        Err(e) => fail(e),
    }
}

fn set_enabled(id: &str, on: bool) -> i32 {
    let p = plugins();
    let mut list = p.registered();
    let Some(entry) = list.iter_mut().find(|r| r.id == id) else {
        return fail(format!("no plugin {id}"));
    };
    entry.enabled = on;
    match p.save(&list) {
        Ok(()) => 0,
        Err(e) => fail(e),
    }
}

/// `owner/repo[/subdir…]` → (clone URL, subdirectory).
fn parse_source(source: &str) -> Option<(String, PathBuf)> {
    let mut parts = source.trim_matches('/').split('/');
    let owner = parts.next().filter(|s| !s.is_empty())?;
    let repo = parts.next().filter(|s| !s.is_empty())?;
    let valid = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid(owner) || !valid(repo) {
        return None;
    }
    let sub: PathBuf = parts.collect();
    if sub.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    Some((format!("https://github.com/{owner}/{repo}"), sub))
}

fn git(args: &[&str], dir: Option<&Path>) -> Result<String, String> {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.arg("-C").arg(dir);
    }
    let output = command.args(args).output().map_err(|e| format!("git: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

fn confirm(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    matches!(line.trim(), "y" | "Y" | "yes")
}

/// Clone, preview, build and register; returns the plugin id.
fn fetch_and_register(source: &str, yes: bool, previous_commit: Option<&str>) -> Result<Option<String>, String> {
    let (url, sub) = parse_source(source).ok_or_else(|| format!("{source}: expected owner/repo[/subdir]"))?;
    let p = plugins();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let checkout = p.installs_dir().join(format!("{}-{stamp}", source.replace('/', "-")));
    std::fs::create_dir_all(p.installs_dir()).map_err(|e| e.to_string())?;
    let target = checkout.to_string_lossy().into_owned();
    git(&["clone", "--depth", "1", "--quiet", &url, &target], None)?;
    let commit = git(&["rev-parse", "HEAD"], Some(&checkout)).ok();
    if previous_commit.is_some() && commit.as_deref() == previous_commit {
        let _ = std::fs::remove_dir_all(&checkout);
        return Ok(None);
    }
    let root = checkout.join(&sub);
    let manifest_text = std::fs::read_to_string(root.join(MANIFEST)).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let (manifest, problems) = Manifest::parse(&manifest_text)?;
    if crate::cli::plugin_commands::too_new(&manifest) {
        return Err(format!("{} needs notmux {} or newer", manifest.id, manifest.min_version));
    }
    eprintln!("{} {} — {}", manifest.id, manifest.version, manifest.description.clone().unwrap_or_default());
    eprintln!("  from {url} {}", commit.clone().unwrap_or_default());
    for b in &manifest.build {
        eprintln!("  build:   {}", b.command.join(" "));
    }
    for s in &manifest.startup {
        eprintln!("  startup: {}", s.command.join(" "));
    }
    for e in &manifest.events {
        eprintln!("  on {}: {}", e.on, e.command.join(" "));
    }
    for p in problems {
        eprintln!("  warning: {p}");
    }
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin());
    if !yes && (!interactive || !confirm("install and run these commands?")) {
        let _ = std::fs::remove_dir_all(&checkout);
        return Err("not installed (use --yes to install without asking)".into());
    }
    for (i, b) in manifest.build.iter().enumerate().filter(|(_, b)| manifest.runs_here(Some(b))) {
        let Some((program, rest)) = b.command.split_first() else {
            continue;
        };
        let status = Command::new(program).args(rest).current_dir(&root).status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => return Err(format!("{}: build {i} ({}) failed: {s}", manifest.id, b.command.join(" "))),
            Err(e) => return Err(format!("{}: build {i} ({}): {e}", manifest.id, b.command.join(" "))),
        }
    }
    // A build must not change the manifest it was approved with.
    if std::fs::read_to_string(root.join(MANIFEST)).ok().as_deref() != Some(manifest_text.as_str()) {
        return Err(format!("{}: the build changed {MANIFEST}; not installed", manifest.id));
    }
    let m = p.register(&root, Some(source.to_string()), commit, version())?;
    Ok(Some(m.id))
}

pub fn too_new(manifest: &Manifest) -> bool {
    notmux_tui::version_newer(&manifest.min_version, version())
}

fn install(source: &str, yes: bool) -> i32 {
    match fetch_and_register(source, yes, None) {
        Ok(Some(id)) => {
            println!("installed {id}");
            0
        }
        Ok(None) => 0,
        Err(e) => fail(e),
    }
}

fn update(targets: &[&String], yes: bool) -> i32 {
    let p = plugins();
    let mut code = 0;
    for r in p.registered().into_iter().filter(|r| r.source.is_some()) {
        let source = r.source.clone().unwrap_or_default();
        if !targets.is_empty() && !targets.iter().any(|t| **t == r.id || **t == source) {
            continue;
        }
        match fetch_and_register(&source, yes, r.commit.as_deref()) {
            Ok(Some(id)) => println!("updated {id}"),
            Ok(None) => println!("{}: unchanged", r.id),
            Err(e) => {
                eprintln!("{}: {e}", r.id);
                code = 1;
            }
        }
    }
    code
}

fn action_list(plugin: Option<&str>) -> i32 {
    for (r, m) in plugins().loaded() {
        if plugin.is_some_and(|p| p != r.id) {
            continue;
        }
        for a in m.actions.iter().filter(|a| m.runs_here(Some(a))) {
            println!("{}.{}\t{}", r.id, a.id, a.title);
        }
    }
    0
}

/// The context of a CLI invocation: the terminal it runs in, if any.
fn cli_context() -> (serde_json::Value, Vec<(String, String)>) {
    let terminal = std::env::var("NOTMUX_TERMINAL_ID").ok().filter(|s| !s.is_empty());
    let mut env = Vec::new();
    if let Some(t) = &terminal {
        env.push(("NOTMUX_PANE_ID".to_string(), t.clone()));
    }
    (serde_json::json!({ "invocation_source": "cli", "pane_id": terminal }), env)
}

fn action_invoke(qualified: &str) -> i32 {
    let p = plugins();
    let Some((r, _, action)) = p.action(qualified) else {
        return fail(format!("no action {qualified} (notmux plugin action list)"));
    };
    let (context, mut env) = cli_context();
    env.push(("NOTMUX_PLUGIN_ACTION_ID".to_string(), action.id.clone()));
    env.push(("NOTMUX_PLUGIN_CONTEXT_JSON".to_string(), context.to_string()));
    match p.spawn(&r, &action.command, &env, &format!("action-{}", action.id)) {
        Ok(()) => {
            println!("started {qualified}; log: {}", p.logs_dir(&r.id).display());
            0
        }
        Err(e) => fail(e),
    }
}

fn pane_open(plugin: &str, pane: &str) -> i32 {
    let p = plugins();
    let Some((r, _, entry)) = p.pane(plugin, pane) else {
        return fail(format!("no pane {pane} in plugin {plugin}"));
    };
    let (context, mut env) = cli_context();
    env.push(("NOTMUX_PLUGIN_ENTRYPOINT_ID".to_string(), entry.id.clone()));
    env.push(("NOTMUX_PLUGIN_CONTEXT_JSON".to_string(), context.to_string()));
    let server = crate::cli::server_commands::local_server();
    let client = match server.connect_or_start("notmux-plugin", Box::new(|_| {})) {
        Ok((client, _)) => client,
        Err(e) => return fail(format!("{e:#}")),
    };
    let mut command = notmux_terminal::pty_server::client::local_command(&r.root, entry.command.clone());
    command.env.extend(p.env(&r, &env));
    let id = uuid::Uuid::new_v4().to_string();
    match client.spawn(
        &id,
        notmux_terminal::pty_server::SpawnSpec::Exact { command },
        false,
        notmux_terminal::pty_server::TermSize::default(),
    ) {
        Ok(_) => {
            println!("{id}");
            0
        }
        Err(e) => fail(format!("{e:#}")),
    }
}

fn log_list(plugin: &str, tail: bool) -> i32 {
    let dir = plugins().logs_dir(plugin);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    files.reverse();
    if files.is_empty() {
        println!("no logs in {}", dir.display());
        return 0;
    }
    for (i, file) in files.iter().take(20).enumerate() {
        println!("{}", file.display());
        if tail && i == 0
            && let Ok(text) = std::fs::read_to_string(file)
        {
            for line in text.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev() {
                println!("  {line}");
            }
        }
    }
    0
}

/// Runs plugin startup hooks when a server starts, and event hooks for the
/// changes between its listings, from inside the server.
struct PluginObserver {
    plugins: Plugins,
    before: Option<Vec<notmux_terminal::pty_server::TerminalInfo>>,
}

/// Map a terminal change (as `notmux server events` reports it) to a
/// plugin event name.
pub fn event_name(change: &str) -> Option<&'static str> {
    Some(match change {
        "started" => "pane.created",
        "exited" => "pane.exited",
        "removed" => "pane.closed",
        "agent_started" => "pane.agent_detected",
        "agent_state" => "agent.state_changed",
        _ => return None,
    })
}

impl notmux_terminal::pty_server::host::ServerObserver for PluginObserver {
    fn started(&mut self) {
        self.plugins.startup();
    }

    fn listing(&mut self, terminals: &[notmux_terminal::pty_server::TerminalInfo]) {
        if let Some(before) = &self.before {
            for mut change in crate::cli::server_commands::changes(before, terminals) {
                if let Some(event) = change.get("event").and_then(|e| e.as_str()).and_then(event_name) {
                    change["event"] = event.into();
                    self.plugins.fire(event, &change);
                }
            }
        }
        self.before = Some(terminals.to_vec());
    }
}

/// The observer for `notmux server run`; `None` without plugins.
pub fn server_observer() -> Option<notmux_terminal::pty_server::host::Observer> {
    let plugins = plugins();
    if plugins.registered().is_empty() {
        return None;
    }
    Some(Box::new(PluginObserver { plugins, before: None }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_changes_map_to_plugin_events() {
        assert_eq!(event_name("agent_started"), Some("pane.agent_detected"));
        assert_eq!(event_name("removed"), Some("pane.closed"));
        assert_eq!(event_name("other"), None);
        assert!(event_name("agent_state").is_some_and(|e| notmux_tui::plugins::EVENTS.contains(&e)));
    }

    #[test]
    fn github_sources_parse_safely() {
        assert_eq!(
            parse_source("owner/repo/sub/dir"),
            Some(("https://github.com/owner/repo".to_string(), PathBuf::from("sub/dir")))
        );
        assert_eq!(parse_source("owner/repo").map(|(_, s)| s), Some(PathBuf::new()));
        assert_eq!(parse_source("owner"), None);
        assert_eq!(parse_source("owner/repo/../x"), None);
        assert_eq!(parse_source("own er/repo"), None);
    }
}
