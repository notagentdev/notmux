//! Agent automation contract (notherdr's `herdr agent …`): control a
//! recognized coding agent in a pane by name or terminal id — read it, send
//! it keys and prompts, wait for its lifecycle, collect its own report. It
//! runs in the session server beside the orchestration; the `notmux agent`
//! CLI sends [`AutomationRequest`]s and prints the JSON result.
//!
//! Nothing here depends on the server or the terminal runtime.

use serde::{Deserialize, Serialize};

/// Stable error codes (notherdr's spellings).
pub mod codes {
    pub const USAGE: &str = "usage";
    pub const AGENT_NOT_FOUND: &str = "agent_not_found";
    pub const AGENT_NAME_TAKEN: &str = "agent_name_taken";
    pub const INVALID_NAME: &str = "invalid_agent_name";
    pub const AGENT_NOT_READY: &str = "agent_not_ready";
    pub const AGENT_BLOCKED: &str = "agent_blocked";
    pub const AGENT_PROMPT_STALLED: &str = "agent_prompt_stalled";
    pub const AGENT_PROMPT_UNCONFIRMED: &str = "agent_prompt_unconfirmed";
    pub const AGENT_NOT_RUNNING: &str = "agent_not_running";
    pub const PANE_NOT_FOUND: &str = "pane_not_found";
    pub const PANE_BUSY: &str = "pane_busy";
    pub const TIMEOUT: &str = "timeout";
    pub const UNSUPPORTED: &str = "unsupported";
    pub const TRUST_FAILED: &str = "trust_preparation_failed";
}

/// A failed automation request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationError {
    pub code: String,
    pub message: String,
}

impl AutomationError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

/// What `agent read` reads (notherdr's `--source`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadSource {
    Visible,
    #[default]
    Recent,
    RecentUnwrapped,
    Detection,
    AgentOutput,
}

impl ReadSource {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "visible" => Self::Visible,
            "recent" => Self::Recent,
            "recent-unwrapped" => Self::RecentUnwrapped,
            "detection" => Self::Detection,
            "agent-output" => Self::AgentOutput,
            _ => return None,
        })
    }
}

/// Events `agent wait --for` accepts.
pub const WAIT_EVENTS: &[&str] = &["report", "idle", "error", "blocked", "exited", "any"];
/// Statuses `--until` accepts.
pub const STATUSES: &[&str] = &["working", "blocked", "done", "idle", "unknown"];
/// `--until` when none is given: settled.
pub const SETTLED: &[&str] = &["idle", "done", "blocked"];
/// Report states.
pub const REPORT_STATES: &[&str] = &["done", "blocked", "failed"];

/// Agent names: `[a-z][a-z0-9_-]{0,31}`.
pub fn valid_agent_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z'))
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AutomationRequest {
    List,
    Get {
        target: String,
    },
    Read {
        target: String,
        #[serde(default)]
        source: ReadSource,
        #[serde(default)]
        lines: Option<usize>,
    },
    SendKeys {
        target: String,
        keys: Vec<String>,
    },
    Prompt {
        target: String,
        text: String,
        #[serde(default)]
        wait: bool,
        #[serde(default)]
        until: Vec<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        ready_timeout_ms: Option<u64>,
        #[serde(default)]
        confirm: bool,
    },
    Rename {
        target: String,
        /// `None`: clear the name.
        name: Option<String>,
    },
    Focus {
        target: String,
    },
    Wait {
        targets: Vec<String>,
        #[serde(default)]
        until: Vec<String>,
        /// `--for`: wait for the first of these events on any target.
        #[serde(default)]
        events: Vec<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        after_seq: Option<u64>,
        #[serde(default)]
        lines: Option<usize>,
    },
    Start {
        name: String,
        kind: String,
        /// The terminal (pane) to start in: an idle shell.
        pane: String,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        trust_folder: bool,
        #[serde(default)]
        auto_continue: Option<u32>,
        #[serde(default)]
        auto_continue_delay_ms: Option<u64>,
        #[serde(default)]
        args: Vec<String>,
    },
    Report {
        target: String,
        state: String,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        artifacts: Vec<String>,
    },
    /// Events after `after_seq`, waiting up to `timeout_ms` for one.
    Events {
        #[serde(default)]
        after_seq: u64,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
}

/// An agent's own report (`agent report`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReport {
    pub seq: u64,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    pub at_ms: i64,
}

/// `agent start --auto-continue`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoContinue {
    pub max: u32,
    pub used: u32,
    pub delay_ms: u64,
}

/// An agent as `agent list` / `agent get` show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentView {
    /// The terminal the agent runs in (NotMux's pane id).
    pub pane_id: String,
    pub terminal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub kind: String,
    /// working | blocked | done | idle | unknown
    pub agent_status: String,
    pub activity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_detail: Option<String>,
    #[serde(default)]
    pub error_retries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<AgentReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launch_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_continue: Option<AutoContinue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// One automation event (`events --follow`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub seq: u64,
    /// agent.reported | agent.activity_changed | pane.agent_detected |
    /// pane.exited | pane.closed
    pub event: String,
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentView>,
    pub at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_names_follow_notherdrs_pattern() {
        for ok in ["reviewer", "a", "w-1", "parser_2", "abcdefghijklmnopqrstuvwxyz012345"] {
            assert!(valid_agent_name(ok), "{ok}");
        }
        for bad in ["", "1a", "Reviewer", "a b", "-a", "abcdefghijklmnopqrstuvwxyz0123456"] {
            assert!(!valid_agent_name(bad), "{bad}");
        }
    }

    #[test]
    fn requests_round_trip_with_an_op_tag() -> Result<(), String> {
        let request = AutomationRequest::Read {
            target: "reviewer".into(),
            source: ReadSource::RecentUnwrapped,
            lines: Some(40),
        };
        let json = serde_json::to_value(&request).map_err(|e| e.to_string())?;
        assert_eq!(json["op"], "read");
        assert_eq!(json["source"], "recent-unwrapped");
        let back: AutomationRequest = serde_json::from_value(json).map_err(|e| e.to_string())?;
        assert_eq!(back, request);
        Ok(())
    }
}
