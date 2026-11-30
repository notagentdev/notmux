//! End-to-end tests of `notmux agent …` and `notmux events --follow`
//! against a real session server, modelled on herdr's
//! `tests/cli/agent_signals.rs`, `agent_wait.rs` and `agents.rs`.
//!
//! The agent is a shell script named `pi` on the panes' PATH. pi's hooks
//! own its lifecycle, so the script drives it with `notmux agent-status`,
//! as herdr's fake agent does with `pane report-agent`. These tests
//! exercise NotMux, not a vendor's screen.

#![cfg(unix)]

mod support;

use anyhow::{Context, Result};
use notmux_terminal::pty_server::protocol::ExactCommand;
use notmux_terminal::pty_server::{ClientEvent, ServerClient, SpawnSpec};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::thread;
use std::time::{Duration, Instant};
use support::*;

struct Fixture {
    server: Arc<TestServer>,
    client: Arc<ServerClient>,
    _events: Receiver<ClientEvent>,
    bin: PathBuf,
    prompts: PathBuf,
    panes: AtomicU32,
}

/// A fake agent: reports its lifecycle through the hook command and reacts
/// to a few scripted prompts. Every prompt it reads goes to `prompts`.
fn write_fake_agent(bin: &Path, prompts: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        r#"#!/bin/sh
state() {{ '{notmux}' agent-status "$1" >/dev/null 2>&1; }}
state idle
while printf '> ' && IFS= read -r prompt; do
  printf '%s\n' "$prompt" >> '{prompts}'
  state working
  sleep 0.3
  case "$prompt" in
    report-done)
      '{notmux}' agent report self --state done --summary "parser finished" --artifact out/result.md >/dev/null
      ;;
    *)
      printf 'working on it\n'
      ;;
  esac
  state idle
done
"#,
        notmux = BINARY,
        prompts = prompts.display(),
    );
    let path = bin.join("pi");
    std::fs::write(&path, script)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn fixture(name: &str) -> Result<Fixture> {
    let server = TestServer::start_for_cli(name)?;
    let bin = server.dir.join("bin");
    let prompts = server.dir.join("prompts");
    std::fs::create_dir_all(&bin)?;
    write_fake_agent(&bin, &prompts)?;
    let (client, events) = server.connect("agent-tests")?;
    Ok(Fixture {
        server: Arc::new(server),
        client,
        _events: events,
        bin,
        prompts,
        panes: AtomicU32::new(0),
    })
}

impl Fixture {
    /// A new terminal with an interactive shell at its prompt.
    fn new_pane(&self) -> Result<String> {
        let id = format!("pane-{}", self.panes.fetch_add(1, Ordering::Relaxed) + 1);
        let base = self.server.dir.to_string_lossy().into_owned();
        let env = [
            ("PATH", format!("{}:/usr/bin:/bin", self.bin.display())),
            ("TERM", "xterm-256color".into()),
            ("HOME", base.clone()),
            ("PS1", "$ ".into()),
            ("NOTMUX_CONFIG_DIR", self.server.config.to_string_lossy().into_owned()),
            ("NOTMUX_TERMINAL_ID", id.clone()),
        ];
        let spec = SpawnSpec::Exact {
            command: ExactCommand {
                argv: vec!["/bin/sh".into()],
                env: env.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                cwd: Some(base),
            },
        };
        self.client.spawn(&id, spec, false, size(100, 30))?;
        wait_until("the shell waits at its prompt", || {
            self.client.list().is_ok_and(|list| {
                list.iter().any(|t| {
                    t.terminal_id == id
                        && t.foreground_pid.is_some()
                        && t.foreground_pid == t.pid
                        && t.foreground.as_deref().is_some_and(|f| f.ends_with("sh"))
                })
            })
        })?;
        Ok(id)
    }

    fn start(&self, name: &str, pane: &str, extra: &[&str]) -> Result<serde_json::Value> {
        let mut args = vec!["agent", "start", name, "--kind", "pi", "--pane", pane, "--wait-ready", "--timeout", "10000"];
        args.extend_from_slice(extra);
        self.server.cli_json(&args)
    }

    fn prompt(&self, name: &str, text: &str) -> Result<()> {
        self.server.cli_json(&["agent", "prompt", name, text, "--confirm"]).map(|_| ())
    }

    fn agent(&self, name: &str) -> Result<serde_json::Value> {
        Ok(self.server.cli_json(&["agent", "get", name])?["result"]["agent"].clone())
    }

    fn wait_for_activity(&self, name: &str, activity: &str) -> Result<serde_json::Value> {
        let mut last = serde_json::Value::Null;
        wait_until(&format!("{name} is {activity}"), || {
            last = self.agent(name).unwrap_or_default();
            last["activity"] == activity
        })
        .with_context(|| format!("last agent: {last}"))?;
        Ok(last)
    }

    fn prompts_seen(&self) -> Vec<String> {
        std::fs::read_to_string(&self.prompts)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// Screen text naming a marker is no completion signal: a report wait
/// returns only when the agent reports, `agent-output` leaves the prompt
/// echo out, and a new prompt clears the old report.
#[test]
fn wait_for_report_ignores_markers_in_prompts_and_output_until_the_agent_reports() -> Result<()> {
    let fx = fixture("report")?;
    let pane = fx.new_pane()?;
    let started = fx.start("parser", &pane, &[])?;
    assert_eq!(started["result"]["agent"]["activity"], "ready", "{started}");

    fx.prompt("parser", "Implement the parser, then print XYZ DONE when finished")?;
    fx.wait_for_activity("parser", "idle")?;
    let recent = fx.server.cli(&["agent", "read", "parser", "--source", "recent"])?;
    assert!(String::from_utf8_lossy(&recent.stdout).contains("XYZ DONE"));

    let (code, early) = fx.server.cli_error(&["agent", "wait", "parser", "--for", "report", "--timeout", "1500"])?;
    assert_eq!(code, Some(1), "report wait returned early: {early}");
    assert_eq!(early["error"]["code"], "timeout");

    let output = fx.server.cli(&["agent", "read", "parser", "--source", "agent-output"])?;
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(!output.contains("XYZ DONE"), "prompt echo leaked: {output}");
    assert!(output.contains("working on it"), "{output}");

    let server = fx.server.clone();
    let waiter = thread::spawn(move || server.cli_json(&["agent", "wait", "parser", "--for", "report", "--timeout", "10000"]));
    thread::sleep(Duration::from_millis(300));
    fx.prompt("parser", "report-done")?;
    let reported = waiter.join().map_err(|_| anyhow::anyhow!("the waiter panicked"))??;
    assert_eq!(reported["result"]["event"], "report", "{reported}");
    assert_eq!(reported["result"]["agent"]["name"], "parser");
    let report = &reported["result"]["report"];
    assert_eq!(report["state"], "done");
    assert_eq!(report["summary"], "parser finished");
    let artifact = report["artifacts"][0].as_str().context("an artifact")?;
    assert!(artifact.ends_with("out/result.md") && Path::new(artifact).is_absolute(), "{artifact}");

    fx.wait_for_activity("parser", "reported_done")?;
    let seq = report["seq"].as_u64().context("a report seq")?.to_string();
    let (code, _) = fx.server.cli_error(&[
        "agent", "wait", "parser", "--for", "report", "--after-seq", &seq, "--timeout", "800",
    ])?;
    assert_eq!(code, Some(1), "a handled report satisfied the wait again");

    // A new prompt starts a new turn: the old report no longer counts.
    fx.prompt("parser", "another task")?;
    fx.wait_for_activity("parser", "idle")?;
    assert!(fx.agent("parser")?.get("report").is_none());
    Ok(())
}

/// A prompt sent while `agent start` still runs waits for the agent instead
/// of being typed into the shell.
#[test]
fn prompt_waits_for_a_starting_agent_instead_of_typing_into_the_shell() -> Result<()> {
    let fx = fixture("early")?;
    let pane = fx.new_pane()?;
    let server = fx.server.clone();
    let start_pane = pane.clone();
    let starter = thread::spawn(move || {
        server.cli_json(&["agent", "start", "early", "--kind", "pi", "--pane", &start_pane, "--timeout", "10000"])
    });
    // Race the start: the prompt is retried until the agent is ready.
    let mut prompted = false;
    wait_until("the prompt is accepted", || {
        prompted = fx
            .server
            .cli(&["agent", "prompt", "early", "hello early", "--confirm"])
            .is_ok_and(|out| out.status.success());
        prompted
    })?;
    starter.join().map_err(|_| anyhow::anyhow!("the starter panicked"))??;
    wait_until("the agent read the prompt", || fx.prompts_seen().iter().any(|p| p == "hello early"))
        .with_context(|| format!("prompts seen: {:?}", fx.prompts_seen()))?;
    Ok(())
}

/// A live agent's name is taken; closing its pane frees it, and the list
/// shows the new agent with its launch arguments.
#[test]
fn closing_a_pane_frees_the_name_and_list_shows_launch_details() -> Result<()> {
    let fx = fixture("names")?;
    let first = fx.new_pane()?;
    fx.start("reuse", &first, &["--", "--model", "fast"])?;
    let duplicate_pane = fx.new_pane()?;
    let (code, duplicate) =
        fx.server.cli_error(&["agent", "start", "reuse", "--kind", "pi", "--pane", &duplicate_pane])?;
    assert_eq!(code, Some(1));
    assert_eq!(duplicate["error"]["code"], "agent_name_taken");

    fx.client.kill(&first);
    let second = fx.new_pane()?;
    let started = fx.start("reuse", &second, &["--", "--model", "slow"])?;
    assert_eq!(started["result"]["agent"]["pane_id"], second.as_str());

    let list = fx.server.cli_json(&["agent", "list"])?;
    let named: Vec<&serde_json::Value> = list["result"]["agents"]
        .as_array()
        .context("an agent list")?
        .iter()
        .filter(|agent| agent["name"] == "reuse")
        .collect();
    assert_eq!(named.len(), 1, "{list}");
    let agent = named[0];
    assert_eq!(agent["kind"], "pi");
    assert_eq!(agent["pane_id"], second.as_str());
    assert_eq!(agent["launch_args"], serde_json::json!(["--model", "slow"]));
    assert_eq!(agent["activity"], "ready");
    Ok(())
}

/// One `events --follow --json` stream carries the reports of agents
/// prompted in parallel, in report order; a multi-agent report wait sees an
/// existing report at once.
#[test]
fn one_event_stream_carries_the_reports_of_five_parallel_agents_in_order() -> Result<()> {
    let fx = fixture("events")?;
    let names: Vec<String> = (0..5).map(|i| format!("agent{i}")).collect();
    let panes = names.iter().map(|_| fx.new_pane()).collect::<Result<Vec<_>>>()?;
    let starters: Vec<_> = names
        .iter()
        .zip(&panes)
        .map(|(name, pane)| {
            let (server, name, pane) = (fx.server.clone(), name.clone(), pane.clone());
            thread::spawn(move || {
                server.cli_json(&["agent", "start", &name, "--kind", "pi", "--pane", &pane, "--wait-ready", "--timeout", "10000"])
            })
        })
        .collect();
    for starter in starters {
        starter.join().map_err(|_| anyhow::anyhow!("a starter panicked"))??;
    }

    let mut follower = Command::new(BINARY)
        .args(["events", "--follow", "--json"])
        .env("NOTMUX_CONFIG_DIR", &fx.server.config)
        .env_remove("NOTMUX_TERMINAL_ID")
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = follower.stdout.take().context("the follower's stdout")?;
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    // Let the subscription start before anything reports.
    thread::sleep(Duration::from_millis(500));

    let prompters: Vec<_> = names
        .iter()
        .map(|name| {
            let (server, name) = (fx.server.clone(), name.clone());
            thread::spawn(move || server.cli_json(&["agent", "prompt", &name, "report-done"]))
        })
        .collect();
    for prompter in prompters {
        prompter.join().map_err(|_| anyhow::anyhow!("a prompter panicked"))??;
    }

    let mut reports = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while reports.len() < names.len() && Instant::now() < deadline {
        let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        let event: serde_json::Value = serde_json::from_str(&line).with_context(|| format!("event line {line}"))?;
        if event["event"] == "agent.reported" {
            reports.push(event["agent"].clone());
        }
    }
    let _ = follower.kill();
    let _ = follower.wait();

    assert_eq!(reports.len(), names.len(), "{reports:?}");
    let seqs: Vec<u64> = reports.iter().filter_map(|agent| agent["report"]["seq"].as_u64()).collect();
    assert_eq!(seqs.len(), names.len(), "{reports:?}");
    assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]), "{seqs:?}");
    let mut reported: Vec<String> = reports
        .iter()
        .filter_map(|agent| agent["name"].as_str().map(str::to_string))
        .collect();
    reported.sort();
    assert_eq!(reported, names);

    let any = fx.server.cli_json(&[
        "agent", "wait", "agent0", "agent1", "agent2", "--for", "report", "--timeout", "2000",
    ])?;
    assert_eq!(any["result"]["event"], "report");
    Ok(())
}

/// `agent wait --until` returns at once when the status already matches,
/// with any of several statuses, and times out when none does.
#[test]
fn agent_wait_returns_on_a_matching_status_and_times_out_otherwise() -> Result<()> {
    let fx = fixture("wait")?;
    let pane = fx.new_pane()?;
    fx.start("waiter", &pane, &[])?;

    let asked = Instant::now();
    let waited = fx.server.cli_json(&["agent", "wait", "waiter", "--until", "idle", "--timeout", "5000"])?;
    assert!(asked.elapsed() < Duration::from_secs(3), "waited {:?}", asked.elapsed());
    assert_eq!(waited["result"]["agent"]["agent_status"], "idle");
    assert_eq!(waited["result"]["agent"]["kind"], "pi");

    let either = fx.server.cli_json(&[
        "agent", "wait", "waiter", "--until", "working", "--until", "idle", "--timeout", "5000",
    ])?;
    assert_eq!(either["result"]["agent"]["agent_status"], "idle");

    let asked = Instant::now();
    let (code, error) = fx.server.cli_error(&["agent", "wait", "waiter", "--until", "working", "--timeout", "800"])?;
    assert_eq!(code, Some(1));
    assert_eq!(error["error"]["code"], "timeout");
    assert!(asked.elapsed() >= Duration::from_millis(800));
    Ok(())
}

/// A wait for one agent ignores the others and fails with
/// `agent_not_running` when its pane closes.
#[test]
fn agent_wait_ignores_other_panes_and_errors_when_its_pane_closes() -> Result<()> {
    let fx = fixture("wait-close")?;
    let first = fx.new_pane()?;
    let second = fx.new_pane()?;
    fx.start("worker", &first, &[])?;
    fx.start("other", &second, &[])?;

    let server = fx.server.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = done_tx.send(server.cli(&["agent", "wait", "worker", "--until", "working", "--timeout", "10000"]));
    });
    thread::sleep(Duration::from_millis(300));
    fx.prompt("other", "busy elsewhere")?;
    fx.wait_for_activity("other", "idle")?;
    assert!(
        matches!(done_rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
        "another agent's activity ended the wait"
    );

    fx.client.kill(&first);
    let waited = done_rx.recv_timeout(Duration::from_secs(5)).context("the wait did not end")??;
    assert_eq!(waited.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&waited.stderr)?;
    assert_eq!(error["error"]["code"], "agent_not_running", "{error}");
    Ok(())
}

/// Invalid names, unknown kinds and a pane without an idle shell are
/// refused before anything is typed.
#[test]
fn agent_start_rejects_invalid_names_unknown_kinds_and_busy_panes() -> Result<()> {
    let fx = fixture("refusals")?;
    let pane = fx.new_pane()?;

    let (code, error) = fx.server.cli_error(&["agent", "start", "reviewer one", "--kind", "pi", "--pane", &pane])?;
    assert_eq!(code, Some(1));
    assert_eq!(error["error"]["code"], "invalid_agent_name");

    let (code, _) = fx.server.cli_error(&["agent", "start", "reviewer", "--kind", "nosuchagent", "--pane", &pane])?;
    assert_eq!(code, Some(2), "an unknown kind is a usage error");

    fx.client.spawn("busy", shell("exec sleep 60"), false, size(80, 24))?;
    let (code, error) = fx.server.cli_error(&["agent", "start", "reviewer", "--kind", "pi", "--pane", "busy"])?;
    assert_eq!(code, Some(1));
    assert_eq!(error["error"]["code"], "pane_busy");

    let (code, error) = fx.server.cli_error(&["agent", "start", "reviewer", "--kind", "pi", "--pane", "nosuchpane"])?;
    assert_eq!(code, Some(1));
    assert_eq!(error["error"]["code"], "pane_not_found");

    fx.start("reviewer", &pane, &[])?;
    let (code, error) = fx.server.cli_error(&["agent", "rename", "reviewer", "reviewer one"])?;
    assert_eq!(code, Some(1));
    assert_eq!(error["error"]["code"], "invalid_agent_name");
    assert!(fx.prompts_seen().is_empty(), "something was typed: {:?}", fx.prompts_seen());
    Ok(())
}
