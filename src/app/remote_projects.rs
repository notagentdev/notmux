//! This app's projects for apps on other machines: requests forwarded by
//! the session server are answered through the command bridge
//! (`remote_hosts::serve`), and every change of the workspace, its
//! services or git status is announced (debounced) so those apps fetch the
//! state again.

use super::NotMux;
use crate::remote::bridge::BridgeSender;
use gpui::*;
use notmux_terminal::pty_server::ServerClient;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Changes within this window are announced once.
const ANNOUNCE_DELAY: Duration = Duration::from_millis(500);

fn schedule_announce(pending: &Arc<AtomicBool>, server: &Arc<ServerClient>, cx: &mut App) {
    if pending.swap(true, Ordering::SeqCst) {
        return;
    }
    let (pending, server) = (pending.clone(), server.clone());
    cx.background_executor()
        .spawn(async move {
            smol::Timer::after(ANNOUNCE_DELAY).await;
            pending.store(false, Ordering::SeqCst);
            crate::remote_hosts::serve::announce_change(&server);
        })
        .detach();
}

impl NotMux {
    pub(super) fn start_remote_project_serving(&mut self, bridge: &BridgeSender, cx: &mut Context<Self>) {
        let Some(server) = self.pty_manager.server().cloned() else {
            return;
        };
        crate::remote_hosts::serve::start(server.clone(), bridge.clone());
        let pending = Arc::new(AtomicBool::new(false));
        {
            let (pending, server) = (pending.clone(), server.clone());
            cx.observe(&self.workspace, move |_, _, cx| schedule_announce(&pending, &server, cx))
                .detach();
        }
        {
            let (pending, server) = (pending.clone(), server.clone());
            cx.observe(&self.service_manager, move |_, _, cx| schedule_announce(&pending, &server, cx))
                .detach();
        }
        cx.observe(&self.git_watcher, move |_, _, cx| schedule_announce(&pending, &server, cx))
            .detach();
    }
}
