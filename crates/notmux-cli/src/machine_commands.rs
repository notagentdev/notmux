//! `notmux machine <verb>`: the machines reached over SSH that `notmux tui`
//! and the app's REMOTE section show (`<config dir>/tui-machines`, see
//! [`crate::machines`]). Results print as JSON (`{"result": …}`); errors go
//! to stderr as JSON with exit status 1; invalid syntax exits 2.

use crate::machines::{self, DEFAULT_REMOTE_COMMAND};

const USAGE: &str = "\
Usage:
  notmux machine list
  notmux machine add <host> [--remote-command PATH]
  notmux machine remove <host>
  notmux machine status [<host>]
  notmux machine connect <host>

  <host>: as ssh takes it (an alias of ~/.ssh/config, user@host).
  --remote-command: notmux on that host when it is not on its PATH.
  status: connects over SSH without prompting (BatchMode) to the notmux
  server there and reports its version and terminals; unreachable
  machines carry the error. Without <host>, every listed machine.
  connect: `notmux tui` with that machine alone; ssh may ask for a password.
  `notmux tui` without --ssh shows this machine and every listed one.";

type Failure = (String, String);

fn usage(message: impl Into<String>) -> Failure {
    ("usage".to_string(), message.into())
}

/// The words that are neither flags nor a flag's value.
fn positional(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--remote-command" {
            i += 2;
            continue;
        }
        if !args[i].starts_with("--") {
            out.push(args[i].as_str());
        }
        i += 1;
    }
    out
}

fn host_arg(args: &[String]) -> Result<&str, Failure> {
    let host = positional(args)
        .first()
        .copied()
        .ok_or_else(|| usage("missing <host>"))?;
    if host.starts_with('-') || host.chars().any(char::is_whitespace) {
        return Err(usage(format!("invalid host {host:?}")));
    }
    Ok(host)
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// The listed machine named `host`.
fn listed(host: &str) -> Result<(String, String), Failure> {
    machines::load()
        .into_iter()
        .find(|(h, _)| h == host)
        .ok_or_else(|| ("machine_not_found".to_string(), format!("{host} is not listed; `notmux machine add {host}`")))
}

fn status_of(host: &str, command: &str) -> serde_json::Value {
    let version = env!("CARGO_PKG_VERSION");
    match notmux_terminal::pty_server::client::connect_over_ssh(host, command, "notmux-machine", version, Box::new(|_| {})) {
        Ok((client, link)) => {
            let identity = client.identity();
            let listed = client.list();
            link.close();
            match listed {
                Ok(list) => {
                    let live: Vec<_> = list.iter().filter(|t| !t.exited).collect();
                    serde_json::json!({
                        "host": host,
                        "remote_command": command,
                        "reachable": true,
                        "server_version": identity.version,
                        "terminals": live.len(),
                        "agents": live.iter().filter(|t| t.agent_kind.is_some()).count(),
                    })
                }
                Err(e) => serde_json::json!({
                    "host": host,
                    "remote_command": command,
                    "reachable": false,
                    "error": format!("{e:#}"),
                }),
            }
        }
        Err(e) => serde_json::json!({
            "host": host,
            "remote_command": command,
            "reachable": false,
            "error": format!("{e:#}"),
        }),
    }
}

fn run(verb: &str, args: &[String]) -> Result<serde_json::Value, Failure> {
    match verb {
        "list" => {
            let list: Vec<serde_json::Value> = machines::load()
                .into_iter()
                .map(|(host, command)| serde_json::json!({ "host": host, "remote_command": command }))
                .collect();
            Ok(serde_json::json!({ "machines": list }))
        }
        "add" => {
            let host = host_arg(args)?;
            let command = flag(args, "--remote-command").unwrap_or(DEFAULT_REMOTE_COMMAND);
            let added = machines::add(host, command)
                .map_err(|e| ("failed".to_string(), format!("{}: {e}", machines::machines_file().display())))?;
            if !added {
                return Err(("exists".to_string(), format!("{host} is listed already")));
            }
            Ok(serde_json::json!({ "added": host, "remote_command": command }))
        }
        "remove" => {
            let host = host_arg(args)?;
            listed(host)?;
            machines::remove(host)
                .map_err(|e| ("failed".to_string(), format!("{}: {e}", machines::machines_file().display())))?;
            Ok(serde_json::json!({ "removed": host }))
        }
        "status" => {
            let targets = if positional(args).is_empty() {
                machines::load()
            } else {
                vec![listed(host_arg(args)?)?]
            };
            let list: Vec<serde_json::Value> = targets.iter().map(|(host, command)| status_of(host, command)).collect();
            Ok(serde_json::json!({ "machines": list }))
        }
        other => Err(usage(format!("unknown command {other:?}"))),
    }
}

/// `notmux machine <verb> …`
pub fn cli_machine(args: &[String]) -> i32 {
    let Some(verb) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let rest = args.get(1..).unwrap_or_default();
    if verb == "help" || rest.iter().any(|a| a == "--help") {
        println!("{USAGE}");
        return 0;
    }
    if verb == "connect" {
        let target = host_arg(rest).and_then(|host| listed(host));
        return match target {
            Ok((host, command)) => super::server_commands::cli_tui(&[
                "--ssh".to_string(),
                host,
                "--remote-command".to_string(),
                command,
            ]),
            Err((code, message)) if code == "usage" => {
                eprintln!("error: {message}\n{USAGE}");
                2
            }
            Err((code, message)) => {
                eprintln!("{}", serde_json::json!({ "error": { "code": code, "message": message } }));
                1
            }
        };
    }
    if !["list", "add", "remove", "status"].contains(&verb) {
        eprintln!("error: unknown command {verb:?}\n{USAGE}");
        return 2;
    }
    match run(verb, rest) {
        Ok(result) => {
            println!("{}", serde_json::json!({ "result": result }));
            0
        }
        Err((code, message)) if code == "usage" => {
            eprintln!("error: {message}\n{USAGE}");
            2
        }
        Err((code, message)) => {
            eprintln!("{}", serde_json::json!({ "error": { "code": code, "message": message } }));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_host_is_the_first_word_that_is_not_a_flag() {
        assert_eq!(host_arg(&strings(&["devbox"])), Ok("devbox"));
        assert_eq!(host_arg(&strings(&["--remote-command", "/opt/notmux", "build"])), Ok("build"));
        assert_eq!(flag(&strings(&["devbox", "--remote-command", "/opt/notmux"]), "--remote-command"), Some("/opt/notmux"));
        assert!(host_arg(&strings(&[])).is_err());
        assert!(host_arg(&strings(&["a b"])).is_err());
    }
}
