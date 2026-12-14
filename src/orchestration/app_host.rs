//! The app's side of a run: its state on the terminal model (pane header,
//! sidebar rollup, API). The runtime itself runs in the session server
//! ([`super::server_host`]); the app applies the run states it reports.

use crate::terminal::terminal::ManagedRunInfo;
use crate::views::root::TerminalsRegistry;
use notmux_core::orchestration::{AssignmentState, RunRecord};

/// Show a run on its terminal model: header, sidebar rollup, API.
pub fn publish_to_terminal(terminals: &TerminalsRegistry, run: &RunRecord, task_state: Option<AssignmentState>) {
    use notmux_core::agent_state::{AgentState, AgentStateSource};
    use notmux_core::orchestration::{HarnessKind, ProcessState, WorkerAvailability};
    let terminal = terminals.lock().get(&run.terminal_id).cloned();
    let Some(terminal) = terminal else {
        return;
    };
    let (worker_state, remaining_starts) = if run.role.is_root() {
        let state = match run.root_state {
            Some(s) => s.as_str(),
            None => "unknown",
        };
        (state.to_string(), run.budget.as_ref().and_then(|b| b.remaining_starts))
    } else {
        (run.worker_state.as_str().to_string(), None)
    };
    terminal.set_managed_run(Some(ManagedRunInfo {
        run_id: run.id.clone(),
        role: run.role.as_str().to_string(),
        harness: run.harness.as_str().to_string(),
        name: run.name.clone(),
        worker_state,
        process_state: run.process_state.as_str().to_string(),
        remaining_starts,
        task_state: task_state.map(|s| s.as_str().to_string()),
    }));
    // Workers without their own hooks (generic, Codex) still roll up into
    // the sidebar through the ordinary agent state: working while an
    // assignment runs, idle between, gone with the process.
    if !run.role.is_root() {
        terminal.set_agent_kind(Some(run.harness.as_str().to_string()));
        let state = match (run.process_state, run.worker_state) {
            (ProcessState::Exited | ProcessState::Lost, _) => None,
            (_, WorkerAvailability::Busy | WorkerAvailability::Starting) => Some(AgentState::Working),
            (_, WorkerAvailability::Stopped) => Some(AgentState::Done),
            (_, WorkerAvailability::Waiting | WorkerAvailability::Idle) => Some(AgentState::Idle),
        };
        if run.harness == HarnessKind::Generic || run.harness == HarnessKind::Codex || state.is_none() {
            terminal.set_agent_state(state, AgentStateSource::Hook);
        }
    }
}
