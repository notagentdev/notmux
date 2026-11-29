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
    /// The project whose board a board pane shows.
    pub(crate) fn board_project(&self, pane: &PaneRef) -> Option<String> {
        if let Some(project) = board_tab_project(&pane.id) {
            return Some(project.to_string());
        }
        self.backed(pane)
    }

    fn board_call(&self, request: BoardRequest) -> Result<ServerResponse, String> {
        let index = self.local_index().ok_or("no local server")?;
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
        match self.board_call(BoardRequest::Show {
            project_id: Some(project.to_string()),
        }) {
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
        if let Err(e) = self.board_call(request) {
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
        let planned_count = column_cards(&board, 0).len();
        let selected = self.selected_card(pane, &project, &board);
        let planned_ticket = selected
            .as_ref()
            .filter(|c| c.column == Column::Planned)
            .and_then(|c| c.ticket_id.clone());
        let task = selected.as_ref().and_then(|c| c.task_id.clone());
        let column_of = selected.as_ref().map(|c| c.column);
        match key.code {
            KeyCode::Left | KeyCode::Char('h') => column = column.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => column = (column + 1).min(Column::ALL.len() - 1),
            KeyCode::Up | KeyCode::Char('k') => row = row.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => row += 1,
            KeyCode::Esc => {
                self.boards.detail_open.remove(pane);
            }
            KeyCode::Enter => {
                if !self.boards.detail_open.remove(pane) && selected.is_some() {
                    self.boards.detail_open.insert(pane.clone());
                }
            }
            KeyCode::Char('n') => {
                self.mode = Mode::Prompt {
                    purpose: Prompt::BoardAdd(project),
                    field: TextField::default(),
                };
                return;
            }
            KeyCode::Char('e') => {
                if let (Some(ticket), Some(card)) = (planned_ticket, &selected) {
                    self.mode = Mode::Prompt {
                        purpose: Prompt::BoardRename(project, ticket),
                        field: TextField::with_text(&card.title),
                    };
                }
                return;
            }
            KeyCode::Char('b') => {
                if let (Some(ticket), Some(card)) = (planned_ticket, &selected) {
                    self.mode = Mode::Prompt {
                        purpose: Prompt::BoardBody(project, ticket),
                        field: TextField::with_text(&card.body),
                    };
                }
                return;
            }
            KeyCode::Char('K') | KeyCode::Char('J') => {
                if let Some(ticket) = planned_ticket {
                    let up = key.code == KeyCode::Char('K');
                    let target = if up { row.saturating_sub(1) } else { row + 1 };
                    if target != row && target < planned_count {
                        self.board_change(&project, BoardRequest::Move { ticket_id: ticket, index: target });
                        row = target;
                    }
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(ticket) = planned_ticket {
                    self.board_change(&project, BoardRequest::Remove { ticket_id: ticket });
                }
            }
            KeyCode::Char('H') => {
                if let (Some(ticket), Some(card)) = (planned_ticket, &selected) {
                    let hold = !card.on_hold;
                    self.board_change(&project, BoardRequest::Hold { ticket_id: ticket, hold });
                }
            }
            KeyCode::Char('s') => match (column_of, task) {
                (Some(Column::Running), Some(task_id)) => self.board_change(&project, BoardRequest::Stop { task_id }),
                _ => self.say("s stops the worker of a running card"),
            },
            KeyCode::Char('c') => match (column_of, task) {
                (Some(Column::Queued), Some(task_id)) => self.board_change(&project, BoardRequest::Cancel { task_id }),
                _ => self.say("c cancels a queued card"),
            },
            KeyCode::Char('p') => match (&selected, column_of) {
                (Some(card), Some(Column::Queued | Column::Running)) => {
                    if let Some(worker_id) = card.worker_id.clone() {
                        let paused = !board.queue_paused(card);
                        self.board_change(&project, BoardRequest::Pause { worker_id, paused });
                    }
                }
                _ => self.say("p pauses the queue of a queued or running card's worker"),
            },
            KeyCode::Char('R') => match (&selected, task) {
                (Some(card), Some(task_id)) if card.can_retry() => {
                    self.board_change(&project, BoardRequest::Retry { task_id, index: None })
                }
                _ => self.say("R plans a failed or cancelled card again"),
            },
            KeyCode::Char('g') => {
                let terminal = selected
                    .as_ref()
                    .and_then(|c| c.worker_id.as_deref())
                    .and_then(|w| board.run(w))
                    .filter(|r| r.process_state.is_live() && !r.terminal_id.is_empty())
                    .map(|r| r.terminal_id.clone());
                match terminal {
                    Some(pane_id) => {
                        if let Err(e) = self.pane_op(notmux_layout::shared::PaneOp::Focus { pane: pane_id }) {
                            self.say(format!("board: {e}"));
                        }
                        return;
                    }
                    None => self.say("this card has no live worker pane"),
                }
            }
            KeyCode::Char('a') => {
                let entry = (project.clone(), column);
                if !self.boards.expanded.remove(&entry) {
                    self.boards.expanded.insert(entry);
                }
            }
            KeyCode::Char('r') => self.fetch_board(&project),
            _ => {}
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

    /// The prompt for a board ticket was answered.
    pub(crate) fn board_prompt_done(&mut self, purpose: Prompt, text: String) {
        match purpose {
            Prompt::BoardAdd(project) if !text.is_empty() => self.board_change(
                &project.clone(),
                BoardRequest::Add {
                    project_id: Some(project),
                    title: text,
                    body: String::new(),
                    index: None,
                },
            ),
            Prompt::BoardRename(project, ticket) if !text.is_empty() => self.board_change(
                &project,
                BoardRequest::Edit {
                    ticket_id: ticket,
                    title: Some(text),
                    body: None,
                },
            ),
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
        let Some(project) = self.backed(&focus) else {
            self.say("the board belongs to a project of this machine");
            return;
        };
        let board = board_tab_pane(&focus.host, &project);
        if self.layout.locate(&board).is_none() {
            self.say("this workspace has no board (only the app's projects do)");
            return;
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
