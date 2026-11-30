//! Classification of an agent's lifecycle state from what is on the screen,
//! with herdr's detection manifests (`agent_manifest`, `agent_manifests/`).
//!
//! Lifecycle hooks are the authoritative source of `working` / `blocked` /
//! `idle` — but not every agent has hooks, and those that do fire nothing on
//! some transitions (an interrupted turn, a prompt answered with plain text).
//! This module fills that gap: given the trimmed visible rows of a terminal,
//! its OSC title and its OSC 9;4 progress, it evaluates the manifest of the
//! agent kind occupying the pane. As in herdr, a known agent no rule matches
//! is `idle`, and a rule may say to keep the previous state.

use crate::agent_manifest::{self, DetectionInput};
use notmux_core::agent_state::AgentState;

pub use crate::agent_manifest::{ActivityHint, ActivityKind, DEFAULT_KNOWN_AGENT_IDLE_FALLBACK};

/// What the detector saw and decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detection {
    pub state: AgentState,
    /// The rule that produced `state`; `None` for the idle fallback.
    pub rule: Option<String>,
    /// The region text the winning rule evaluated (for explain output).
    pub region_text: String,
    /// The winning rule says to keep the previous state (herdr's
    /// `skip_state_update`): the screen is in a passing shape.
    pub skip_state_update: bool,
}

/// Screen input for one evaluation.
#[derive(Clone, Copy, Debug)]
pub struct ScreenSnapshot<'a> {
    /// Visible rows, top to bottom, trailing whitespace trimmed.
    pub lines: &'a [String],
    pub title: Option<&'a str>,
    /// The newest OSC 9;4 progress payload (`4;1;-1`).
    pub progress: Option<&'a str>,
}

impl ScreenSnapshot<'_> {
    fn with_input<R>(&self, f: impl FnOnce(DetectionInput<'_>) -> R) -> R {
        let screen = self.lines.join("\n");
        f(DetectionInput {
            screen: &screen,
            osc_title: self.title.unwrap_or_default(),
            osc_progress: self.progress.unwrap_or_default(),
        })
    }
}

/// Evaluate the manifest for `kind` against the screen. `None` when the kind
/// has no manifest (an agent we do not know how to read).
pub fn detect(kind: &str, screen: ScreenSnapshot<'_>) -> Option<Detection> {
    screen
        .with_input(|input| agent_manifest::detect(kind, input))
        .map(|d| Detection {
            state: d.state,
            rule: d.rule,
            region_text: d.region_text,
            skip_state_update: d.skip_state_update,
        })
}

/// The activity hint of the screen (a background shell, a model at
/// capacity, a lost connection), from the manifest's annotation rules.
pub fn activity_hint(kind: &str, screen: ScreenSnapshot<'_>) -> Option<ActivityHint> {
    screen.with_input(|input| agent_manifest::activity_hint(kind, input))
}

/// Agent kinds with a manifest.
pub fn known_kinds() -> &'static [&'static str] {
    &agent_manifest::MANIFEST_KINDS
}

/// Agents whose hooks report their whole lifecycle: once a hook reported,
/// its state wins over the screen (herdr's `full_lifecycle_hook_authority`).
pub fn hooks_own_lifecycle(kind: &str) -> bool {
    matches!(
        kind,
        "pi" | "omp" | "mastracode" | "opencode" | "kilo" | "kimi" | "notagent" | "notagent-lite"
    )
}

/// The program `notmux agent start` types for a kind (herdr's
/// `interactive_agent_executable`).
pub fn interactive_executable(kind: &str) -> &str {
    match kind {
        "cursor" if cfg!(windows) => "cursor-agent.cmd",
        "cursor" => "cursor-agent",
        "antigravity" => "agy",
        "kiro" => "kiro-cli",
        other => other,
    }
}

/// Human-readable product name for an agent kind (badge titles).
pub fn display_name(kind: &str) -> String {
    match kind {
        "claude" => "Claude Code".to_string(),
        "codex" => "Codex".to_string(),
        "gemini" => "Gemini CLI".to_string(),
        "opencode" => "OpenCode".to_string(),
        "cursor" => "Cursor".to_string(),
        "notagent" => "notagent".to_string(),
        "notagent-lite" => "notagent-lite".to_string(),
        "pi" => "Pi".to_string(),
        "antigravity" => "Antigravity".to_string(),
        "kimi" => "Kimi Code".to_string(),
        "copilot" => "GitHub Copilot".to_string(),
        "qwen" => "Qwen Code".to_string(),
        "kilo" => "Kilo Code".to_string(),
        "letta" => "Letta Code".to_string(),
        "qodercli" => "Qoder CLI".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => "Agent".to_string(),
            }
        }
    }
}

/// Map a child process command line to an agent kind. Looks at the first
/// few argv tokens because interpreter launches (`node …/cli.js`) put the
/// agent after the runtime, and at package paths because npm shims name the
/// script, not the product (herdr's process names and package paths).
pub fn kind_from_command_line(cmdline: &str) -> Option<&'static str> {
    let lower = cmdline.to_ascii_lowercase().replace('\\', "/");
    for (needle, kind) in [
        ("@anthropic-ai/claude-code", "claude"),
        ("@openai/codex", "codex"),
        ("@google/gemini-cli", "gemini"),
        ("opencode-ai", "opencode"),
        ("@earendil-works/pi-coding-agent/dist/cli.js", "pi"),
        ("@earendil-works/pi-coding-agent/dist/bundle/cli.js", "pi"),
        ("@moonshot-ai/kimi-code/dist/main.mjs", "kimi"),
        ("@qwen-code/qwen-code/dist/index", "qwen"),
        ("node_modules/mastracode/dist/cli", "mastracode"),
        ("@letta-ai/letta-code/letta", "letta"),
    ] {
        if lower.contains(needle) {
            return Some(kind);
        }
    }
    for token in lower.split_whitespace().take(3) {
        let base = token.rsplit('/').next().unwrap_or(token);
        let base = base.strip_suffix(".exe").unwrap_or(base);
        match base {
            "claude" | "claude-code" => return Some("claude"),
            "codex" => return Some("codex"),
            "gemini" => return Some("gemini"),
            "opencode" | "opencode2" | "open-code" => return Some("opencode"),
            "cursor-agent" | "cursor" => return Some("cursor"),
            "notagent" => return Some("notagent"),
            // A node script (`node …/notagent-lite`), as notherdr detects it.
            "notagent-lite" => return Some("notagent-lite"),
            "pi" => return Some("pi"),
            "agy" | "antigravity" | "antigravity-cli" => return Some("antigravity"),
            "kimi" | "kimi-code" => return Some("kimi"),
            "copilot" | "github-copilot" | "ghcs" => return Some("copilot"),
            "devin" | "devin-cli" => return Some("devin"),
            "droid" => return Some("droid"),
            "mastracode" | "mastra-code" => return Some("mastracode"),
            "omp" => return Some("omp"),
            "hermes" | "hermes-agent" => return Some("hermes"),
            "qodercli" | "qoderclicn" | "qoder" | "qodercn" => return Some("qodercli"),
            "qwen" | "qwen-code" => return Some("qwen"),
            "kilo" | "kilo-code" => return Some("kilo"),
            "grok" | "grok-build" => return Some("grok"),
            "letta" | "letta-code" => return Some("letta"),
            "cline" | ".cline" => return Some("cline"),
            "kiro" | "kiro-cli" => return Some("kiro"),
            "amp" | "amp-local" => return Some("amp"),
            "maki" => return Some("maki"),
            "muse" | "muse-code" | "muse-cli" => return Some("muse"),
            // Muse's launcher execs `muse-bin-<version>`.
            _ if base
                .strip_prefix("muse-bin-")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit())) =>
            {
                return Some("muse");
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(|l| l.trim_end().to_string()).collect()
    }

    fn run(kind: &str, screen: &str, title: Option<&str>) -> Option<Detection> {
        let ls = lines(screen);
        detect(
            kind,
            ScreenSnapshot {
                lines: &ls,
                title,
                progress: None,
            },
        )
    }

    #[test]
    fn unknown_kind_has_no_manifest() {
        assert!(run("mystery-agent", "anything", None).is_none());
        assert!(run("notagent", "anything", None).is_none());
    }

    #[test]
    fn every_known_kind_is_recognized_by_its_process() {
        for kind in known_kinds() {
            let program = interactive_executable(kind);
            assert_eq!(kind_from_command_line(program), Some(*kind), "{program}");
        }
    }

    #[test]
    fn known_agents_read_from_their_manifests() {
        let state = |kind, screen| run(kind, screen, None).map(|d| d.state);
        assert_eq!(state("pi", "── ⠋ Working ──────────"), Some(AgentState::Working));
        assert_eq!(
            state("opencode", "△ Permission required\n  bash: rm -rf dist"),
            Some(AgentState::Blocked)
        );
        assert_eq!(state("opencode", "building… esc to interrupt"), Some(AgentState::Working));
        assert_eq!(
            state(
                "antigravity",
                "Requesting permission for:\n  rm -rf dist\nDo you want to proceed?"
            ),
            Some(AgentState::Blocked)
        );
        assert_eq!(state("antigravity", "⠋ Thinking"), Some(AgentState::Working));
    }

    /// As herdr: a known agent no rule matches is idle (its fallback).
    #[test]
    fn a_known_agent_without_a_matching_rule_is_idle() {
        let d = run("pi", "some transcript text", None);
        assert_eq!(d.as_ref().map(|d| d.state), Some(AgentState::Idle));
        assert_eq!(d.and_then(|d| d.rule), None);
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name("claude"), "Claude Code");
        assert_eq!(display_name("kimi"), "Kimi Code");
        assert_eq!(display_name("mystery"), "Mystery");
    }

    #[test]
    fn command_line_kind_mapping() {
        assert_eq!(kind_from_command_line("claude --resume abc"), Some("claude"));
        assert_eq!(
            kind_from_command_line("node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"),
            Some("claude")
        );
        assert_eq!(kind_from_command_line("/opt/homebrew/bin/codex resume 1"), Some("codex"));
        assert_eq!(kind_from_command_line("cursor-agent"), Some("cursor"));
        assert_eq!(kind_from_command_line("C:\\tools\\gemini.exe"), Some("gemini"));
        assert_eq!(kind_from_command_line("vim main.rs"), None);
        assert_eq!(kind_from_command_line("cargo build"), None);
    }

    /// herdr's package-path fixtures.
    #[test]
    fn package_launched_agents_are_detected() {
        for (cmdline, kind) in [
            (
                "node C:\\Users\\u\\AppData\\Roaming\\npm\\node_modules\\@earendil-works\\pi-coding-agent\\dist\\cli.js",
                "pi",
            ),
            ("node /x/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js", "pi"),
            ("node C:\\p\\node_modules\\@moonshot-ai\\kimi-code\\dist\\main.mjs", "kimi"),
            ("/home/u/.local/share/pnpm/global/node_modules/opencode-ai/bin/opencode.exe", "opencode"),
            ("muse-bin-0.1.0-R708.1", "muse"),
        ] {
            assert_eq!(kind_from_command_line(cmdline), Some(kind), "{cmdline}");
        }
        assert_eq!(
            kind_from_command_line("node /x/node_modules/@earendil-works/pi-coding-agent/scripts/build.js"),
            None
        );
        assert_eq!(kind_from_command_line("muse-binary"), None);
    }

    /// Every agent a session can be resumed for is recognized by its
    /// process names (notherdr's aliases).
    #[test]
    fn resumable_agents_are_detected() {
        for (cmdline, kind) in [
            ("copilot --resume=abc", "copilot"),
            ("/usr/local/bin/ghcs", "copilot"),
            ("devin-cli", "devin"),
            ("droid --resume x", "droid"),
            ("kimi --session x", "kimi"),
            ("node /opt/bin/mastracode --thread t", "mastracode"),
            ("bun /opt/bin/omp", "omp"),
            ("hermes-agent", "hermes"),
            ("qodercn", "qodercli"),
            ("node /opt/bin/qwen", "qwen"),
            ("kilo --session x", "kilo"),
            ("grok-build", "grok"),
            ("letta --conversation c", "letta"),
            ("antigravity-cli", "antigravity"),
        ] {
            assert_eq!(kind_from_command_line(cmdline), Some(kind), "{cmdline}");
            assert!(
                crate::agent_sessions::resume_argv(kind, "id").is_some(),
                "{kind} has no resume command"
            );
        }
    }

    /// As notherdr: a node-launched notagent-lite is told apart from
    /// notagent and from look-alike helper scripts.
    #[test]
    fn notagent_lite_node_scripts_are_told_apart() {
        for cmdline in [
            "node /opt/homebrew/bin/notagent-lite --session id",
            "notagent-lite",
            "notagent-lite.exe",
        ] {
            assert_eq!(kind_from_command_line(cmdline), Some("notagent-lite"), "{cmdline}");
        }
        assert_eq!(kind_from_command_line("node /opt/homebrew/bin/notagent"), Some("notagent"));
        assert_eq!(kind_from_command_line("node /opt/homebrew/bin/notagent-lite-helper"), None);
        assert_eq!(kind_from_command_line("node /opt/homebrew/bin/notagent-helper"), None);
    }
}
