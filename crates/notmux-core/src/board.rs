//! The kanban board of a project: the orchestration store as columns, plus
//! tickets planned for later.
//!
//! Every project has one board. Its cards are the project's assignments,
//! exactly as the orchestration store holds them (queued, running, done,
//! failed), and the tickets planned for the project that no orchestrator
//! has handed out yet. A planned ticket becomes an ordinary assignment when
//! the root assigns it to a worker (or spawns a worker with it); from then
//! on the board shows that assignment.
//!
//! The user and the project's root plan tickets; workers only read.

use crate::orchestration::{
    AgentError, AgentRequest, AssignmentState, MAX_TASK_BYTES, RunRecord, TaskResult, validate_name,
    validate_non_empty, validate_text, validate_uuid,
};
use serde::{Deserialize, Serialize};

/// Planned tickets one project may hold.
pub const MAX_PLANNED_TICKETS: usize = 256;

/// A ticket planned for a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketRecord {
    pub id: String,
    pub project_id: String,
    /// Becomes the assignment's name.
    pub title: String,
    /// Becomes the assignment's task document.
    #[serde(default)]
    pub body: String,
    /// Order among the project's planned tickets, lowest first.
    pub position: u64,
    /// The root that planned it; `None` for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// The assignment it became.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_at_ms: Option<i64>,
    /// Held back: the root skips it, and it cannot be handed out until it
    /// is released.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_hold: bool,
}

/// A board column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    Planned,
    Queued,
    Running,
    Done,
    /// Failed and interrupted assignments.
    Failed,
    /// Assignments stopped or cancelled before they reported.
    Cancelled,
}

impl Column {
    pub const ALL: [Column; 6] = [
        Column::Planned,
        Column::Queued,
        Column::Running,
        Column::Done,
        Column::Failed,
        Column::Cancelled,
    ];

    /// The column of an assignment in this state.
    pub fn of(state: AssignmentState) -> Column {
        match state {
            AssignmentState::Queued => Column::Queued,
            AssignmentState::Running => Column::Running,
            AssignmentState::Succeeded => Column::Done,
            AssignmentState::Failed | AssignmentState::Interrupted => Column::Failed,
            AssignmentState::Cancelled => Column::Cancelled,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Column::Planned => "Planned",
            Column::Queued => "Queued",
            Column::Running => "Running",
            Column::Done => "Done",
            Column::Failed => "Failed",
            Column::Cancelled => "Cancelled",
        }
    }

    /// Finished cards: their column is collapsed to the newest few.
    pub fn is_finished(self) -> bool {
        matches!(self, Column::Done | Column::Failed | Column::Cancelled)
    }
}

/// One card: a planned ticket or an assignment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardCard {
    pub column: Column,
    /// The planned ticket, or the ticket the assignment came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<AssignmentState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
    /// Who planned the ticket: a root's run id, `None` for the user (and for
    /// assignments that did not come from a ticket).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<TaskResult>,
    /// A planned ticket that is held back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_hold: bool,
}

impl BoardCard {
    /// Whether the user may plan this card again (`Retry`).
    pub fn can_retry(&self) -> bool {
        matches!(self.column, Column::Failed | Column::Cancelled) && self.task_id.is_some()
    }

    /// How long the card runs or ran, and when: "running 3m 12s",
    /// "took 4m 02s · 2h ago", "5m ago".
    pub fn time_label(&self, now_ms: i64) -> String {
        match self.column {
            Column::Planned | Column::Queued => format_ago(self.created_at_ms, now_ms),
            Column::Running => match self.started_at_ms {
                Some(started) => format!("running {}", format_duration(now_ms - started)),
                None => "starting".to_string(),
            },
            Column::Done | Column::Failed | Column::Cancelled => {
                let finished = self.finished_at_ms.unwrap_or(self.created_at_ms);
                match self.started_at_ms {
                    Some(started) => format!(
                        "took {} · {}",
                        format_duration(finished - started),
                        format_ago(finished, now_ms)
                    ),
                    None => format_ago(finished, now_ms),
                }
            }
        }
    }
}

/// "42s", "3m 12s", "2h 05m", "4d 3h".
pub fn format_duration(ms: i64) -> String {
    let secs = (ms / 1000).max(0);
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s if s < 86_400 => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
        s => format!("{}d {}h", s / 86_400, (s % 86_400) / 3600),
    }
}

/// "just now", "5m ago", "2h ago", "3d ago".
pub fn format_ago(ms: i64, now_ms: i64) -> String {
    match ((now_ms - ms) / 1000).max(0) {
        s if s < 60 => "just now".to_string(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// A project's board.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub project_id: String,
    /// Planned tickets in their order, then the assignments: queued in the
    /// order they will run, running by start, finished newest first.
    pub cards: Vec<BoardCard>,
    /// The project's runs (roots and workers), for names, states and budgets.
    #[serde(default)]
    pub runs: Vec<RunRecord>,
}

impl Board {
    /// The cards of one column, in board order.
    pub fn column(&self, column: Column) -> impl Iterator<Item = &BoardCard> {
        self.cards.iter().filter(move |c| c.column == column)
    }

    /// A run of the project by id.
    pub fn run(&self, run_id: &str) -> Option<&RunRecord> {
        self.runs.iter().find(|r| r.id == run_id)
    }

    /// Whether the queue of this card's worker is paused.
    pub fn queue_paused(&self, card: &BoardCard) -> bool {
        card.worker_id
            .as_deref()
            .and_then(|w| self.run(w))
            .is_some_and(|r| r.queue_paused)
    }
}

/// A board request (the body of `ServerRequest::Board`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoardRequest {
    /// The board; defaults to the caller's project.
    Show {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    /// Plan a ticket at the end (or at `index`) of the planned column.
    Add {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        /// The new ticket's id (a UUID), chosen by the caller: a retry after
        /// a lost answer finds the ticket instead of planning it twice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket_id: Option<String>,
    },
    /// Change a planned ticket.
    Edit {
        ticket_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    /// Move a planned ticket to `index` among the planned tickets.
    Move { ticket_id: String, index: usize },
    /// Delete a planned ticket.
    Remove { ticket_id: String },
    /// Hold a planned ticket back (`hold: true`) or release it.
    Hold { ticket_id: String, hold: bool },
    /// Stop the worker that runs this assignment: its process ends and its
    /// open assignments are cancelled.
    Stop { task_id: String },
    /// Cancel one queued assignment; its worker runs on.
    Cancel { task_id: String },
    /// Plan a failed or cancelled assignment again as a new ticket.
    Retry {
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    /// Pause (`paused: true`) or resume a worker's queue. The current
    /// assignment runs on; queued ones wait.
    Pause { worker_id: String, paused: bool },
    /// Queue a planned ticket on a running worker of the project (the user,
    /// or the worker's root).
    Assign {
        ticket_id: String,
        worker_id: String,
        request_id: String,
    },
    /// Root only: start a worker with a planned ticket as its first
    /// assignment. `spawn` is a `Spawn` request; its name defaults to the
    /// ticket's title and its task is the ticket's body.
    Spawn {
        ticket_id: String,
        spawn: Box<AgentRequest>,
    },
}

impl BoardRequest {
    /// Whether the request changes the board.
    pub fn is_write(&self) -> bool {
        !matches!(self, BoardRequest::Show { .. })
    }

    /// Whether sending the request again after a lost answer changes
    /// nothing: a read, or a new ticket whose id the caller chose.
    pub fn is_retry_safe(&self) -> bool {
        matches!(
            self,
            BoardRequest::Show { .. } | BoardRequest::Add { ticket_id: Some(_), .. }
        )
    }

    /// Structural validation that needs no state.
    pub fn validate(&self) -> Result<(), AgentError> {
        match self {
            BoardRequest::Show { project_id } => project_id
                .as_deref()
                .map_or(Ok(()), |p| validate_non_empty("project_id", p)),
            BoardRequest::Add {
                project_id,
                title,
                body,
                ticket_id,
                ..
            } => {
                if let Some(p) = project_id {
                    validate_non_empty("project_id", p)?;
                }
                if let Some(id) = ticket_id {
                    validate_uuid("ticket_id", id)?;
                }
                validate_name(title)?;
                validate_body(body)
            }
            BoardRequest::Edit { ticket_id, title, body } => {
                validate_uuid("ticket_id", ticket_id)?;
                if title.is_none() && body.is_none() {
                    return Err(AgentError::usage("nothing to change: give a title or a body"));
                }
                if let Some(title) = title {
                    validate_name(title)?;
                }
                body.as_deref().map_or(Ok(()), validate_body)
            }
            BoardRequest::Move { ticket_id, .. }
            | BoardRequest::Remove { ticket_id }
            | BoardRequest::Hold { ticket_id, .. } => validate_uuid("ticket_id", ticket_id),
            BoardRequest::Stop { task_id }
            | BoardRequest::Cancel { task_id }
            | BoardRequest::Retry { task_id, .. } => validate_uuid("task_id", task_id),
            BoardRequest::Pause { worker_id, .. } => validate_uuid("worker_id", worker_id),
            BoardRequest::Assign {
                ticket_id,
                worker_id,
                request_id,
            } => {
                validate_uuid("ticket_id", ticket_id)?;
                validate_uuid("worker_id", worker_id)?;
                validate_uuid("request_id", request_id)
            }
            BoardRequest::Spawn { ticket_id, spawn } => {
                validate_uuid("ticket_id", ticket_id)?;
                match spawn.as_ref() {
                    AgentRequest::Spawn { .. } => Ok(()),
                    other => Err(AgentError::usage(format!(
                        "a ticket spawn takes a spawn request, not {}",
                        other.op()
                    ))),
                }
            }
        }
    }
}

/// A ticket body may be empty (the title says it all); otherwise it is a
/// task document within the task limit.
fn validate_body(body: &str) -> Result<(), AgentError> {
    if body.is_empty() {
        return Ok(());
    }
    validate_text("body", body, MAX_TASK_BYTES)
}

/// The task an assignment from this ticket carries: the body, or the title
/// when the body is empty.
pub fn ticket_task(ticket: &TicketRecord) -> String {
    if ticket.body.trim().is_empty() {
        ticket.title.clone()
    } else {
        ticket.body.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_assignment_state_has_its_column() {
        assert_eq!(Column::of(AssignmentState::Queued), Column::Queued);
        assert_eq!(Column::of(AssignmentState::Running), Column::Running);
        assert_eq!(Column::of(AssignmentState::Succeeded), Column::Done);
        for state in [
            AssignmentState::Failed,
            AssignmentState::Interrupted,
        ] {
            assert_eq!(Column::of(state), Column::Failed);
        }
        assert_eq!(Column::of(AssignmentState::Cancelled), Column::Cancelled);
    }

    #[test]
    fn requests_are_validated_before_they_reach_the_store() {
        let id = "0b5f3c1e-8a5d-4f6e-9a3b-2c1d0e9f8a7b".to_string();
        let empty_title = BoardRequest::Add {
            project_id: None,
            title: String::new(),
            body: String::new(),
            index: None,
            ticket_id: None,
        };
        assert!(empty_title.validate().is_err());
        let bad_id = BoardRequest::Add {
            project_id: None,
            title: "a ticket".into(),
            body: String::new(),
            index: None,
            ticket_id: Some("not-a-uuid".into()),
        };
        assert!(bad_id.validate().is_err());
        let no_change = BoardRequest::Edit {
            ticket_id: id.clone(),
            title: None,
            body: None,
        };
        assert!(no_change.validate().is_err());
        let not_a_spawn = BoardRequest::Spawn {
            ticket_id: id.clone(),
            spawn: Box::new(AgentRequest::List),
        };
        assert!(not_a_spawn.validate().is_err());
        let fine = BoardRequest::Add {
            project_id: Some("p".into()),
            title: "Parser".into(),
            body: String::new(),
            index: Some(0),
            ticket_id: Some(id.clone()),
        };
        assert!(fine.validate().is_ok());
        assert!(fine.is_retry_safe());
    }

    #[test]
    fn times_read_like_a_clock() {
        assert_eq!(format_duration(42_000), "42s");
        assert_eq!(format_duration(192_000), "3m 12s");
        assert_eq!(format_duration(7_500_000), "2h 05m");
        assert_eq!(format_duration(-5), "0s");
        assert_eq!(format_ago(0, 30_000), "just now");
        assert_eq!(format_ago(0, 7_200_000), "2h ago");
    }

    #[test]
    fn a_ticket_without_body_hands_out_its_title() {
        let mut ticket = TicketRecord {
            id: "t".into(),
            project_id: "p".into(),
            title: "Write the docs".into(),
            body: "  ".into(),
            position: 0,
            created_by: None,
            created_at_ms: 0,
            updated_at_ms: 0,
            assignment_id: None,
            assigned_at_ms: None,
            on_hold: false,
        };
        assert_eq!(ticket_task(&ticket), "Write the docs");
        ticket.body = "Every command in docs/tui.md".into();
        assert_eq!(ticket_task(&ticket), "Every command in docs/tui.md");
    }
}
