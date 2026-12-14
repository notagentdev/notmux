//! The projects' kanban boards in the orchestration store: planned tickets
//! and the board view over runs and assignments (`notmux_core::board`).

use super::model::{Model, Termination, runtime_result};
use notmux_core::board::{Board, BoardCard, Column, MAX_PLANNED_TICKETS, TicketRecord, ticket_task};
use notmux_core::orchestration::*;

/// Who changes a board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Planner {
    /// The user (a client, or the CLI outside an orchestrated pane).
    User,
    /// A root, by run id: only on its own project's board.
    Root(String),
}

impl Planner {
    fn run_id(&self) -> Option<String> {
        match self {
            Planner::User => None,
            Planner::Root(id) => Some(id.clone()),
        }
    }
}

fn err(code: AgentErrorCode, message: impl Into<String>) -> AgentError {
    AgentError::new(code, message)
}

impl Model {
    /// Who the caller is on a board: a root, the user, or (refused) a
    /// worker. `caller` resolves to a live run, or to nobody.
    pub fn planner_of(&self, caller: &Caller) -> Result<Planner, AgentError> {
        if caller.run_id.is_none() && caller.terminal_id.is_none() {
            return Ok(Planner::User);
        }
        match self.resolve_caller(caller) {
            Ok(run) if run.role.is_root() => Ok(Planner::Root(run.id.clone())),
            Ok(_) => Err(err(
                AgentErrorCode::RootOnly,
                "workers do not plan tickets; send the root a message instead",
            )),
            // A pane without a run is the user's.
            Err(e) if e.code == AgentErrorCode::NotRegistered => Ok(Planner::User),
            Err(e) => Err(e),
        }
    }

    /// A root may only change its own project's board.
    fn check_planner(&self, planner: &Planner, project_id: &str) -> Result<(), AgentError> {
        let Planner::Root(root_id) = planner else {
            return Ok(());
        };
        let root = self.require_active_root(root_id)?;
        if root.project_id != project_id {
            return Err(err(
                AgentErrorCode::ScopeViolation,
                format!("the board of {project_id} belongs to another project than root {root_id}"),
            ));
        }
        Ok(())
    }

    /// The planned (not yet handed out) tickets of a project, in order.
    pub fn planned_tickets(&self, project_id: &str) -> Vec<&TicketRecord> {
        let mut planned: Vec<_> = self
            .tickets
            .values()
            .filter(|t| t.project_id == project_id && t.assignment_id.is_none())
            .collect();
        planned.sort_by(|a, b| a.position.cmp(&b.position).then(a.created_at_ms.cmp(&b.created_at_ms)));
        planned
    }

    /// Give the planned tickets of a project the positions 0.. in `order`.
    fn renumber(&mut self, order: &[String]) {
        for (position, id) in order.iter().enumerate() {
            if let Some(ticket) = self.tickets.get_mut(id) {
                ticket.position = position as u64;
            }
        }
    }

    fn planned_ticket(&self, ticket_id: &str) -> Result<&TicketRecord, AgentError> {
        let ticket = self
            .tickets
            .get(ticket_id)
            .ok_or_else(|| err(AgentErrorCode::NotFound, format!("ticket {ticket_id} not found")))?;
        if let Some(task) = &ticket.assignment_id {
            return Err(err(
                AgentErrorCode::AlreadyFinished,
                format!("ticket {ticket_id} was handed out as assignment {task} and no longer changes"),
            ));
        }
        Ok(ticket)
    }

    /// Plan a ticket. Every active root of the project hears of it (a
    /// `ticket_planned` event wakes its `wait`).
    pub fn add_ticket(
        &mut self,
        planner: &Planner,
        ticket_id: &str,
        project_id: &str,
        title: &str,
        body: &str,
        index: Option<usize>,
        now: i64,
    ) -> Result<TicketRecord, AgentError> {
        validate_name(title)?;
        self.check_planner(planner, project_id)?;
        // A retry of a request whose answer was lost: the ticket is there.
        if let Some(existing) = self.tickets.get(ticket_id) {
            if existing.project_id == project_id && existing.title == title && existing.body == body {
                return Ok(existing.clone());
            }
            return Err(err(
                AgentErrorCode::RequestConflict,
                format!("ticket {ticket_id} already exists with other content"),
            ));
        }
        let mut order: Vec<String> = self.planned_tickets(project_id).iter().map(|t| t.id.clone()).collect();
        if order.len() >= MAX_PLANNED_TICKETS {
            return Err(err(
                AgentErrorCode::QueueFull,
                format!("the board of {project_id} already holds {MAX_PLANNED_TICKETS} planned tickets"),
            ));
        }
        let ticket = TicketRecord {
            id: ticket_id.to_string(),
            project_id: project_id.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            position: 0,
            created_by: planner.run_id(),
            created_at_ms: now,
            updated_at_ms: now,
            assignment_id: None,
            assigned_at_ms: None,
            on_hold: false,
        };
        self.tickets.insert(ticket.id.clone(), ticket);
        let at = index.unwrap_or(order.len()).min(order.len());
        order.insert(at, ticket_id.to_string());
        self.renumber(&order);
        self.announce_ticket(project_id, ticket_id, now);
        self.tickets
            .get(ticket_id)
            .cloned()
            .ok_or_else(|| err(AgentErrorCode::StorageFailed, "the planned ticket vanished"))
    }

    /// Tell every active root of the project that a ticket is ready.
    fn announce_ticket(&mut self, project_id: &str, ticket_id: &str, now: i64) {
        let roots: Vec<String> = self
            .runs
            .values()
            .filter(|r| {
                r.role.is_root()
                    && r.project_id == project_id
                    && r.root_state == Some(RootState::Active)
                    && r.process_state.is_live()
            })
            .map(|r| r.id.clone())
            .collect();
        for root_id in roots {
            self.push_event(
                &root_id,
                EventKind::TicketPlanned {
                    ticket_id: ticket_id.to_string(),
                },
                now,
            );
        }
    }

    /// Hold a planned ticket back or release it. A release announces the
    /// ticket again (`ticket_planned`).
    pub fn hold_ticket(
        &mut self,
        planner: &Planner,
        ticket_id: &str,
        hold: bool,
        now: i64,
    ) -> Result<TicketRecord, AgentError> {
        let project_id = self.planned_ticket(ticket_id)?.project_id.clone();
        self.check_planner(planner, &project_id)?;
        let ticket = self
            .tickets
            .get_mut(ticket_id)
            .ok_or_else(|| err(AgentErrorCode::NotFound, format!("ticket {ticket_id} not found")))?;
        let released = ticket.on_hold && !hold;
        ticket.on_hold = hold;
        ticket.updated_at_ms = now;
        let ticket = ticket.clone();
        if released {
            self.announce_ticket(&project_id, ticket_id, now);
        }
        Ok(ticket)
    }

    /// An assignment of a project's worker, checked against the planner.
    fn board_assignment(&self, planner: &Planner, task_id: &str) -> Result<(AssignmentRecord, RunRecord), AgentError> {
        let task = self
            .assignments
            .get(task_id)
            .ok_or_else(|| err(AgentErrorCode::NotFound, format!("task {task_id} not found")))?
            .clone();
        let worker = self.run(&task.worker_id)?.clone();
        self.check_planner(planner, &worker.project_id)?;
        Ok((task, worker))
    }

    /// Stop the worker that runs a running assignment. Returns the
    /// termination; its `kill_run_ids` must be killed.
    pub fn stop_card(&mut self, planner: &Planner, task_id: &str, now: i64) -> Result<Termination, AgentError> {
        let (task, worker) = self.board_assignment(planner, task_id)?;
        if task.state != AssignmentState::Running {
            return Err(err(
                AgentErrorCode::AlreadyFinished,
                format!("task {task_id} is {}, not running", task.state.as_str()),
            ));
        }
        let kill = self.stop_worker(&worker.id, "stopped from the board", now).into_iter().collect();
        let root_id = self.root_id_of(&worker);
        self.refresh_budget(&root_id);
        Ok(Termination {
            run: self.run(&worker.id)?.clone(),
            kill_run_ids: kill,
        })
    }

    /// Cancel one queued assignment; its worker runs on.
    pub fn cancel_card(&mut self, planner: &Planner, task_id: &str, now: i64) -> Result<AssignmentRecord, AgentError> {
        let (task, worker) = self.board_assignment(planner, task_id)?;
        if task.state != AssignmentState::Queued {
            return Err(err(
                AgentErrorCode::AlreadyFinished,
                format!("task {task_id} is {}, not queued", task.state.as_str()),
            ));
        }
        let a = self
            .assignments
            .get_mut(task_id)
            .ok_or_else(|| err(AgentErrorCode::NotFound, format!("task {task_id} not found")))?;
        a.state = AssignmentState::Cancelled;
        a.result = Some(runtime_result(Outcome::Failed, "cancelled from the board", now));
        let cancelled = a.clone();
        self.push_event(
            &task.root_id,
            EventKind::AssignmentFinished {
                worker_id: worker.id.clone(),
                task_id: task_id.to_string(),
                outcome: Outcome::Failed,
            },
            now,
        );
        Ok(cancelled)
    }

    /// Plan a failed or cancelled assignment again: a new ticket with the
    /// same title and text.
    pub fn retry_card(
        &mut self,
        planner: &Planner,
        ticket_id: &str,
        task_id: &str,
        index: Option<usize>,
        now: i64,
    ) -> Result<TicketRecord, AgentError> {
        let (task, worker) = self.board_assignment(planner, task_id)?;
        if !matches!(Column::of(task.state), Column::Failed | Column::Cancelled) {
            return Err(err(
                AgentErrorCode::Usage,
                format!("task {task_id} is {}; only failed or cancelled tasks are planned again", task.state.as_str()),
            ));
        }
        // The text of the ticket it came from, so an empty body stays empty.
        let body = self
            .tickets
            .values()
            .find(|t| t.assignment_id.as_deref() == Some(task_id))
            .map_or_else(|| task.body.clone(), |t| t.body.clone());
        self.add_ticket(planner, ticket_id, &worker.project_id, &task.name, &body, index, now)
    }

    /// Pause or resume a worker's queue.
    pub fn pause_queue(
        &mut self,
        planner: &Planner,
        worker_id: &str,
        paused: bool,
    ) -> Result<RunRecord, AgentError> {
        let worker = self.run(worker_id)?.clone();
        if worker.role.is_root() {
            return Err(err(AgentErrorCode::Usage, "a root has no queue to pause"));
        }
        self.check_planner(planner, &worker.project_id)?;
        if worker.worker_state == WorkerAvailability::Stopped {
            return Err(err(
                AgentErrorCode::AlreadyFinished,
                format!("worker {worker_id} is stopped"),
            ));
        }
        let w = self.run_mut(worker_id)?;
        w.queue_paused = paused;
        Ok(w.clone())
    }

    pub fn edit_ticket(
        &mut self,
        planner: &Planner,
        ticket_id: &str,
        title: Option<&str>,
        body: Option<&str>,
        now: i64,
    ) -> Result<TicketRecord, AgentError> {
        if let Some(title) = title {
            validate_name(title)?;
        }
        let project_id = self.planned_ticket(ticket_id)?.project_id.clone();
        self.check_planner(planner, &project_id)?;
        let ticket = self
            .tickets
            .get_mut(ticket_id)
            .ok_or_else(|| err(AgentErrorCode::NotFound, format!("ticket {ticket_id} not found")))?;
        if let Some(title) = title {
            ticket.title = title.to_string();
        }
        if let Some(body) = body {
            ticket.body = body.to_string();
        }
        ticket.updated_at_ms = now;
        Ok(ticket.clone())
    }

    /// Move a planned ticket to `index` among its project's planned tickets.
    pub fn move_ticket(
        &mut self,
        planner: &Planner,
        ticket_id: &str,
        index: usize,
        now: i64,
    ) -> Result<TicketRecord, AgentError> {
        let project_id = self.planned_ticket(ticket_id)?.project_id.clone();
        self.check_planner(planner, &project_id)?;
        let mut order: Vec<String> = self
            .planned_tickets(&project_id)
            .iter()
            .map(|t| t.id.clone())
            .filter(|id| id != ticket_id)
            .collect();
        order.insert(index.min(order.len()), ticket_id.to_string());
        self.renumber(&order);
        let ticket = self
            .tickets
            .get_mut(ticket_id)
            .ok_or_else(|| err(AgentErrorCode::NotFound, format!("ticket {ticket_id} not found")))?;
        ticket.updated_at_ms = now;
        Ok(ticket.clone())
    }

    pub fn remove_ticket(&mut self, planner: &Planner, ticket_id: &str) -> Result<TicketRecord, AgentError> {
        let project_id = self.planned_ticket(ticket_id)?.project_id.clone();
        self.check_planner(planner, &project_id)?;
        let removed = self
            .tickets
            .remove(ticket_id)
            .ok_or_else(|| err(AgentErrorCode::NotFound, format!("ticket {ticket_id} not found")))?;
        let order: Vec<String> = self.planned_tickets(&project_id).iter().map(|t| t.id.clone()).collect();
        self.renumber(&order);
        Ok(removed)
    }

    /// The planned ticket a root may hand out: on its own project's board.
    /// A held ticket is refused.
    pub fn ticket_for_root(&self, root_id: &str, ticket_id: &str) -> Result<TicketRecord, AgentError> {
        let ticket = self.planned_ticket(ticket_id)?.clone();
        self.check_planner(&Planner::Root(root_id.to_string()), &ticket.project_id)?;
        if ticket.on_hold {
            return Err(err(
                AgentErrorCode::Usage,
                format!("ticket {ticket_id} is on hold; skip it until it is released"),
            ));
        }
        Ok(ticket)
    }

    /// Queue a planned ticket on a worker. A root assigns within its group;
    /// the user assigns to any worker of the ticket's project, in the name
    /// of the worker's root. The ticket becomes that assignment.
    pub fn assign_ticket(
        &mut self,
        planner: &Planner,
        request_id: &str,
        ticket_id: &str,
        worker_id: &str,
        now: i64,
    ) -> Result<AssignmentRecord, AgentError> {
        let root_id = match planner {
            Planner::Root(id) => id.clone(),
            Planner::User => {
                let worker = self.run(worker_id)?;
                if worker.role.is_root() {
                    return Err(err(AgentErrorCode::Usage, "a root cannot be assigned tasks"));
                }
                let ticket = self.planned_ticket(ticket_id)?;
                if worker.project_id != ticket.project_id {
                    return Err(err(
                        AgentErrorCode::ScopeViolation,
                        format!("worker {worker_id} works on another project than ticket {ticket_id}"),
                    ));
                }
                self.root_id_of(worker)
            }
        };
        let ticket = self.ticket_for_root(&root_id, ticket_id)?;
        let assignment = self.assign(&root_id, request_id, worker_id, &ticket.title, &ticket_task(&ticket), now)?;
        self.link_ticket(ticket_id, &assignment.id, now)?;
        Ok(assignment)
    }

    /// Record the assignment a planned ticket became.
    pub fn link_ticket(&mut self, ticket_id: &str, task_id: &str, now: i64) -> Result<(), AgentError> {
        let project_id = self.planned_ticket(ticket_id)?.project_id.clone();
        if !self.assignments.contains_key(task_id) {
            return Err(err(AgentErrorCode::NotFound, format!("assignment {task_id} not found")));
        }
        if let Some(ticket) = self.tickets.get_mut(ticket_id) {
            ticket.assignment_id = Some(task_id.to_string());
            ticket.assigned_at_ms = Some(now);
        }
        let order: Vec<String> = self.planned_tickets(&project_id).iter().map(|t| t.id.clone()).collect();
        self.renumber(&order);
        Ok(())
    }

    /// A project's board: its planned tickets and every assignment of its
    /// workers, as the store holds them.
    pub fn board(&self, project_id: &str) -> Board {
        let mut cards: Vec<BoardCard> = self
            .planned_tickets(project_id)
            .into_iter()
            .map(|t| BoardCard {
                column: Column::Planned,
                ticket_id: Some(t.id.clone()),
                task_id: None,
                title: t.title.clone(),
                body: t.body.clone(),
                state: None,
                worker_id: None,
                worker_name: None,
                root_id: None,
                created_by: t.created_by.clone(),
                created_at_ms: t.created_at_ms,
                started_at_ms: None,
                finished_at_ms: None,
                result: None,
                on_hold: t.on_hold,
            })
            .collect();
        let mut handed_out: Vec<BoardCard> = self
            .assignments
            .values()
            .filter_map(|a| {
                let worker = self.runs.get(&a.worker_id)?;
                if worker.project_id != project_id {
                    return None;
                }
                let ticket = self
                    .tickets
                    .values()
                    .find(|t| t.assignment_id.as_deref() == Some(a.id.as_str()));
                Some(BoardCard {
                    column: Column::of(a.state),
                    ticket_id: ticket.map(|t| t.id.clone()),
                    task_id: Some(a.id.clone()),
                    title: a.name.clone(),
                    body: a.body.clone(),
                    state: Some(a.state),
                    worker_id: Some(worker.id.clone()),
                    worker_name: Some(worker.name.clone()),
                    root_id: Some(a.root_id.clone()),
                    created_by: ticket.and_then(|t| t.created_by.clone()),
                    created_at_ms: a.created_at_ms,
                    started_at_ms: a.started_at_ms,
                    finished_at_ms: a.result.as_ref().map(|r| r.reported_at_ms),
                    result: a.result.clone(),
                    on_hold: false,
                })
            })
            .collect();
        handed_out.sort_by(|a, b| {
            a.column.cmp(&b.column).then_with(|| match a.column {
                // The order they run in.
                Column::Queued => a.created_at_ms.cmp(&b.created_at_ms),
                Column::Running => a.started_at_ms.cmp(&b.started_at_ms),
                // Newest first.
                _ => b
                    .finished_at_ms
                    .unwrap_or(b.created_at_ms)
                    .cmp(&a.finished_at_ms.unwrap_or(a.created_at_ms)),
            })
        });
        cards.extend(handed_out);
        let mut runs: Vec<RunRecord> = self
            .runs
            .values()
            .filter(|r| r.project_id == project_id)
            .cloned()
            .collect();
        runs.sort_by_key(|r| r.created_at_ms);
        Board {
            project_id: project_id.to_string(),
            cards,
            runs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LaunchSpec, NextClaim, WorkerIds};
    use crate::new_id;

    const T0: i64 = 1_000;

    fn spec() -> LaunchSpec {
        LaunchSpec {
            harness: HarnessKind::Claude,
            executable: "/bin/agent".into(),
            cwd: "/work".into(),
            delivery: DeliveryMode::Cooperative,
            completion: CompletionMode::Reported,
            files: RunFiles::default(),
            trust_writes: vec![],
            agent_args: vec![],
            pane_adopted: false,
        }
    }

    fn root(m: &mut Model, project: &str, terminal: &str) -> Result<String, AgentError> {
        Ok(m
            .register_root(&new_id(), terminal, project, "/work", HarnessKind::Claude, "", "", None, false, T0)?
            .id)
    }

    fn worker(m: &mut Model, root_id: &str, name: &str) -> Result<(String, String), AgentError> {
        let (w, a) = m.accept_worker(root_id, &new_id(), WorkerIds::fresh(), name, "task", spec(), T0)?;
        m.mark_started(&w.id, &format!("term-{name}"), "slot", T0)?;
        Ok((w.id, a.id))
    }

    fn titles(m: &Model, project: &str) -> Vec<String> {
        m.planned_tickets(project).iter().map(|t| t.title.clone()).collect()
    }

    #[test]
    fn planned_tickets_keep_their_order_through_add_move_and_remove() -> Result<(), AgentError> {
        let mut m = Model::default();
        let user = Planner::User;
        let a = new_id();
        let b = new_id();
        let c = new_id();
        m.add_ticket(&user, &a, "p", "A", "", None, T0)?;
        m.add_ticket(&user, &b, "p", "B", "", None, T0)?;
        m.add_ticket(&user, &c, "p", "C", "", Some(0), T0)?;
        assert_eq!(titles(&m, "p"), ["C", "A", "B"]);
        m.move_ticket(&user, &c, 9, T0)?;
        assert_eq!(titles(&m, "p"), ["A", "B", "C"]);
        m.move_ticket(&user, &b, 0, T0)?;
        assert_eq!(titles(&m, "p"), ["B", "A", "C"]);
        m.remove_ticket(&user, &a)?;
        assert_eq!(titles(&m, "p"), ["B", "C"]);
        let positions: Vec<u64> = m.planned_tickets("p").iter().map(|t| t.position).collect();
        assert_eq!(positions, [0, 1]);
        // Another project's board is separate.
        m.add_ticket(&user, &new_id(), "q", "Q", "", None, T0)?;
        assert_eq!(titles(&m, "p"), ["B", "C"]);
        Ok(())
    }

    /// `ticket add` sent again after its answer was lost (same id) plans
    /// nothing twice; the same id with other content is refused.
    #[test]
    fn a_retried_add_returns_the_ticket_it_planned() -> Result<(), AgentError> {
        let mut m = Model::default();
        let user = Planner::User;
        let id = new_id();
        let first = m.add_ticket(&user, &id, "p", "A", "body", None, T0)?;
        let again = m.add_ticket(&user, &id, "p", "A", "body", None, T0 + 1)?;
        assert_eq!(again, first);
        assert_eq!(titles(&m, "p"), ["A"]);
        let other = m.add_ticket(&user, &id, "p", "B", "body", None, T0);
        assert_eq!(other.map_err(|e| e.code).err(), Some(AgentErrorCode::RequestConflict));
        assert_eq!(titles(&m, "p"), ["A"]);
        Ok(())
    }

    #[test]
    fn workers_read_and_roots_plan_only_on_their_own_board() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let (worker_id, _) = worker(&mut m, &root_id, "w1")?;
        let as_worker = Caller {
            run_id: Some(worker_id),
            terminal_id: None,
        };
        assert_eq!(
            m.planner_of(&as_worker).map_err(|e| e.code),
            Err(AgentErrorCode::RootOnly)
        );
        let plain_pane = Caller {
            run_id: None,
            terminal_id: Some("some-shell".into()),
        };
        assert_eq!(m.planner_of(&plain_pane)?, Planner::User);
        let as_root = m.planner_of(&Caller {
            run_id: None,
            terminal_id: Some("term-root".into()),
        })?;
        assert_eq!(as_root, Planner::Root(root_id.clone()));
        let refused = m.add_ticket(&as_root, &new_id(), "other", "X", "", None, T0);
        assert_eq!(refused.map_err(|e| e.code).err(), Some(AgentErrorCode::ScopeViolation));
        let planned = m.add_ticket(&as_root, &new_id(), "p", "Mine", "", None, T0)?;
        assert_eq!(planned.created_by, Some(root_id));
        Ok(())
    }

    #[test]
    fn a_planned_ticket_wakes_the_projects_roots() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let other = root(&mut m, "q", "term-other")?;
        let before = m.events(&root_id, 0, None).items.len();
        let other_before = m.events(&other, 0, None).items.len();
        let ticket = new_id();
        m.add_ticket(&Planner::User, &ticket, "p", "A", "", None, T0)?;
        let events = m.events(&root_id, 0, None).items;
        assert_eq!(events.len(), before + 1);
        assert!(matches!(
            events.last().map(|e| &e.kind),
            Some(EventKind::TicketPlanned { ticket_id }) if *ticket_id == ticket
        ));
        assert_eq!(m.events(&other, 0, None).items.len(), other_before);
        Ok(())
    }

    #[test]
    fn an_assigned_ticket_becomes_its_assignment_on_the_board() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let (worker_id, first_task) = worker(&mut m, &root_id, "w1")?;
        let ticket = new_id();
        m.add_ticket(&Planner::User, &ticket, "p", "Docs", "", None, T0)?;
        m.add_ticket(&Planner::User, &new_id(), "p", "Later", "", None, T0)?;
        let assignment = m.assign_ticket(&Planner::Root(root_id.clone()), &new_id(), &ticket, &worker_id, T0 + 1)?;
        // The title is the task when the body is empty.
        assert_eq!(assignment.body, "Docs");
        assert_eq!(titles(&m, "p"), ["Later"]);
        assert_eq!(m.planned_tickets("p").first().map(|t| t.position), Some(0));
        // Handed out tickets no longer change.
        let edit = m.edit_ticket(&Planner::User, &ticket, Some("New"), None, T0);
        assert_eq!(edit.map_err(|e| e.code).err(), Some(AgentErrorCode::AlreadyFinished));

        let board = m.board("p");
        let columns: Vec<(Column, String)> = board.cards.iter().map(|c| (c.column, c.title.clone())).collect();
        // The first assignment runs (started worker), the ticket waits.
        assert_eq!(
            columns,
            [
                (Column::Planned, "Later".to_string()),
                (Column::Queued, "Docs".to_string()),
                (Column::Running, "w1".to_string()),
            ]
        );
        let docs = board.cards.iter().find(|c| c.task_id.as_deref() == Some(assignment.id.as_str()));
        assert_eq!(docs.and_then(|c| c.ticket_id.clone()), Some(ticket));
        assert_eq!(docs.and_then(|c| c.worker_name.clone()), Some("w1".to_string()));

        m.finish_task(&worker_id, &first_task, Outcome::Succeeded, "ok", &new_id(), T0 + 2)?;
        let done: Vec<Column> = m.board("p").cards.iter().map(|c| c.column).collect();
        assert!(done.contains(&Column::Done));
        assert_eq!(m.board("p").runs.len(), 2);
        assert!(m.board("q").cards.is_empty());
        Ok(())
    }

    fn column_of(m: &Model, project: &str, task_id: &str) -> Option<Column> {
        m.board(project)
            .cards
            .iter()
            .find(|c| c.task_id.as_deref() == Some(task_id))
            .map(|c| c.column)
    }

    #[test]
    fn stopping_a_running_card_stops_its_worker_and_cancels_its_queue() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let (worker_id, running) = worker(&mut m, &root_id, "w1")?;
        let queued = m.assign(&root_id, &new_id(), &worker_id, "next", "task", T0)?.id;
        // Only a running card stops.
        let early = m.stop_card(&Planner::User, &queued, T0);
        assert_eq!(early.map_err(|e| e.code).err(), Some(AgentErrorCode::AlreadyFinished));
        let t = m.stop_card(&Planner::User, &running, T0 + 1)?;
        assert_eq!(t.kill_run_ids, [worker_id.clone()]);
        assert_eq!(column_of(&m, "p", &running), Some(Column::Cancelled));
        assert_eq!(column_of(&m, "p", &queued), Some(Column::Cancelled));
        // A root of another project may not stop it.
        let other = root(&mut m, "q", "term-other")?;
        let (_, other_task) = worker(&mut m, &other, "w2")?;
        let scope = m.stop_card(&Planner::Root(root_id), &other_task, T0 + 2);
        assert_eq!(scope.map_err(|e| e.code).err(), Some(AgentErrorCode::ScopeViolation));
        Ok(())
    }

    #[test]
    fn a_cancelled_queued_card_leaves_its_worker_running() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let (worker_id, running) = worker(&mut m, &root_id, "w1")?;
        let queued = m.assign(&root_id, &new_id(), &worker_id, "next", "task", T0)?.id;
        let running_cancel = m.cancel_card(&Planner::User, &running, T0);
        assert_eq!(running_cancel.map_err(|e| e.code).err(), Some(AgentErrorCode::AlreadyFinished));
        m.cancel_card(&Planner::User, &queued, T0 + 1)?;
        assert_eq!(column_of(&m, "p", &queued), Some(Column::Cancelled));
        assert_eq!(column_of(&m, "p", &running), Some(Column::Running));
        assert_ne!(m.run(&worker_id)?.worker_state, WorkerAvailability::Stopped);
        Ok(())
    }

    #[test]
    fn a_cancelled_card_is_planned_again_with_its_ticket_text() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let (worker_id, running) = worker(&mut m, &root_id, "w1")?;
        let ticket = new_id();
        m.add_ticket(&Planner::User, &ticket, "p", "Docs", "", None, T0)?;
        let task = m.assign_ticket(&Planner::User, &new_id(), &ticket, &worker_id, T0)?.id;
        // Running and queued cards are not retried.
        let early = m.retry_card(&Planner::User, &new_id(), &running, None, T0);
        assert_eq!(early.map_err(|e| e.code).err(), Some(AgentErrorCode::Usage));
        m.cancel_card(&Planner::User, &task, T0 + 1)?;
        let again = m.retry_card(&Planner::User, &new_id(), &task, None, T0 + 2)?;
        assert_eq!(again.title, "Docs");
        // The ticket's empty body stays empty, not the title as task.
        assert_eq!(again.body, "");
        assert_eq!(titles(&m, "p"), ["Docs"]);
        Ok(())
    }

    #[test]
    fn a_held_ticket_is_not_handed_out_until_released() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let (worker_id, _) = worker(&mut m, &root_id, "w1")?;
        let ticket = new_id();
        m.add_ticket(&Planner::User, &ticket, "p", "Docs", "", None, T0)?;
        m.hold_ticket(&Planner::User, &ticket, true, T0)?;
        assert!(m.board("p").cards.iter().any(|c| c.on_hold));
        let held = m.assign_ticket(&Planner::Root(root_id.clone()), &new_id(), &ticket, &worker_id, T0);
        assert_eq!(held.map_err(|e| e.code).err(), Some(AgentErrorCode::Usage));
        let before = m.events(&root_id, 0, None).items.len();
        m.hold_ticket(&Planner::User, &ticket, false, T0 + 1)?;
        // The release announces the ticket again.
        assert_eq!(m.events(&root_id, 0, None).items.len(), before + 1);
        m.assign_ticket(&Planner::Root(root_id), &new_id(), &ticket, &worker_id, T0 + 2)?;
        Ok(())
    }

    #[test]
    fn a_paused_queue_hands_out_nothing_until_resumed() -> Result<(), AgentError> {
        let mut m = Model::default();
        let root_id = root(&mut m, "p", "term-root")?;
        let (worker_id, running) = worker(&mut m, &root_id, "w1")?;
        let queued = m.assign(&root_id, &new_id(), &worker_id, "next", "task", T0)?.id;
        m.pause_queue(&Planner::User, &worker_id, true)?;
        assert!(m.board("p").runs.iter().any(|r| r.queue_paused));
        m.finish_task(&worker_id, &running, Outcome::Succeeded, "ok", &new_id(), T0 + 1)?;
        assert!(matches!(m.claim_next(&worker_id, None, T0 + 2)?, NextClaim::Nothing));
        assert_eq!(column_of(&m, "p", &queued), Some(Column::Queued));
        m.pause_queue(&Planner::User, &worker_id, false)?;
        assert!(matches!(m.claim_next(&worker_id, None, T0 + 3)?, NextClaim::Task(t) if t.id == queued));
        Ok(())
    }
}
