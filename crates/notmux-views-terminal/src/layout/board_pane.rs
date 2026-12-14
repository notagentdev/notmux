//! The kanban board pane: a project's orchestration (planned tickets,
//! queued, running, done, failed and cancelled assignments) as columns,
//! rendered as a `LayoutNode::Board` leaf that drags and splits like a
//! terminal pane.
//!
//! The boards themselves live in the session server. [`Boards`] (a global
//! entity) holds the boards the app received and the requests panes queue;
//! the app sends those requests and stores the answers.

use crate::simple_input::{SimpleInput, SimpleInputState};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_component::tooltip::Tooltip;
use notmux_core::board::{Board, BoardCard, BoardRequest, Column};
use notmux_core::orchestration::{Outcome, RunRole};
use notmux_files::theme::theme;
use notmux_ui::theme::with_alpha;
use notmux_ui::tokens::{ui_text_md, ui_text_sm, ui_text_xs};
use notmux_workspace::state::Workspace;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

/// Finished columns show this many cards until "show all".
const FINISHED_SHOWN: usize = 10;

/// The boards the app knows and the requests waiting to be sent.
#[derive(Default)]
pub struct Boards {
    boards: HashMap<String, Board>,
    errors: HashMap<String, String>,
    /// Requests with the project they are about.
    pending: VecDeque<(String, BoardRequest)>,
    /// Projects with an open board pane: their boards are kept current.
    watched: HashSet<String>,
    /// Projects whose board pane should be shown (opened when there is none).
    open: Vec<String>,
    /// Terminals to show and focus (a worker's pane, from a card).
    focus: Vec<String>,
    /// The project whose board covers the whole middle instead of the
    /// project columns (the board belongs to the project, its worktrees
    /// included).
    center: Option<String>,
}

/// The app's [`Boards`].
pub struct GlobalBoards(pub Entity<Boards>);

impl Global for GlobalBoards {}

impl Boards {
    pub fn board(&self, project_id: &str) -> Option<&Board> {
        self.boards.get(project_id)
    }

    pub fn error(&self, project_id: &str) -> Option<&str> {
        self.errors.get(project_id).map(String::as_str)
    }

    pub fn is_watched(&self, project_id: &str) -> bool {
        self.watched.contains(project_id)
    }

    /// The project whose board covers the middle.
    pub fn center(&self) -> Option<&str> {
        self.center.as_deref()
    }

    /// Show a project's board over the middle (`None`: the columns again).
    /// The board is asked for here, on the click: a request queued while
    /// the pane first renders would wait for the next event.
    pub fn set_center(&mut self, project_id: Option<String>, cx: &mut Context<Self>) {
        if self.center != project_id {
            if let Some(id) = &project_id {
                self.watch(id, cx);
            }
            self.center = project_id;
            cx.notify();
        }
    }

    /// Show the project's board over the middle, or the columns when it is
    /// shown already.
    pub fn toggle_center(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let next = (self.center() != Some(project_id)).then(|| project_id.to_string());
        self.set_center(next, cx);
    }

    /// Keep a project's board current; asks for it the first time.
    pub fn watch(&mut self, project_id: &str, cx: &mut Context<Self>) {
        if self.watched.insert(project_id.to_string()) {
            self.refresh(project_id, cx);
        }
    }

    /// Ask the server for a project's board again.
    pub fn refresh(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let entry = (
            project_id.to_string(),
            BoardRequest::Show {
                project_id: Some(project_id.to_string()),
            },
        );
        if !self.pending.contains(&entry) {
            self.pending.push_back(entry);
            cx.notify();
        }
    }

    /// Queue a change of a project's board; the app sends it and refreshes
    /// the board.
    pub fn request(&mut self, project_id: &str, request: BoardRequest, cx: &mut Context<Self>) {
        self.errors.remove(project_id);
        self.pending.push_back((project_id.to_string(), request));
        cx.notify();
    }

    /// The requests to send now (the app drains them).
    pub fn take_pending(&mut self) -> Vec<(String, BoardRequest)> {
        self.pending.drain(..).collect()
    }

    /// Show a project's board pane (the "Open Board" action); the server
    /// opens one beside the focused pane when the project has none.
    pub fn open(&mut self, project_id: &str, cx: &mut Context<Self>) {
        self.open.push(project_id.to_string());
        cx.notify();
    }

    pub fn take_open(&mut self) -> Vec<String> {
        std::mem::take(&mut self.open)
    }

    /// Show and focus a terminal pane.
    pub fn focus_pane(&mut self, terminal_id: &str, cx: &mut Context<Self>) {
        self.focus.push(terminal_id.to_string());
        cx.notify();
    }

    pub fn take_focus(&mut self) -> Vec<String> {
        std::mem::take(&mut self.focus)
    }

    pub fn set_board(&mut self, board: Board, cx: &mut Context<Self>) {
        self.errors.remove(&board.project_id);
        self.boards.insert(board.project_id.clone(), board);
        cx.notify();
    }

    pub fn set_error(&mut self, project_id: &str, message: String, cx: &mut Context<Self>) {
        self.errors.insert(project_id.to_string(), message);
        cx.notify();
    }
}

/// What the editor edits.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Editing {
    /// A new ticket.
    New,
    /// A planned ticket, by id.
    Ticket(String),
}

/// What a card offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardAction {
    Up,
    Down,
    Edit,
    Hold,
    Release,
    Delete,
    Stop,
    Cancel,
    PauseQueue,
    ResumeQueue,
    Retry,
    ShowPane,
}

impl CardAction {
    fn label(self) -> &'static str {
        match self {
            CardAction::Up => "Up",
            CardAction::Down => "Down",
            CardAction::Edit => "Edit",
            CardAction::Hold => "Hold",
            CardAction::Release => "Release",
            CardAction::Delete => "Delete",
            CardAction::Stop => "Stop worker",
            CardAction::Cancel => "Cancel",
            CardAction::PauseQueue => "Pause queue",
            CardAction::ResumeQueue => "Resume queue",
            CardAction::Retry => "Retry",
            CardAction::ShowPane => "Show pane",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            CardAction::Up => "icons/chevron-up.svg",
            CardAction::Down => "icons/chevron-down.svg",
            CardAction::Edit => "icons/edit.svg",
            CardAction::Hold => "icons/lock.svg",
            CardAction::Release => "icons/play.svg",
            CardAction::Delete => "icons/trash.svg",
            CardAction::Stop => "icons/stop.svg",
            CardAction::Cancel => "icons/close.svg",
            CardAction::PauseQueue => "icons/pause.svg",
            CardAction::ResumeQueue => "icons/play.svg",
            CardAction::Retry => "icons/refresh.svg",
            CardAction::ShowPane => "icons/focus.svg",
        }
    }

    /// Destructive actions are tinted red.
    fn is_destructive(self) -> bool {
        matches!(self, CardAction::Delete | CardAction::Stop | CardAction::Cancel)
    }
}

/// The actions of a card, all of them (the detail panel) or the main ones
/// (the card's hover row).
fn card_actions(card: &BoardCard, board: &Board, all: bool) -> Vec<CardAction> {
    let paused = board.queue_paused(card);
    let pause = if paused {
        CardAction::ResumeQueue
    } else {
        CardAction::PauseQueue
    };
    let worker_live = card
        .worker_id
        .as_deref()
        .and_then(|w| board.run(w))
        .is_some_and(|r| r.process_state.is_live() && !r.terminal_id.is_empty());
    let hold = if card.on_hold {
        CardAction::Release
    } else {
        CardAction::Hold
    };
    let mut actions = match card.column {
        Column::Planned if all => vec![CardAction::Edit, hold, CardAction::Up, CardAction::Down, CardAction::Delete],
        Column::Planned => vec![CardAction::Edit, hold, CardAction::Delete],
        Column::Queued => vec![pause, CardAction::Cancel],
        Column::Running => vec![pause, CardAction::Stop],
        Column::Done => vec![],
        Column::Failed | Column::Cancelled => vec![CardAction::Retry],
    };
    if worker_live {
        actions.insert(0, CardAction::ShowPane);
    }
    actions
}

/// A card's key: its task id (handed out) or ticket id (planned).
fn card_key(card: &BoardCard) -> Option<&str> {
    card.task_id.as_deref().or(card.ticket_id.as_deref())
}

/// The payload of a dragged planned ticket.
#[derive(Clone)]
struct CardDrag {
    ticket_id: String,
    title: String,
}

/// The ghost shown while a ticket is dragged.
struct CardDragView {
    title: String,
}

impl Render for CardDragView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div()
            .max_w(px(260.0))
            .px(px(10.0))
            .py(px(6.0))
            .bg(with_alpha(t.bg_secondary, 0.95))
            .border_1()
            .border_color(rgb(t.border_active))
            .rounded(px(6.0))
            .shadow_xl()
            .truncate()
            .text_size(ui_text_md(cx))
            .text_color(rgb(t.text_primary))
            .child(self.title.clone())
    }
}

/// The time line of a card, now.
fn card_time(card: &BoardCard) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    card.time_label(now)
}

pub struct BoardPane {
    workspace: Entity<Workspace>,
    project_id: String,
    slot_id: String,
    /// The selected card: its ticket id or task id.
    selected: Option<String>,
    editing: Option<Editing>,
    title_input: Entity<SimpleInputState>,
    body_input: Entity<SimpleInputState>,
    /// Finished columns shown in full.
    expanded: HashSet<Column>,
    /// Room kept free left and right of the header (the window chrome that
    /// floats over the board shown over the middle).
    header_insets: (f32, f32),
    _observe: Subscription,
    /// Redraws running cards every second (their running time).
    _ticker: Task<()>,
}

impl BoardPane {
    pub fn new(workspace: Entity<Workspace>, project_id: String, slot_id: String, cx: &mut Context<Self>) -> Self {
        let title_input = cx.new(|cx| SimpleInputState::new(cx).placeholder("Title"));
        let body_input = cx.new(|cx| {
            SimpleInputState::new(cx)
                .placeholder("Description: what the worker has to do (optional)")
                .multiline()
        });
        let observe = match cx.try_global::<GlobalBoards>().map(|g| g.0.clone()) {
            Some(boards) => {
                // After the frame: the pane is made while the window draws,
                // and a notify then reaches no observer (the app's sync), so
                // the board would not be asked for until some later event.
                let project = project_id.clone();
                let watched = boards.clone();
                cx.defer(move |cx| watched.update(cx, |b, cx| b.watch(&project, cx)));
                cx.observe(&boards, |_, _, cx| cx.notify())
            }
            None => cx.observe(&workspace, |_, _, _| {}),
        };
        let ticker = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.has_running(cx) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Self {
            workspace,
            project_id,
            slot_id,
            selected: None,
            editing: None,
            title_input,
            body_input,
            expanded: HashSet::new(),
            header_insets: (0.0, 0.0),
            _observe: observe,
            _ticker: ticker,
        }
    }

    /// Keep `left` and `right` pixels of the header free (the window's
    /// traffic lights and title-bar buttons over the board over the
    /// middle, as the column title bars do).
    pub fn set_header_insets(&mut self, left: f32, right: f32, cx: &mut Context<Self>) {
        if self.header_insets != (left, right) {
            self.header_insets = (left, right);
            cx.notify();
        }
    }

    pub fn slot_id(&self) -> &str {
        &self.slot_id
    }

    fn boards(cx: &App) -> Option<Entity<Boards>> {
        cx.try_global::<GlobalBoards>().map(|g| g.0.clone())
    }

    fn current_board(&self, cx: &App) -> Option<Board> {
        Self::boards(cx).and_then(|b| b.read(cx).board(&self.project_id).cloned())
    }

    fn has_running(&self, cx: &App) -> bool {
        Self::boards(cx)
            .and_then(|b| b.read(cx).board(&self.project_id).map(|board| board.column(Column::Running).next().is_some()))
            .unwrap_or(false)
    }

    fn send(&self, request: BoardRequest, cx: &mut Context<Self>) {
        if let Some(boards) = Self::boards(cx) {
            let project = self.project_id.clone();
            boards.update(cx, |b, cx| b.request(&project, request, cx));
        }
    }

    fn start_editing(&mut self, editing: Editing, title: String, body: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = Some(editing);
        self.title_input.update(cx, |input, cx| {
            input.set_value(title, cx);
            input.select_all(cx);
        });
        self.body_input.update(cx, |input, cx| input.set_value(body, cx));
        let handle = self.title_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn commit_editing(&mut self, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx).value().trim().to_string();
        let body = self.body_input.read(cx).value().trim_end().to_string();
        if title.is_empty() {
            return;
        }
        let Some(editing) = self.editing.take() else {
            return;
        };
        let request = match editing {
            Editing::New => BoardRequest::Add {
                project_id: Some(self.project_id.clone()),
                title,
                body,
                index: None,
                ticket_id: None,
            },
            Editing::Ticket(ticket_id) => BoardRequest::Edit {
                ticket_id,
                title: Some(title),
                body: Some(body),
            },
        };
        self.send(request, cx);
        cx.notify();
    }

    fn cancel_editing(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        cx.notify();
    }

    /// Move a planned ticket by `delta` places.
    fn move_ticket(&mut self, board: &Board, ticket_id: &str, delta: isize, cx: &mut Context<Self>) {
        let planned: Vec<&BoardCard> = board.column(Column::Planned).collect();
        let Some(index) = planned.iter().position(|c| c.ticket_id.as_deref() == Some(ticket_id)) else {
            return;
        };
        let target = index as isize + delta;
        if target < 0 || target as usize >= planned.len() {
            return;
        }
        self.send(
            BoardRequest::Move {
                ticket_id: ticket_id.to_string(),
                index: target as usize,
            },
            cx,
        );
    }

    fn run_action(&mut self, action: CardAction, card: &BoardCard, window: &mut Window, cx: &mut Context<Self>) {
        let Some(board) = self.current_board(cx) else {
            return;
        };
        let ticket = card.ticket_id.clone().unwrap_or_default();
        let task = card.task_id.clone().unwrap_or_default();
        let worker = card.worker_id.clone().unwrap_or_default();
        match action {
            CardAction::Up => self.move_ticket(&board, &ticket, -1, cx),
            CardAction::Down => self.move_ticket(&board, &ticket, 1, cx),
            CardAction::Edit => {
                self.start_editing(Editing::Ticket(ticket), card.title.clone(), card.body.clone(), window, cx)
            }
            CardAction::Hold | CardAction::Release => self.send(
                BoardRequest::Hold {
                    ticket_id: ticket,
                    hold: action == CardAction::Hold,
                },
                cx,
            ),
            CardAction::Delete => {
                self.send(BoardRequest::Remove { ticket_id: ticket }, cx);
                self.selected = None;
            }
            CardAction::Stop => self.send(BoardRequest::Stop { task_id: task }, cx),
            CardAction::Cancel => self.send(BoardRequest::Cancel { task_id: task }, cx),
            CardAction::PauseQueue | CardAction::ResumeQueue => self.send(
                BoardRequest::Pause {
                    worker_id: worker,
                    paused: action == CardAction::PauseQueue,
                },
                cx,
            ),
            CardAction::Retry => self.send(BoardRequest::Retry { task_id: task, index: None }, cx),
            CardAction::ShowPane => {
                let terminal = board.run(&worker).map(|r| r.terminal_id.clone()).unwrap_or_default();
                if !terminal.is_empty()
                    && let Some(boards) = Self::boards(cx)
                {
                    // The pane shows among the columns: leave the board.
                    boards.update(cx, |b, cx| {
                        b.set_center(None, cx);
                        b.focus_pane(&terminal, cx);
                    });
                }
            }
        }
        cx.notify();
    }

    /// A planned ticket was dropped on a card: reorder before a planned
    /// card, or queue it on the worker of a queued or running card.
    fn drop_on_card(&mut self, drag: &CardDrag, target: &BoardCard, board: &Board, cx: &mut Context<Self>) {
        match target.column {
            Column::Planned => {
                if target.ticket_id.as_deref() == Some(drag.ticket_id.as_str()) {
                    return;
                }
                let Some(index) = board
                    .column(Column::Planned)
                    .filter(|c| c.ticket_id.as_deref() != Some(drag.ticket_id.as_str()))
                    .position(|c| c.ticket_id == target.ticket_id)
                else {
                    return;
                };
                self.send(
                    BoardRequest::Move {
                        ticket_id: drag.ticket_id.clone(),
                        index,
                    },
                    cx,
                );
            }
            Column::Queued | Column::Running => {
                if let Some(worker_id) = target.worker_id.clone() {
                    self.send(
                        BoardRequest::Assign {
                            ticket_id: drag.ticket_id.clone(),
                            worker_id,
                            request_id: uuid::Uuid::new_v4().to_string(),
                        },
                        cx,
                    );
                }
            }
            _ => {}
        }
    }

    /// The color of a column (its dot, badge and card accents).
    fn column_color(column: Column, cx: &App) -> u32 {
        let t = theme(cx);
        match column {
            Column::Planned => t.text_secondary,
            Column::Queued => t.term_yellow,
            Column::Running => t.term_blue,
            Column::Done => t.success,
            Column::Failed => t.error,
            Column::Cancelled => t.text_muted,
        }
    }

    fn icon_button(
        id: SharedString,
        action: CardAction,
        with_label: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let t = theme(cx);
        let color = if action.is_destructive() { t.error } else { t.text_secondary };
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(if with_label { 8.0 } else { 4.0 }))
            .py(px(if with_label { 3.0 } else { 4.0 }))
            .rounded(px(4.0))
            .cursor_pointer()
            .when(with_label, |d| d.border_1().border_color(rgb(t.border)))
            .hover(move |s| s.bg(rgb(t.bg_hover)))
            .child(svg().path(action.icon()).size(px(12.0)).text_color(rgb(color)))
            .when(with_label, |d| {
                d.child(
                    div()
                        .text_size(ui_text_sm(cx))
                        .text_color(rgb(if action.is_destructive() { t.error } else { t.text_primary }))
                        .child(action.label()),
                )
            })
            .when(!with_label, |d| {
                d.tooltip(move |window, cx| Tooltip::new(action.label()).build(window, cx))
            })
    }

    fn render_card(&self, card: &BoardCard, board: &Board, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let key = card_key(card).map(str::to_string).unwrap_or_default();
        let selected = !key.is_empty() && Some(&key) == self.selected.as_ref();
        let accent = Self::column_color(card.column, cx);
        let group = SharedString::from(format!("board-card-{key}"));
        let paused = board.queue_paused(card) && matches!(card.column, Column::Queued | Column::Running);

        let actions: Vec<AnyElement> = card_actions(card, board, false)
            .into_iter()
            .map(|action| {
                let card = card.clone();
                Self::icon_button(SharedString::from(format!("{key}-{action:?}")), action, false, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.run_action(action, &card, window, cx);
                    }))
                    .into_any_element()
            })
            .collect();

        let worker_chip = card.worker_name.clone().map(|name| {
            div()
                .flex()
                .items_center()
                .gap(px(3.0))
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(rgb(t.bg_secondary))
                .max_w(px(140.0))
                .child(svg().path("icons/terminal.svg").size(px(10.0)).text_color(rgb(accent)))
                .child(div().truncate().child(name))
        });
        let badge = |label: &'static str, color: u32| {
            div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(with_alpha(color, 0.18))
                .text_color(rgb(color))
                .text_size(ui_text_xs(cx))
                .child(label)
        };
        let planner = match (card.column, &card.created_by) {
            (Column::Planned, Some(_)) => Some("orchestrator"),
            (Column::Planned, None) => Some("you"),
            _ => None,
        };
        let outcome_line = card
            .result
            .as_ref()
            .and_then(|r| r.body.lines().find(|l| !l.trim().is_empty()))
            .map(str::to_string);

        let mut el = div()
            .id(SharedString::from(format!("board-card-{key}")))
            .group(group.clone())
            .relative()
            .w_full()
            // overflow_hidden drops the content-sized minimum: without this
            // the cards squeeze into the column instead of letting it scroll.
            .flex_shrink_0()
            .flex()
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(if selected { t.border_active } else { t.border }))
            .bg(rgb(if selected { t.bg_selection } else { t.bg_primary }))
            .hover(|s| s.shadow_md().border_color(rgb(t.border_active)))
            .cursor_pointer()
            .overflow_hidden()
            .when(card.on_hold, |d| d.opacity(0.6))
            // The column color as the card's left edge.
            .child(div().w(px(3.0)).flex_shrink_0().bg(rgb(accent)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.0))
                    .py(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(6.0))
                            .when(card.on_hold, |d| {
                                d.child(svg().path("icons/lock.svg").size(px(12.0)).mt(px(2.0)).text_color(rgb(t.text_muted)))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(ui_text_md(cx))
                                    .text_color(rgb(t.text_primary))
                                    .line_clamp(2)
                                    .child(card.title.clone()),
                            ),
                    )
                    .when_some(outcome_line.filter(|_| card.column.is_finished()), |d, line| {
                        d.child(
                            div()
                                .truncate()
                                .text_size(ui_text_sm(cx))
                                .text_color(rgb(t.text_secondary))
                                .child(line),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(ui_text_xs(cx))
                            .text_color(rgb(t.text_muted))
                            .when_some(worker_chip, |d, chip| d.child(chip))
                            .when(paused, |d| d.child(badge("paused", t.term_yellow)))
                            .when(card.on_hold, |d| d.child(badge("on hold", t.text_muted)))
                            .when_some(planner, |d, who| d.child(format!("by {who}")))
                            .child(card_time(card)),
                    ),
            )
            .when(!actions.is_empty(), |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(4.0))
                        .right(px(4.0))
                        .flex()
                        .gap(px(1.0))
                        .p(px(1.0))
                        .rounded(px(4.0))
                        .bg(rgb(t.bg_secondary))
                        .border_1()
                        .border_color(rgb(t.border))
                        .opacity(0.0)
                        .group_hover(group.clone(), |s| s.opacity(1.0))
                        .children(actions),
                )
            });

        let select_key = key.clone();
        el = el.on_click(cx.listener(move |this, _, _window, cx| {
            let key = Some(select_key.clone());
            this.selected = if this.selected == key { None } else { key };
            cx.notify();
        }));

        // Planned tickets drag: onto planned cards (reorder) or onto a
        // queued or running card (queue it on that worker).
        if card.column == Column::Planned
            && let Some(ticket_id) = card.ticket_id.clone()
        {
            el = el.on_drag(
                CardDrag {
                    ticket_id,
                    title: card.title.clone(),
                },
                |drag, _position, _window, cx| cx.new(|_| CardDragView { title: drag.title.clone() }),
            );
        }
        if matches!(card.column, Column::Planned | Column::Queued | Column::Running) {
            let highlight = with_alpha(accent, 0.15);
            let border = accent;
            let target = card.clone();
            el = el
                .drag_over::<CardDrag>(move |style, _drag, _, _| style.bg(highlight).border_color(rgb(border)))
                .on_drop(cx.listener(move |this, drag: &CardDrag, _window, cx| {
                    if let Some(board) = this.current_board(cx) {
                        this.drop_on_card(drag, &target, &board, cx);
                    }
                }));
        }
        el.into_any_element()
    }

    fn render_column(&self, board: &Board, column: Column, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let color = Self::column_color(column, cx);
        let all: Vec<&BoardCard> = board.column(column).collect();
        let count = all.len();
        let limit = if column.is_finished() && !self.expanded.contains(&column) {
            FINISHED_SHOWN
        } else {
            usize::MAX
        };
        let hidden = count.saturating_sub(limit);
        let cards: Vec<AnyElement> = all
            .iter()
            .take(limit)
            .map(|card| self.render_card(card, board, cx))
            .collect();
        let empty = match column {
            Column::Planned => "Nothing planned. Add a ticket with +.",
            Column::Queued => "No queued work",
            Column::Running => "No worker is busy",
            Column::Done => "Nothing done yet",
            Column::Failed => "Nothing failed",
            Column::Cancelled => "Nothing cancelled",
        };
        let marker = if column == Column::Running && count > 0 {
            svg()
                .path("icons/spinner.svg")
                .size(px(11.0))
                .text_color(rgb(color))
                .with_animation(
                    "board-running-spinner",
                    Animation::new(Duration::from_secs(1)).repeat(),
                    |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
                )
                .into_any_element()
        } else {
            div().size(px(8.0)).rounded_full().bg(rgb(color)).into_any_element()
        };
        let mut body = div()
            .id(SharedString::from(format!("board-column-{}", column.title())))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .when(cards.is_empty(), |d| {
                d.child(
                    div()
                        .py(px(12.0))
                        .text_center()
                        .text_size(ui_text_sm(cx))
                        .text_color(rgb(t.text_muted))
                        .child(empty),
                )
            })
            .children(cards)
            .when(hidden > 0 || (column.is_finished() && self.expanded.contains(&column)), |d| {
                let label = if hidden > 0 {
                    format!("Show {hidden} more")
                } else {
                    "Show fewer".to_string()
                };
                d.child(
                    div()
                        .id(SharedString::from(format!("board-more-{}", column.title())))
                        .py(px(4.0))
                        .text_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .text_size(ui_text_sm(cx))
                        .text_color(rgb(t.text_secondary))
                        .hover(|s| s.bg(rgb(t.bg_hover)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            if !this.expanded.remove(&column) {
                                this.expanded.insert(column);
                            }
                            cx.notify();
                        })),
                )
            });
        if column == Column::Planned {
            // Dropped on the column itself: to the end of the plan.
            body = body
                .drag_over::<CardDrag>(move |style, _, _, _| style.bg(with_alpha(color, 0.06)))
                .on_drop(cx.listener(|this, drag: &CardDrag, _w, cx| {
                    if let Some(board) = this.current_board(cx) {
                        let last = board.column(Column::Planned).count().saturating_sub(1);
                        this.send(
                            BoardRequest::Move {
                                ticket_id: drag.ticket_id.clone(),
                                index: last,
                            },
                            cx,
                        );
                    }
                }));
        }
        div()
            .flex_1()
            .min_w(px(170.0))
            .h_full()
            .flex()
            .flex_col()
            .rounded(px(8.0))
            .bg(rgb(t.bg_secondary))
            .border_1()
            .border_color(rgb(t.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .border_b_1()
                    .border_color(rgb(t.border))
                    .child(marker)
                    .child(
                        div()
                            .flex_1()
                            .text_size(ui_text_sm(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text_primary))
                            .child(column.title()),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .rounded_full()
                            .bg(with_alpha(color, 0.18))
                            .text_size(ui_text_xs(cx))
                            .text_color(rgb(color))
                            .child(count.to_string()),
                    )
                    .when(column == Column::Planned, |d| {
                        d.child(
                            div()
                                .id("board-add-ticket")
                                .p(px(3.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(t.bg_hover)))
                                .tooltip(|window, cx| Tooltip::new("Plan a ticket").build(window, cx))
                                .child(svg().path("icons/plus.svg").size(px(12.0)).text_color(rgb(t.text_primary)))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_editing(Editing::New, String::new(), String::new(), window, cx);
                                })),
                        )
                    }),
            )
            .child(body)
            .into_any_element()
    }

    fn render_editor(&self, editing: &Editing, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let heading = match editing {
            Editing::New => "Plan a ticket",
            Editing::Ticket(_) => "Edit the ticket",
        };
        let field = |input: &Entity<SimpleInputState>, min_h: f32| {
            div()
                .min_h(px(min_h))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(rgb(t.border))
                .bg(rgb(t.bg_primary))
                .child(SimpleInput::new(input).text_size(ui_text_md(cx)))
        };
        div()
            .id("board-editor")
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(t.border_active))
            .bg(rgb(t.bg_secondary))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let keystroke = &event.keystroke;
                match keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.cancel_editing(cx);
                    }
                    "enter" if keystroke.modifiers.platform || keystroke.modifiers.control => {
                        cx.stop_propagation();
                        this.commit_editing(cx);
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .text_size(ui_text_sm(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_primary))
                    .child(heading),
            )
            .child(field(&self.title_input, 0.0).on_key_down(cx.listener(|this, event: &KeyDownEvent, _w, cx| {
                if event.keystroke.key == "enter" {
                    cx.stop_propagation();
                    this.commit_editing(cx);
                }
            })))
            .child(field(&self.body_input, 72.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .text_size(ui_text_xs(cx))
                            .text_color(rgb(t.text_muted))
                            .child("Enter in the title or ⌘↩ saves · Esc cancels"),
                    )
                    .child(
                        div()
                            .id("board-editor-cancel")
                            .px(px(10.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(rgb(t.border))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(t.bg_hover)))
                            .text_size(ui_text_sm(cx))
                            .text_color(rgb(t.text_primary))
                            .child("Cancel")
                            .on_click(cx.listener(|this, _, _w, cx| this.cancel_editing(cx))),
                    )
                    .child(
                        div()
                            .id("board-editor-save")
                            .px(px(10.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(rgb(t.button_primary_bg))
                            .hover(|s| s.bg(rgb(t.button_primary_hover)))
                            .text_size(ui_text_sm(cx))
                            .text_color(rgb(t.button_primary_fg))
                            .child("Save")
                            .on_click(cx.listener(|this, _, _w, cx| this.commit_editing(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_detail(&self, board: &Board, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = theme(cx);
        let card = board
            .cards
            .iter()
            .find(|c| card_key(c).is_some() && card_key(c) == self.selected.as_deref())?;
        let accent = Self::column_color(card.column, cx);
        let mut meta = vec![card.column.title().to_string()];
        if let Some(worker) = &card.worker_name {
            meta.push(format!("worker {worker}"));
        }
        if board.queue_paused(card) {
            meta.push("queue paused".to_string());
        }
        if card.on_hold {
            meta.push("on hold".to_string());
        }
        meta.push(card_time(card));
        let actions: Vec<AnyElement> = card_actions(card, board, true)
            .into_iter()
            .map(|action| {
                let card = card.clone();
                Self::icon_button(SharedString::from(format!("detail-{action:?}")), action, true, cx)
                    .on_click(cx.listener(move |this, _, window, cx| this.run_action(action, &card, window, cx)))
                    .into_any_element()
            })
            .collect();
        let section = |label: &'static str, text: String, color: u32| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(ui_text_xs(cx))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(color))
                        .child(label),
                )
                .child(
                    div()
                        .text_size(ui_text_sm(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(text),
                )
        };
        let result = card.result.as_ref().map(|r| {
            let (label, color) = match card.column {
                Column::Cancelled => ("CANCELLED", t.text_muted),
                _ if r.outcome == Outcome::Succeeded => ("RESULT", t.success),
                _ => ("FAILED", t.error),
            };
            section(label, r.body.clone(), color)
        });
        let close_id = "board-detail-close";
        Some(
            div()
                .flex()
                .rounded(px(8.0))
                .border_1()
                .border_color(rgb(t.border))
                .bg(rgb(t.bg_secondary))
                .overflow_hidden()
                .child(div().w(px(3.0)).flex_shrink_0().bg(rgb(accent)))
                .child(
                    div()
                        .id("board-detail")
                        .flex_1()
                        .min_w_0()
                        .max_h(px(280.0))
                        .overflow_y_scroll()
                        .p(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(ui_text_md(cx))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(t.text_primary))
                                                .child(card.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(ui_text_sm(cx))
                                                .text_color(rgb(t.text_muted))
                                                .child(meta.join(" · ")),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(close_id)
                                        .p(px(3.0))
                                        .rounded(px(4.0))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(t.bg_hover)))
                                        .child(svg().path("icons/close.svg").size(px(12.0)).text_color(rgb(t.text_muted)))
                                        .on_click(cx.listener(|this, _, _w, cx| {
                                            this.selected = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when(!actions.is_empty(), |d| {
                            d.child(div().flex().flex_wrap().gap(px(6.0)).children(actions))
                        })
                        .when(!card.body.is_empty() && card.body != card.title, |d| {
                            d.child(section("TASK", card.body.clone(), t.text_muted))
                        })
                        .when_some(result, |d, r| d.child(r)),
                )
                .into_any_element(),
        )
    }

    fn render_header(&self, board: Option<&Board>, project_name: String, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let root = board.and_then(|b| {
            b.runs
                .iter()
                .rev()
                .find(|r| r.role == RunRole::Root && r.process_state.is_live())
        });
        let status: AnyElement = match root {
            Some(root) => {
                let budget = root.budget.clone().unwrap_or_default();
                let max = budget.max_live_workers.max(1);
                let filled = (budget.live_workers.min(max) as f32) / (max as f32);
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(div().size(px(7.0)).rounded_full().bg(rgb(t.success)))
                            .child(root.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(format!("{}/{} workers", budget.live_workers, budget.max_live_workers))
                            .child(
                                div()
                                    .w(px(48.0))
                                    .h(px(4.0))
                                    .rounded_full()
                                    .bg(rgb(t.bg_hover))
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(filled))
                                            .rounded_full()
                                            .bg(rgb(t.term_blue)),
                                    ),
                            ),
                    )
                    // Only a root started with `--budget` has a limit of
                    // starts.
                    .when_some(budget.remaining_starts, |d, left| d.child(format!("{left} starts left")))
                    .into_any_element()
            }
            None => div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(ui_text_sm(cx))
                .text_color(rgb(t.text_muted))
                .child(div().size(px(7.0)).rounded_full().bg(rgb(t.text_muted)))
                .child("no orchestrator running")
                .into_any_element(),
        };
        let (inset_left, inset_right) = self.header_insets;
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .pl(px(inset_left))
            .pr(px(inset_right))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(ui_text_md(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text_primary))
                            .child("Board"),
                    )
                    .child(
                        div()
                            .text_size(ui_text_sm(cx))
                            .text_color(rgb(t.text_muted))
                            .child(project_name),
                    ),
            )
            .child(div().flex_1().min_w_0().overflow_hidden().child(status))
            .child(
                div()
                    .id("board-refresh")
                    .p(px(4.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.bg_hover)))
                    .tooltip(|window, cx| Tooltip::new("Reload the board").build(window, cx))
                    .child(svg().path("icons/refresh.svg").size(px(12.0)).text_color(rgb(t.text_secondary)))
                    .on_click(cx.listener(|this, _, _w, cx| {
                        if let Some(boards) = Self::boards(cx) {
                            let project = this.project_id.clone();
                            boards.update(cx, |b, cx| b.refresh(&project, cx));
                        }
                    })),
            )
            // Over the middle, the board closes back to the columns.
            .when(self.covers_center(cx), |el| {
                el.child(
                    div()
                        .id("board-close")
                        .p(px(4.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(t.bg_hover)))
                        .tooltip(|window, cx| Tooltip::new("Close the board").build(window, cx))
                        .child(svg().path("icons/close.svg").size(px(12.0)).text_color(rgb(t.text_secondary)))
                        .on_click(cx.listener(|_, _, _w, cx| {
                            if let Some(boards) = Self::boards(cx) {
                                boards.update(cx, |b, cx| b.set_center(None, cx));
                            }
                        })),
                )
            })
            .into_any_element()
    }

    /// Whether this pane is the board over the middle (not a pane in a
    /// layout).
    fn covers_center(&self, cx: &App) -> bool {
        Self::boards(cx).is_some_and(|b| b.read(cx).center() == Some(self.project_id.as_str()))
            && self.slot_id == center_slot(&self.project_id)
    }
}

/// The slot id of the board over the middle.
pub fn center_slot(project_id: &str) -> String {
    format!("board-center-{project_id}")
}

impl Render for BoardPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let boards = Self::boards(cx);
        let board = boards.as_ref().and_then(|b| b.read(cx).board(&self.project_id).cloned());
        let error = boards
            .as_ref()
            .and_then(|b| b.read(cx).error(&self.project_id).map(str::to_string));
        let project_name = self
            .workspace
            .read(cx)
            .project(&self.project_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| self.project_id.clone());
        let header = self.render_header(board.as_ref(), project_name, cx);
        let mut root = div()
            .size_full()
            .p(px(10.0))
            .bg(rgb(t.bg_primary))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(header);
        if let Some(editing) = self.editing.clone() {
            root = root.child(self.render_editor(&editing, cx));
        }
        if let Some(error) = error {
            root = root.child(
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .bg(with_alpha(t.error, 0.12))
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.error))
                    .child(error),
            );
        }
        let Some(board) = board else {
            return root.child(
                div()
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.text_muted))
                    .child("Loading the board…"),
            );
        };
        let columns: Vec<AnyElement> = Column::ALL
            .iter()
            .map(|column| self.render_column(&board, *column, cx))
            .collect();
        let detail = self.render_detail(&board, cx);
        let mut row = div()
            .id("board-columns")
            .flex_1()
            .min_h_0()
            .overflow_x_scroll()
            .flex()
            .gap(px(8.0))
            .children(columns);
        // A vertical wheel scrolls the column under the mouse only, not the
        // row of columns sideways as well.
        row.style().restrict_scroll_to_axis = Some(true);
        root.child(row).when_some(detail, |d, detail| d.child(detail))
    }
}

#[cfg(test)]
mod tests {
    use super::{BoardCard, CardAction, Column, card_actions, card_key};
    use notmux_core::board::Board;

    fn card(column: Column) -> BoardCard {
        BoardCard {
            column,
            ticket_id: Some("ticket".into()),
            task_id: None,
            title: "t".into(),
            body: String::new(),
            state: None,
            worker_id: None,
            worker_name: None,
            root_id: None,
            created_by: None,
            created_at_ms: 0,
            started_at_ms: None,
            finished_at_ms: None,
            result: None,
            on_hold: false,
        }
    }

    #[test]
    fn a_card_is_addressed_by_its_assignment_once_handed_out() {
        let mut card = card(Column::Planned);
        assert_eq!(card_key(&card), Some("ticket"));
        card.task_id = Some("task".into());
        assert_eq!(card_key(&card), Some("task"));
    }

    #[test]
    fn every_column_offers_its_own_actions() {
        let board = Board::default();
        let mut planned = card(Column::Planned);
        assert_eq!(
            card_actions(&planned, &board, false),
            [CardAction::Edit, CardAction::Hold, CardAction::Delete]
        );
        planned.on_hold = true;
        assert!(card_actions(&planned, &board, true).contains(&CardAction::Release));
        assert_eq!(
            card_actions(&card(Column::Running), &board, false),
            [CardAction::PauseQueue, CardAction::Stop]
        );
        assert_eq!(
            card_actions(&card(Column::Queued), &board, false),
            [CardAction::PauseQueue, CardAction::Cancel]
        );
        assert_eq!(card_actions(&card(Column::Cancelled), &board, false), [CardAction::Retry]);
        assert!(card_actions(&card(Column::Done), &board, false).is_empty());
    }
}
