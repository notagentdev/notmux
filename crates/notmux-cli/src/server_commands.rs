//! `notmux server …` and `notmux tui`: run, inspect and drive the session
//! server that owns the terminals.

use notmux_config::persistence::config_dir;
use notmux_terminal::pty_server::client::local_command;
use notmux_terminal::pty_server::{
    LocalServer, ServerClient, SpawnSpec, TermSize, TerminalInfo, host, socket_in,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Seconds without terminals and clients after which the server exits.
const DEFAULT_IDLE_EXIT_SECS: u64 = 30;
/// Machines `notmux tui` connects to besides this one, one per line:
/// `host [notmux path on host]` (shared with the app's REMOTE section).
use crate::machines::{MACHINES_FILE, parse_machines};

/// The named session CLI commands use (`--session <name>` or
/// `NOTMUX_SESSION`); `None`: the default session.
static SESSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Session names: letters, digits, `.`, `_`, `-`; not starting with `.`.
pub fn valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn session() -> Option<String> {
    SESSION
        .get_or_init(|| {
            std::env::var("NOTMUX_SESSION")
                .ok()
                .filter(|s| !s.is_empty() && s != "default" && valid_session_name(s))
        })
        .clone()
}

/// Remove `--session <name>` from `args` and select that session.
fn take_session_flag(args: &[String]) -> Result<Vec<String>, String> {
    let Some(pos) = args.iter().position(|a| a == "--session") else {
        return Ok(args.to_vec());
    };
    let name = args.get(pos + 1).ok_or("--session needs a name")?;
    if !valid_session_name(name) {
        return Err(format!("invalid session name {name:?} (letters, digits, . _ -)"));
    }
    let chosen = (name != "default").then(|| name.clone());
    if SESSION.set(chosen).is_err() && session().as_deref() != Some(name.as_str()) {
        return Err("only one --session per command".into());
    }
    let mut rest = args.to_vec();
    rest.drain(pos..=pos + 1);
    Ok(rest)
}

fn sessions_dir() -> std::path::PathBuf {
    config_dir().join("sessions")
}

fn server_in(dir: &std::path::Path) -> LocalServer {
    LocalServer {
        socket: socket_in(dir),
        // The app starts the `notmux` beside it, never itself.
        executable: notmux_core::process::notmux_binary(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// The server the app uses: always the default session.
pub fn app_server() -> LocalServer {
    server_in(&config_dir())
}

/// The server of the selected session.
pub fn local_server() -> LocalServer {
    match session() {
        Some(name) => {
            let dir = sessions_dir().join(name);
            // `session list` finds sessions by their directory, also when
            // the socket itself lives in the temp directory.
            let _ = std::fs::create_dir_all(&dir);
            server_in(&dir)
        }
        None => app_server(),
    }
}

/// `notmux session list|attach <name>|stop <name>`: separate servers,
/// sockets and saved state per name (herdr's named sessions).
pub fn cli_session(rest: &[String]) -> i32 {
    let args = rest.get(1..).unwrap_or_default();
    match rest.first().map(String::as_str) {
        Some("list" | "ls") | None => {
            let mut names = vec!["default".to_string()];
            if let Ok(entries) = std::fs::read_dir(sessions_dir()) {
                let mut more: Vec<String> = entries
                    .filter_map(Result::ok)
                    .filter(|e| e.path().is_dir())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| valid_session_name(n))
                    .collect();
                more.sort();
                names.extend(more);
            }
            for name in names {
                let server = if name == "default" {
                    app_server()
                } else {
                    server_in(&sessions_dir().join(&name))
                };
                let state = match server.connect("notmux-cli", Box::new(|_| {})) {
                    Ok(client) => {
                        let running = client.list().map(|l| l.iter().filter(|t| !t.exited).count()).unwrap_or(0);
                        format!("running\t{running} terminal(s)")
                    }
                    Err(_) => "stopped".to_string(),
                };
                println!("{name}\t{state}");
            }
            0
        }
        Some("attach") => match args.first() {
            Some(name) => {
                let mut tui_args = vec!["--session".to_string(), name.clone()];
                tui_args.extend(args.iter().skip(1).cloned());
                cli_tui(&tui_args)
            }
            None => {
                eprintln!("usage: notmux session attach <name>");
                2
            }
        },
        Some("stop") => match args.first() {
            Some(name) => match take_session_flag(&["--session".to_string(), name.clone()]) {
                Ok(_) => stop(),
                Err(e) => {
                    eprintln!("{e}");
                    2
                }
            },
            None => {
                eprintln!("usage: notmux session stop <name>");
                2
            }
        },
        _ => {
            eprintln!("Usage: notmux session list | attach <name> | stop <name>");
            eprintln!("  Named sessions are separate servers with their own terminals and saved");
            eprintln!("  state. `--session <name>` (or NOTMUX_SESSION) selects one for any");
            eprintln!("  `notmux server …` command and for `notmux tui`. The app uses `default`.");
            2
        }
    }
}

pub fn cli_server(rest: &[String]) -> i32 {
    let rest = match take_session_flag(rest) {
        Ok(rest) => rest,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let args = rest.get(1..).unwrap_or_default();
    match rest.first().map(String::as_str) {
        Some("run") => run(args),
        Some("status") => status(args),
        Some("list" | "ls") => list(args),
        Some("agents") => agents(args),
        Some("stop") => stop(),
        Some("upgrade") => upgrade(args),
        Some("bridge") => bridge(),
        Some("spawn") => spawn(args),
        Some("send") => send(args),
        Some("read") => read(args),
        Some("wait") => wait(args),
        Some("kill") => kill(args),
        Some("keys") => keys(args),
        Some("resize") => resize(args),
        Some("events") => events(args),
        Some("report-metadata") => report_metadata(args),
        Some("help" | "--help" | "-h") | None => {
            print_help();
            0
        }
        Some(other) => {
            eprintln!("Unknown server command: {other}");
            print_help();
            2
        }
    }
}

fn print_help() {
    eprintln!("Usage: notmux server <command>");
    eprintln!();
    eprintln!("The session server owns the terminals, so they keep running while no");
    eprintln!("NotMux window or `notmux tui` is open, survive upgrades (`upgrade`), and");
    eprintln!("come back after a restart. It starts on demand and exits by itself once it");
    eprintln!("has no terminals and no clients.");
    eprintln!();
    eprintln!("  status [--json]     Version, pid, socket and open file descriptors of the running server");
    eprintln!("  list [--json]       Terminals: id, pid, state, size, clients, command, cwd");
    eprintln!("  agents [--json] [--local] [--ssh <host>]... [--machines]");
    eprintln!("                      Agents and their state, on this and/or other machines");
    eprintln!("                      (--machines: the hosts in tui-machines)");
    eprintln!("  report-metadata [<id>] [--workspace <name>] --token k=v… [--clear k]…");
    eprintln!("                      Values for `$k` tokens in the tui sidebar");
    eprintln!("  --session <name>    Use a named session (also NOTMUX_SESSION; `notmux session`)");
    eprintln!("  events [--interval <ms>]   One JSON line per change: started, exited, removed,");
    eprintln!("                      agent_started, agent_state");
    eprintln!("  upgrade [--ssh <host> [--remote-command <p>]]");
    eprintln!("                      Move every terminal to a server of this version, without stopping");
    eprintln!("                      them; --ssh: on that host, to the notmux installed there");
    eprintln!("  stop                Kill all terminals and stop the server");
    eprintln!("  run [--socket <p>] [--idle-exit <secs>]  Run the server in the foreground");
    eprintln!("  bridge              Connect stdin/stdout to the server (for `ssh host notmux server bridge`)");
    eprintln!();
    eprintln!("Driving terminals without a window (agents, scripts):");
    eprintln!("  spawn [--cwd <dir>] [-- <command> [args]]   Start a terminal, print its id");
    eprintln!("  send <id> <text> [--enter]                 Type text into a terminal");
    eprintln!("  read <id>                                  Print the terminal's screen");
    eprintln!("  wait <id> (--output <text> | --regex <re> | --agent-state <s,…> | --exit)");
    eprintln!("            [--timeout <secs>]");
    eprintln!("                      Block until the screen shows it, the agent reaches a state");
    eprintln!("                      (working, blocked, done, idle) or the program exits");
    eprintln!("                      (exit 0 reached, 1 exited first, 124 timed out)");
    eprintln!("  keys <id> <key>...                         Send special keys (enter, esc, ctrl-c, up, …)");
    eprintln!("  resize <id> <cols> <rows>                  Resize a terminal");
    eprintln!("  kill <id>                                  Kill a terminal");
    eprintln!();
    eprintln!("The interactive client is `notmux tui` (see `notmux tui --help`).");
}

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn flag_values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].as_str())
        .collect()
}

/// The config directory a server's socket belongs to
/// (`<config dir>/server/notmux.sock`), when it is laid out so.
fn config_dir_of_socket(socket: &std::path::Path) -> Option<std::path::PathBuf> {
    let server_dir = socket.parent()?;
    (server_dir.file_name()? == "server").then(|| server_dir.parent().map(Into::into))?
}

fn run(args: &[String]) -> i32 {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();
    // A server works in the config directory of its socket: a successor
    // (`server upgrade`) or a server started by a client of another build
    // must not take another directory's projects and arrangement (a release
    // and a debug build default to different ones).
    if let Some(socket) = flag_value(args, "--socket")
        && let Some(dir) = config_dir_of_socket(std::path::Path::new(socket))
        && dir != notmux_config::persistence::config_dir()
    {
        log::info!("notmux server: config directory {} (of its socket)", dir.display());
        // SAFETY: at the start of `server run`, before any thread is
        // started, nothing reads the environment concurrently.
        unsafe { std::env::set_var("NOTMUX_CONFIG_DIR", &dir) };
    }
    // The directory it works in goes into its environment, so a successor
    // (`server upgrade`, started from this process) keeps it, whatever
    // build it is (a debug and a release build default to different ones;
    // a long path's socket lies elsewhere and names no directory).
    if std::env::var_os("NOTMUX_CONFIG_DIR").is_none_or(|d| d.is_empty()) {
        let dir = notmux_config::persistence::config_dir();
        // SAFETY: as above, no thread runs yet.
        unsafe { std::env::set_var("NOTMUX_CONFIG_DIR", &dir) };
    }
    let server = local_server();
    let socket = flag_value(args, "--socket").map(Into::into).unwrap_or(server.socket);
    let idle_secs = match flag_value(args, "--idle-exit") {
        Some(v) => match v.parse::<u64>() {
            Ok(secs) => secs,
            Err(_) => {
                eprintln!("--idle-exit expects seconds, got {v:?}");
                return 2;
            }
        },
        None => DEFAULT_IDLE_EXIT_SECS,
    };
    let options = host::HostOptions {
        socket,
        version: server.version,
        idle_exit: Duration::from_secs(idle_secs),
        adopt: flag_value(args, "--adopt").map(Into::into),
        observer: crate::plugin_commands::server_observer(),
        // Agent orchestration runs here, beside the terminals (as in
        // notherdr), for the app and `notmux tui` alike.
        extension: Some(std::sync::Arc::new(notmux_orchestration::server_host::ServerOrchestration::default())),
        // The server resumes agents when it restores a terminal (as
        // notherdr's `session.resume_agents_on_restore`), for every client.
        resume_agents: notmux_config::settings::load_settings().auto_resume_agent_sessions,
    };
    match host::run(options) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("notmux server: {e:#}");
            1
        }
    }
}

/// Connect to the running server without starting one.
fn connect() -> Result<Arc<ServerClient>, i32> {
    let server = local_server();
    match server.connect("notmux-cli", Box::new(|_| {})) {
        Ok(client) => Ok(client),
        Err(_) => {
            eprintln!("No notmux server is running ({}).", server.socket.display());
            Err(1)
        }
    }
}

/// Connect, starting the server when none runs (for commands that create
/// terminals).
fn connect_or_start() -> Result<Arc<ServerClient>, i32> {
    match local_server().connect_or_start("notmux-cli", |_| {}) {
        Ok((client, _)) => Ok(client),
        Err(e) => {
            eprintln!("notmux server: {e:#}");
            Err(1)
        }
    }
}

fn status(args: &[String]) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    let terminals = match client.list() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e:#}");
            return 1;
        }
    };
    let identity = client.identity();
    let usage = client.resources().ok();
    let descriptors = usage.as_ref().and_then(|u| u.server_descriptors);
    let descriptor_limit = usage.as_ref().and_then(|u| u.server_descriptor_limit);
    let running = terminals.iter().filter(|t| !t.exited).count();
    let restorable = terminals.iter().filter(|t| t.dormant).count();
    let own_version = env!("CARGO_PKG_VERSION");
    let socket = local_server().socket;
    if json {
        let value = serde_json::json!({
            "version": identity.version,
            "pid": identity.pid,
            "socket": socket,
            "terminals": running,
            "restorable": restorable,
            "matches_cli_version": identity.version == own_version,
            "live_handoff": LIVE_HANDOFF,
            "descriptors": descriptors,
            "descriptor_limit": descriptor_limit,
        });
        println!("{value}");
    } else {
        println!("version\t{}", identity.version);
        println!("pid\t{}", identity.pid);
        println!("socket\t{}", socket.display());
        println!("terminals\t{running}");
        println!("restorable\t{restorable}");
        println!(
            "live handoff\t{}",
            if LIVE_HANDOFF { "yes" } else { "no (Windows: a pseudo console cannot move to another process)" }
        );
        match (descriptors, descriptor_limit) {
            (Some(open), Some(limit)) => println!("descriptors\t{open} of {limit}"),
            (Some(open), None) => println!("descriptors\t{open}"),
            _ => {}
        }
        #[cfg(unix)]
        if let (Some(open), Some(limit)) = (descriptors, descriptor_limit)
            && notmux_terminal::pty_server::fds::near_limit(open, limit)
        {
            println!("warning\tthe server is close to its file descriptor limit; at the limit no program starts and no client connects");
        }
        if identity.version != own_version {
            println!("note\tthis CLI is {own_version}; `notmux server upgrade` moves the terminals to it");
        }
    }
    0
}

fn state_label(t: &TerminalInfo) -> String {
    if t.dormant {
        return "restorable".into();
    }
    if !t.exited {
        return "running".into();
    }
    match t.exit_code {
        Some(code) => format!("exited:{code}"),
        None => "exited".into(),
    }
}

fn print_json<T: serde::Serialize>(value: &T) -> i32 {
    match serde_json::to_string(value) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn listing() -> Result<Vec<TerminalInfo>, i32> {
    let client = connect()?;
    client.list().map_err(|e| {
        eprintln!("{e:#}");
        1
    })
}

fn list(args: &[String]) -> i32 {
    let terminals = match listing() {
        Ok(t) => t,
        Err(code) => return code,
    };
    if args.iter().any(|a| a == "--json") {
        return print_json(&terminals);
    }
    for t in &terminals {
        println!(
            "{}\t{}\t{}\t{}x{}\t{}\t{}\t{}",
            t.terminal_id,
            t.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
            state_label(t),
            t.size.cols,
            t.size.rows,
            t.clients,
            t.command,
            t.cwd.as_deref().unwrap_or("-"),
        );
    }
    0
}

/// Machines to query: this one unless only `--ssh` hosts are given, every
/// `--ssh <host>`, and with `--machines` the hosts of `tui-machines`.
fn machine_targets(args: &[String]) -> (bool, Vec<(String, String)>) {
    let remote_command = flag_value(args, "--remote-command").unwrap_or("notmux");
    let mut hosts: Vec<(String, String)> = flag_values(args, "--ssh")
        .into_iter()
        .map(|h| (h.to_string(), remote_command.to_string()))
        .collect();
    if args.iter().any(|a| a == "--machines")
        && let Ok(text) = std::fs::read_to_string(config_dir().join(MACHINES_FILE))
    {
        hosts.extend(parse_machines(&text));
    }
    let local = hosts.is_empty() || args.iter().any(|a| a == "--local");
    (local, hosts)
}

/// `agents [--json] [--local] [--ssh <host>]… [--machines]`: agents on one
/// or more machines. Unreachable machines are reported on stderr.
fn agents(args: &[String]) -> i32 {
    let (local, hosts) = machine_targets(args);
    let mut rows: Vec<(String, TerminalInfo)> = Vec::new();
    let mut failed = false;
    if local {
        match connect().and_then(|c| c.list().map_err(|e| {
            eprintln!("local: {e:#}");
            1
        })) {
            Ok(list) => rows.extend(list.into_iter().map(|t| ("local".to_string(), t))),
            Err(_) => failed = true,
        }
    }
    for (host, command) in hosts {
        let version = env!("CARGO_PKG_VERSION");
        match notmux_terminal::pty_server::client::connect_over_ssh(
            &host,
            &command,
            "notmux-cli",
            version,
            Box::new(|_| {}),
        ) {
            Ok((client, link)) => {
                match client.list() {
                    Ok(list) => rows.extend(list.into_iter().map(|t| (host.clone(), t))),
                    Err(e) => {
                        eprintln!("{host}: {e:#}");
                        failed = true;
                    }
                }
                link.close();
            }
            Err(e) => {
                eprintln!("{host}: {e:#}");
                failed = true;
            }
        }
    }
    rows.retain(|(_, t)| t.agent_kind.is_some() && !t.exited);
    if args.iter().any(|a| a == "--json") {
        let value: Vec<serde_json::Value> = rows
            .iter()
            .map(|(host, t)| {
                serde_json::json!({
                    "machine": host,
                    "terminal_id": t.terminal_id,
                    "agent": t.agent_kind,
                    "state": t.agent_state,
                    "cwd": t.cwd,
                })
            })
            .collect();
        let code = print_json(&value);
        return if failed { 1 } else { code };
    }
    for (host, t) in &rows {
        println!(
            "{host}\t{}\t{}\t{}\t{}",
            t.terminal_id,
            t.agent_kind.as_deref().unwrap_or("-"),
            t.agent_state.as_deref().unwrap_or("unknown"),
            t.cwd.as_deref().unwrap_or("-"),
        );
    }
    i32::from(failed)
}

/// Special keys for `keys`, as the bytes a terminal sends.
fn key_bytes(name: &str) -> Option<&'static [u8]> {
    Some(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => b"\r",
        "tab" => b"\t",
        "esc" | "escape" => b"\x1b",
        "space" => b" ",
        "backspace" => b"\x7f",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        "delete" => b"\x1b[3~",
        "ctrl-c" => b"\x03",
        "ctrl-d" => b"\x04",
        "ctrl-z" => b"\x1a",
        "ctrl-l" => b"\x0c",
        "ctrl-u" => b"\x15",
        "ctrl-r" => b"\x12",
        _ => return None,
    })
}

/// `keys <id> <key>…`: send special keys (enter, esc, ctrl-c, up, …).
fn keys(args: &[String]) -> i32 {
    let Some((id, names)) = args.split_first().filter(|(_, n)| !n.is_empty()) else {
        eprintln!("Usage: notmux server keys <id> <key>... (enter, tab, esc, space, backspace, up, down, left, right, home, end, pageup, pagedown, delete, ctrl-c, ctrl-d, ctrl-z, ctrl-l, ctrl-u, ctrl-r)");
        return 2;
    };
    let mut bytes = Vec::new();
    for name in names {
        match key_bytes(name) {
            Some(b) => bytes.extend_from_slice(b),
            None => {
                eprintln!("unknown key {name:?}");
                return 2;
            }
        }
    }
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    if let Err(message) = running(&client, id) {
        eprintln!("{message}");
        return 1;
    }
    client.send_input(id, &bytes);
    let _ = client.list();
    0
}

/// `resize <id> <cols> <rows>`
fn resize(args: &[String]) -> i32 {
    let (Some(id), Some(Ok(cols)), Some(Ok(rows))) = (
        args.first(),
        args.get(1).map(|c| c.parse::<u16>()),
        args.get(2).map(|r| r.parse::<u16>()),
    ) else {
        eprintln!("Usage: notmux server resize <id> <cols> <rows>");
        return 2;
    };
    if cols == 0 || rows == 0 {
        eprintln!("cols and rows must be positive");
        return 2;
    }
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    if let Err(message) = running(&client, id) {
        eprintln!("{message}");
        return 1;
    }
    client.resize(id, TermSize { cols, rows });
    let _ = client.list();
    0
}

/// One change between two listings, for `events`.
pub(crate) fn changes(before: &[TerminalInfo], after: &[TerminalInfo]) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for t in after {
        match before.iter().find(|b| b.terminal_id == t.terminal_id) {
            None if !t.exited => out.push(serde_json::json!({
                "event": "started", "terminal_id": t.terminal_id, "command": t.command,
                "cwd": t.cwd, "agent": t.agent_kind, "state": t.agent_state,
            })),
            None => {}
            Some(b) => {
                if !b.exited && t.exited && !t.dormant {
                    out.push(serde_json::json!({
                        "event": "exited", "terminal_id": t.terminal_id, "exit_code": t.exit_code,
                    }));
                }
                if b.agent_kind != t.agent_kind && t.agent_kind.is_some() {
                    out.push(serde_json::json!({
                        "event": "agent_started", "terminal_id": t.terminal_id, "agent": t.agent_kind,
                    }));
                }
                if b.agent_state != t.agent_state
                    && let Some(state) = &t.agent_state
                {
                    out.push(serde_json::json!({
                        "event": "agent_state", "terminal_id": t.terminal_id,
                        "agent": t.agent_kind, "state": state, "previous": b.agent_state,
                    }));
                }
            }
        }
    }
    for b in before {
        if !b.exited && !after.iter().any(|t| t.terminal_id == b.terminal_id) {
            out.push(serde_json::json!({ "event": "removed", "terminal_id": b.terminal_id }));
        }
    }
    out
}

/// `events [--interval <ms>]`: one JSON line per change (terminal started,
/// exited or removed, agent started, agent state changed) until stopped.
fn events(args: &[String]) -> i32 {
    let interval = match flag_value(args, "--interval").map(str::parse::<u64>) {
        Some(Ok(ms)) if ms >= 100 => Duration::from_millis(ms),
        Some(_) => {
            eprintln!("--interval expects milliseconds (at least 100)");
            return 2;
        }
        None => Duration::from_millis(500),
    };
    // A watcher may start before anything else: start the server for it.
    let client = match connect_or_start() {
        Ok(client) => client,
        Err(code) => return code,
    };
    let mut before = match client.list() {
        Ok(list) => list,
        Err(e) => {
            eprintln!("{e:#}");
            return 1;
        }
    };
    loop {
        std::thread::sleep(interval);
        let after = match client.list() {
            Ok(list) => list,
            Err(e) => {
                eprintln!("{e:#}");
                return 1;
            }
        };
        for change in changes(&before, &after) {
            println!("{change}");
        }
        before = after;
    }
}

fn stop() -> i32 {
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    let pid = client.identity().pid;
    match client.stop_server() {
        Ok(()) => {
            // Wait until it is gone, so the next command finds no server.
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline
                && local_server()
                    .connect("notmux-cli", Box::new(|_| {}))
                    .is_ok_and(|c| c.identity().pid == pid)
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            println!("notmux server stopped");
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

/// Whether this platform's server can hand its terminals to a new server.
const LIVE_HANDOFF: bool = cfg!(unix);

fn upgrade(args: &[String]) -> i32 {
    if let Some(host) = flag_value(args, "--ssh") {
        // The host's own notmux hands its server over to itself: install
        // the new version there first.
        let command = flag_value(args, "--remote-command").unwrap_or("notmux");
        return match std::process::Command::new("ssh")
            .arg(host)
            .arg(command)
            .args(["server", "upgrade"])
            .status()
        {
            Ok(status) => status.code().unwrap_or(1),
            Err(e) => {
                eprintln!("ssh {host}: {e}");
                1
            }
        };
    }
    let server = local_server();
    let client = match server.connect("notmux-cli", Box::new(|_| {})) {
        Ok(client) => client,
        // A server of an older protocol refuses this client; it hands its
        // terminals over in its own protocol.
        Err(_) => return upgrade_older(&server),
    };
    let before = client.identity();
    if let Err(e) = client.upgrade(&server.executable) {
        eprintln!("upgrade refused: {e:#}");
        return 1;
    }
    // The client follows the server to its successor by itself.
    let deadline = Instant::now() + Duration::from_secs(20);
    let outcome = loop {
        if let Some(reason) = client.take_upgrade_failure() {
            break UpgradeOutcome::FailedOldServerKept(reason);
        }
        let now = client.identity();
        if client.is_connected() && now.pid != before.pid {
            break UpgradeOutcome::Complete(now);
        }
        if Instant::now() >= deadline {
            break if client.is_connected() {
                UpgradeOutcome::Unknown
            } else {
                UpgradeOutcome::NoServer
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let log = server.log_path();
    match outcome {
        UpgradeOutcome::Complete(now) => {
            println!(
                "notmux server {} (pid {}) took over from {} (pid {}); terminals kept running",
                now.version, now.pid, before.version, before.pid
            );
            0
        }
        UpgradeOutcome::FailedOldServerKept(reason) => {
            eprintln!("upgrade failed: {reason}");
            eprintln!(
                "the old server ({} pid {}) keeps running with every terminal; log: {}",
                before.version,
                before.pid,
                log.display()
            );
            1
        }
        UpgradeOutcome::NoServer => {
            eprintln!(
                "upgrade failed and no server answers; terminals saved on disk are restorable \
                 at the next start; log: {}",
                log.display()
            );
            1
        }
        UpgradeOutcome::Unknown => {
            eprintln!(
                "the upgrade did not finish in time; the outcome is unknown \
                 (`notmux server status`); log: {}",
                log.display()
            );
            1
        }
    }
}

/// `notmux server upgrade` with a running server that speaks an older
/// protocol: ask it to hand its terminals to this executable and wait for
/// the new server to answer.
fn upgrade_older(server: &LocalServer) -> i32 {
    match server.upgrade_older_server() {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("No notmux server is running ({}).", server.socket.display());
            return 1;
        }
        Err(e) => {
            eprintln!("upgrade failed: {e:#}");
            return 1;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(client) = server.connect("notmux-cli", Box::new(|_| {})) {
            let now = client.identity();
            println!(
                "notmux server {} (pid {}) took over from a server of an older protocol; \
                 terminals kept running",
                now.version, now.pid
            );
            return 0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!(
        "the upgrade did not finish in time; the outcome is unknown \
         (`notmux server status`); log: {}",
        server.log_path().display()
    );
    1
}

use notmux_terminal::pty_server::protocol::WORKSPACE_METADATA_KEY;

/// `report-metadata [<id>] [--workspace <name>] --token k=v… [--clear k]…`:
/// values for `$name` tokens in `notmux tui`'s sidebar (herdr's
/// `pane/workspace report-metadata`). Without an id: the terminal this runs
/// in (`NOTMUX_TERMINAL_ID`).
fn report_metadata(args: &[String]) -> i32 {
    let mut values: Vec<(String, Option<String>)> = Vec::new();
    for token in flag_values(args, "--token") {
        let Some((key, value)) = token.split_once('=') else {
            eprintln!("--token expects key=value, got {token:?}");
            return 2;
        };
        values.push((key.to_string(), Some(value.to_string())));
    }
    for key in flag_values(args, "--clear") {
        values.push((key.to_string(), None));
    }
    if values.is_empty() {
        eprintln!("usage: notmux server report-metadata [<terminal-id>] [--workspace <name>] --token k=v… [--clear k]…");
        return 2;
    }
    if values.iter().any(|(k, _)| !notmux_terminal::pty_server::protocol::valid_metadata_key(k)) {
        eprintln!("metadata keys are letters, digits, _ and -");
        return 2;
    }
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    if let Some(workspace) = flag_value(args, "--workspace") {
        let mut all: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> = client
            .layout(WORKSPACE_METADATA_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        let entry = all.entry(workspace.to_string()).or_default();
        for (key, value) in values {
            match value {
                Some(value) => {
                    entry.insert(key, value);
                }
                None => {
                    entry.remove(&key);
                }
            }
        }
        all.retain(|_, v| !v.is_empty());
        return match serde_json::to_string(&all) {
            Ok(json) => {
                client.set_layout(WORKSPACE_METADATA_KEY, &json);
                // set_layout does not answer; a listing makes sure it arrived.
                let _ = client.list();
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    let positional = args
        .iter()
        .enumerate()
        .find(|(i, a)| {
            !a.starts_with("--")
                && !matches!(args.get(i.wrapping_sub(1)).map(String::as_str), Some("--token" | "--clear" | "--source" | "--workspace"))
        })
        .map(|(_, a)| a.clone());
    let Some(id) = positional.or_else(|| std::env::var("NOTMUX_TERMINAL_ID").ok().filter(|s| !s.is_empty())) else {
        eprintln!("which terminal? give its id (or run inside a NotMux terminal)");
        return 2;
    };
    match client.set_metadata(&id, values) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

enum UpgradeOutcome {
    Complete(notmux_terminal::pty_server::ServerIdentity),
    FailedOldServerKept(String),
    NoServer,
    Unknown,
}

fn bridge() -> i32 {
    match notmux_terminal::pty_server::client::bridge_stdio(&local_server()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("notmux server bridge: {e:#}");
            1
        }
    }
}

fn spawn(args: &[String]) -> i32 {
    let (own, command) = match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], args[i + 1..].to_vec()),
        None => (args, Vec::new()),
    };
    let cwd = match flag_value(own, "--cwd") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => std::env::current_dir().unwrap_or_else(|_| "/".into()),
    };
    if !cwd.is_dir() {
        eprintln!("--cwd {} is not a directory", cwd.display());
        return 2;
    }
    let client = match connect_or_start() {
        Ok(client) => client,
        Err(code) => return code,
    };
    let terminal_id = uuid::Uuid::new_v4().to_string();
    let spec = SpawnSpec::Exact {
        command: local_command(&cwd, command),
    };
    let size = TermSize { cols: 120, rows: 32 };
    match client.spawn(&terminal_id, spec, false, size) {
        Ok(_) => {
            // The terminal keeps running after this client disconnects.
            client.detach(&terminal_id);
            println!("{terminal_id}");
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

/// The running terminal `id`, or an error message.
fn running(client: &ServerClient, id: &str) -> Result<(), String> {
    match client.list() {
        Ok(list) if list.iter().any(|t| t.terminal_id == id && !t.exited) => Ok(()),
        Ok(_) => Err(format!("No running terminal {id}.")),
        Err(e) => Err(format!("{e:#}")),
    }
}

fn send(args: &[String]) -> i32 {
    let enter = args.iter().any(|a| a == "--enter");
    let positional: Vec<&String> = args.iter().filter(|a| *a != "--enter").collect();
    let (Some(id), Some(text)) = (positional.first(), positional.get(1)) else {
        eprintln!("Usage: notmux server send <id> <text> [--enter]");
        return 2;
    };
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    if let Err(message) = running(&client, id) {
        eprintln!("{message}");
        return 1;
    }
    let mut bytes = text.as_bytes().to_vec();
    if enter {
        bytes.push(b'\r');
    }
    client.send_input(id, &bytes);
    // A request after the input: it is processed before the connection closes.
    let _ = client.list();
    0
}

fn read(args: &[String]) -> i32 {
    let Some(id) = args.first() else {
        eprintln!("Usage: notmux server read <id>");
        return 2;
    };
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    match client.screen(id) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

/// What `notmux server wait` waits for.
enum Condition {
    Text(String),
    Regex(regex::Regex),
    AgentState(Vec<String>),
    Exit,
}

impl Condition {
    fn parse(args: &[String]) -> Result<Self, String> {
        if let Some(text) = flag_value(args, "--output") {
            return Ok(Self::Text(text.to_string()));
        }
        if let Some(re) = flag_value(args, "--regex") {
            return regex::Regex::new(re)
                .map(Self::Regex)
                .map_err(|e| format!("invalid --regex: {e}"));
        }
        if let Some(states) = flag_value(args, "--agent-state") {
            let states: Vec<String> = states.split(',').map(|s| s.trim().to_string()).collect();
            let known = ["working", "blocked", "done", "idle", "unknown"];
            if let Some(bad) = states.iter().find(|s| !known.contains(&s.as_str())) {
                return Err(format!("unknown agent state {bad:?} (use {})", known.join(", ")));
            }
            return Ok(Self::AgentState(states));
        }
        if args.iter().any(|a| a == "--exit") {
            return Ok(Self::Exit);
        }
        Err("wait needs --output, --regex, --agent-state or --exit".into())
    }

    fn reached(&self, info: &TerminalInfo, screen: &[String]) -> bool {
        match self {
            Self::Text(text) => screen.join("\n").contains(text.as_str()),
            Self::Regex(re) => re.is_match(&screen.join("\n")),
            Self::AgentState(states) => info
                .agent_state
                .as_ref()
                .is_some_and(|s| states.iter().any(|w| w == s)),
            Self::Exit => false,
        }
    }
}

fn wait(args: &[String]) -> i32 {
    let usage = "Usage: notmux server wait <id> (--output <text> | --regex <re> | --agent-state <s,…> | --exit) [--timeout <secs>]";
    let Some(id) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("{usage}");
        return 2;
    };
    let condition = match Condition::parse(args) {
        Ok(c) => c,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let timeout = match flag_value(args, "--timeout").map(str::parse::<u64>) {
        Some(Ok(secs)) => Duration::from_secs(secs),
        Some(Err(_)) => {
            eprintln!("--timeout expects seconds");
            return 2;
        }
        None => Duration::from_secs(600),
    };
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    let deadline = Instant::now() + timeout;
    loop {
        let list = match client.list() {
            Ok(list) => list,
            Err(e) => {
                eprintln!("{e:#}");
                return 1;
            }
        };
        let Some(info) = list.iter().find(|t| &t.terminal_id == id) else {
            eprintln!("No terminal {id}.");
            return 1;
        };
        if info.exited {
            if matches!(condition, Condition::Exit) {
                let code = info.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "-".into());
                println!("exited {code}");
                return 0;
            }
            eprintln!("terminal exited before the condition was reached");
            return 1;
        }
        let screen = client.screen(id).unwrap_or_default();
        if condition.reached(info, &screen) {
            return 0;
        }
        if Instant::now() >= deadline {
            eprintln!("timed out");
            return 124;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn kill(args: &[String]) -> i32 {
    let Some(id) = args.first() else {
        eprintln!("Usage: notmux server kill <id>");
        return 2;
    };
    let client = match connect() {
        Ok(client) => client,
        Err(code) => return code,
    };
    let known = client
        .list()
        .map(|l| l.iter().any(|t| &t.terminal_id == id))
        .unwrap_or(false);
    if !known {
        eprintln!("No terminal {id}.");
        return 1;
    }
    client.kill(id);
    let _ = client.list();
    0
}

/// `notmux tui [--local] [--ssh <host>]… [--remote-command <cmd>]`
pub fn cli_tui(args: &[String]) -> i32 {
    let owned = match take_session_flag(args) {
        Ok(rest) => rest,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let args = owned.as_slice();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        eprintln!("Usage: notmux tui [--session <name>] [--local] [--ssh <host>]... [--remote-command <notmux path on host>]");
        eprintln!();
        eprintln!("Terminal client for the session server, modelled on herdr: workspaces of tabs of");
        eprintln!("split panes over the terminals of this machine and/or other machines over SSH,");
        eprintln!("with every agent and its state in the sidebar. Terminals keep running when you");
        eprintln!("detach (ctrl+b q) or lose the connection; `notmux tui` re-attaches.");
        eprintln!("Without --ssh: this machine plus the machines listed in");
        eprintln!("{} (`host [notmux path]` per line).", config_dir().join(MACHINES_FILE).display());
        eprintln!();
        eprintln!("herdr's keys after ctrl+b: c new tab · v / - split · hjkl focus · z zoom ·");
        eprintln!("  shift+n new workspace · w workspaces · g go to · [ copy · r resize · x close ·");
        eprintln!("  b sidebar · ? all keys · q detach. Config: {}", config_dir().join("tui.toml").display());
        return 0;
    }
    let version = env!("CARGO_PKG_VERSION");
    let remote_command = flag_value(args, "--remote-command").unwrap_or("notmux");
    let ssh_hosts = flag_values(args, "--ssh");
    let mut targets = Vec::new();
    if ssh_hosts.is_empty() || args.iter().any(|a| a == "--local") {
        targets.push(notmux_tui::Target::Local(local_server()));
    }
    if ssh_hosts.is_empty() {
        let file = config_dir().join(MACHINES_FILE);
        if let Ok(text) = std::fs::read_to_string(&file) {
            for (host, command) in parse_machines(&text) {
                targets.push(notmux_tui::Target::Ssh {
                    host,
                    remote_command: command,
                });
            }
        }
    }
    for host in ssh_hosts {
        targets.push(notmux_tui::Target::Ssh {
            host: host.to_string(),
            remote_command: remote_command.to_string(),
        });
    }
    let settings = notmux_config::settings::load_settings();
    let options = notmux_tui::Options {
        config_dir: config_dir(),
        session: session(),
        app_theme: settings.theme.clone(),
        // `notmux agent attach`: open zoomed into this local terminal.
        attach: flag_value(args, "--attach").map(str::to_string),
    };
    // `writeln!` and not `eprintln!`: after the terminal hung up stderr is
    // gone, and `eprintln!` would panic on the way out.
    use std::io::Write as _;
    let mut stderr = std::io::stderr();
    match notmux_tui::run(targets, version, options) {
        Ok(notmux_tui::Exit::Detached) => {
            let _ = writeln!(stderr, "detached; the terminals keep running. `notmux tui` re-attaches.");
            0
        }
        Ok(notmux_tui::Exit::ConnectionLost) => {
            let _ = writeln!(stderr, "connection lost; the terminals keep running on their machines.");
            1
        }
        Err(e) => {
            let _ = writeln!(stderr, "notmux tui: {e:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_works_in_its_sockets_config_directory() {
        let dir = config_dir_of_socket(std::path::Path::new("/Users/me/.notmux-dev/server/notmux.sock"));
        assert_eq!(dir, Some(std::path::PathBuf::from("/Users/me/.notmux-dev")));
        // A socket elsewhere (tests, a temp dir) says nothing.
        assert_eq!(config_dir_of_socket(std::path::Path::new("/tmp/notmux-501/ab.sock")), None);
    }

    #[test]
    fn machine_lines_are_parsed() {
        let parsed = parse_machines("# devboxes\ndevbox\n\nbuild ~/.local/bin/notmux  # big one\n");
        assert_eq!(
            parsed,
            vec![
                ("devbox".to_string(), "notmux".to_string()),
                ("build".to_string(), "~/.local/bin/notmux".to_string()),
            ]
        );
    }

    fn terminal(id: &str, exited: bool, agent: Option<&str>, state: Option<&str>) -> TerminalInfo {
        TerminalInfo {
            terminal_id: id.into(),
            pid: None,
            managed: false,
            exited,
            exit_code: exited.then_some(0),
            size: TermSize::default(),
            clients: 0,
            command: "sh".into(),
            cwd: None,
            foreground: None,
            foreground_pid: None,
            argv: Vec::new(),
            dormant: false,
            agent_kind: agent.map(Into::into),
            agent_state: state.map(Into::into),
            offset: 0,
            metadata: Default::default(),
        }
    }

    #[test]
    fn events_describe_what_changed() {
        let before = vec![
            terminal("a", false, Some("claude"), Some("working")),
            terminal("b", false, None, None),
            terminal("gone", false, None, None),
        ];
        let after = vec![
            terminal("a", false, Some("claude"), Some("blocked")),
            terminal("b", true, None, None),
            terminal("new", false, None, None),
        ];
        let kinds: Vec<String> = changes(&before, &after)
            .iter()
            .filter_map(|c| Some(format!("{}:{}", c["event"].as_str()?, c["terminal_id"].as_str()?)))
            .collect();
        assert_eq!(kinds, vec!["agent_state:a", "exited:b", "started:new", "removed:gone"]);
        assert!(changes(&after, &after).is_empty());
    }

    #[test]
    fn session_names_are_validated() {
        assert!(valid_session_name("work"));
        assert!(valid_session_name("side-project_2.x"));
        assert!(!valid_session_name(""));
        assert!(!valid_session_name(".hidden"));
        assert!(!valid_session_name("a/b"));
        assert!(!valid_session_name("with space"));
    }

    #[test]
    fn special_keys_map_to_terminal_bytes() {
        assert_eq!(key_bytes("Enter"), Some(&b"\r"[..]));
        assert_eq!(key_bytes("ctrl-c"), Some(&b"\x03"[..]));
        assert_eq!(key_bytes("up"), Some(&b"\x1b[A"[..]));
        assert_eq!(key_bytes("hyper-x"), None);
    }

    #[test]
    fn wait_conditions_parse_and_match() -> Result<(), String> {
        let args = |s: &[&str]| s.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let info = |state: Option<&str>| TerminalInfo {
            terminal_id: "t".into(),
            pid: None,
            managed: false,
            exited: false,
            exit_code: None,
            size: TermSize::default(),
            clients: 0,
            command: String::new(),
            cwd: None,
            foreground: None,
            foreground_pid: None,
            argv: Vec::new(),
            dormant: false,
            agent_kind: Some("claude".into()),
            agent_state: state.map(Into::into),
            offset: 0,
            metadata: Default::default(),
        };
        let screen = vec!["test result: ok. 3 passed".to_string()];
        assert!(Condition::parse(&args(&["t", "--output", "test result"]))?.reached(&info(None), &screen));
        assert!(Condition::parse(&args(&["t", "--regex", r"\d+ passed"]))?.reached(&info(None), &screen));
        let blocked = Condition::parse(&args(&["t", "--agent-state", "blocked,done"]))?;
        assert!(blocked.reached(&info(Some("done")), &[]));
        assert!(!blocked.reached(&info(Some("working")), &[]));
        assert!(Condition::parse(&args(&["t", "--agent-state", "sleeping"])).is_err());
        assert!(Condition::parse(&args(&["t"])).is_err());
        Ok(())
    }
}
