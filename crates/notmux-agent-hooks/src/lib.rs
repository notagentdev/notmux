//! Agent notification hook installation (Claude Code, Codex, shell).
//!
//! Installs/uninstalls hooks into agent config files so that agents
//! call `notmux notify` when they finish a turn or need input.

mod config;
#[cfg(test)]
mod integration_tests;
#[cfg(test)]
mod notagent_install_tests;
#[cfg(test)]
mod tests;
pub mod trust;

use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn home_dir() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

thread_local! {
    /// Set while [`integrations`] tries an installer: its writes are noted
    /// (whether the file it would replace held our hooks), not made.
    static TRIAL: std::cell::RefCell<Option<Vec<bool>>> = const { std::cell::RefCell::new(None) };
}

fn in_trial() -> bool {
    TRIAL.with(|trial| trial.borrow().is_some())
}

/// A write a trial would make: `old` is the file's present content.
fn note_write(old: Option<&[u8]>) {
    let ours = old.is_some_and(|old| old.windows(b"notmux".len()).any(|w| w == b"notmux"));
    TRIAL.with(|trial| {
        if let Some(writes) = trial.borrow_mut().as_mut() {
            writes.push(ours);
        }
    });
}

/// `std::fs::write`, noted instead during a trial (only when it changes
/// the file).
fn write_file(path: &std::path::Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    if !in_trial() {
        return std::fs::write(path, contents);
    }
    let old = std::fs::read(path).ok();
    if old.as_deref() != Some(contents.as_ref()) {
        note_write(old.as_deref());
    }
    Ok(())
}

/// `std::fs::create_dir_all`, skipped during a trial.
fn create_dir_all(path: &std::path::Path) -> std::io::Result<()> {
    if in_trial() { Ok(()) } else { std::fs::create_dir_all(path) }
}

/// How far an agent's hooks are in place (herdr's integration states).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegrationState {
    /// Installed as this notmux would install them.
    Current,
    /// Ours, from another notmux (other bodies or binary path).
    Outdated,
    NotInstalled,
}

/// An agent notmux can install hooks for (herdr's `NamedIntegrationInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Integration {
    pub label: &'static str,
    /// The agent is set up here (its config directory exists): its
    /// installer only runs then.
    pub available: bool,
    pub state: IntegrationState,
}

impl Integration {
    /// herdr's `integration_needs_install`.
    pub fn needs_install(&self) -> bool {
        self.state == IntegrationState::Outdated
            || self.available && self.state == IntegrationState::NotInstalled
    }
}

struct Target {
    label: &'static str,
    set_up: fn() -> bool,
    install: fn() -> Result<(), String>,
}

fn dir_exists(dir: Option<PathBuf>) -> bool {
    dir.is_some_and(|dir| dir.exists())
}

/// The agents, in the app's install order (herdr's labels).
const TARGETS: [Target; 9] = [
    Target {
        label: "claude",
        set_up: || dir_exists(claude_settings_path().ok().and_then(|p| p.parent().map(PathBuf::from))),
        install: install_claude,
    },
    Target { label: "codex", set_up: || dir_exists(codex_config_dir().ok()), install: install_codex },
    Target {
        label: "notagent",
        set_up: || NOTAGENT.agent_dir().is_some_and(|d| d.exists() || d.parent().is_some_and(|p| p.exists())),
        install: install_notagent,
    },
    Target {
        label: "notagent-lite",
        set_up: || NOTAGENT_LITE.agent_dir().is_some_and(|d| d.exists() || d.parent().is_some_and(|p| p.exists())),
        install: install_notagent_lite,
    },
    Target { label: "opencode", set_up: || dir_exists(opencode_config_dir()), install: install_opencode },
    Target { label: "pi", set_up: || dir_exists(pi_agent_dir()), install: install_pi },
    Target {
        label: "antigravity",
        set_up: || dir_exists(home_dir().map(|h| h.join(".gemini"))),
        install: install_antigravity,
    },
    Target { label: "cursor", set_up: || dir_exists(home_dir().map(|h| h.join(".cursor"))), install: install_cursor },
    Target { label: "kimi", set_up: || dir_exists(kimi_config_dir()), install: install_kimi },
];

/// The state of a trial: no write is current, a write over our hooks is
/// outdated, any other write (or a failure) is not installed.
fn trial_state(result: Result<(), String>, writes: &[bool]) -> IntegrationState {
    match result {
        Ok(()) if writes.is_empty() => IntegrationState::Current,
        Ok(()) if writes.iter().any(|ours| *ours) => IntegrationState::Outdated,
        _ => IntegrationState::NotInstalled,
    }
}

/// Run `install` as a trial that writes nothing.
fn trial(install: impl FnOnce() -> Result<(), String>) -> IntegrationState {
    TRIAL.with(|trial| *trial.borrow_mut() = Some(Vec::new()));
    let result = install();
    let writes = TRIAL.with(|trial| trial.borrow_mut().take()).unwrap_or_default();
    trial_state(result, &writes)
}

/// Every agent and how far its hooks are in place: its installer runs as a
/// trial that writes nothing.
pub fn integrations() -> Vec<Integration> {
    TARGETS
        .iter()
        .map(|target| {
            let available = (target.set_up)();
            let state = if available {
                trial(target.install)
            } else {
                IntegrationState::NotInstalled
            };
            Integration { label: target.label, available, state }
        })
        .collect()
}

/// Install the hooks of the agent `label` (one of [`integrations`]).
pub fn install_integration(label: &str) -> Result<(), String> {
    match TARGETS.iter().find(|target| target.label == label) {
        Some(target) => (target.install)(),
        None => Err(format!("no integration {label}")),
    }
}

/// Resolve the notmux CLI binary path: the `notmux` beside the running
/// executable, so the installed app and dev builds both work.
/// Symlinks resolved (macOS's `current_exe` keeps a link such as
/// `~/.local/bin/notmux`): the app and a CLI started through the link write
/// the same path, and neither sees the other's hooks as outdated.
fn notmux_binary() -> String {
    let binary = notmux_core::process::notmux_binary();
    std::fs::canonicalize(&binary).unwrap_or(binary).to_string_lossy().to_string()
}

const MARKER_BEGIN: &str = "# >>> notmux hooks >>>";
const MARKER_END: &str = "# <<< notmux hooks <<<";
/// Timeout (ms) baked into every codex hook — must match the value used when
/// computing the trust hash, or codex will treat the hook as untrusted.
const CODEX_HOOK_TIMEOUT_MS: u64 = 10_000;

/// Compute codex's per-hook trust hash for a `command`-type handler with no
/// matcher. Verified byte-for-byte against codex 0.142.5: `sha256:` + sha256 of
/// the canonical JSON
/// `{"event_name":<label>,"hooks":[{"async":false,"command":<cmd>,"timeout":<ms>,"type":"command"}]}`
/// (keys in exactly this order, forward slashes unescaped). `serde_json` matches
/// codex's serialization for ASCII commands, which ours always are.
fn codex_hook_trust_hash(event_label: &str, command: &str, timeout_ms: u64) -> String {
    let cmd = serde_json::to_string(command).unwrap_or_else(|_| "\"\"".to_string());
    let label = serde_json::to_string(event_label).unwrap_or_else(|_| "\"\"".to_string());
    let identity = format!(
        "{{\"event_name\":{label},\"hooks\":[{{\"async\":false,\"command\":{cmd},\"timeout\":{timeout_ms},\"type\":\"command\"}}]}}"
    );
    let digest = Sha256::digest(identity.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

fn claude_settings_path() -> Result<PathBuf, String> {
    let home = home_dir().ok_or("HOME not set")?;
    let directory = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    Ok(directory.join("settings.json"))
}

/// Install our Claude hooks without replacing user hooks or settings.
pub fn install_claude() -> Result<(), String> {
    let path = claude_settings_path()?;
    config::edit_claude(&path, claude_hooks(&notmux_binary()), true)?;
    log::info!("Installed Claude Code hooks -> {}", path.display());
    Ok(())
}

fn claude_hooks(exe: &str) -> serde_json::Value {
    let mut settings = serde_json::json!({});
    // Static, guarded bodies. Guard on NOTMUX_SURFACE_ID so `claude` run outside
    // notmux never broadcasts to every pane. Use a fixed short "Turn complete"
    // rather than the assistant's full message — the message could be long and,
    // when it contained quotes/newlines, broke the `--body "$(…)"` interpolation
    // and produced an empty label.
    // All hook bodies stay silent (`>/dev/null 2>&1`) and exit 0 (`|| true`):
    // Claude Code surfaces any hook stdout/stderr and non-zero exit in the
    // conversation (e.g. `notmux notify` token errors under "Ran 2 stop
    // hooks"), and silence + success is the supported way to keep hooks
    // invisible there.
    // Stop also confirms the session: the first completed turn is what makes
    // a recorded session restorable (`agent-session confirm` promotes the
    // pending SessionStart record). `confirm` reads the payload from stdin,
    // so it runs first in the group.
    let stop_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && {{ \"{exe}\" agent-session confirm --kind claude --pid \"$PPID\"; \"{exe}\" notify --title \"Claude Code\" --body \"Turn complete\"; }} >/dev/null 2>&1 || true"
    );
    // Submitting a prompt marks the agent as working (drives the sidebar spinner)
    // and clears any stale turn-complete notification.
    let working_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-status working >/dev/null 2>&1 || true"
    );
    // Session restore: SessionStart persists {session_id, transcript_path, cwd}
    // from the hook's stdin payload keyed by this pane's surface id; `$PPID` is
    // the claude process (hook shells are its direct children) and serves as
    // liveness evidence on restore. SessionEnd marks a normal exit so the
    // session is not auto-resumed after a relaunch.
    let session_start_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-session record --kind claude --pid \"$PPID\" >/dev/null 2>&1 || true"
    );
    let session_end_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-session end --kind claude >/dev/null 2>&1 || true"
    );

    let hooks = settings
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}));
    let hooks_obj = hooks.as_object_mut().unwrap();

    hooks_obj.insert(
        "Stop".to_string(),
        serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": stop_cmd }] }]),
    );
    hooks_obj.insert(
        "UserPromptSubmit".to_string(),
        serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": working_cmd }] }]),
    );
    hooks_obj.insert(
        "SessionStart".to_string(),
        serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": session_start_cmd }] }]),
    );
    hooks_obj.insert(
        "SessionEnd".to_string(),
        serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": session_end_cmd }] }]),
    );
    // Claude's `Notification` event fires for both permission requests and the
    // ~60s idle ping. Read the stdin payload once, then branch on the
    // `notification_type` field (with a message-text fallback for older
    // versions): approvals ring the bell, the idle ping only stops the working
    // spinner and stays silent. The idle ping is what recovers a turn the user
    // interrupted with Esc — Claude fires no `Stop` hook for those, so the
    // spinner would otherwise rotate until the next prompt.
    let notification_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && {{ nm_payload=$(cat); if printf '%s' \"$nm_payload\" | grep -qE '\"notification_type\"[[:space:]]*:[[:space:]]*\"permission_prompt\"|needs your permission'; then \"{exe}\" notify --title \"Claude Code\" --body \"Approval needed\" --state blocked; elif printf '%s' \"$nm_payload\" | grep -qE '\"notification_type\"[[:space:]]*:[[:space:]]*\"idle_prompt\"'; then \"{exe}\" agent-status idle; fi; }} >/dev/null 2>&1 || true"
    );
    hooks_obj.insert(
        "Notification".to_string(),
        serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": notification_cmd }] }]),
    );
    // Recovery from a stale "Approval needed" badge any tool starting means the user already approved
    // / answered and Claude is working again, so restore the spinner and clear
    // the badge. The two blocking needs-input tools are excluded — they are
    // about to prompt the user, and the Notification hook sets their badge.
    let pre_tool_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && ! grep -qE '\"tool_name\"[[:space:]]*:[[:space:]]*\"(AskUserQuestion|ExitPlanMode)\"' && \"{exe}\" agent-status working >/dev/null 2>&1 || true"
    );
    hooks_obj.insert(
        "PreToolUse".to_string(),
        serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": pre_tool_cmd }] }]),
    );
    // Answering an AskUserQuestion (or approving an ExitPlanMode plan)
    // completes that tool, so its PostToolUse fires right at the user's
    // answer — the earliest point to drop the "Approval needed" badge, even
    // when Claude's next step is plain text with no further tool call.
    let post_tool_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-status working >/dev/null 2>&1 || true"
    );
    hooks_obj.insert(
        "PostToolUse".to_string(),
        serde_json::json!([{ "matcher": "AskUserQuestion|ExitPlanMode", "hooks": [{ "type": "command", "command": post_tool_cmd }] }]),
    );

    settings
}

/// Remove only our Claude hooks, including entries from a previous binary path.
pub fn uninstall_claude() -> Result<(), String> {
    let path = claude_settings_path()?;
    if !path.exists() { return Ok(()); }
    config::edit_claude(&path, claude_hooks(&notmux_binary()), false)?;
    log::info!("Removed Claude Code hooks <- {}", path.display());
    Ok(())
}

/// Install persistent, *trusted* codex hooks so they run WITHOUT the
/// `--dangerously-bypass-hook-trust` warning.
///
/// Merges into `~/.codex/hooks.json` and, in `config.toml`, defaults
/// `features.hooks` to true only when unset, then adds the matching
/// `[hooks.state."…"]` trust hashes codex expects. Each hook command no-ops
/// unless `NOTMUX_SURFACE_ID` is set, so plain codex outside notmux stays quiet.
///
/// Only runs when codex is already set up (`~/.codex` exists) — we never create
/// codex config for users who don't use it.
pub fn install_codex() -> Result<(), String> {
    let directory = codex_config_dir()?;
    if !directory.exists() { return Ok(()); }
    config::edit_codex(&directory, codex_hooks(&notmux_binary()), true)?;
    log::info!("Installed Codex hooks -> {}", directory.display());
    Ok(())
}

fn codex_config_dir() -> Result<PathBuf, String> {
    let home = home_dir().ok_or("HOME not set")?;
    Ok(std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex")))
}

fn codex_hooks(exe: &str) -> serde_json::Value {
    // ASCII-only, guarded, fire-and-forget (codex blocks on hooks). The exact
    // bytes here feed the trust hash below, so keep them in sync.
    // Stop also confirms the session (turn evidence → restorable). Codex may
    // close the stdin pipe before a backgrounded child reads it, so the
    // payload is captured synchronously and handed to the backgrounded
    // confirm — same pattern as session_start below.
    let stop_cmd = format!(
        "payload=$(cat); [ -n \"$NOTMUX_SURFACE_ID\" ] && ( printf %s \"$payload\" | nohup \"{exe}\" agent-session confirm --kind codex --pid \"$PPID\" >/dev/null 2>&1 & nohup \"{exe}\" notify --title Codex --body \"Turn complete\" >/dev/null 2>&1 & ) 2>/dev/null; echo {{}}"
    );
    let working_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && ( nohup \"{exe}\" agent-status working >/dev/null 2>&1 & ) 2>/dev/null; echo {{}}"
    );
    // Fires right before codex shows an interactive approval prompt. The
    // trailing `echo {}` returns "no decision" so the prompt still appears.
    let approval_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && ( nohup \"{exe}\" notify --title Codex --body \"Approval needed\" --state blocked >/dev/null 2>&1 & ) 2>/dev/null; echo {{}}"
    );
    // Session restore: capture the stdin payload synchronously (codex may
    // close the pipe before a backgrounded child reads it), then hand it to
    // the slow binary in the background so codex is never blocked on us.
    let session_start_cmd = format!(
        "payload=$(cat); [ -n \"$NOTMUX_SURFACE_ID\" ] && ( printf %s \"$payload\" | nohup \"{exe}\" agent-session record --kind codex --pid \"$PPID\" >/dev/null 2>&1 & ) 2>/dev/null; echo {{}}"
    );

    let doc = serde_json::json!({
        "hooks": {
            "Stop": [{ "hooks": [{ "type": "command", "command": stop_cmd, "timeout": CODEX_HOOK_TIMEOUT_MS }] }],
            "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": working_cmd, "timeout": CODEX_HOOK_TIMEOUT_MS }] }],
            "PermissionRequest": [{ "hooks": [{ "type": "command", "command": approval_cmd, "timeout": CODEX_HOOK_TIMEOUT_MS }] }],
            "SessionStart": [{ "hooks": [{ "type": "command", "command": session_start_cmd, "timeout": CODEX_HOOK_TIMEOUT_MS }] }],
        }
    });
    doc
}

/// Remove our Codex entries and their trust records, never the shared file.
pub fn uninstall_codex() -> Result<(), String> {
    let directory = codex_config_dir()?;
    if !directory.join("hooks.json").exists() { return Ok(()); }
    config::edit_codex(&directory, codex_hooks(&notmux_binary()), false)?;
    log::info!("Removed Codex hooks <- {}", directory.display());
    Ok(())
}

/// Install shell integration: `notmux-notify` helper function.
pub fn install_shell() -> Result<(), String> {
    let home = home_dir().ok_or("HOME not set")?;
    let exe = notmux_binary();
    let block = format!(
        "{MARKER_BEGIN}\n\
         # Send a notification to notmux (e.g. after a long build)\n\
         # Usage: notmux-notify \"Build complete\" or: make build && notmux-notify \"Done\"\n\
         notmux-notify() {{ {exe} notify --title \"Shell\" --body \"$1\" 2>/dev/null; }}\n\
         {MARKER_END}\n"
    );
    for rc in [".zshrc", ".bashrc"] {
        let rc_path = home.join(rc);
        let existing = std::fs::read_to_string(&rc_path).unwrap_or_default();
        let new_content = if existing.contains(MARKER_BEGIN) {
            let start = existing.find(MARKER_BEGIN).unwrap();
            let end = existing.find(MARKER_END).unwrap() + MARKER_END.len();
            format!("{}{}{}", &existing[..start], block.trim_end(), &existing[end..])
        } else {
            let mut c = existing;
            if !c.ends_with('\n') && !c.is_empty() {
                c.push('\n');
            }
            c.push_str(&block);
            c
        };
        std::fs::write(&rc_path, new_content)
            .map_err(|e| format!("Failed to write {}: {e}", rc_path.display()))?;
        log::info!("Installed shell integration -> {}", rc_path.display());
    }
    Ok(())
}

/// Remove shell integration.
pub fn uninstall_shell() -> Result<(), String> {
    let home = home_dir().ok_or("HOME not set")?;
    for rc in [".zshrc", ".bashrc"] {
        let rc_path = home.join(rc);
        let existing = match std::fs::read_to_string(&rc_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if let (Some(start), Some(end_idx)) =
            (existing.find(MARKER_BEGIN), existing.find(MARKER_END))
        {
            let mut end = end_idx + MARKER_END.len();
            if end < existing.len() && existing.as_bytes()[end] == b'\n' {
                end += 1;
            }
            let new_content = format!("{}{}", &existing[..start], &existing[end..]);
            let _ = std::fs::write(&rc_path, new_content);
            log::info!("Removed shell integration <- {}", rc_path.display());
        }
    }
    Ok(())
}

/// notagent and notagent-lite share the `hooks.json` contract; they differ in
/// where it lives and in the events they raise (as in notherdr's
/// `integration/notagent.rs`).
pub struct NotagentFlavor {
    /// Agent kind and notification title.
    pub label: &'static str,
    /// Environment variable that overrides the agent dir.
    dir_env: &'static str,
    /// Directory under `$HOME` that holds `agent/`.
    home_dir: &'static str,
    /// Whether the agent raises `PermissionRequest`/`PermissionResult`.
    permission_events: bool,
}

/// notagent (v2): `crates/notagent/src/config.rs::get_agent_dir`.
pub const NOTAGENT: NotagentFlavor = NotagentFlavor {
    label: "notagent",
    dir_env: "NOTAGENT_CODING_AGENT_DIR",
    home_dir: ".notagent",
    permission_events: true,
};

/// notagent-lite: `src/config/paths.ts::getAgentDir`; its hook events
/// (`src/hooks/load.ts`) have no permission pair.
pub const NOTAGENT_LITE: NotagentFlavor = NotagentFlavor {
    label: "notagent-lite",
    dir_env: "NOTAGENT_LITE_AGENT_DIR",
    home_dir: ".notagent-lite",
    permission_events: false,
};

impl NotagentFlavor {
    /// Where the agent reads its user-level `hooks.json` from: the override
    /// (tilde-expanded) or `~/<home_dir>/agent`.
    pub fn agent_dir(&self) -> Option<PathBuf> {
        if let Ok(dir) = std::env::var(self.dir_env)
            && !dir.is_empty()
        {
            if let Some(rest) = dir.strip_prefix("~/") {
                return home_dir().map(|h| h.join(rest));
            }
            return Some(PathBuf::from(dir));
        }
        home_dir().map(|h| h.join(self.home_dir).join("agent"))
    }
}

/// Resolve the notagent agent dir: `$NOTAGENT_CODING_AGENT_DIR`
/// (tilde-expanded) or `~/.notagent/agent`.
pub fn notagent_agent_dir() -> Option<PathBuf> {
    NOTAGENT.agent_dir()
}

/// Whether a `hooks.json` command is one notmux wrote. Every notmux hook
/// gates on `$NOTMUX_SURFACE_ID`, whatever binary path it was installed with,
/// so a build from another target dir still replaces its predecessor.
fn is_notmux_hook_command(command: &str) -> bool {
    command.contains("$NOTMUX_SURFACE_ID") || command.contains("$NOTMUX_RUN_ID")
}

/// A notagent `hooks.json`, split into what we rewrite and what we keep.
/// notagent accepts a flat array of entries or an object with a `hooks`
/// array (`core/hooks.rs::load_file`); the object form is preserved on write
/// so the user's other keys survive. The v1 per-event object layout is
/// rejected by notagent wholesale, so it is dropped rather than carried
/// forward as a parse error — it was written by notmux in the first place.
struct NotagentHooksDoc {
    entries: Vec<serde_json::Value>,
    /// The surrounding object (minus `hooks`) when the file used object form.
    object: Option<serde_json::Map<String, serde_json::Value>>,
    /// The file held the v1 layout and must be rewritten even if nothing else
    /// changed.
    legacy: bool,
}

fn parse_notagent_hooks(doc: Option<serde_json::Value>) -> NotagentHooksDoc {
    let (entries, object, legacy) = match doc {
        Some(serde_json::Value::Array(entries)) => (entries, None, false),
        Some(serde_json::Value::Object(mut obj)) => match obj.remove("hooks") {
            Some(serde_json::Value::Array(entries)) => (entries, Some(obj), false),
            Some(serde_json::Value::Object(_)) => {
                log::info!("notagent hooks.json uses the legacy per-event layout; rewriting");
                (Vec::new(), None, true)
            }
            _ => (Vec::new(), Some(obj), false),
        },
        _ => (Vec::new(), None, false),
    };
    NotagentHooksDoc {
        entries,
        object,
        legacy,
    }
}

fn write_notagent_hooks(hooks_path: &PathBuf, doc: NotagentHooksDoc) -> Result<(), String> {
    let value = match doc.object {
        Some(mut obj) => {
            obj.insert("hooks".to_string(), serde_json::Value::Array(doc.entries));
            serde_json::Value::Object(obj)
        }
        None => serde_json::Value::Array(doc.entries),
    };
    write_file(hooks_path, serde_json::to_string_pretty(&value).unwrap())
        .map_err(|e| format!("Failed to write {}: {e}", hooks_path.display()))
}

/// Install notagent hooks into `<agent dir>/hooks.json`. notagent's hook
/// contract (`crates/notagent/src/core/hooks.rs`): a flat array of
/// `{event, matcher?, command, timeout_ms}` entries, no global on/off switch,
/// commands run through `/bin/sh -c` with the payload on stdin; several
/// entries per event all run, so our own are replaced by marker and the
/// user's are kept. Its events follow the Kimi model — `Stop` only on
/// success, `StopFailure`/`Interrupt` otherwise, `PermissionRequest` paired
/// with `PermissionResult` — so both needs-input states clear the moment
/// they resolve. `UserPromptSubmit` and `PreToolUse` are blocking (a
/// non-zero exit refuses the prompt) and stdout is parsed for a decision, so
/// every command is fail-open and silenced. notagent has no user-question
/// tool, hence no "Input needed" hook. `SessionEnd` is deliberately absent:
/// notagent fires it with reason `quit` on SIGHUP too, so it cannot tell an
/// intentional exit from a terminal disconnect and would break auto-resume.
/// Only runs if `~/.notagent` already exists.
pub fn install_notagent() -> Result<(), String> {
    install_flavor(&NOTAGENT)
}

/// notagent-lite's hooks, the same contract as notagent's minus the
/// permission events. Only runs if `~/.notagent-lite` already exists.
pub fn install_notagent_lite() -> Result<(), String> {
    install_flavor(&NOTAGENT_LITE)
}

fn install_flavor(flavor: &NotagentFlavor) -> Result<(), String> {
    let agent_dir = flavor.agent_dir().ok_or("HOME not set")?;
    // The agent creates its agent dir lazily; its parent (`~/.notagent`,
    // `~/.notagent-lite`) is what marks an existing setup.
    let set_up = agent_dir.exists() || agent_dir.parent().is_some_and(|p| p.exists());
    if !set_up {
        log::info!(
            "{} not set up ({} missing); skipping",
            flavor.label,
            agent_dir.display()
        );
        return Ok(());
    }
    install_flavor_at(flavor, &agent_dir, &notmux_binary())
}

/// The installer body, parameterized for tests: writes `hooks.json`, the
/// orchestration skill and the two NotMux modes under `agent_dir`.
pub fn install_notagent_at(agent_dir: &std::path::Path, exe: &str) -> Result<(), String> {
    install_flavor_at(&NOTAGENT, agent_dir, exe)
}

/// [`install_notagent_at`] for notagent-lite.
pub fn install_notagent_lite_at(agent_dir: &std::path::Path, exe: &str) -> Result<(), String> {
    install_flavor_at(&NOTAGENT_LITE, agent_dir, exe)
}

fn install_flavor_at(flavor: &NotagentFlavor, agent_dir: &std::path::Path, exe: &str) -> Result<(), String> {
    create_dir_all(agent_dir)
        .map_err(|e| format!("Failed to create {}: {e}", agent_dir.display()))?;

    let label = flavor.label;
    let gated = |body: &str| format!("[ -n \"$NOTMUX_SURFACE_ID\" ] && {body} >/dev/null 2>&1 || true");
    let group = |parts: &[String]| format!("{{ {}; }}", parts.join("; "));
    let notify = |body: &str| format!("\"{exe}\" notify --title {label} --body \"{body}\"");
    // Needs-input badges also report the agent as blocked.
    let notify_blocked =
        |body: &str| format!("\"{exe}\" notify --title {label} --body \"{body}\" --state blocked");
    let status = |state: &str| format!("\"{exe}\" agent-status {state}");
    // `agent-session` reads the payload from stdin, so it runs first in a group.
    let session = |action: &str| {
        format!("\"{exe}\" agent-session {action} --kind {label} --pid \"$PPID\"")
    };

    let entries: [(&str, String); 7] = [
        // notagent currently raises SessionStart only on `/reload`
        // (`AgentSession::start` has no caller), but the payload carries the
        // session id whenever it does fire.
        ("SessionStart", gated(&session("record"))),
        // A new prompt is the reliable start signal: it records the session
        // (id in the payload), marks the agent working and clears stale badges.
        (
            "UserPromptSubmit",
            gated(&group(&[session("record"), status("working")])),
        ),
        // Turn evidence → restorable.
        (
            "Stop",
            gated(&group(&[session("confirm"), notify("Turn complete")])),
        ),
        (
            "StopFailure",
            gated(&group(&[session("confirm"), notify("Turn failed")])),
        ),
        // User pressed Esc: still a completed exchange, but no badge — just
        // stop the spinner (`Stop` does not fire on interrupts).
        (
            "Interrupt",
            gated(&group(&[session("confirm"), status("idle")])),
        ),
        // Fires only for real interactive prompts, never auto-approvals.
        ("PermissionRequest", gated(&notify_blocked("Approval needed"))),
        // Fires right after the approve/deny decision — the immediate badge
        // clear Claude has no event for.
        ("PermissionResult", gated(&status("working"))),
    ];

    let hooks_path = agent_dir.join("hooks.json");
    let existing = match std::fs::read_to_string(&hooks_path) {
        Ok(text) if text.trim().is_empty() => None,
        Ok(text) => Some(serde_json::from_str::<serde_json::Value>(&text).map_err(|e| {
            format!(
                "{} is not valid JSON ({e}); not touching it",
                hooks_path.display()
            )
        })?),
        Err(_) => None,
    };
    let mut doc = parse_notagent_hooks(existing);
    doc.entries.retain(|entry| {
        !entry
            .get("command")
            .and_then(|c| c.as_str())
            .is_some_and(is_notmux_hook_command)
    });
    for (event, command) in entries {
        // notagent-lite rejects unknown events, so it gets no permission pair.
        if !flavor.permission_events && event.starts_with("Permission") {
            continue;
        }
        doc.entries.push(serde_json::json!({
            "event": event,
            "command": command,
            "timeout_ms": 10_000,
        }));
    }
    // Orchestration inbox drain, only inside a managed run (`NOTMUX_RUN_ID`),
    // appended after the status entries so those are unchanged. stdout must
    // reach notagent here: a prompt hook's plain stdout becomes context.
    // Fail-open (`|| true`) so a blocking event never refuses the prompt.
    // No Stop entry: notagent's Stop hook is a notification and cannot
    // continue the agent; managed notagent workers wait cooperatively.
    doc.entries.push(serde_json::json!({
        "event": "UserPromptSubmit",
        "command": format!(
            "[ -n \"$NOTMUX_RUN_ID\" ] && \"{exe}\" agent hook --event prompt 2>/dev/null || true"
        ),
        "timeout_ms": 15_000,
    }));
    write_notagent_hooks(&hooks_path, doc)?;
    log::info!("Installed {label} hooks -> {}", hooks_path.display());
    Ok(())
}

/// Remove the notagent hooks written by [`install_notagent`].
pub fn uninstall_notagent() -> Result<(), String> {
    uninstall_flavor(&NOTAGENT)
}

/// Remove the notagent-lite hooks written by [`install_notagent_lite`].
pub fn uninstall_notagent_lite() -> Result<(), String> {
    uninstall_flavor(&NOTAGENT_LITE)
}

fn uninstall_flavor(flavor: &NotagentFlavor) -> Result<(), String> {
    let agent_dir = flavor.agent_dir().ok_or("HOME not set")?;
    let hooks_path = agent_dir.join("hooks.json");
    if let Ok(content) = std::fs::read_to_string(&hooks_path)
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&content)
    {
        let mut doc = parse_notagent_hooks(Some(parsed));
        let before = doc.entries.len();
        doc.entries.retain(|entry| {
            !entry
                .get("command")
                .and_then(|c| c.as_str())
                .is_some_and(is_notmux_hook_command)
        });
        if doc.legacy || doc.entries.len() != before {
            write_notagent_hooks(&hooks_path, doc)?;
        }
    }
    log::info!("Removed {} hooks <- {}", flavor.label, agent_dir.display());
    Ok(())
}

/// Markers delimiting the notmux-managed `[[hooks]]` block in Kimi Code's
/// `config.toml`. Everything between them (inclusive) is ours to rewrite;
/// the rest of the user's config is never touched.
const KIMI_HOOKS_BEGIN: &str = "# notmux kimi hooks begin";
const KIMI_HOOKS_END: &str = "# notmux kimi hooks end";

/// Resolve the Kimi Code config dir: `$KIMI_CODE_HOME` or `~/.kimi-code`.
fn kimi_config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("KIMI_CODE_HOME")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    home_dir().map(|h| h.join(".kimi-code"))
}

/// Return `existing` with the notmux-managed `[[hooks]]` block removed.
fn strip_kimi_hooks_block(existing: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut inside = false;
    for line in existing.lines() {
        match line.trim() {
            KIMI_HOOKS_BEGIN => inside = true,
            KIMI_HOOKS_END => inside = false,
            _ if !inside => out.push(line),
            _ => {}
        }
    }
    let mut joined = out.join("\n");
    let trimmed = joined.trim_end().len();
    joined.truncate(trimmed);
    if !joined.is_empty() {
        joined.push('\n');
    }
    joined
}

/// Install Kimi Code hooks: a marker-delimited `[[hooks]]` block appended to
/// `~/.kimi-code/config.toml` (Kimi has no hooks file of its own — hooks live
/// in the main config; exactly four fields per entry; fail-open; commands run
/// through the shell). Kimi mirrors Claude's events and adds the ones Claude
/// lacks: `PermissionResult` fires right after an approval decision and
/// `PostToolUse` right after the user answers an `AskUserQuestion`, so both
/// needs-input states clear at the exact moment they resolve. Commands are
/// TOML literal strings ('…'); none of them may contain a single quote.
/// Only runs if Kimi is already set up.
pub fn install_kimi() -> Result<(), String> {
    let config_dir = kimi_config_dir().ok_or("HOME not set")?;
    if !config_dir.exists() {
        log::info!(
            "Kimi Code not set up ({} missing); skipping",
            config_dir.display()
        );
        return Ok(());
    }
    let exe = notmux_binary();
    let notify = |body: &str| {
        format!(
            "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" notify --title \"Kimi Code\" --body \"{body}\" >/dev/null 2>&1 || true"
        )
    };
    // Needs-input badges also report the agent as blocked.
    let notify_blocked = |body: &str| {
        format!(
            "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" notify --title \"Kimi Code\" --body \"{body}\" --state blocked >/dev/null 2>&1 || true"
        )
    };
    let working_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-status working >/dev/null 2>&1 || true"
    );
    let idle_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-status idle >/dev/null 2>&1 || true"
    );
    // Session restore, as notherdr's kimi hook: SessionStart carries the
    // `session_id` (read from the stdin payload; `$PPID` is the kimi
    // process), and a finished turn confirms it. `confirm` reads stdin, so it
    // runs first in the group.
    let record_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-session record --kind kimi --pid \"$PPID\" >/dev/null 2>&1 || true"
    );
    let stop_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && {{ \"{exe}\" agent-session confirm --kind kimi --pid \"$PPID\"; \"{exe}\" notify --title \"Kimi Code\" --body \"Turn complete\"; }} >/dev/null 2>&1 || true"
    );

    let entries: [(&str, Option<&str>, String); 9] = [
        ("SessionStart", None, record_cmd),
        // A new prompt marks the agent working and clears stale badges.
        ("UserPromptSubmit", None, working_cmd.clone()),
        ("Stop", None, stop_cmd),
        ("StopFailure", None, notify("Turn failed")),
        // User pressed Esc: no badge, just stop the spinner (`Stop` does not
        // fire on interrupts).
        ("Interrupt", None, idle_cmd),
        // Fires only for real interactive prompts, never auto-approvals.
        ("PermissionRequest", None, notify_blocked("Approval needed")),
        // Fires right after the approve/deny decision — the immediate badge
        // clear Claude has no event for.
        ("PermissionResult", None, working_cmd.clone()),
        // Follow-up questions: badge on when the question appears, off the
        // moment it is answered.
        ("PreToolUse", Some("AskUserQuestion"), notify_blocked("Input needed")),
        ("PostToolUse", Some("AskUserQuestion"), working_cmd),
    ];

    let mut block = String::new();
    block.push_str(KIMI_HOOKS_BEGIN);
    block.push('\n');
    for (event, matcher, command) in &entries {
        if command.contains('\'') {
            return Err(format!(
                "Kimi hook command contains a single quote and cannot be TOML-encoded: {command}"
            ));
        }
        block.push_str("[[hooks]]\n");
        block.push_str(&format!("event = \"{event}\"\n"));
        if let Some(m) = matcher {
            block.push_str(&format!("matcher = \"{m}\"\n"));
        }
        block.push_str(&format!("command = '{command}'\n"));
        block.push_str("timeout = 10\n\n");
    }
    block.push_str(KIMI_HOOKS_END);
    block.push('\n');

    let config_path = config_dir.join("config.toml");
    let existing = std::fs::read_to_string(&config_path).unwrap_or_default();
    let mut updated = strip_kimi_hooks_block(&existing);
    if !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(&block);
    write_file(&config_path, updated)
        .map_err(|e| format!("Failed to write {}: {e}", config_path.display()))?;
    log::info!("Installed Kimi Code hooks -> {}", config_path.display());
    Ok(())
}

/// Remove the Kimi Code hooks block written by [`install_kimi`].
pub fn uninstall_kimi() -> Result<(), String> {
    let config_dir = kimi_config_dir().ok_or("HOME not set")?;
    let config_path = config_dir.join("config.toml");
    if let Ok(existing) = std::fs::read_to_string(&config_path) {
        let cleaned = strip_kimi_hooks_block(&existing);
        if cleaned != existing {
            std::fs::write(&config_path, cleaned)
                .map_err(|e| format!("Failed to write {}: {e}", config_path.display()))?;
        }
    }
    log::info!("Removed Kimi Code hooks <- {}", config_dir.display());
    Ok(())
}

/// Marker identifying our OpenCode plugin file (never edit foreign files).
const OPENCODE_PLUGIN_MARKER: &str = "notmux-opencode-plugin-marker";

/// Resolve the OpenCode config dir: `$OPENCODE_CONFIG_DIR` or `~/.config/opencode`.
fn opencode_config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("OPENCODE_CONFIG_DIR")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    home_dir().map(|h| h.join(".config/opencode"))
}

/// Install the OpenCode integration: a small JS plugin (OpenCode has no
/// hooks.json — plugins subscribe to the event bus). Turn completion comes
/// from `session.idle`, approvals from the permission events. No "working"
/// signal: `message.updated` is NOT a reliable
/// prompt-submit — OpenCode re-emits it for the *user* message at turn end,
/// which would clear the fresh turn-complete bell and restart the spinner.
/// Only runs if OpenCode is already set up.
pub fn install_opencode() -> Result<(), String> {
    let config_dir = opencode_config_dir().ok_or("HOME not set")?;
    if !config_dir.exists() {
        log::info!(
            "OpenCode not set up ({} missing); skipping",
            config_dir.display()
        );
        return Ok(());
    }
    let exe = serde_json::to_string(&notmux_binary()).unwrap_or_else(|_| "\"notmux\"".to_string());
    let plugin = format!(
        r#"// {OPENCODE_PLUGIN_MARKER} v3
// Bridges OpenCode lifecycle events to notmux (bell + agent status).
// Installed by notmux. DO NOT EDIT MANUALLY — notmux rewrites this file.
import {{ spawnSync }} from "node:child_process";

const NOTMUX = {exe};

function send(args) {{
  // Only inside a notmux terminal — plain opencode elsewhere stays quiet.
  if (!process.env.NOTMUX_SURFACE_ID) return;
  try {{
    spawnSync(NOTMUX, args, {{ stdio: ["ignore", "ignore", "ignore"], timeout: 5000 }});
  }} catch (_) {{}}
}}

// Session restore: same id candidates
// (resumable via `opencode --session <id>`).
function sessionIdFor(event, props) {{
  const candidates = [
    props.info && props.info.id,
    props.sessionID,
    props.sessionId,
    props.session_id,
    props.session && props.session.id,
    event && event.sessionID,
  ];
  for (const c of candidates) {{
    if (typeof c === "string" && c.length > 0) return c;
  }}
  return null;
}}

// "record" marks a freshly created session as pending; "confirm" (turn
// evidence, fired on idle) is what makes it restorable for auto-resume.
function sessionAction(action, event, props) {{
  const id = sessionIdFor(event, props);
  if (!id) return;
  send([
    "agent-session", action, "--kind", "opencode",
    "--session-id", id,
    "--cwd", process.cwd(),
    "--pid", String(process.pid),
  ]);
}}

export const NotmuxBridge = async () => ({{
  event: async ({{ event }}) => {{
    const type = event && event.type;
    const props = (event && event.properties) || {{}};
    // No prompt-submit/"working" mapping: message.updated re-fires for the
    // user message at turn end and would undo the turn-complete bell.
    if (type === "session.created") {{
      sessionAction("record", event, props);
      return;
    }}
    if (type === "session.deleted") {{
      send(["agent-session", "end", "--kind", "opencode"]);
      return;
    }}
    if (
      type === "session.idle" ||
      (type === "session.status" && props.status && props.status.type === "idle")
    ) {{
      sessionAction("confirm", event, props);
      send(["notify", "--title", "OpenCode", "--body", "Turn complete"]);
      return;
    }}
    if (type === "permission.updated" || type === "permission.asked") {{
      send(["notify", "--title", "OpenCode", "--body", "Approval needed", "--state", "blocked"]);
    }}
  }},
}});
export default NotmuxBridge;
"#
    );

    let plugins_dir = config_dir.join("plugins");
    create_dir_all(&plugins_dir)
        .map_err(|e| format!("Failed to create {}: {e}", plugins_dir.display()))?;
    let plugin_path = plugins_dir.join("notmux-session.js");
    // Never overwrite a foreign file at our path.
    if let Ok(existing) = std::fs::read_to_string(&plugin_path)
        && !existing.contains(OPENCODE_PLUGIN_MARKER)
    {
        return Err(format!(
            "{} exists but was not written by notmux; not overwriting",
            plugin_path.display()
        ));
    }
    write_file(&plugin_path, plugin)
        .map_err(|e| format!("Failed to write {}: {e}", plugin_path.display()))?;
    log::info!("Installed OpenCode plugin -> {}", plugin_path.display());
    Ok(())
}

/// Remove the OpenCode plugin written by [`install_opencode`].
pub fn uninstall_opencode() -> Result<(), String> {
    let Some(config_dir) = opencode_config_dir() else {
        return Ok(());
    };
    let plugin_path = config_dir.join("plugins/notmux-session.js");
    if let Ok(existing) = std::fs::read_to_string(&plugin_path)
        && existing.contains(OPENCODE_PLUGIN_MARKER)
    {
        let _ = std::fs::remove_file(&plugin_path);
        log::info!("Removed OpenCode plugin <- {}", plugin_path.display());
    }
    Ok(())
}

/// Marker identifying our Pi extension file (never edit foreign files).
const PI_EXTENSION_MARKER: &str = "notmux-pi-extension-marker";

/// Resolve the Pi agent dir: `$PI_CODING_AGENT_DIR` or `~/.pi/agent`.
fn pi_agent_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("PI_CODING_AGENT_DIR")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    home_dir().map(|h| h.join(".pi/agent"))
}

/// Install the Pi integration: a TypeScript extension (Pi has no hooks.json —
/// extensions subscribe to lifecycle events). `before_agent_start` marks the
/// agent working, `agent_end` rings "Turn complete". Pi has no approval
/// system, so —`toolStartMaybeApproval` — a *side-effecting*
/// tool starting (bash/edit/write) rings an attention bell; read-only tools
/// stay quiet. Only runs if Pi is already set up.
pub fn install_pi() -> Result<(), String> {
    let agent_dir = pi_agent_dir().ok_or("HOME not set")?;
    if !agent_dir.exists() {
        log::info!("Pi not set up ({} missing); skipping", agent_dir.display());
        return Ok(());
    }
    let exe = serde_json::to_string(&notmux_binary()).unwrap_or_else(|_| "\"notmux\"".to_string());
    let extension = format!(
        r#"// {PI_EXTENSION_MARKER} v3
// Bridges Pi lifecycle events to notmux (bell + agent status).
// Installed by notmux. DO NOT EDIT MANUALLY — notmux rewrites this file.
import {{ spawn }} from "node:child_process";

const NOTMUX = {exe};

function send(args: string[]) {{
  // Only inside a notmux terminal — plain pi elsewhere stays quiet.
  if (!process.env.NOTMUX_SURFACE_ID) return;
  try {{
    const child = spawn(NOTMUX, args, {{ stdio: "ignore", detached: true }});
    child.on("error", () => {{}});
    child.unref();
  }} catch (_) {{}}
}}

// Pi has no approval system; ring the bell when a side-effecting tool
// starts — read-only tools
// (read/grep/find/ls) stay quiet.
const SIDE_EFFECTING = new Set([
  "bash", "write", "edit", "multiedit", "notebookedit", "apply_patch", "shell",
]);

// Session restore: persist the current session id (resumable via
// `pi --session <id>`) keyed by this pane's surface id. "record" marks the
// session pending; "confirm" (turn evidence, fired on agent_end) is what
// makes it restorable for auto-resume.
function sessionAction(pi: any, action: string) {{
  try {{
    const id =
      pi && pi.sessionManager && typeof pi.sessionManager.getSessionId === "function"
        ? pi.sessionManager.getSessionId()
        : null;
    if (typeof id === "string" && id.length > 0) {{
      send([
        "agent-session", action, "--kind", "pi",
        "--session-id", id,
        "--cwd", process.cwd(),
        "--pid", String(process.pid),
      ]);
    }}
  }} catch (_) {{}}
}}

export default function notmuxPiBridge(pi: any) {{
  pi.on("before_agent_start", async () => {{
    send(["agent-status", "working"]);
    sessionAction(pi, "record");
  }});
  pi.on("tool_execution_start", async (event: any) => {{
    const tool = String(
      (event && (event.toolName || event.tool_name || event.name)) || ""
    ).toLowerCase();
    if (SIDE_EFFECTING.has(tool)) {{
      // Mid-turn attention ping — keep the working spinner running.
      send(["notify", "--title", "Pi", "--body", "Running " + tool, "--keep-working"]);
    }}
  }});
  pi.on("agent_end", async () => {{
    send(["notify", "--title", "Pi", "--body", "Turn complete"]);
    sessionAction(pi, "confirm");
  }});
}}
"#
    );

    let extensions_dir = agent_dir.join("extensions");
    create_dir_all(&extensions_dir)
        .map_err(|e| format!("Failed to create {}: {e}", extensions_dir.display()))?;
    let extension_path = extensions_dir.join("notmux-session.ts");
    // Never overwrite a foreign file at our path.
    if let Ok(existing) = std::fs::read_to_string(&extension_path)
        && !existing.contains(PI_EXTENSION_MARKER)
    {
        return Err(format!(
            "{} exists but was not written by notmux; not overwriting",
            extension_path.display()
        ));
    }
    write_file(&extension_path, extension)
        .map_err(|e| format!("Failed to write {}: {e}", extension_path.display()))?;
    log::info!("Installed Pi extension -> {}", extension_path.display());
    Ok(())
}

/// Remove the Pi extension written by [`install_pi`].
pub fn uninstall_pi() -> Result<(), String> {
    let Some(agent_dir) = pi_agent_dir() else {
        return Ok(());
    };
    let extension_path = agent_dir.join("extensions/notmux-session.ts");
    if let Ok(existing) = std::fs::read_to_string(&extension_path)
        && existing.contains(PI_EXTENSION_MARKER)
    {
        let _ = std::fs::remove_file(&extension_path);
        log::info!("Removed Pi extension <- {}", extension_path.display());
    }
    Ok(())
}

/// Install Cursor (cursor-agent) hooks into `~/.cursor/hooks.json` — flat
/// format: `{"version": 1, "hooks": {"<event>": [{"command": …}]}}`.
/// `beforeSubmitPrompt` marks the agent working, `stop` rings "Turn
/// complete", and `beforeShellExecution` rings "Approval needed" (Cursor
/// gates shell commands interactively; there is no dedicated approval
/// event). Our commands print nothing, so Cursor's own permission flow is
/// untouched. Only replaces our own event keys; other events are preserved.
pub fn install_cursor() -> Result<(), String> {
    let home = home_dir().ok_or("HOME not set")?;
    let cursor_dir = home.join(".cursor");
    if !cursor_dir.exists() {
        log::info!(
            "Cursor not set up ({} missing); skipping",
            cursor_dir.display()
        );
        return Ok(());
    }
    let exe = notmux_binary();
    // Cursor has no session-start hook event; every hook payload carries the
    // conversation id, so session recording rides along on prompt-submit and
    // stop (`agent-session record` reads the payload from stdin; `$PPID` is
    // the cursor-agent process).
    let working_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && {{ \"{exe}\" agent-session record --kind cursor --pid \"$PPID\"; \"{exe}\" agent-status working; }} >/dev/null 2>&1 || true"
    );
    // stop = turn evidence → confirm (promotes/creates the restorable
    // record); beforeSubmitPrompt keeps recording the pending session.
    let stop_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && {{ \"{exe}\" agent-session confirm --kind cursor --pid \"$PPID\"; \"{exe}\" notify --title Cursor --body \"Turn complete\"; }} >/dev/null 2>&1 || true"
    );
    let approval_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" notify --title Cursor --body \"Approval needed\" --keep-working --state blocked >/dev/null 2>&1 || true"
    );

    let hooks_path = cursor_dir.join("hooks.json");
    let mut doc: serde_json::Value = std::fs::read_to_string(&hooks_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let root = doc.as_object_mut().ok_or("hooks.json is not an object")?;
    root.entry("version").or_insert(serde_json::json!(1));
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}));
    let hooks_obj = hooks.as_object_mut().ok_or("hooks is not an object")?;
    let entry = |cmd: &str| serde_json::json!([{ "command": cmd }]);
    hooks_obj.insert("beforeSubmitPrompt".to_string(), entry(&working_cmd));
    hooks_obj.insert("stop".to_string(), entry(&stop_cmd));
    hooks_obj.insert("beforeShellExecution".to_string(), entry(&approval_cmd));

    write_file(&hooks_path, serde_json::to_string_pretty(&doc).unwrap())
        .map_err(|e| format!("Failed to write {}: {e}", hooks_path.display()))?;
    log::info!("Installed Cursor hooks -> {}", hooks_path.display());
    Ok(())
}

/// Remove the Cursor hooks written by [`install_cursor`].
pub fn uninstall_cursor() -> Result<(), String> {
    let Some(home) = home_dir() else {
        return Ok(());
    };
    let hooks_path = home.join(".cursor/hooks.json");
    if let Ok(content) = std::fs::read_to_string(&hooks_path)
        && let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&content)
    {
        let exe = notmux_binary();
        let mut changed = false;
        if let Some(hooks_obj) = doc.get_mut("hooks").and_then(|h| h.as_object_mut()) {
            for key in ["beforeSubmitPrompt", "stop", "beforeShellExecution"] {
                if hooks_obj
                    .get(key)
                    .map(|v| v.to_string().contains(&exe))
                    .unwrap_or(false)
                {
                    hooks_obj.remove(key);
                    changed = true;
                }
            }
        }
        if changed {
            let _ = std::fs::write(&hooks_path, serde_json::to_string_pretty(&doc).unwrap());
            log::info!("Removed Cursor hooks <- {}", hooks_path.display());
        }
    }
    Ok(())
}

/// Resolve the Antigravity (agy) config dir: `~/.gemini/config`.
fn antigravity_config_dir() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".gemini/config"))
}

/// Install Antigravity (agy) hooks. Its `hooks.json` holds *named* hook
/// groups at the top level — we own the `"notmux"` key and leave everything
/// else (other tools' groups, user entries) untouched. `PreInvocation` marks
/// the agent working, `Stop`/`turn-completion` ring "Turn complete",
/// `Notification` rings "Attention needed" (fires when agy blocks on the
/// user, e.g. tool approvals), and a `suggested_responses` tool start rings
/// a sticky "Input needed". Only runs if `~/.gemini` is already set up.
pub fn install_antigravity() -> Result<(), String> {
    let home = home_dir().ok_or("HOME not set")?;
    if !home.join(".gemini").exists() {
        log::info!("Antigravity not set up (~/.gemini missing); skipping");
        return Ok(());
    }
    let config_dir = antigravity_config_dir().ok_or("HOME not set")?;
    create_dir_all(&config_dir)
        .map_err(|e| format!("Failed to create {}: {e}", config_dir.display()))?;

    let exe = notmux_binary();
    let working_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-status working >/dev/null 2>&1 || true"
    );
    // Stop also confirms the session (turn evidence → restorable); confirm
    // reads the payload from stdin, so it runs first in the group.
    let stop_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && {{ \"{exe}\" agent-session confirm --kind antigravity --pid \"$PPID\"; \"{exe}\" notify --title Antigravity --body \"Turn complete\"; }} >/dev/null 2>&1 || true"
    );
    let attention_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" notify --title Antigravity --body \"Attention needed\" --state blocked >/dev/null 2>&1 || true"
    );
    // Antigravity has no dedicated approval event — a side-effecting tool
    // starting rings the bell
    // (filtered on the hook's stdin payload); read-only tools stay quiet.
    let tool_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && grep -qE '\"tool_name\"[[:space:]]*:[[:space:]]*\"(run_command|write_to_file|replace_file_content|multi_replace_file_content|Bash|Write|Edit|shell)\"' && \"{exe}\" notify --title Antigravity --body \"Approval needed\" --keep-working --state blocked >/dev/null 2>&1 || true"
    );
    // Follow-up questions: `suggested_responses` is non-blocking — agy asks
    // as the turn's final act, the turn ends, and the answer arrives as the
    // next invocation. The badge is set --sticky so the Stop hook's "Turn
    // complete" (fired right after the question) can't overwrite it; the
    // answer's PreInvocation → agent-status working clears it.
    let followup_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && grep -qE '\"tool_name\"[[:space:]]*:[[:space:]]*\"suggested_responses\"' && \"{exe}\" notify --title Antigravity --body \"Input needed\" --sticky --state blocked >/dev/null 2>&1 || true"
    );
    // Session restore: the hook payload carries the conversation id
    // (resumable via `agy --conversation <id>`).
    let session_start_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-session record --kind antigravity --pid \"$PPID\" >/dev/null 2>&1 || true"
    );
    let session_end_cmd = format!(
        "[ -n \"$NOTMUX_SURFACE_ID\" ] && \"{exe}\" agent-session end --kind antigravity >/dev/null 2>&1 || true"
    );
    let entry = |cmd: &str| {
        serde_json::json!([{ "type": "command", "command": cmd, "timeout": 10 }])
    };
    let group = serde_json::json!({
        "PreInvocation": entry(&working_cmd),
        "Stop": entry(&stop_cmd),
        "turn-completion": entry(&stop_cmd),
        "Notification": entry(&attention_cmd),
        "SessionStart": entry(&session_start_cmd),
        "SessionEnd": entry(&session_end_cmd),
        // Tool events take the matcher-wrapped form.
        "PreToolUse": [{
            "matcher": "*",
            "hooks": [
                { "type": "command", "command": tool_cmd, "timeout": 10 },
                { "type": "command", "command": followup_cmd, "timeout": 10 },
            ],
        }],
    });

    let hooks_path = config_dir.join("hooks.json");
    let mut doc: serde_json::Value = std::fs::read_to_string(&hooks_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    doc.as_object_mut()
        .ok_or("hooks.json is not an object")?
        .insert("notmux".to_string(), group);
    write_file(&hooks_path, serde_json::to_string_pretty(&doc).unwrap())
        .map_err(|e| format!("Failed to write {}: {e}", hooks_path.display()))?;
    log::info!("Installed Antigravity hooks -> {}", hooks_path.display());
    Ok(())
}

/// Remove the Antigravity hook group written by [`install_antigravity`].
pub fn uninstall_antigravity() -> Result<(), String> {
    let Some(config_dir) = antigravity_config_dir() else {
        return Ok(());
    };
    let hooks_path = config_dir.join("hooks.json");
    if let Ok(content) = std::fs::read_to_string(&hooks_path)
        && let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&content)
        && let Some(obj) = doc.as_object_mut()
        && obj.remove("notmux").is_some()
    {
        let _ = std::fs::write(&hooks_path, serde_json::to_string_pretty(&doc).unwrap());
        log::info!("Removed Antigravity hooks <- {}", hooks_path.display());
    }
    Ok(())
}

/// Install all agent hooks. Returns a list of errors (empty on full success).
pub fn install_all() -> Vec<String> {
    let mut errors = Vec::new();
    if let Err(e) = install_claude() {
        errors.push(e);
    }
    if let Err(e) = install_codex() {
        errors.push(e);
    }
    if let Err(e) = install_notagent() {
        errors.push(e);
    }
    if let Err(e) = install_notagent_lite() {
        errors.push(e);
    }
    if let Err(e) = install_opencode() {
        errors.push(e);
    }
    if let Err(e) = install_pi() {
        errors.push(e);
    }
    if let Err(e) = install_antigravity() {
        errors.push(e);
    }
    if let Err(e) = install_cursor() {
        errors.push(e);
    }
    if let Err(e) = install_kimi() {
        errors.push(e);
    }
    if let Err(e) = install_shell() {
        errors.push(e);
    }
    errors
}

/// Uninstall all agent hooks. Returns a list of errors (empty on full success).
pub fn uninstall_all() -> Vec<String> {
    let mut errors = Vec::new();
    if let Err(e) = uninstall_claude() {
        errors.push(e);
    }
    if let Err(e) = uninstall_codex() {
        errors.push(e);
    }
    if let Err(e) = uninstall_notagent() {
        errors.push(e);
    }
    if let Err(e) = uninstall_notagent_lite() {
        errors.push(e);
    }
    if let Err(e) = uninstall_opencode() {
        errors.push(e);
    }
    if let Err(e) = uninstall_pi() {
        errors.push(e);
    }
    if let Err(e) = uninstall_antigravity() {
        errors.push(e);
    }
    if let Err(e) = uninstall_cursor() {
        errors.push(e);
    }
    if let Err(e) = uninstall_kimi() {
        errors.push(e);
    }
    if let Err(e) = uninstall_shell() {
        errors.push(e);
    }
    errors
}
