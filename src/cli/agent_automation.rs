//! `notmux agent <verb>`: notherdr's agent automation — control a recognized
//! coding agent in a pane by its terminal id or a unique name. Every verb is
//! answered by the session server; results print as JSON (`{"result": …}`),
//! `read` prints the text itself. Errors go to stderr as JSON with exit
//! status 1; invalid syntax exits with status 2.

use notmux_core::automation::*;
use notmux_core::orchestration::{ServerRequest, ServerResponse};
use std::time::Duration;

const USAGE: &str = "\
Usage:
  notmux agent list
  notmux agent get <target>
  notmux agent read <target> [--source visible|recent|recent-unwrapped|detection|agent-output] [--lines N]
  notmux agent send-keys <target> <key> [key ...]
  notmux agent prompt <target> <text> [--wait] [--until STATUS]... [--timeout MS] [--ready-timeout MS] [--confirm]
  notmux agent rename <target> <name>|--clear
  notmux agent focus <target>
  notmux agent wait <target> [--until STATUS]... [--timeout MS]
  notmux agent wait <target>... --for report|idle|error|blocked|exited|any [--for ...] [--timeout MS] [--after-seq N] [--lines N]
  notmux agent report <target|self> --state done|blocked|failed [--summary TEXT] [--artifact PATH]...
  notmux agent attach <target>
  notmux agent start <name> --kind KIND --pane ID [--timeout MS] [--wait-ready] [--trust-folder] [--auto-continue N] [--auto-continue-delay MS] [-- <agent-args...>]
  notmux agent explain [--terminal ID]

  targets accept unique agent names and terminal ids that currently host agents
  orchestration (register, spawn, next, finish, …): notmux orchestrate";

struct Parsed {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
    rest: Vec<String>,
}

/// Flags that take no value.
const SWITCHES: &[&str] = &["wait", "confirm", "clear", "wait-ready", "trust-folder", "json", "follow", "takeover"];

fn parse(args: &[String]) -> Parsed {
    let mut out = Parsed {
        positional: Vec::new(),
        flags: Vec::new(),
        rest: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            out.rest = args[i + 1..].to_vec();
            break;
        }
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

impl Parsed {
    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(k, _)| k == name).and_then(|(_, v)| v.as_deref())
    }
    fn all(&self, name: &str) -> Vec<String> {
        self.flags.iter().filter(|(k, _)| k == name).filter_map(|(_, v)| v.clone()).collect()
    }
    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == name)
    }
    fn number(&self, name: &str) -> Result<Option<u64>, String> {
        self.flag(name)
            .map(|v| v.parse::<u64>().map_err(|_| format!("--{name} needs a number, got {v:?}")))
            .transpose()
    }
    fn target(&self) -> Result<String, String> {
        self.positional.first().cloned().ok_or_else(|| "a target is required".to_string())
    }
}

fn build(verb: &str, p: &Parsed) -> Result<AutomationRequest, String> {
    Ok(match verb {
        "list" => AutomationRequest::List,
        "get" => AutomationRequest::Get { target: p.target()? },
        "focus" => AutomationRequest::Focus { target: p.target()? },
        "read" => AutomationRequest::Read {
            target: p.target()?,
            source: match p.flag("source") {
                Some(s) => ReadSource::parse(s).ok_or_else(|| format!("unknown source {s:?}"))?,
                None => ReadSource::default(),
            },
            lines: p.number("lines")?.map(|n| n as usize),
        },
        "send-keys" => {
            let target = p.target()?;
            let keys: Vec<String> = p.positional[1..].to_vec();
            if keys.is_empty() {
                return Err("name at least one key".into());
            }
            AutomationRequest::SendKeys { target, keys }
        }
        "prompt" => AutomationRequest::Prompt {
            target: p.target()?,
            text: p.positional.get(1).cloned().ok_or("the prompt text is required")?,
            wait: p.has("wait"),
            until: p.all("until"),
            timeout_ms: p.number("timeout")?,
            ready_timeout_ms: p.number("ready-timeout")?,
            confirm: p.has("confirm"),
        },
        "rename" => {
            let target = p.target()?;
            let name = if p.has("clear") {
                None
            } else {
                Some(p.positional.get(1).cloned().ok_or("a name or --clear is required")?)
            };
            AutomationRequest::Rename { target, name }
        }
        "wait" => {
            if p.positional.is_empty() {
                return Err("a target is required".into());
            }
            AutomationRequest::Wait {
                targets: p.positional.clone(),
                until: p.all("until"),
                events: p.all("for"),
                timeout_ms: p.number("timeout")?,
                after_seq: p.number("after-seq")?,
                lines: p.number("lines")?.map(|n| n as usize),
            }
        }
        "report" => AutomationRequest::Report {
            target: p.target()?,
            state: p.flag("state").ok_or("--state done|blocked|failed is required")?.to_string(),
            summary: p.flag("summary").map(str::to_string),
            artifacts: p.all("artifact"),
        },
        "start" => AutomationRequest::Start {
            name: p.positional.first().cloned().ok_or("a name is required")?,
            kind: p.flag("kind").ok_or("--kind KIND is required")?.to_string(),
            pane: p.flag("pane").ok_or("--pane ID is required")?.to_string(),
            timeout_ms: p.number("timeout")?,
            trust_folder: p.has("trust-folder"),
            auto_continue: p.number("auto-continue")?.map(|n| n.min(u64::from(u32::MAX)) as u32),
            auto_continue_delay_ms: p.number("auto-continue-delay")?,
            args: p.rest.clone(),
        },
        other => return Err(format!("unknown agent command {other:?}")),
    })
}

/// How long the client waits for the server's answer: the request's own
/// timeout plus a margin, or a day for waits without one.
fn client_timeout(request: &AutomationRequest) -> Duration {
    let own = match request {
        AutomationRequest::Prompt { timeout_ms, wait: true, .. } | AutomationRequest::Wait { timeout_ms, .. } => {
            Some(timeout_ms.unwrap_or(24 * 3600 * 1000))
        }
        AutomationRequest::Prompt { ready_timeout_ms, .. } => Some(ready_timeout_ms.unwrap_or(30_000) + 15_000),
        AutomationRequest::Start { timeout_ms, .. } => Some(timeout_ms.unwrap_or(30_000)),
        AutomationRequest::Events { timeout_ms, .. } => Some(timeout_ms.unwrap_or(30_000)),
        _ => None,
    };
    Duration::from_millis(own.unwrap_or(0) + 30_000)
}

/// Ask the server; `Ok(result)` or the error to print.
fn ask(request: AutomationRequest) -> Result<serde_json::Value, AutomationError> {
    let timeout = client_timeout(&request);
    let body = serde_json::to_string(&ServerRequest::Automation {
        request,
        caller_terminal: std::env::var("NOTMUX_TERMINAL_ID").ok().filter(|s| !s.is_empty()),
    })
    .map_err(|e| AutomationError::new(codes::USAGE, e.to_string()))?;
    let server = super::server_commands::local_server();
    let client = server
        .connect("notmux-agent", Box::new(|_| {}))
        .map_err(|e| AutomationError::new(codes::UNSUPPORTED, format!("cannot reach the notmux server: {e:#}")))?;
    let answer = client
        .extension(&body, timeout)
        .map_err(|e| AutomationError::new(codes::TIMEOUT, format!("{e:#}")))?;
    match serde_json::from_str::<ServerResponse>(&answer) {
        Ok(ServerResponse::Automation { result }) => Ok(result),
        Ok(ServerResponse::AutomationError { error }) => Err(error),
        Ok(_) => Err(AutomationError::new(codes::UNSUPPORTED, "unexpected answer from the server")),
        Err(e) => Err(AutomationError::new(codes::UNSUPPORTED, format!("unexpected answer: {e}"))),
    }
}

fn print_error(error: &AutomationError) -> i32 {
    eprintln!("{}", serde_json::json!({ "error": error }));
    1
}

pub fn cli(args: &[String]) -> i32 {
    let Some(verb) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let parsed = parse(&args[1..]);
    if verb == "help" || parsed.has("help") {
        println!("{USAGE}");
        return 0;
    }
    if verb == "explain" {
        return super::commands::cli_agent_explain(&args[1..]);
    }
    if verb == "attach" {
        // Resolve, then open the TUI zoomed into that terminal.
        return match parsed.target().map_err(|e| AutomationError::new(codes::USAGE, e)).and_then(|target| ask(AutomationRequest::Get { target })) {
            Ok(result) => match result["agent"]["terminal_id"].as_str() {
                Some(terminal) => super::server_commands::cli_tui(&["--attach".to_string(), terminal.to_string()]),
                None => print_error(&AutomationError::new(codes::AGENT_NOT_FOUND, "the server named no terminal")),
            },
            Err(e) if e.code == codes::USAGE => {
                eprintln!("error: {}\n{USAGE}", e.message);
                2
            }
            Err(e) => print_error(&e),
        };
    }
    let request = match build(verb, &parsed) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("error: {message}\n{USAGE}");
            return 2;
        }
    };
    let is_read = matches!(request, AutomationRequest::Read { .. });
    match ask(request) {
        Ok(result) if is_read => {
            println!("{}", result["read"]["text"].as_str().unwrap_or_default());
            0
        }
        Ok(result) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "result": result })).unwrap_or_default()
            );
            0
        }
        Err(e) if e.code == codes::USAGE => {
            eprintln!("{}", serde_json::json!({ "error": e }));
            2
        }
        Err(e) => print_error(&e),
    }
}

/// `notmux events --follow --json`: every automation event as one JSON
/// line, as notherdr's `herdr events --follow --json`.
pub fn follow_events() -> i32 {
    let mut after = 0u64;
    loop {
        match ask(AutomationRequest::Events {
            after_seq: after,
            timeout_ms: Some(30_000),
        }) {
            Ok(result) => {
                let events: Vec<AgentEvent> = serde_json::from_value(result["events"].clone()).unwrap_or_default();
                for event in events {
                    after = after.max(event.seq);
                    match serde_json::to_string(&event) {
                        Ok(line) => println!("{line}"),
                        Err(e) => eprintln!("error: {e}"),
                    }
                }
            }
            Err(e) => return print_error(&e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Parsed {
        parse(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn prompt_wait_and_start_parse_like_notherdr() -> Result<(), String> {
        let prompt = build("prompt", &args(&["reviewer", "Review it", "--wait", "--until", "idle", "--until", "done", "--confirm"]))?;
        assert_eq!(
            prompt,
            AutomationRequest::Prompt {
                target: "reviewer".into(),
                text: "Review it".into(),
                wait: true,
                until: vec!["idle".into(), "done".into()],
                timeout_ms: None,
                ready_timeout_ms: None,
                confirm: true,
            }
        );
        let wait = build("wait", &args(&["parser", "lexer", "--for", "report", "--for", "exited", "--timeout", "100"]))?;
        assert!(matches!(wait, AutomationRequest::Wait { ref targets, ref events, timeout_ms: Some(100), .. }
            if targets.len() == 2 && events.len() == 2));
        let start = build("start", &args(&["reviewer", "--kind", "codex", "--pane", "t1", "--trust-folder", "--", "-m", "gpt-5.4"]))?;
        assert!(matches!(start, AutomationRequest::Start { ref args, trust_folder: true, .. } if args == &["-m", "gpt-5.4"]));
        assert!(build("read", &args(&["x", "--source", "nope"])).is_err());
        assert!(build("send-keys", &args(&["x"])).is_err());
        Ok(())
    }
}
