//! The app as a client of the session server's agent orchestration: the
//! runtime runs in `notmux server` (as in notherdr); the app shows what it
//! reports. The server places a launched run's pane in the project's tree
//! (see `layout_sync`), and every run's state goes to its terminal (header,
//! sidebar, API). Without the server backend there is no orchestration in
//! the app.

use super::NotMux;
use gpui::*;
use notmux_core::orchestration::{OrchestrationEvent, RunView, ServerRequest, ServerResponse};
use std::time::Duration;

impl NotMux {
    /// One event of the server's orchestration; `None` (after the start or
    /// a reconnect): fetch every live pane and run state.
    pub(crate) fn on_orchestration(&mut self, body: Option<String>, cx: &mut Context<Self>) {
        let Some(body) = body else {
            self.layout_resync(cx);
            self.reconcile_orchestration(cx);
            return;
        };
        // The arrangement (worker panes included) comes as layout events.
        if self.on_layout_event(&body, cx) {
            return;
        }
        match serde_json::from_str::<OrchestrationEvent>(&body) {
            // The server places the pane in the project's tree; the tree
            // arrives as a layout event and the pane adopts the terminal.
            Ok(OrchestrationEvent::PaneInserted { .. }) => {}
            Ok(OrchestrationEvent::PaneRemoved { terminal_id, .. }) => {
                if let Some(terminal_id) = terminal_id {
                    self.terminals.lock().remove(&terminal_id);
                }
            }
            Ok(OrchestrationEvent::Run { view }) => {
                self.board_changed(&view.run.project_id, cx);
                self.publish_orchestrated(&view);
            }
            Ok(OrchestrationEvent::Board { project_id }) => self.board_changed(&project_id, cx),
            // `notmux agent focus`: focus the pane showing that terminal.
            Ok(OrchestrationEvent::Focus { terminal_id }) => {
                self.workspace.update(cx, |ws, cx| {
                    let found = ws.data().projects.iter().find_map(|p| {
                        p.layout
                            .as_ref()
                            .and_then(|l| l.find_terminal_path(&terminal_id))
                            .map(|path| (p.id.clone(), path))
                    });
                    if let Some((project_id, path)) = found {
                        ws.set_focused_project(Some(project_id.clone()), cx);
                        ws.set_focused_terminal(project_id, path, cx);
                    }
                });
            }
            Err(e) => log::debug!("orchestration: unknown event: {e}"),
        }
    }

    /// Ask the server for the state of every live run, off the UI thread,
    /// and show it on its terminal (the panes come with the arrangement).
    pub(crate) fn reconcile_orchestration(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.pty_manager.server().cloned() else {
            return;
        };
        let Ok(request) = serde_json::to_string(&ServerRequest::Panes) else {
            return;
        };
        let answer = cx
            .background_executor()
            .spawn(async move { server.extension(&request, Duration::from_secs(10)) });
        cx.spawn(async move |this: WeakEntity<NotMux>, cx| {
            let answer = match answer.await {
                Ok(answer) => answer,
                Err(e) => {
                    log::debug!("orchestration: no panes from the server: {e:#}");
                    return;
                }
            };
            let Ok(ServerResponse::Panes { runs, .. }) = serde_json::from_str::<ServerResponse>(&answer) else {
                return;
            };
            let _ = this.update(cx, |this, _cx| {
                for view in &runs {
                    this.publish_orchestrated(view);
                }
            });
        })
        .detach();
    }

    fn publish_orchestrated(&self, view: &RunView) {
        crate::orchestration::app_host::publish_to_terminal(&self.terminals, &view.run, view.task_state);
    }
}
