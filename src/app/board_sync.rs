//! The projects' kanban boards come from the session server's orchestration.
//! Board panes queue their requests in the global `Boards`; the app sends
//! them, stores the answers, and asks again when the server reports a
//! change of a watched project (a ticket, a run).

use super::NotMux;
use gpui::*;
use notmux_core::orchestration::{AgentError, ServerRequest, ServerResponse};
use notmux_layout::shared::{LayoutEnvelope, LayoutRequest, LayoutResponse, PaneOp};
use notmux_views_terminal::layout::board_pane::{Boards, GlobalBoards};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);

impl NotMux {
    /// Create the global boards and serve their requests.
    pub(crate) fn start_board_sync(&mut self, cx: &mut Context<Self>) {
        let boards = cx.new(|_| Boards::default());
        cx.set_global(GlobalBoards(boards.clone()));
        cx.observe(&boards, |this, boards, cx| this.send_board_requests(boards, cx))
            .detach();
    }

    fn send_board_requests(&mut self, boards: Entity<Boards>, cx: &mut Context<Self>) {
        for project in boards.update(cx, |b, _| b.take_open()) {
            self.send_layout_op(
                PaneOp::Board {
                    project,
                    pane: None,
                    side: None,
                    ratio: None,
                },
                cx,
            );
        }
        for pane in boards.update(cx, |b, _| b.take_focus()) {
            self.send_layout_op(PaneOp::Focus { pane }, cx);
        }
        let requests = boards.update(cx, |b, _| b.take_pending());
        for (project, request) in requests {
            let Some(server) = self.pty_manager.server().cloned() else {
                boards.update(cx, |b, cx| {
                    b.set_error(&project, "the board needs the NotMux session server".into(), cx)
                });
                continue;
            };
            let body = match serde_json::to_string(&ServerRequest::Board {
                caller: Default::default(),
                request,
            }) {
                Ok(body) => body,
                Err(e) => {
                    log::error!("board: cannot encode a request: {e}");
                    continue;
                }
            };
            let answer = cx
                .background_executor()
                .spawn(async move { server.extension(&body, TIMEOUT) });
            let boards = boards.clone();
            cx.spawn(async move |_this: WeakEntity<NotMux>, cx| {
                let answer = answer
                    .await
                    .map_err(|e| format!("{e:#}"))
                    .and_then(|a| serde_json::from_str::<ServerResponse>(&a).map_err(|e| e.to_string()));
                let _ = boards.update(cx, |b, cx| match answer {
                    Ok(ServerResponse::Board { board }) => {
                        log::debug!("board: {} cards for {}", board.cards.len(), board.project_id);
                        b.set_board(board, cx);
                    }
                    // A change: show the board as it is now.
                    Ok(ServerResponse::Ticket { ticket }) => b.refresh(&ticket.project_id, cx),
                    Ok(ServerResponse::Error {
                        error: AgentError { message, .. },
                    }) => b.set_error(&project, message, cx),
                    Ok(_) => log::warn!("board: unexpected answer"),
                    Err(e) => b.set_error(&project, format!("the server did not answer: {e}"), cx),
                });
            })
            .detach();
        }
    }

    /// A pane operation for a board (show the board pane, focus a worker's
    /// pane); the arrangement comes back as a layout event.
    fn send_layout_op(&mut self, op: PaneOp, cx: &mut Context<Self>) {
        let Some(server) = self.pty_manager.server().cloned() else {
            log::warn!("board: the board needs the NotMux session server");
            return;
        };
        let Ok(body) = serde_json::to_string(&LayoutEnvelope::new(LayoutRequest::Op { op })) else {
            return;
        };
        let answer = cx
            .background_executor()
            .spawn(async move { server.extension(&body, TIMEOUT) });
        cx.spawn(async move |_this: WeakEntity<NotMux>, _cx| match answer.await {
            Ok(answer) => {
                if let Ok(LayoutResponse::Error { message, .. }) = serde_json::from_str::<LayoutResponse>(&answer) {
                    log::warn!("board: pane operation refused: {message}");
                }
            }
            Err(e) => log::warn!("board: pane operation failed: {e:#}"),
        })
        .detach();
    }

    /// The server reported a change of a project's board (its tickets or one
    /// of its runs): an open board asks again.
    pub(crate) fn board_changed(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(boards) = cx.try_global::<GlobalBoards>().map(|g| g.0.clone()) else {
            return;
        };
        boards.update(cx, |b, cx| {
            if b.is_watched(project_id) {
                b.refresh(project_id, cx);
            }
        });
    }
}
