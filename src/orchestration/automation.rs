//! Agent automation in the session server (notherdr's `herdr agent …`):
//! every terminal hosting a recognized agent is an agent, addressable by
//! its terminal id or a unique name. A poller reads them every second —
//! status from the server's screen detection, `done` until seen, activity
//! refined by notherdr's annotation rules (background shells, reconnects,
//! capacity errors) and by reports — and records events. Requests read
//! screens, type keys and prompts, wait for statuses or events, start agents
//! in idle shells, and store the agents' own reports.

use super::server_host::{at_idle_shell, interactive_launch_command};
use notmux_core::automation::*;
use notmux_terminal::pty_server::TerminalInfo;
use notmux_terminal::pty_server::host::ServerContext;
use regex::Regex;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Events kept for `events --follow` and `wait --for`.
const EVENT_LIMIT: usize = 4096;
/// `agent start` waits this long by default; `--timeout` must lie in
/// (3000, 300000] ms.
const START_TIMEOUT_MS: u64 = 30_000;
const START_TIMEOUT_MIN_MS: u64 = 3_000;
const START_TIMEOUT_MAX_MS: u64 = 300_000;
/// `agent prompt` retries a not-ready agent this long by default.
const READY_TIMEOUT_MS: u64 = 30_000;
/// After a prompt from a settled state, activity must show within this.
const PROMPT_ACTIVITY_MS: u64 = 5_000;
/// `--confirm`: the agent must react within this.
const CONFIRM_MS: u64 = 10_000;
/// The Enter after a prompt's text comes this much later.
const ENTER_DELAY: Duration = Duration::from_millis(120);
/// Auto-continue back-off starts here and doubles per attempt.
const AUTO_CONTINUE_DELAY_MS: u64 = 20_000;
/// Rows `recent` reads read without `--lines`.
const RECENT_ROWS: usize = 80;
/// Output lines `wait --for` returns without `--lines`.
const WAIT_OUTPUT_LINES: usize = 20;

fn now_ms() -> i64 {
    super::now_ms()
}

fn err(code: &str, message: impl Into<String>) -> AutomationError {
    AutomationError::new(code, message)
}

/// notherdr's annotation rules (engine 4): they refine activity, never the
/// status.
struct Annotation {
    activity: &'static str,
    region: Region,
    pattern: Regex,
}

#[derive(Clone, Copy)]
enum Region {
    /// The lines after the last horizontal rule (Claude's footer).
    AfterLastRule,
    /// The last `n` non-empty lines.
    BottomNonEmpty(usize),
}

fn annotations(kind: &str) -> &'static [Annotation] {
    static CLAUDE: OnceLock<Vec<Annotation>> = OnceLock::new();
    static CODEX: OnceLock<Vec<Annotation>> = OnceLock::new();
    let build = |rules: &[(&'static str, Region, &str)]| -> Vec<Annotation> {
        rules
            .iter()
            .filter_map(|(activity, region, pattern)| {
                Regex::new(pattern).ok().map(|pattern| Annotation {
                    activity,
                    region: *region,
                    pattern,
                })
            })
            .collect()
    };
    match kind {
        // Claude Code keeps a live background-shell counter in the footer
        // below the prompt box: "⏵⏵ auto mode on · 1 shell · ↓ to manage".
        "claude" => CLAUDE.get_or_init(|| {
            build(&[(
                "waiting_background",
                Region::AfterLastRule,
                r"(?:^\s*|·\s+)[1-9]\d* shells?\s+·\s+↓ to manage",
            )])
        }),
        // Codex replaces its status line while it retries a lost
        // connection, and reports a model at capacity.
        "codex" => CODEX.get_or_init(|| {
            build(&[
                ("error_capacity", Region::BottomNonEmpty(8), r"^\s*(?:[■•⚠]\s*)?Selected model is at capacity\."),
                ("error_disconnected", Region::BottomNonEmpty(6), r"^\s*•\s+Reconnecting\.\.\."),
            ])
        }),
        _ => &[],
    }
}

fn is_rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.chars().count() >= 8 && trimmed.chars().all(|c| matches!(c, '─' | '━' | '-' | '═'))
}

fn region_lines(lines: &[String], region: Region) -> Vec<&str> {
    match region {
        Region::AfterLastRule => match lines.iter().rposition(|l| is_rule(l)) {
            Some(i) => lines[i + 1..].iter().map(String::as_str).collect(),
            None => Vec::new(),
        },
        Region::BottomNonEmpty(n) => {
            let non_empty: Vec<&str> = lines.iter().map(String::as_str).filter(|l| !l.trim().is_empty()).collect();
            non_empty[non_empty.len().saturating_sub(n)..].to_vec()
        }
    }
}

/// The annotation activity the screen shows, if any.
fn annotated(kind: &str, lines: &[String]) -> Option<&'static str> {
    annotations(kind)
        .iter()
        .find(|rule| region_lines(lines, rule.region).iter().any(|l| rule.pattern.is_match(l)))
        .map(|rule| rule.activity)
}

/// The bytes of a key name (`agent send-keys`).
fn key_bytes(key: &str) -> Option<Vec<u8>> {
    let lower = key.to_ascii_lowercase();
    let named: Option<&[u8]> = match lower.as_str() {
        "enter" | "return" => Some(b"\r"),
        "esc" | "escape" => Some(b"\x1b"),
        "tab" => Some(b"\t"),
        "shift+tab" | "backtab" => Some(b"\x1b[Z"),
        "backspace" => Some(b"\x7f"),
        "space" => Some(b" "),
        "up" => Some(b"\x1b[A"),
        "down" => Some(b"\x1b[B"),
        "right" => Some(b"\x1b[C"),
        "left" => Some(b"\x1b[D"),
        "home" => Some(b"\x1b[H"),
        "end" => Some(b"\x1b[F"),
        "pageup" => Some(b"\x1b[5~"),
        "pagedown" => Some(b"\x1b[6~"),
        "delete" => Some(b"\x1b[3~"),
        _ => None,
    };
    if let Some(bytes) = named {
        return Some(bytes.to_vec());
    }
    if let Some(letter) = lower.strip_prefix("ctrl+")
        && let [c] = letter.as_bytes()
        && c.is_ascii_lowercase()
    {
        return Some(vec![c & 0x1f]);
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c.to_string().into_bytes()),
        _ => None,
    }
}

/// Rows joined, soft wraps undone.
fn unwrap_rows(rows: &[(String, bool)]) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for (text, wraps) in rows {
        current.push_str(text);
        if !wraps {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// `agent-output`: the unwrapped transcript without the lines that echo
/// prompts sent with `agent prompt`, and without a ruled input box at the
/// bottom (Claude Code's).
fn agent_output(lines: Vec<String>, prompts: &[String]) -> Vec<String> {
    let mut lines = lines;
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    // The input box: the last two rules near the bottom and what lies between
    // and below them.
    let rules: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| is_rule(l)).map(|(i, _)| i).collect();
    if let [.., first, _second] = rules.as_slice()
        && lines.len() - first <= 12
    {
        lines.truncate(*first);
    }
    let prompt_lines: Vec<&str> = prompts
        .iter()
        .flat_map(|p| p.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .into_iter()
        .filter(|line| {
            let trimmed = line.trim().trim_start_matches(['>', '›', '❯', '│']).trim();
            trimmed.is_empty() || !prompt_lines.contains(&trimmed)
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
struct Agent {
    kind: String,
    name: Option<String>,
    /// Detection status (`working`, `blocked`, `idle`, `unknown`).
    detected: String,
    /// The last time it was working; idle since then and not seen = done.
    done: bool,
    activity: String,
    activity_detail: Option<String>,
    error_retries: u32,
    report: Option<AgentReport>,
    launch_args: Vec<String>,
    /// Started with `agent start` and not prompted yet: `ready`.
    awaiting_prompt: bool,
    auto_continue: Option<AutoContinue>,
    /// When the next auto-continue may be sent.
    continue_at_ms: Option<i64>,
    /// Prompts sent with `agent prompt` (for `agent-output`).
    prompts: Vec<String>,
    cwd: Option<String>,
}

impl Agent {
    fn status(&self) -> &str {
        if self.detected == "idle" && self.done { "done" } else { &self.detected }
    }
}

/// A name reserved by `agent start` before its agent is detected.
#[derive(Clone, Debug)]
struct Pending {
    name: String,
    kind: String,
    launch_args: Vec<String>,
    auto_continue: Option<AutoContinue>,
}

#[derive(Default)]
struct State {
    agents: HashMap<String, Agent>,
    pending: HashMap<String, Pending>,
    events: VecDeque<AgentEvent>,
    seq: u64,
    /// Terminals seen in the last listing.
    known: Vec<String>,
}

impl State {
    fn view(&self, terminal_id: &str) -> Option<AgentView> {
        self.agents.get(terminal_id).map(|a| AgentView {
            pane_id: terminal_id.to_string(),
            terminal_id: terminal_id.to_string(),
            name: a.name.clone(),
            kind: a.kind.clone(),
            agent_status: a.status().to_string(),
            activity: a.activity.clone(),
            activity_detail: a.activity_detail.clone(),
            error_retries: a.error_retries,
            report: a.report.clone(),
            launch_args: a.launch_args.clone(),
            auto_continue: a.auto_continue.clone(),
            cwd: a.cwd.clone(),
        })
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn push(&mut self, event: &str, terminal_id: &str) {
        let seq = self.next_seq();
        let agent = self.view(terminal_id);
        self.events.push_back(AgentEvent {
            seq,
            event: event.to_string(),
            pane_id: terminal_id.to_string(),
            agent,
            at_ms: now_ms(),
        });
        while self.events.len() > EVENT_LIMIT {
            self.events.pop_front();
        }
    }

    /// A unique live name, or a terminal id hosting an agent.
    fn resolve(&self, target: &str) -> Result<String, AutomationError> {
        if let Some((id, _)) = self.agents.iter().find(|(_, a)| a.name.as_deref() == Some(target)) {
            return Ok(id.clone());
        }
        if self.agents.contains_key(target) {
            return Ok(target.to_string());
        }
        Err(err(codes::AGENT_NOT_FOUND, format!("no live agent named or in pane {target:?}")))
    }

    fn name_taken(&self, name: &str, except: Option<&str>) -> bool {
        self.agents
            .iter()
            .any(|(id, a)| a.name.as_deref() == Some(name) && Some(id.as_str()) != except)
            || self.pending.values().any(|p| p.name == name)
    }
}

/// The automation of one server.
pub struct Automation {
    context: ServerContext,
    state: Mutex<State>,
    changed: Condvar,
}

impl Automation {
    /// Start the poller.
    pub fn start(context: ServerContext) -> Arc<Automation> {
        let automation = Arc::new(Automation {
            context,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        });
        let poller = Arc::clone(&automation);
        let spawned = std::thread::Builder::new()
            .name("agent-automation".into())
            .spawn(move || {
                loop {
                    poller.poll();
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
        if let Err(e) = spawned {
            log::error!("agent automation: poller not started: {e}");
        }
        automation
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Wait until something changed or `until` passes; `false` at the
    /// deadline.
    fn wait_change<'a>(&'a self, guard: MutexGuard<'a, State>, until: Option<Instant>) -> (MutexGuard<'a, State>, bool) {
        let slice = Duration::from_millis(250);
        let timeout = match until {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()).min(slice),
            None => slice,
        };
        let (guard, _) = self
            .changed
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|p| p.into_inner());
        let alive = until.is_none_or(|d| Instant::now() < d);
        (guard, alive)
    }

    /// One reading of every terminal.
    fn poll(&self) {
        let terminals = self.context.list();
        let mut screens: HashMap<String, Vec<String>> = HashMap::new();
        for t in terminals.iter().filter(|t| !t.exited && t.agent_kind.is_some()) {
            if let Some(lines) = self.context.screen(&t.terminal_id) {
                screens.insert(t.terminal_id.clone(), lines);
            }
        }
        let mut continues: Vec<String> = Vec::new();
        {
            let mut state = self.lock();
            let mut changed = false;
            let live: HashMap<&str, &TerminalInfo> =
                terminals.iter().filter(|t| !t.exited).map(|t| (t.terminal_id.as_str(), t)).collect();
            // Agents that left their pane, panes that closed.
            let gone: Vec<(String, bool)> = state
                .agents
                .keys()
                .filter(|id| live.get(id.as_str()).is_none_or(|t| t.agent_kind.is_none()))
                .map(|id| (id.clone(), live.contains_key(id.as_str())))
                .collect();
            for (id, pane_alive) in gone {
                state.push(if pane_alive { "pane.exited" } else { "pane.closed" }, &id);
                state.agents.remove(&id);
                changed = true;
            }
            for t in live.values() {
                let Some(kind) = t.agent_kind.clone() else {
                    continue;
                };
                let id = t.terminal_id.clone();
                if !state.agents.contains_key(&id) {
                    let pending = state.pending.remove(&id).filter(|p| p.kind == kind);
                    let agent = Agent {
                        kind: kind.clone(),
                        name: pending.as_ref().map(|p| p.name.clone()),
                        detected: "unknown".into(),
                        activity: "starting".into(),
                        launch_args: pending.as_ref().map(|p| p.launch_args.clone()).unwrap_or_default(),
                        awaiting_prompt: pending.is_some(),
                        auto_continue: pending.and_then(|p| p.auto_continue),
                        cwd: t.cwd.clone(),
                        ..Agent::default()
                    };
                    state.agents.insert(id.clone(), agent);
                    state.push("pane.agent_detected", &id);
                    changed = true;
                }
                let lines = screens.get(&id).cloned().unwrap_or_default();
                let detected = t.agent_state.clone().unwrap_or_else(|| "unknown".into());
                let Some(agent) = state.agents.get_mut(&id) else {
                    continue;
                };
                agent.cwd = t.cwd.clone();
                if agent.detected != detected {
                    if agent.detected == "working" && detected == "idle" {
                        agent.done = true;
                    }
                    if detected == "working" {
                        agent.done = false;
                    }
                    agent.detected = detected;
                    changed = true;
                }
                let (activity, detail) = compute_activity(agent, &lines);
                if agent.activity != activity || agent.activity_detail != detail {
                    if activity.starts_with("error_") && !agent.activity.starts_with("error_") {
                        agent.error_retries += 1;
                    }
                    agent.activity = activity;
                    agent.activity_detail = detail;
                    state.push("agent.activity_changed", &id);
                    changed = true;
                }
                // Auto-continue on an error at the prompt, with back-off.
                let Some(agent) = state.agents.get_mut(&id) else {
                    continue;
                };
                if agent.activity.starts_with("error_")
                    && let Some(auto) = agent.auto_continue.as_mut()
                    && auto.used < auto.max
                {
                    let now = now_ms();
                    let delay = auto.delay_ms.saturating_mul(1u64 << auto.used.min(16));
                    let due = *agent.continue_at_ms.get_or_insert(now + delay as i64);
                    if now >= due {
                        auto.used += 1;
                        agent.continue_at_ms = None;
                        log::info!("agent automation: auto-continue {} of {} for {id}", auto.used, auto.max);
                        continues.push(id.clone());
                        changed = true;
                    }
                } else {
                    agent.continue_at_ms = None;
                }
            }
            state.known = live.keys().map(|k| k.to_string()).collect();
            if changed {
                self.changed.notify_all();
            }
        }
        for id in continues {
            let _ = self.submit(&id, "continue");
        }
    }

    /// Type text plus a delayed Enter, honoring bracketed paste.
    fn submit(&self, terminal_id: &str, text: &str) -> Result<(), AutomationError> {
        let bytes = if self.context.bracketed_paste(terminal_id) {
            let clean = text.replace("\x1b[200~", "").replace("\x1b[201~", "");
            format!("\x1b[200~{clean}\x1b[201~").into_bytes()
        } else {
            text.as_bytes().to_vec()
        };
        self.context
            .send_input(terminal_id, &bytes)
            .map_err(|e| err(codes::AGENT_NOT_RUNNING, format!("{e:#}")))?;
        std::thread::sleep(ENTER_DELAY);
        self.context
            .send_input(terminal_id, b"\r")
            .map_err(|e| err(codes::AGENT_NOT_RUNNING, format!("{e:#}")))
    }

    pub fn handle(&self, request: AutomationRequest, caller_terminal: Option<String>) -> Result<serde_json::Value, AutomationError> {
        match request {
            AutomationRequest::List => {
                let state = self.lock();
                let mut ids: Vec<&String> = state.agents.keys().collect();
                ids.sort();
                let agents: Vec<AgentView> = ids.into_iter().filter_map(|id| state.view(id)).collect();
                Ok(serde_json::json!({ "agents": agents }))
            }
            AutomationRequest::Get { target } => {
                let state = self.lock();
                let id = state.resolve(&target)?;
                Ok(serde_json::json!({ "agent": state.view(&id) }))
            }
            AutomationRequest::Read { target, source, lines } => self.read(&target, source, lines),
            AutomationRequest::SendKeys { target, keys } => {
                let id = self.lock().resolve(&target)?;
                let mut bytes = Vec::new();
                for key in &keys {
                    bytes.extend(key_bytes(key).ok_or_else(|| err(codes::USAGE, format!("unknown key {key:?}")))?);
                }
                self.context
                    .send_input(&id, &bytes)
                    .map_err(|e| err(codes::AGENT_NOT_RUNNING, format!("{e:#}")))?;
                Ok(serde_json::json!({ "agent": self.lock().view(&id) }))
            }
            AutomationRequest::Prompt {
                target,
                text,
                wait,
                until,
                timeout_ms,
                ready_timeout_ms,
                confirm,
            } => self.prompt(&target, &text, wait, until, timeout_ms, ready_timeout_ms, confirm),
            AutomationRequest::Rename { target, name } => {
                let mut state = self.lock();
                let id = state.resolve(&target)?;
                if let Some(name) = &name {
                    if !valid_agent_name(name) {
                        return Err(err(codes::INVALID_NAME, format!("{name:?} must match [a-z][a-z0-9_-]{{0,31}}")));
                    }
                    if state.name_taken(name, Some(&id)) {
                        return Err(err(codes::AGENT_NAME_TAKEN, format!("another live agent is named {name}")));
                    }
                }
                if let Some(agent) = state.agents.get_mut(&id) {
                    agent.name = name;
                }
                self.changed.notify_all();
                Ok(serde_json::json!({ "agent": state.view(&id) }))
            }
            AutomationRequest::Focus { target } => {
                let mut state = self.lock();
                let id = state.resolve(&target)?;
                // An explicit focus marks a completion seen.
                if let Some(agent) = state.agents.get_mut(&id) {
                    agent.done = false;
                }
                let view = state.view(&id);
                drop(state);
                let event = notmux_core::orchestration::OrchestrationEvent::Focus { terminal_id: id };
                if let Ok(body) = serde_json::to_string(&event) {
                    self.context.broadcast(body);
                }
                self.changed.notify_all();
                Ok(serde_json::json!({ "agent": view }))
            }
            AutomationRequest::Wait {
                targets,
                until,
                events,
                timeout_ms,
                after_seq,
                lines,
            } => {
                if events.is_empty() {
                    let [target] = targets.as_slice() else {
                        return Err(err(codes::USAGE, "wait --until takes one target; use --for to wait on several"));
                    };
                    self.wait_status(target, &until, timeout_ms.map(Duration::from_millis))
                        .map(|view| serde_json::json!({ "agent": view }))
                } else {
                    self.wait_events(&targets, &events, timeout_ms, after_seq, lines)
                }
            }
            AutomationRequest::Start {
                name,
                kind,
                pane,
                timeout_ms,
                trust_folder,
                auto_continue,
                auto_continue_delay_ms,
                args,
            } => self.start_agent(name, kind, pane, timeout_ms, trust_folder, auto_continue, auto_continue_delay_ms, args),
            AutomationRequest::Report {
                target,
                state,
                summary,
                artifacts,
            } => {
                let target = if target == "self" {
                    caller_terminal.ok_or_else(|| err(codes::USAGE, "`self` needs NOTMUX_TERMINAL_ID (run it inside the agent's pane)"))?
                } else {
                    target
                };
                if !REPORT_STATES.contains(&state.as_str()) {
                    return Err(err(codes::USAGE, "--state must be done, blocked or failed"));
                }
                let mut guard = self.lock();
                let id = guard.resolve(&target)?;
                let cwd = guard.agents.get(&id).and_then(|a| a.cwd.clone());
                let artifacts = artifacts
                    .into_iter()
                    .map(|path| match (&cwd, std::path::Path::new(&path).is_absolute()) {
                        (Some(cwd), false) => std::path::Path::new(cwd).join(&path).to_string_lossy().into_owned(),
                        _ => path,
                    })
                    .collect();
                let seq = guard.next_seq();
                if let Some(agent) = guard.agents.get_mut(&id) {
                    agent.report = Some(AgentReport {
                        seq,
                        state: state.clone(),
                        summary,
                        artifacts,
                        at_ms: now_ms(),
                    });
                    agent.activity = format!("reported_{state}");
                    agent.activity_detail = None;
                }
                guard.push("agent.reported", &id);
                self.changed.notify_all();
                Ok(serde_json::json!({ "agent": guard.view(&id) }))
            }
            AutomationRequest::Events { after_seq, timeout_ms } => {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms.unwrap_or(30_000).min(600_000));
                let mut guard = self.lock();
                loop {
                    let events: Vec<AgentEvent> = guard.events.iter().filter(|e| e.seq > after_seq).cloned().collect();
                    if !events.is_empty() {
                        return Ok(serde_json::json!({ "events": events }));
                    }
                    let (g, alive) = self.wait_change(guard, Some(deadline));
                    guard = g;
                    if !alive {
                        return Ok(serde_json::json!({ "events": [] }));
                    }
                }
            }
        }
    }

    fn read(&self, target: &str, source: ReadSource, lines: Option<usize>) -> Result<serde_json::Value, AutomationError> {
        let (id, prompts) = {
            let state = self.lock();
            let id = state.resolve(target)?;
            let prompts = state.agents.get(&id).map(|a| a.prompts.clone()).unwrap_or_default();
            (id, prompts)
        };
        let not_running = || err(codes::AGENT_NOT_RUNNING, format!("pane {id} is gone"));
        let text_lines: Vec<String> = match source {
            ReadSource::Visible | ReadSource::Detection => {
                let screen = self.context.screen(&id).ok_or_else(not_running)?;
                match lines {
                    Some(n) => screen[screen.len().saturating_sub(n)..].to_vec(),
                    None => screen,
                }
            }
            ReadSource::Recent => {
                let rows = self.context.recent_lines(&id, lines.unwrap_or(RECENT_ROWS)).ok_or_else(not_running)?;
                rows.into_iter().map(|(text, _)| text).collect()
            }
            ReadSource::RecentUnwrapped => {
                let rows = self.context.recent_lines(&id, lines.unwrap_or(RECENT_ROWS)).ok_or_else(not_running)?;
                unwrap_rows(&rows)
            }
            ReadSource::AgentOutput => {
                let rows = self.context.recent_lines(&id, lines.unwrap_or(RECENT_ROWS)).ok_or_else(not_running)?;
                agent_output(unwrap_rows(&rows), &prompts)
            }
        };
        Ok(serde_json::json!({ "read": { "pane_id": id, "text": text_lines.join("\n") } }))
    }

    /// Wait until the agent is ready for a prompt (not starting, not
    /// unknown), up to `timeout`.
    fn wait_ready(&self, id: &str, timeout: Duration) -> Result<(), AutomationError> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.lock();
        loop {
            let agent = guard.agents.get(id).ok_or_else(|| err(codes::AGENT_NOT_RUNNING, format!("the agent in {id} left")))?;
            if agent.status() == "blocked" {
                return Err(err(codes::AGENT_BLOCKED, format!("the agent in {id} shows a dialog; answer it with agent send-keys")));
            }
            if matches!(agent.status(), "idle" | "done" | "working") {
                return Ok(());
            }
            let (g, alive) = self.wait_change(guard, Some(deadline));
            guard = g;
            if !alive {
                return Err(err(codes::AGENT_NOT_READY, format!("the agent in {id} is not ready for input")));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prompt(
        &self,
        target: &str,
        text: &str,
        wait: bool,
        until: Vec<String>,
        timeout_ms: Option<u64>,
        ready_timeout_ms: Option<u64>,
        confirm: bool,
    ) -> Result<serde_json::Value, AutomationError> {
        if !until.is_empty() && !wait {
            return Err(err(codes::USAGE, "--until requires --wait"));
        }
        let started = Instant::now();
        let deadline = timeout_ms.map(|ms| started + Duration::from_millis(ms));
        let id = self.lock().resolve(target)?;
        if self.lock().agents.get(&id).is_some_and(|a| a.status() == "blocked") {
            return Err(err(codes::AGENT_BLOCKED, format!("the agent in {id} shows a dialog; answer it with agent send-keys")));
        }
        self.wait_ready(&id, Duration::from_millis(ready_timeout_ms.unwrap_or(READY_TIMEOUT_MS)))?;
        let was_working = {
            let mut state = self.lock();
            let Some(agent) = state.agents.get_mut(&id) else {
                return Err(err(codes::AGENT_NOT_RUNNING, format!("the agent in {id} left")));
            };
            let was_working = agent.status() == "working";
            // A new turn: the old report goes, errors count anew.
            agent.report = None;
            agent.error_retries = 0;
            agent.awaiting_prompt = false;
            agent.done = false;
            agent.prompts.push(text.to_string());
            if agent.prompts.len() > 32 {
                agent.prompts.remove(0);
            }
            was_working
        };
        self.submit(&id, text)?;
        if confirm {
            self.confirm(&id, text)?;
        }
        if !wait {
            return Ok(serde_json::json!({ "agent": self.lock().view(&id) }));
        }
        if !was_working {
            // Activity must show, or unrelated settled states would end the
            // wait at once.
            let activity_deadline = Instant::now() + Duration::from_millis(PROMPT_ACTIVITY_MS);
            let mut guard = self.lock();
            loop {
                let status = guard.agents.get(&id).map(|a| a.status().to_string());
                match status.as_deref() {
                    None => return Err(err(codes::AGENT_NOT_RUNNING, format!("the agent in {id} left"))),
                    Some("working" | "blocked") => break,
                    _ => {}
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err(err(codes::TIMEOUT, "the wait timed out"));
                }
                let (g, alive) = self.wait_change(guard, Some(activity_deadline));
                guard = g;
                if !alive {
                    return Err(err(codes::AGENT_PROMPT_STALLED, format!("the agent in {id} showed no activity after the prompt")));
                }
            }
        }
        let rest = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        self.wait_status(&id, &until, rest).map(|view| serde_json::json!({ "agent": view }))
    }

    /// `--confirm`: the agent reacts (works or blocks) or shows the prompt
    /// in its transcript within ten seconds.
    fn confirm(&self, id: &str, text: &str) -> Result<(), AutomationError> {
        let probe: String = text.lines().find(|l| !l.trim().is_empty()).unwrap_or(text).trim().chars().take(40).collect();
        let deadline = Instant::now() + Duration::from_millis(CONFIRM_MS);
        while Instant::now() < deadline {
            let reacted = self
                .lock()
                .agents
                .get(id)
                .is_some_and(|a| matches!(a.status(), "working" | "blocked"));
            let shown = self
                .context
                .recent_lines(id, RECENT_ROWS)
                .is_some_and(|rows| unwrap_rows(&rows).iter().any(|l| !probe.is_empty() && l.contains(&probe)));
            if reacted || shown {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err(err(codes::AGENT_PROMPT_UNCONFIRMED, format!("the agent in {id} did not take the prompt")))
    }

    /// Wait until the agent's status is one of `until` (default: settled).
    fn wait_status(&self, target: &str, until: &[String], timeout: Option<Duration>) -> Result<AgentView, AutomationError> {
        for status in until {
            if !STATUSES.contains(&status.as_str()) {
                return Err(err(codes::USAGE, format!("unknown status {status:?}")));
            }
        }
        let wanted: Vec<&str> = if until.is_empty() { SETTLED.to_vec() } else { until.iter().map(String::as_str).collect() };
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut guard = self.lock();
        let id = guard.resolve(target)?;
        loop {
            let Some(agent) = guard.agents.get(&id) else {
                return Err(err(codes::AGENT_NOT_RUNNING, format!("the agent in {id} left")));
            };
            if wanted.contains(&agent.status()) {
                return guard.view(&id).ok_or_else(|| err(codes::AGENT_NOT_RUNNING, "the agent left"));
            }
            let (g, alive) = self.wait_change(guard, deadline);
            guard = g;
            if !alive {
                return Err(err(codes::TIMEOUT, "the wait timed out"));
            }
        }
    }

    /// `wait <targets…> --for EVENT…`: the first match on any target.
    fn wait_events(
        &self,
        targets: &[String],
        events: &[String],
        timeout_ms: Option<u64>,
        after_seq: Option<u64>,
        lines: Option<usize>,
    ) -> Result<serde_json::Value, AutomationError> {
        for event in events {
            if !WAIT_EVENTS.contains(&event.as_str()) {
                return Err(err(codes::USAGE, format!("unknown event {event:?}")));
            }
        }
        if targets.is_empty() {
            return Err(err(codes::USAGE, "name at least one agent"));
        }
        let any = events.iter().any(|e| e == "any");
        let wants = |e: &str| any || events.iter().any(|w| w == e);
        let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
        let after = after_seq.unwrap_or(0);
        let mut guard = self.lock();
        let ids: Vec<String> = targets.iter().map(|t| guard.resolve(t)).collect::<Result<_, _>>()?;
        let found = loop {
            let mut found: Option<(&'static str, String)> = None;
            for id in &ids {
                let Some(agent) = guard.agents.get(id) else {
                    if wants("exited") {
                        found = Some(("exited", id.clone()));
                        break;
                    }
                    continue;
                };
                let event = if agent.report.as_ref().is_some_and(|r| r.seq > after) && wants("report") {
                    Some("report")
                } else if agent.activity.starts_with("error_") && wants("error") {
                    Some("error")
                } else if agent.status() == "blocked" && wants("blocked") {
                    Some("blocked")
                } else if agent.activity == "idle" && wants("idle") {
                    Some("idle")
                } else {
                    None
                };
                if let Some(event) = event {
                    found = Some((event, id.clone()));
                    break;
                }
            }
            if let Some(found) = found {
                break found;
            }
            let (g, alive) = self.wait_change(guard, deadline);
            guard = g;
            if !alive {
                return Err(err(codes::TIMEOUT, "the wait timed out"));
            }
        };
        let (event, id) = found;
        let view = guard.view(&id);
        let report = view.as_ref().and_then(|v| v.report.clone());
        drop(guard);
        let wanted_lines = lines.unwrap_or(WAIT_OUTPUT_LINES);
        let output = if wanted_lines == 0 {
            String::new()
        } else {
            self.context
                .recent_lines(&id, wanted_lines)
                .map(|rows| unwrap_rows(&rows).join("\n"))
                .unwrap_or_default()
        };
        Ok(serde_json::json!({ "event": event, "pane_id": id, "agent": view, "report": report, "output": output }))
    }

    #[allow(clippy::too_many_arguments)]
    fn start_agent(
        &self,
        name: String,
        kind: String,
        pane: String,
        timeout_ms: Option<u64>,
        trust_folder: bool,
        auto_continue: Option<u32>,
        auto_continue_delay_ms: Option<u64>,
        args: Vec<String>,
    ) -> Result<serde_json::Value, AutomationError> {
        if !valid_agent_name(&name) {
            return Err(err(codes::INVALID_NAME, format!("{name:?} must match [a-z][a-z0-9_-]{{0,31}}")));
        }
        if !notmux_terminal::agent_detect::known_kinds().contains(&kind.as_str()) {
            return Err(err(
                codes::USAGE,
                format!("unknown kind {kind:?}; NotMux recognizes {}", notmux_terminal::agent_detect::known_kinds().join(", ")),
            ));
        }
        let timeout = timeout_ms.unwrap_or(START_TIMEOUT_MS);
        if timeout <= START_TIMEOUT_MIN_MS || timeout > START_TIMEOUT_MAX_MS {
            return Err(err(codes::USAGE, "--timeout must be greater than 3000 and at most 300000"));
        }
        let info = self
            .context
            .list()
            .into_iter()
            .find(|t| t.terminal_id == pane && !t.exited)
            .ok_or_else(|| err(codes::PANE_NOT_FOUND, format!("pane {pane} not found")))?;
        if info.agent_kind.is_some() || info.managed || !at_idle_shell(&info) {
            return Err(err(codes::PANE_BUSY, format!("pane {pane} is not at an idle shell prompt")));
        }
        let cwd = info.cwd.clone().unwrap_or_else(|| ".".into());
        let mut trust_writes = Vec::new();
        if trust_folder {
            let path = std::path::Path::new(&cwd);
            let writes = match kind.as_str() {
                "claude" => notmux_hooks::agent_hooks::trust::trust_claude_project(path),
                "codex" => notmux_hooks::agent_hooks::trust::trust_codex_project(path),
                _ => Ok(Vec::new()),
            }
            .map_err(|e| err(codes::TRUST_FAILED, e))?;
            trust_writes = writes
                .into_iter()
                .map(|w| serde_json::json!({ "path": w.path.to_string_lossy(), "key": w.key, "value": w.value }))
                .collect();
        }
        {
            let mut state = self.lock();
            if state.name_taken(&name, None) {
                return Err(err(codes::AGENT_NAME_TAKEN, format!("another live agent is named {name}")));
            }
            state.pending.insert(
                pane.clone(),
                Pending {
                    name: name.clone(),
                    kind: kind.clone(),
                    launch_args: args.clone(),
                    auto_continue: auto_continue.map(|max| AutoContinue {
                        max,
                        used: 0,
                        delay_ms: auto_continue_delay_ms.unwrap_or(AUTO_CONTINUE_DELAY_MS),
                    }),
                },
            );
        }
        let argv: Vec<String> = std::iter::once(kind.clone()).chain(args.iter().cloned()).collect();
        let typed = interactive_launch_command(&argv, &[], &cwd)
            .ok_or_else(|| err(codes::UNSUPPORTED, "the launch cannot be typed into a shell"))
            .and_then(|command| {
                self.context
                    .send_input(&pane, format!("{command}\r").as_bytes())
                    .map_err(|e| err(codes::PANE_NOT_FOUND, format!("{e:#}")))
            });
        if let Err(e) = typed {
            self.lock().pending.remove(&pane);
            return Err(e);
        }
        // Ready = the expected agent detected in this pane and idle.
        let deadline = Instant::now() + Duration::from_millis(timeout);
        let mut guard = self.lock();
        loop {
            if let Some(agent) = guard.agents.get(&pane)
                && agent.kind == kind
            {
                if agent.status() == "blocked" {
                    let dialog = agent.activity_detail.clone().unwrap_or_default();
                    return Err(err(codes::AGENT_NOT_READY, format!("{name} shows a startup dialog: {dialog}")));
                }
                if matches!(agent.status(), "idle" | "done") {
                    return Ok(serde_json::json!({ "agent": guard.view(&pane), "trust_writes": trust_writes }));
                }
            }
            let (g, alive) = self.wait_change(guard, Some(deadline));
            guard = g;
            if !alive {
                guard.pending.remove(&pane);
                return Err(err(codes::AGENT_NOT_READY, format!("{name} was not ready within {timeout} ms")));
            }
        }
    }
}

/// Activity (notherdr's refinement of the status) and its detail.
fn compute_activity(agent: &Agent, lines: &[String]) -> (String, Option<String>) {
    if let Some(report) = &agent.report {
        return (format!("reported_{}", report.state), None);
    }
    let bottom = || {
        let non_empty: Vec<&str> = lines.iter().map(String::as_str).filter(|l| !l.trim().is_empty()).collect();
        non_empty[non_empty.len().saturating_sub(12)..].join("\n")
    };
    match agent.detected.as_str() {
        "blocked" => ("blocked_dialog".into(), Some(bottom())),
        status => {
            if let Some(error) = annotated(&agent.kind, lines).filter(|a| a.starts_with("error_")) {
                return (error.into(), None);
            }
            match status {
                "working" => ("working".into(), None),
                "idle" => {
                    if annotated(&agent.kind, lines) == Some("waiting_background") {
                        ("waiting_background".into(), None)
                    } else if agent.awaiting_prompt {
                        ("ready".into(), None)
                    } else {
                        ("idle".into(), None)
                    }
                }
                _ if agent.activity == "starting" => ("starting".into(), None),
                _ => ("unknown".into(), None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn annotation_rules_refine_activity() {
        let claude = lines("● done\n────────────────────────\n> \n────────────────────────\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage");
        assert_eq!(annotated("claude", &claude), Some("waiting_background"));
        // The turn summary above the box is not evidence.
        let summary = lines("· 1 shell still running\n────────────────────────\n> \n────────────────────────\n  ⏵⏵ auto mode on");
        assert_eq!(annotated("claude", &summary), None);
        let codex = lines("• Reconnecting... waiting for network (17s • esc to interrupt)\n  └ Connection failed\n› Ask Codex");
        assert_eq!(annotated("codex", &codex), Some("error_disconnected"));
        let capacity = lines("■ Selected model is at capacity. Please try a different model.\n› Ask Codex");
        assert_eq!(annotated("codex", &capacity), Some("error_capacity"));
    }

    #[test]
    fn keys_encode_like_a_terminal() {
        assert_eq!(key_bytes("enter").as_deref(), Some(&b"\r"[..]));
        assert_eq!(key_bytes("escape").as_deref(), Some(&b"\x1b"[..]));
        assert_eq!(key_bytes("ctrl+c").as_deref(), Some(&[3u8][..]));
        assert_eq!(key_bytes("up").as_deref(), Some(&b"\x1b[A"[..]));
        assert_eq!(key_bytes("y").as_deref(), Some(&b"y"[..]));
        assert!(key_bytes("hyper+x").is_none());
    }

    #[test]
    fn agent_output_drops_prompt_echoes_and_the_input_box() {
        let transcript = lines(
            "> print MARKER-42 when done\nworking on it\nMARKER-42\n────────────────────────\n> \n────────────────────────\n  ? for shortcuts",
        );
        let out = agent_output(transcript, &["print MARKER-42 when done".to_string()]);
        assert_eq!(out, vec!["working on it", "MARKER-42"]);
    }

    #[test]
    fn soft_wrapped_rows_are_joined() {
        let rows = vec![("abc".to_string(), true), ("def".to_string(), false), ("next".to_string(), false)];
        assert_eq!(unwrap_rows(&rows), vec!["abcdef", "next"]);
    }

    #[test]
    fn done_lasts_until_seen_and_reports_win() {
        let mut agent = Agent {
            kind: "claude".into(),
            detected: "idle".into(),
            done: true,
            ..Agent::default()
        };
        assert_eq!(agent.status(), "done");
        agent.done = false;
        assert_eq!(agent.status(), "idle");
        agent.report = Some(AgentReport {
            seq: 1,
            state: "done".into(),
            summary: None,
            artifacts: vec![],
            at_ms: 0,
        });
        assert_eq!(compute_activity(&agent, &[]).0, "reported_done");
    }
}
