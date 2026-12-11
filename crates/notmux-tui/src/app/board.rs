//! Board panes: a project's kanban board (`notmux_core::board`) as a pane of
//! the server's tree. The board is asked from the local server when a pane
//! shows it and again when the server reports a change of the project (a
//! ticket, a run). Keys in a focused board pane move the selection, change
//! planned tickets and steer the work (stop, cancel, pause, retry);
//! terminals never see them.

use super::*;
use notmux_core::board::{Board, BoardCard, BoardRequest, Column};
use notmux_core::orchestration::{ServerRequest, ServerResponse};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Finished columns show this many cards until `a` shows all.
pub(crate) const FINISHED_SHOWN: usize = 10;

/// What a board does on its selected card or for itself, by key or menu
/// entry (the app's card actions and its board buttons).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BoardCommand {
    Plan,
    Edit,
    EditDescription,
    Hold,
    Up,
    Down,
    Delete,
    Stop,
    Cancel,
    PauseQueue,
    Retry,
    ShowPane,
    /// Queue a planned ticket on this worker.
    QueueOn(String),
    /// Show all or fewer cards of a finished column.
    ToggleMore(usize),
    Reload,
}

/// A card's actions with the app's names, in its order (the detail
/// panel's full set, `card_actions(.., all: true)` in the app's board).
pub(crate) fn card_actions(card: &BoardCard, board: &Board) -> Vec<(&'static str, BoardCommand)> {
    let pause = if board.queue_paused(card) { "Resume queue" } else { "Pause queue" };
    let worker_live = card
        .worker_id
        .as_deref()
        .and_then(|w| board.run(w))
        .is_some_and(|r| r.process_state.is_live() && !r.terminal_id.is_empty());
    let hold = if card.on_hold { "Release" } else { "Hold" };
    let mut actions = match card.column {
        Column::Planned => vec![
            ("Edit", BoardCommand::Edit),
            ("Edit description", BoardCommand::EditDescription),
            (hold, BoardCommand::Hold),
            ("Up", BoardCommand::Up),
            ("Down", BoardCommand::Down),
            ("Delete", BoardCommand::Delete),
        ],
        Column::Queued => vec![(pause, BoardCommand::PauseQueue), ("Cancel", BoardCommand::Cancel)],
        Column::Running => vec![(pause, BoardCommand::PauseQueue), ("Stop worker", BoardCommand::Stop)],
        Column::Done => vec![],
        Column::Failed | Column::Cancelled => vec![("Retry", BoardCommand::Retry)],
    };
    if worker_live {
        actions.insert(0, ("Show pane", BoardCommand::ShowPane));
    }
    actions
}

/// The boards this client shows and the selection per board pane.
#[derive(Default)]
pub(crate) struct Boards {
    pub(crate) boards: HashMap<String, Board>,
    pub(crate) errors: HashMap<String, String>,
    /// Per board pane: selected column and card.
    pub(crate) cursor: HashMap<PaneRef, (usize, usize)>,
    /// Finished columns shown in full: (project, column index).
    pub(crate) expanded: HashSet<(String, usize)>,
    /// Board panes whose detail fills the pane (Enter).
    pub(crate) detail_open: HashSet<PaneRef>,
    /// Per board pane and column: the first card shown (the wheel scrolls
    /// it; a new selection scrolls to the selected card).
    pub(crate) scroll: HashMap<(PaneRef, usize), usize>,
    /// Per board pane: the selection the last frame showed.
    pub(crate) drawn_cursor: HashMap<PaneRef, (usize, usize)>,
}

/// The first card a column of `len` cards shows in room for `room` cards:
/// `first` as scrolled, moved so the selected card (`selected`) is in view
/// when the selection just changed (`follow`), at most so far that the last
/// card is at the bottom.
pub(crate) fn first_shown(first: usize, len: usize, room: usize, selected: Option<usize>, follow: bool) -> usize {
    let room = room.max(1);
    let mut first = first;
    if let Some(sel) = selected.filter(|_| follow) {
        if sel < first {
            first = sel;
        } else if sel >= first + room {
            first = sel + 1 - room;
        }
    }
    first.min(len.saturating_sub(room))
}

/// The cards of a column of `board`.
pub(crate) fn column_cards(board: &Board, column: usize) -> Vec<&BoardCard> {
    Column::ALL
        .get(column)
        .map(|c| board.column(*c).collect())
        .unwrap_or_default()
}

/// The cards a column shows and how many it hides (finished columns are
/// collapsed to the newest [`FINISHED_SHOWN`] unless `expanded`).
pub(crate) fn visible_cards(board: &Board, column: usize, expanded: bool) -> (Vec<&BoardCard>, usize) {
    let mut cards = column_cards(board, column);
    let finished = Column::ALL.get(column).is_some_and(|c| c.is_finished());
    if !finished || expanded || cards.len() <= FINISHED_SHOWN {
        return (cards, 0);
    }
    let hidden = cards.len() - FINISHED_SHOWN;
    cards.truncate(FINISHED_SHOWN);
    (cards, hidden)
}

impl Boards {
    pub(crate) fn is_expanded(&self, project: &str, column: usize) -> bool {
        self.expanded.contains(&(project.to_string(), column))
    }
}

impl App {
    /// The project (a key) whose board a board pane shows: a worktree shows
    /// its main project's (the board belongs to the project).
    pub(crate) fn board_project(&self, pane: &PaneRef) -> Option<String> {
        let index = self.machine_index(&pane.host)?;
        let project = match board_tab_project(&pane.id) {
            Some(project) => self.key_of(index, project),
            None => self.backed(pane)?,
        };
        Some(self.project_row(&project).and_then(|p| p.parent).unwrap_or(project))
    }

    /// A board request to the server of the board's project (a key).
    fn board_call(&self, project: &str, request: BoardRequest) -> Result<ServerResponse, String> {
        let (index, _) = self.target_of(project).ok_or("the project's machine is gone")?;
        let body = serde_json::to_string(&ServerRequest::Board {
            caller: Default::default(),
            request,
        })
        .map_err(|e| e.to_string())?;
        let answer = self.machines[index]
            .client
            .extension(&body, TIMEOUT)
            .map_err(|e| format!("{e:#}"))?;
        match serde_json::from_str::<ServerResponse>(&answer) {
            Ok(ServerResponse::Error { error }) => Err(error.message),
            Ok(response) => Ok(response),
            Err(e) => Err(format!("unexpected answer: {e}")),
        }
    }

    /// Ask the server for a project's board.
    pub(crate) fn fetch_board(&mut self, project: &str) {
        match self.board_call(
            project,
            BoardRequest::Show {
                project_id: Some(crate::projects::raw_id(project).to_string()),
            },
        ) {
            Ok(ServerResponse::Board { board }) => {
                self.boards.errors.remove(project);
                self.boards.boards.insert(project.to_string(), board);
            }
            Ok(_) => log::debug!("tui: unexpected answer to a board request"),
            Err(e) => {
                self.boards.errors.insert(project.to_string(), e);
            }
        }
    }

    /// The board of a pane, fetched the first time it is shown.
    pub(crate) fn board_of(&mut self, pane: &PaneRef) -> Option<(String, Option<Board>)> {
        let project = self.board_project(pane)?;
        if !self.boards.boards.contains_key(&project) && !self.boards.errors.contains_key(&project) {
            self.fetch_board(&project);
        }
        let board = self.boards.boards.get(&project).cloned();
        Some((project, board))
    }

    /// The server reported a change of a project's board: a shown board is
    /// asked again.
    pub(crate) fn board_changed(&mut self, project: &str) {
        if self.boards.boards.contains_key(project) || self.boards.errors.contains_key(project) {
            self.fetch_board(project);
        }
    }

    /// Change the board and show it as it is now.
    fn board_change(&mut self, project: &str, request: BoardRequest) {
        if let Err(e) = self.board_call(project, request) {
            self.say(format!("board: {e}"));
        }
        self.fetch_board(project);
    }

    /// The selected card of a board pane.
    fn selected_card(&self, pane: &PaneRef, project: &str, board: &Board) -> Option<BoardCard> {
        let (column, row) = self.boards.cursor.get(pane).copied().unwrap_or((0, 0));
        let (cards, _) = visible_cards(board, column, self.boards.is_expanded(project, column));
        cards.get(row).map(|c| (*c).clone())
    }

    /// A key in a focused board pane.
    pub(crate) fn board_key(&mut self, pane: &PaneRef, key: &KeyEvent) {
        let Some((project, Some(board))) = self.board_of(pane) else {
            return;
        };
        let (mut column, mut row) = self.boards.cursor.get(pane).copied().unwrap_or((0, 0));
        let selected = self.selected_card(pane, &project, &board);
        let command = match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                column = column.saturating_sub(1);
                None
            }
            KeyCode::Right | KeyCode::Char('l') => {
                column = (column + 1).min(Column::ALL.len() - 1);
                None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                row = row.saturating_sub(1);
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                row += 1;
                None
            }
            KeyCode::Esc => {
                self.boards.detail_open.remove(pane);
                None
            }
            KeyCode::Enter => {
                if !self.boards.detail_open.remove(pane) && selected.is_some() {
                    self.boards.detail_open.insert(pane.clone());
                }
                None
            }
            KeyCode::Char('n') => Some(BoardCommand::Plan),
            KeyCode::Char('e') => Some(BoardCommand::Edit),
            KeyCode::Char('b') => Some(BoardCommand::EditDescription),
            KeyCode::Char('K') => Some(BoardCommand::Up),
            KeyCode::Char('J') => Some(BoardCommand::Down),
            KeyCode::Char('d') | KeyCode::Delete => Some(BoardCommand::Delete),
            KeyCode::Char('H') => Some(BoardCommand::Hold),
            KeyCode::Char('s') => Some(BoardCommand::Stop),
            KeyCode::Char('c') => Some(BoardCommand::Cancel),
            KeyCode::Char('p') => Some(BoardCommand::PauseQueue),
            KeyCode::Char('R') => Some(BoardCommand::Retry),
            KeyCode::Char('g') => Some(BoardCommand::ShowPane),
            KeyCode::Char('a') => Some(BoardCommand::ToggleMore(column)),
            KeyCode::Char('r') => Some(BoardCommand::Reload),
            _ => None,
        };
        if let Some(command) = command {
            self.boards.cursor.insert(pane.clone(), (column, row));
            self.board_command(pane, command);
            return;
        }
        // Keep the selection on a card of the column.
        let rows = self
            .boards
            .boards
            .get(&project)
            .map(|b| visible_cards(b, column, self.boards.is_expanded(&project, column)).0.len())
            .unwrap_or(0);
        row = row.min(rows.saturating_sub(1));
        self.boards.cursor.insert(pane.clone(), (column, row));
    }

    /// A click on a card of a board pane.
    pub(crate) fn board_click(&mut self, pane: &PaneRef, column: usize, row: usize) {
        self.boards.cursor.insert(pane.clone(), (column, row));
    }

    /// Carry out a board command on the selected card (or the board), the
    /// same for its key and its menu entry.
    pub(crate) fn board_command(&mut self, pane: &PaneRef, command: BoardCommand) {
        let Some((project, Some(board))) = self.board_of(pane) else {
            return;
        };
        let (column, row) = self.boards.cursor.get(pane).copied().unwrap_or((0, 0));
        let selected = self.selected_card(pane, &project, &board);
        let planned_ticket = selected
            .as_ref()
            .filter(|c| c.column == Column::Planned)
            .and_then(|c| c.ticket_id.clone());
        let task = selected.as_ref().and_then(|c| c.task_id.clone());
        let column_of = selected.as_ref().map(|c| c.column);
        match command {
            BoardCommand::Plan => {
                self.mode = Mode::Prompt {
                    purpose: Prompt::BoardAdd(project),
                    field: TextField::default(),
                };
            }
            // The app's editor: the title, then the description.
            BoardCommand::Edit => {
                if let (Some(ticket), Some(card)) = (planned_ticket, &selected) {
                    self.mode = Mode::Prompt {
                        purpose: Prompt::BoardRename(project, ticket),
                        field: TextField::with_text(&card.title),
                    };
                }
            }
            BoardCommand::EditDescription => {
                if let (Some(ticket), Some(card)) = (planned_ticket, &selected) {
                    self.mode = Mode::Prompt {
                        purpose: Prompt::BoardBody(project, ticket),
                        field: TextField::with_text(&card.body),
                    };
                }
            }
            BoardCommand::Up | BoardCommand::Down => {
                if let Some(ticket) = planned_ticket {
                    let target = if command == BoardCommand::Up { row.saturating_sub(1) } else { row + 1 };
                    if target != row && target < column_cards(&board, 0).len() {
                        self.board_change(&project, BoardRequest::Move { ticket_id: ticket, index: target });
                        self.boards.cursor.insert(pane.clone(), (column, target));
                    }
                }
            }
            BoardCommand::Delete => {
                if let Some(ticket) = planned_ticket {
                    self.board_change(&project, BoardRequest::Remove { ticket_id: ticket });
                }
            }
            BoardCommand::Hold => {
                if let (Some(ticket), Some(card)) = (planned_ticket, &selected) {
                    let hold = !card.on_hold;
                    self.board_change(&project, BoardRequest::Hold { ticket_id: ticket, hold });
                }
            }
            BoardCommand::Stop => match (column_of, task) {
                (Some(Column::Running), Some(task_id)) => self.board_change(&project, BoardRequest::Stop { task_id }),
                _ => self.say("s stops the worker of a running card"),
            },
            BoardCommand::Cancel => match (column_of, task) {
                (Some(Column::Queued), Some(task_id)) => self.board_change(&project, BoardRequest::Cancel { task_id }),
                _ => self.say("c cancels a queued card"),
            },
            BoardCommand::PauseQueue => match (&selected, column_of) {
                (Some(card), Some(Column::Queued | Column::Running)) => {
                    if let Some(worker_id) = card.worker_id.clone() {
                        let paused = !board.queue_paused(card);
                        self.board_change(&project, BoardRequest::Pause { worker_id, paused });
                    }
                }
                _ => self.say("p pauses the queue of a queued or running card's worker"),
            },
            BoardCommand::Retry => match (&selected, task) {
                (Some(card), Some(task_id)) if card.can_retry() => {
                    self.board_change(&project, BoardRequest::Retry { task_id, index: None })
                }
                _ => self.say("R plans a failed or cancelled card again"),
            },
            BoardCommand::ShowPane => {
                let terminal = selected
                    .as_ref()
                    .and_then(|c| c.worker_id.as_deref())
                    .and_then(|w| board.run(w))
                    .filter(|r| r.process_state.is_live() && !r.terminal_id.is_empty())
                    .map(|r| r.terminal_id.clone());
                match terminal {
                    Some(pane_id) => {
                        let index = self.target_of(&project).map(|(index, _)| index);
                        let focused = index
                            .ok_or_else(|| "the project's machine is gone".to_string())
                            .and_then(|index| self.pane_op(index, notmux_layout::shared::PaneOp::Focus { pane: pane_id }));
                        if let Err(e) = focused {
                            self.say(format!("board: {e}"));
                        }
                    }
                    None => self.say("this card has no live worker pane"),
                }
            }
            // The app's drop of a planned ticket on a worker's card.
            BoardCommand::QueueOn(worker_id) => {
                if let Some(ticket) = planned_ticket {
                    self.board_change(
                        &project,
                        BoardRequest::Assign {
                            ticket_id: ticket,
                            worker_id,
                            request_id: uuid::Uuid::new_v4().to_string(),
                        },
                    );
                }
            }
            BoardCommand::ToggleMore(column) => {
                let entry = (project, column);
                if !self.boards.expanded.remove(&entry) {
                    self.boards.expanded.insert(entry);
                }
            }
            BoardCommand::Reload => self.fetch_board(&project),
        }
    }

    /// The menu of a card (right click): the app's card actions with its
    /// names, and the workers a planned ticket can be queued on (the app
    /// drops it on their cards).
    pub(crate) fn board_card_menu(&mut self, pane: &PaneRef, column: usize, row: usize) -> Option<(String, Vec<(String, MenuAction)>)> {
        self.boards.cursor.insert(pane.clone(), (column, row));
        let (project, board) = self.board_of(pane)?;
        let board = board?;
        let card = self.selected_card(pane, &project, &board)?;
        let mut items: Vec<(String, MenuAction)> = card_actions(&card, &board)
            .into_iter()
            .map(|(label, command)| (label.to_string(), MenuAction::Board(pane.clone(), command)))
            .collect();
        if card.column == Column::Planned {
            let mut workers: Vec<(String, String)> = Vec::new();
            for queued in board.column(Column::Queued).chain(board.column(Column::Running)) {
                if let (Some(id), Some(name)) = (&queued.worker_id, &queued.worker_name)
                    && !workers.iter().any(|(w, _)| w == id)
                {
                    workers.push((id.clone(), name.clone()));
                }
            }
            items.extend(workers.into_iter().map(|(id, name)| {
                (format!("Queue on {name}"), MenuAction::Board(pane.clone(), BoardCommand::QueueOn(id)))
            }));
        }
        Some((card.title.clone(), items))
    }

    /// The menu of a column (right click on it outside the cards): the
    /// app's `+`, reload and "Show more".
    pub(crate) fn board_column_menu(&mut self, pane: &PaneRef, column: usize) -> Option<(String, Vec<(String, MenuAction)>)> {
        let (project, board) = self.board_of(pane)?;
        let kind = Column::ALL.get(column).copied()?;
        let mut items = vec![("Plan a ticket".to_string(), MenuAction::Board(pane.clone(), BoardCommand::Plan))];
        if let Some(board) = board
            && kind.is_finished()
        {
            let (_, hidden) = visible_cards(&board, column, self.boards.is_expanded(&project, column));
            if hidden > 0 {
                items.push((format!("Show {hidden} more"), MenuAction::Board(pane.clone(), BoardCommand::ToggleMore(column))));
            } else if self.boards.is_expanded(&project, column) {
                items.push(("Show fewer".to_string(), MenuAction::Board(pane.clone(), BoardCommand::ToggleMore(column))));
            }
        }
        items.push(("Reload the board".to_string(), MenuAction::Board(pane.clone(), BoardCommand::Reload)));
        Some((kind.title().to_string(), items))
    }

    /// The prompt for a board ticket was answered.
    pub(crate) fn board_prompt_done(&mut self, purpose: Prompt, text: String) {
        match purpose {
            Prompt::BoardAdd(project) if !text.is_empty() => self.board_change(
                &project.clone(),
                BoardRequest::Add {
                    project_id: Some(crate::projects::raw_id(&project).to_string()),
                    title: text,
                    body: String::new(),
                    index: None,
                    ticket_id: None,
                },
            ),
            // The app's editor: the title, then the description.
            Prompt::BoardRename(project, ticket) if !text.is_empty() => {
                let body = self
                    .boards
                    .boards
                    .get(&project)
                    .and_then(|b| b.cards.iter().find(|c| c.ticket_id.as_deref() == Some(ticket.as_str())))
                    .map(|c| c.body.clone())
                    .unwrap_or_default();
                self.board_change(
                    &project,
                    BoardRequest::Edit {
                        ticket_id: ticket.clone(),
                        title: Some(text),
                        body: None,
                    },
                );
                self.mode = Mode::Prompt {
                    purpose: Prompt::BoardBody(project, ticket),
                    field: TextField::with_text(&body),
                };
            }
            // An empty description is allowed: the title is the task then.
            Prompt::BoardBody(project, ticket) => self.board_change(
                &project,
                BoardRequest::Edit {
                    ticket_id: ticket,
                    title: None,
                    body: Some(text),
                },
            ),
            _ => {}
        }
    }

    /// Switch the focused project between its terminals tab and its board
    /// tab (the app's board button).
    pub(crate) fn open_board(&mut self) {
        let Some(focus) = self.focused() else {
            self.say("no project to show the board of");
            return;
        };
        if board_tab_project(&focus.id).is_some() {
            self.leave_board_tab(&focus);
            return;
        }
        let Some((w, _)) = self.layout.locate(&focus) else {
            return;
        };
        // Every listed NotMux project has the board (a worktree its main
        // project's): also one without terminals or opened here first,
        // which the mirrored layout gave no board tab.
        let machine = self.machine_index(&focus.host);
        let project = self.layout.workspaces[w].project.clone().filter(|key| {
            self.project_row(key).is_some() && self.target_of(key).map(|(index, _)| index) == machine
        });
        let Some(project) = project else {
            self.say("the board belongs to a listed NotMux project");
            return;
        };
        let board = board_tab_pane(&focus.host, crate::projects::raw_id(&project));
        if self.layout.locate(&board).is_none() {
            let ws = &mut self.layout.workspaces[w];
            if let Some(tab) = ws.tabs.first_mut()
                && !tab.named
            {
                tab.name = TERMINALS_TAB.into();
                tab.named = true;
            }
            ws.tabs.push(crate::layout::Tab {
                name: BOARD_TAB.into(),
                named: true,
                root: crate::layout::Node::leaf(board.clone()),
                focus: board.clone(),
                zoom: false,
            });
        }
        self.remember_focus();
        self.layout.focus(&board);
        self.layout_changed();
    }

    /// From a board tab back to its workspace's terminals tab.
    pub(crate) fn leave_board_tab(&mut self, board: &PaneRef) {
        let Some((w, _)) = self.layout.locate(board) else {
            return;
        };
        let Some(focus) = self.layout.workspaces[w].tabs.first().map(|t| t.focus.clone()) else {
            return;
        };
        if focus == *board {
            return;
        }
        self.layout.focus(&focus);
        self.layout_changed();
    }
}

/// Pane id prefix of a project's board tab. The tab is this client's own:
/// it never goes to the server's tree.
const BOARD_TAB_PREFIX: &str = "board-tab:";

/// The names of an app project's two tabs (the app shows the same board
/// behind its title-bar button).
pub(crate) const TERMINALS_TAB: &str = "Terminals";
pub(crate) const BOARD_TAB: &str = "Board";

/// The pane of a project's board tab.
pub(crate) fn board_tab_pane(host: &str, project: &str) -> PaneRef {
    PaneRef {
        host: host.to_string(),
        id: format!("{BOARD_TAB_PREFIX}{project}"),
    }
}

/// The project of a board tab's pane id; `None` for any other pane.
pub(crate) fn board_tab_project(id: &str) -> Option<&str> {
    id.strip_prefix(BOARD_TAB_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::first_shown;

    /// The wheel scrolls a full column (not past its last card); a new
    /// selection brings its card into view, an old one does not pull back.
    #[test]
    fn a_full_column_scrolls_and_follows_a_new_selection() {
        // 10 cards, room for 4: the wheel's offset stops at the last page.
        assert_eq!(first_shown(3, 10, 4, None, false), 3);
        assert_eq!(first_shown(50, 10, 4, None, false), 6);
        // Scrolled away from the selected card: it stays scrolled.
        assert_eq!(first_shown(5, 10, 4, Some(0), false), 5);
        // A new selection below or above the view scrolls to it.
        assert_eq!(first_shown(0, 10, 4, Some(8), true), 5);
        assert_eq!(first_shown(5, 10, 4, Some(2), true), 2);
        // Fewer cards than room: nothing to scroll.
        assert_eq!(first_shown(2, 3, 4, None, false), 0);
    }
}
