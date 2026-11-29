//! Remote projects over the session server: what a NotMux app connected
//! through `ssh <host> notmux server bridge` asks the server on that host
//! for its projects' git, files, services, worktrees, folders and colors.
//!
//! The server executes what only needs the host's filesystem (git and file
//! actions, see [`server_action_project`]) itself. Everything that lives in
//! the NotMux app on that host (its workspace: services, worktree projects,
//! folders, colors, names) is forwarded to that app, which polls the server
//! for such requests ([`ProjectRequest::AppServe`]) and answers them with the
//! code that serves its HTTP API (`ActionRequest`, `StateResponse`).

use crate::api::ActionRequest;
use serde::{Deserialize, Serialize};

/// The `kind` of a server extension request carrying a [`ProjectRequest`].
pub const REQUEST_KIND: &str = "project";

/// Carries an [`ActionRequest`] to wherever the project lives and returns
/// its JSON answer (`None`: done, nothing to return).
pub trait ActionTransport: Send + Sync {
    fn post_action(&self, action: ActionRequest) -> Result<Option<serde_json::Value>, String>;
}

/// Body of a server extension request.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectEnvelope {
    /// [`REQUEST_KIND`].
    pub kind: String,
    pub request: ProjectRequest,
}

impl ProjectEnvelope {
    pub fn new(request: ProjectRequest) -> Self {
        Self {
            kind: REQUEST_KIND.to_string(),
            request,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProjectRequest {
    /// An action on a project of the server's machine.
    Action { action: ActionRequest },
    /// The workspace state of the NotMux app on the server's machine
    /// (`StateResponse`, as `GET /v1/state` returns it).
    State,
    /// Sent by the NotMux app on the server's machine: wait at most
    /// `timeout_ms` for a request forwarded to it.
    AppServe { timeout_ms: u64 },
    /// The app's answer to a forwarded request.
    AppReply { id: u64, reply: ProjectResponse },
    /// The app's workspace state changed; the server tells every client.
    AppChanged,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProjectResponse {
    Ok {
        #[serde(default)]
        value: Option<serde_json::Value>,
    },
    Error {
        message: String,
    },
    /// Answer to `AppServe`: a request for the app.
    Forwarded { id: u64, request: AppRequest },
    /// Answer to `AppServe`: nothing arrived in time.
    Idle,
}

impl ProjectResponse {
    /// The result of an `Action` or `State` request.
    pub fn into_result(self) -> Result<Option<serde_json::Value>, String> {
        match self {
            ProjectResponse::Ok { value } => Ok(value),
            ProjectResponse::Error { message } => Err(message),
            ProjectResponse::Forwarded { .. } | ProjectResponse::Idle => {
                Err("unexpected answer from the notmux server".to_string())
            }
        }
    }
}

/// What the server forwards to the NotMux app on its machine.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppRequest {
    Action { action: ActionRequest },
    State,
}

/// What the server tells every client (server `Event` body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ProjectEvent {
    /// The app's workspace state changed: ask for it again.
    AppStateChanged,
}

/// The project of an action the server executes itself because it only
/// needs the project's directory (git and files); `None` for actions that
/// go to the NotMux app.
pub fn server_action_project(action: &ActionRequest) -> Option<&str> {
    match action {
        ActionRequest::GitStatus { project_id }
        | ActionRequest::GitDiffSummary { project_id }
        | ActionRequest::GitDiff { project_id, .. }
        | ActionRequest::GitBranches { project_id }
        | ActionRequest::GitFileContents { project_id, .. }
        | ActionRequest::GitCommitLog { project_id, .. }
        | ActionRequest::GitListBranches { project_id }
        | ActionRequest::GitWorkingTreeStatus { project_id }
        | ActionRequest::GitStageFile { project_id, .. }
        | ActionRequest::GitUnstageFile { project_id, .. }
        | ActionRequest::GitStageAll { project_id }
        | ActionRequest::GitUnstageAll { project_id }
        | ActionRequest::GitDiscardFile { project_id, .. }
        | ActionRequest::GitCommit { project_id, .. }
        | ActionRequest::GitUncommit { project_id }
        | ActionRequest::GitFetch { project_id }
        | ActionRequest::GitPull { project_id }
        | ActionRequest::GitPush { project_id }
        | ActionRequest::ListFiles { project_id, .. }
        | ActionRequest::ReadFile { project_id, .. }
        | ActionRequest::FileSize { project_id, .. }
        | ActionRequest::SearchContent { project_id, .. }
        | ActionRequest::RenameFile { project_id, .. }
        | ActionRequest::DeleteFile { project_id, .. }
        | ActionRequest::CreateFile { project_id, .. }
        | ActionRequest::CreateDirectory { project_id, .. } => Some(project_id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_and_file_actions_run_in_the_server_and_the_rest_goes_to_the_app() {
        let git = ActionRequest::GitStatus {
            project_id: "p".into(),
        };
        let file = ActionRequest::ReadFile {
            project_id: "q".into(),
            relative_path: "a.txt".into(),
        };
        let rename = ActionRequest::RenameProject {
            project_id: "p".into(),
            name: "n".into(),
        };
        let service = ActionRequest::StartService {
            project_id: "p".into(),
            service_name: "web".into(),
        };
        assert_eq!(server_action_project(&git), Some("p"));
        assert_eq!(server_action_project(&file), Some("q"));
        assert_eq!(server_action_project(&rename), None);
        assert_eq!(server_action_project(&service), None);
    }

    #[test]
    fn envelopes_roundtrip_with_their_action() -> Result<(), serde_json::Error> {
        let body = serde_json::to_string(&ProjectEnvelope::new(ProjectRequest::Action {
            action: ActionRequest::GitPull {
                project_id: "p1".into(),
            },
        }))?;
        let back: ProjectEnvelope = serde_json::from_str(&body)?;
        assert_eq!(back.kind, REQUEST_KIND);
        assert!(matches!(
            back.request,
            ProjectRequest::Action {
                action: ActionRequest::GitPull { project_id }
            } if project_id == "p1"
        ));
        let event = serde_json::to_string(&ProjectEvent::AppStateChanged)?;
        assert_eq!(event, r#"{"event":"app_state_changed"}"#);
        Ok(())
    }

    #[test]
    fn only_ok_and_error_are_results() {
        assert!(matches!(
            ProjectResponse::Ok { value: None }.into_result(),
            Ok(None)
        ));
        assert!(ProjectResponse::Error { message: "x".into() }.into_result().is_err());
        assert!(ProjectResponse::Idle.into_result().is_err());
    }
}
