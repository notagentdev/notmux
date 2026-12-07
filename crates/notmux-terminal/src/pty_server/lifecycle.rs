//! The agent state of a terminal, decided by the session server for every
//! client (the app and `notmux tui` only show it).
//!
//! Hooks first: what the agent's hooks report holds. The screen fills the
//! gaps: it decides while no hook has reported, and under a reported
//! `blocked` it may only end the dialog (working or idle on the screen) —
//! the case hooks do not cover (a prompt answered with plain text, an Esc).
//! A finished turn (`done` reported) stays `done` until a client says the
//! user looked at the pane (`seen`); a new turn ends it as well. An
//! interrupt typed in the pane (Esc, Ctrl+C) ends a running turn, as no hook
//! reports it.

use crate::agent_detect::Detection;
use notmux_core::agent_state::AgentState;

/// What a client may send with `SetAgentState` besides a state: the user
/// looked at the pane, or interrupted the agent there.
pub const SEEN: &str = "seen";
pub const INTERRUPT: &str = "interrupt";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Hook,
    Screen,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Lifecycle {
    /// The stored state; never `Done` (that is `Idle` plus `unseen`).
    state: Option<AgentState>,
    source: Option<Source>,
    /// A finished turn nobody has looked at yet.
    unseen: bool,
}

impl Lifecycle {
    /// A hook's report.
    pub(crate) fn report(&mut self, state: AgentState) {
        match state {
            AgentState::Working => self.unseen = false,
            AgentState::Done => self.unseen = true,
            _ => {}
        }
        self.state = Some(if state == AgentState::Done { AgentState::Idle } else { state });
        self.source = Some(Source::Hook);
    }

    /// What the screen shows (`None`: nothing the agent's rules know).
    pub(crate) fn screen(&mut self, detection: Option<&Detection>) {
        let hook_owned = self.source == Some(Source::Hook);
        if hook_owned && self.state != Some(AgentState::Blocked) {
            return;
        }
        let Some(detection) = detection else {
            return;
        };
        // A passing screen shape keeps the state (herdr's `skip_state_update`).
        if detection.skip_state_update {
            return;
        }
        // Under a reported `blocked` only definite "the dialog is gone"
        // counts: working or idle by a rule, not the idle fallback (no rule
        // matched, as for a dialog the manifest does not know).
        if hook_owned
            && (!matches!(detection.state, AgentState::Working | AgentState::Idle) || detection.rule.is_none())
        {
            return;
        }
        self.state = Some(if detection.state == AgentState::Done { AgentState::Idle } else { detection.state });
        self.source = Some(Source::Screen);
    }

    /// The user looked at the pane: a finished turn is seen.
    pub(crate) fn seen(&mut self) {
        self.unseen = false;
    }

    /// Esc or Ctrl+C in the pane: a running turn is over.
    pub(crate) fn interrupt(&mut self) {
        if matches!(self.state, Some(AgentState::Working | AgentState::Blocked | AgentState::Unknown)) {
            self.state = Some(AgentState::Idle);
        }
    }

    /// The agent left the terminal.
    pub(crate) fn ended(&mut self) {
        *self = Self::default();
    }

    /// Whether a hook has reported since the agent came (or the screen
    /// decided before).
    pub(crate) fn reported(&self) -> bool {
        self.source == Some(Source::Hook)
    }

    /// The state clients show: `idle` with an unseen finished turn is
    /// `done`.
    pub(crate) fn shown(&self) -> Option<AgentState> {
        match self.state {
            Some(AgentState::Idle) if self.unseen => Some(AgentState::Done),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detection(state: AgentState, skip: bool) -> Detection {
        Detection {
            state,
            rule: Some("rule".into()),
            region_text: String::new(),
            skip_state_update: skip,
        }
    }

    #[test]
    fn a_hook_report_holds_against_the_screen() {
        let mut agent = Lifecycle::default();
        agent.report(AgentState::Working);
        agent.screen(Some(&detection(AgentState::Idle, false)));
        assert_eq!(agent.shown(), Some(AgentState::Working));
        agent.report(AgentState::Idle);
        agent.screen(Some(&detection(AgentState::Blocked, false)));
        assert_eq!(agent.shown(), Some(AgentState::Idle));
    }

    #[test]
    fn the_screen_decides_until_a_hook_reports() {
        let mut agent = Lifecycle::default();
        assert_eq!(agent.shown(), None);
        agent.screen(Some(&detection(AgentState::Working, false)));
        assert_eq!(agent.shown(), Some(AgentState::Working));
        agent.screen(Some(&detection(AgentState::Blocked, true)));
        assert_eq!(agent.shown(), Some(AgentState::Working), "a passing shape keeps the state");
        agent.screen(None);
        assert_eq!(agent.shown(), Some(AgentState::Working));
        agent.screen(Some(&detection(AgentState::Blocked, false)));
        assert_eq!(agent.shown(), Some(AgentState::Blocked));
        assert!(!agent.reported());
    }

    #[test]
    fn under_a_reported_blocked_only_the_dialog_going_away_counts() {
        let mut agent = Lifecycle::default();
        agent.report(AgentState::Blocked);
        agent.screen(Some(&detection(AgentState::Unknown, false)));
        assert_eq!(agent.shown(), Some(AgentState::Blocked));
        // The idle fallback (no rule matched) is no evidence.
        let fallback = Detection { rule: None, ..detection(AgentState::Idle, false) };
        agent.screen(Some(&fallback));
        assert_eq!(agent.shown(), Some(AgentState::Blocked));
        agent.screen(Some(&detection(AgentState::Working, false)));
        assert_eq!(agent.shown(), Some(AgentState::Working));
        // The screen took over: it decides again.
        agent.screen(Some(&detection(AgentState::Idle, false)));
        assert_eq!(agent.shown(), Some(AgentState::Idle));
    }

    #[test]
    fn a_finished_turn_is_done_until_seen_or_a_new_turn() {
        let mut agent = Lifecycle::default();
        agent.report(AgentState::Working);
        agent.report(AgentState::Done);
        assert_eq!(agent.shown(), Some(AgentState::Done));
        // Idle reports (the idle ping) keep the finished turn.
        agent.report(AgentState::Idle);
        assert_eq!(agent.shown(), Some(AgentState::Done));
        agent.seen();
        assert_eq!(agent.shown(), Some(AgentState::Idle));
        agent.report(AgentState::Done);
        agent.report(AgentState::Working);
        assert_eq!(agent.shown(), Some(AgentState::Working));
        agent.report(AgentState::Idle);
        assert_eq!(agent.shown(), Some(AgentState::Idle));
    }

    #[test]
    fn an_interrupt_ends_a_running_turn_only() {
        let mut agent = Lifecycle::default();
        agent.report(AgentState::Working);
        agent.interrupt();
        assert_eq!(agent.shown(), Some(AgentState::Idle));
        agent.report(AgentState::Done);
        agent.interrupt();
        assert_eq!(agent.shown(), Some(AgentState::Done), "a finished turn stays finished");
        agent.ended();
        assert_eq!(agent, Lifecycle::default());
    }
}
