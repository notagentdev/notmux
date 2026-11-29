//! This app as the NotMux app of its machine for apps on other machines:
//! the session server forwards their requests for this machine's projects
//! (services, worktrees, folders, colors, names, the workspace state) to
//! the app, which answers them through the same bridge its HTTP API uses
//! (`RemoteCommand::Action` / `GetState`), and tells the server when its
//! workspace changed so the other apps ask again.

use crate::remote::bridge::{BridgeMessage, BridgeSender, CommandResult, RemoteCommand};
use notmux_core::remote_project::{AppRequest, ProjectEnvelope, ProjectRequest, ProjectResponse};
use notmux_terminal::pty_server::ServerClient;
use std::sync::Arc;
use std::time::Duration;

/// How long one poll waits on the server.
const POLL: Duration = Duration::from_secs(25);
/// Pause after a failed poll (the server is restarting or gone).
const RETRY: Duration = Duration::from_secs(2);

fn request_body(request: ProjectRequest) -> Option<String> {
    serde_json::to_string(&ProjectEnvelope::new(request)).ok()
}

fn response_of(result: Result<CommandResult, String>) -> ProjectResponse {
    match result {
        Ok(CommandResult::Ok(value)) => ProjectResponse::Ok { value },
        Ok(CommandResult::OkBytes(_)) => ProjectResponse::Ok { value: None },
        Ok(CommandResult::Err(message)) | Err(message) => ProjectResponse::Error { message },
    }
}

/// Run one forwarded request through the app's command bridge.
fn execute(bridge: &BridgeSender, request: AppRequest) -> ProjectResponse {
    let command = match request {
        AppRequest::Action { action } => RemoteCommand::Action(action),
        AppRequest::State => RemoteCommand::GetState,
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    let message = BridgeMessage {
        command,
        reply: Some(reply),
    };
    if bridge.send_blocking(message).is_err() {
        return response_of(Err("the app is shutting down".to_string()));
    }
    response_of(answer.blocking_recv().map_err(|_| "the app did not answer".to_string()))
}

/// Answer forwarded requests until the app exits (a background thread).
pub fn start(server: Arc<ServerClient>, bridge: BridgeSender) {
    let spawned = std::thread::Builder::new().name("remote-projects".into()).spawn(move || {
        let Some(poll) = request_body(ProjectRequest::AppServe {
            timeout_ms: POLL.as_millis() as u64,
        }) else {
            return;
        };
        loop {
            let answer = server
                .extension(&poll, POLL + Duration::from_secs(10))
                .ok()
                .and_then(|a| serde_json::from_str::<ProjectResponse>(&a).ok());
            match answer {
                Some(ProjectResponse::Forwarded { id, request }) => {
                    // Answered on its own thread: the next poll starts at
                    // once, so a slow request (a worktree) holds up nothing.
                    let (server, bridge) = (server.clone(), bridge.clone());
                    let answering = std::thread::Builder::new().name("remote-project-request".into()).spawn(move || {
                        let reply = execute(&bridge, request);
                        if let Some(body) = request_body(ProjectRequest::AppReply { id, reply })
                            && let Err(e) = server.extension(&body, Duration::from_secs(10))
                        {
                            log::warn!("remote projects: answer {id} not delivered: {e:#}");
                        }
                    });
                    if let Err(e) = answering {
                        log::error!("remote projects: cannot answer request {id}: {e}");
                    }
                }
                Some(ProjectResponse::Idle) => {}
                // An older server without remote projects, or no server:
                // try again later.
                _ => std::thread::sleep(RETRY),
            }
        }
    });
    if let Err(e) = spawned {
        log::error!("remote projects: cannot start the serving thread: {e}");
    }
}

/// Tell the server (and through it every app on another machine) that this
/// app's workspace changed.
pub fn announce_change(server: &ServerClient) {
    if let Some(body) = request_body(ProjectRequest::AppChanged)
        && let Err(e) = server.extension(&body, Duration::from_secs(10))
    {
        log::debug!("remote projects: change not announced: {e:#}");
    }
}
