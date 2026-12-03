//! Remote projects inside the session server: the requests a NotMux app on
//! another machine (`ssh <host> notmux server bridge`) sends for the
//! projects of this machine (`notmux_core::remote_project`).
//!
//! Git and file actions only need a project's directory, which the server
//! knows from the shared arrangement: the server executes them itself, so
//! they work whether or not a NotMux app runs here. Everything else lives in
//! the NotMux app of this machine (its workspace: services, worktree
//! projects, folders, colors, names, its state): forwarded to that app, which
//! polls for such requests (`AppServe`) and answers them (`AppReply`). Each
//! extension request runs on its own thread, so waiting blocks nothing else.

use super::layouts::LayoutStore;
use notmux_core::remote_project::{AppRequest, ProjectEvent, ProjectRequest, ProjectResponse, server_action_project};
use notmux_terminal::pty_server::host::ServerContext;
use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The longest an app's poll waits for a request.
const MAX_SERVE_WAIT: Duration = Duration::from_secs(30);
/// An app that polled this recently still counts as present (it is between
/// two polls, answering a request).
const APP_GRACE: Duration = Duration::from_secs(5);
/// How long a forwarded request waits for the app's answer.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(20);
/// Creating or removing a worktree runs git and the project's hooks.
const SLOW_FORWARD_TIMEOUT: Duration = Duration::from_secs(90);

const NO_APP: &str = "no NotMux app is running on this machine";

#[derive(Default)]
struct ForwardState {
    /// Requests waiting for the app, oldest first.
    queue: VecDeque<(u64, AppRequest)>,
    /// Requests handed out or queued, with the app's answer once it came.
    answers: HashMap<u64, Option<ProjectResponse>>,
    next_id: u64,
    /// App polls waiting now.
    serving: usize,
    /// When an app poll last started or ended.
    last_served: Option<Instant>,
}

/// Hands requests to the NotMux app of this machine and its answers back.
#[derive(Default)]
pub struct Forwarder {
    state: Mutex<ForwardState>,
    changed: Condvar,
}

impl Forwarder {
    fn lock(&self) -> MutexGuard<'_, ForwardState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, ForwardState>, timeout: Duration) -> MutexGuard<'a, ForwardState> {
        match self.changed.wait_timeout(guard, timeout) {
            Ok((guard, _)) => guard,
            Err(poisoned) => poisoned.into_inner().0,
        }
    }

    fn app_present(state: &ForwardState) -> bool {
        state.serving > 0 || state.last_served.is_some_and(|t| t.elapsed() < APP_GRACE)
    }

    /// Give `request` to the app and wait at most `timeout` for its answer.
    pub fn forward(&self, request: AppRequest, timeout: Duration) -> ProjectResponse {
        let mut state = self.lock();
        if !Self::app_present(&state) {
            return ProjectResponse::Error {
                message: NO_APP.to_string(),
            };
        }
        state.next_id += 1;
        let id = state.next_id;
        state.queue.push_back((id, request));
        state.answers.insert(id, None);
        self.changed.notify_all();
        let deadline = Instant::now() + timeout;
        loop {
            if matches!(state.answers.get(&id), Some(Some(_)))
                && let Some(Some(answer)) = state.answers.remove(&id)
            {
                return answer;
            }
            let now = Instant::now();
            if now >= deadline {
                state.answers.remove(&id);
                state.queue.retain(|(queued, _)| *queued != id);
                return ProjectResponse::Error {
                    message: "the NotMux app on this machine did not answer in time".to_string(),
                };
            }
            state = self.wait(state, deadline - now);
        }
    }

    /// An app poll: the next request for it, or `Idle` after `timeout`.
    pub fn serve(&self, timeout: Duration) -> ProjectResponse {
        let mut state = self.lock();
        state.serving += 1;
        state.last_served = Some(Instant::now());
        let deadline = Instant::now() + timeout.min(MAX_SERVE_WAIT);
        let next = loop {
            if let Some(next) = state.queue.pop_front() {
                break Some(next);
            }
            let now = Instant::now();
            if now >= deadline {
                break None;
            }
            state = self.wait(state, deadline - now);
        };
        state.serving = state.serving.saturating_sub(1);
        state.last_served = Some(Instant::now());
        match next {
            Some((id, request)) => ProjectResponse::Forwarded { id, request },
            None => ProjectResponse::Idle,
        }
    }

    /// The app's answer to request `id`; ignored when nobody waits for it.
    pub fn answer(&self, id: u64, reply: ProjectResponse) {
        let mut state = self.lock();
        if let Some(slot) = state.answers.get_mut(&id) {
            *slot = Some(reply);
            self.changed.notify_all();
        }
    }
}

fn forward_timeout(request: &AppRequest) -> Duration {
    use notmux_core::api::ActionRequest;
    match request {
        AppRequest::Action {
            action:
                ActionRequest::CreateWorktree { .. }
                | ActionRequest::RemoveWorktreeProject { .. }
                | ActionRequest::CloseWorktree { .. },
        } => SLOW_FORWARD_TIMEOUT,
        _ => FORWARD_TIMEOUT,
    }
}

/// Answer one remote-project request.
pub fn handle(
    forwarder: &Forwarder,
    layouts: Option<&LayoutStore>,
    context: Option<&ServerContext>,
    request: ProjectRequest,
) -> ProjectResponse {
    let result = |r: Result<Option<serde_json::Value>, String>| match r {
        Ok(value) => ProjectResponse::Ok { value },
        Err(message) => ProjectResponse::Error { message },
    };
    match request {
        ProjectRequest::Action { action } => {
            if let Some(project_id) = server_action_project(&action) {
                let path = layouts.and_then(|l| l.project_path(project_id)).filter(|p| !p.is_empty());
                let Some(path) = path else {
                    return ProjectResponse::Error {
                        message: format!("project not found: {project_id}"),
                    };
                };
                return result(crate::path_actions::execute(action, &path));
            }
            let request = AppRequest::Action { action };
            let timeout = forward_timeout(&request);
            forwarder.forward(request, timeout)
        }
        ProjectRequest::State => forwarder.forward(AppRequest::State, FORWARD_TIMEOUT),
        ProjectRequest::AppServe { timeout_ms } => forwarder.serve(Duration::from_millis(timeout_ms)),
        ProjectRequest::AppReply { id, reply } => {
            forwarder.answer(id, reply);
            ProjectResponse::Ok { value: None }
        }
        ProjectRequest::AppChanged => {
            if let (Some(context), Ok(body)) = (context, serde_json::to_string(&ProjectEvent::AppStateChanged)) {
                context.broadcast(body);
            }
            ProjectResponse::Ok { value: None }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notmux_core::api::ActionRequest;
    use std::sync::Arc;

    fn rename(name: &str) -> AppRequest {
        AppRequest::Action {
            action: ActionRequest::RenameProject {
                project_id: "p".into(),
                name: name.into(),
            },
        }
    }

    #[test]
    fn without_an_app_a_request_fails_at_once() {
        let forwarder = Forwarder::default();
        let started = Instant::now();
        let answer = forwarder.forward(AppRequest::State, Duration::from_secs(5));
        assert!(matches!(answer, ProjectResponse::Error { message } if message == NO_APP));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_polling_app_gets_the_request_and_its_answer_reaches_the_caller() -> Result<(), String> {
        let forwarder = Arc::new(Forwarder::default());
        let app = {
            let forwarder = forwarder.clone();
            std::thread::spawn(move || {
                let ProjectResponse::Forwarded { id, request } = forwarder.serve(Duration::from_secs(5)) else {
                    return false;
                };
                let renamed = matches!(
                    request,
                    AppRequest::Action { action: ActionRequest::RenameProject { name, .. } } if name == "new"
                );
                forwarder.answer(
                    id,
                    ProjectResponse::Ok {
                        value: Some(serde_json::json!({"done": true})),
                    },
                );
                renamed
            })
        };
        // The poll is registered before the request is forwarded.
        let deadline = Instant::now() + Duration::from_secs(5);
        while forwarder.lock().serving == 0 {
            if Instant::now() >= deadline {
                return Err("the app never polled".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let answer = forwarder.forward(rename("new"), Duration::from_secs(5));
        assert!(matches!(answer, ProjectResponse::Ok { value: Some(v) } if v == serde_json::json!({"done": true})));
        assert!(app.join().map_err(|_| "app thread panicked".to_string())?);
        Ok(())
    }

    #[test]
    fn an_unanswered_request_times_out_and_is_withdrawn() {
        let forwarder = Forwarder::default();
        // An app polled a moment ago but is busy: the request waits, then
        // gives up and leaves nothing behind for the next poll.
        assert!(matches!(forwarder.serve(Duration::from_millis(1)), ProjectResponse::Idle));
        let answer = forwarder.forward(rename("late"), Duration::from_millis(50));
        assert!(matches!(answer, ProjectResponse::Error { .. }));
        assert!(matches!(forwarder.serve(Duration::from_millis(1)), ProjectResponse::Idle));
        // A late answer for the withdrawn request is dropped.
        forwarder.answer(1, ProjectResponse::Ok { value: None });
        assert!(forwarder.lock().answers.is_empty());
    }

    #[test]
    fn git_actions_of_unknown_projects_are_refused_without_the_app() {
        let forwarder = Forwarder::default();
        let layouts = LayoutStore::open(None);
        let answer = handle(
            &forwarder,
            Some(&layouts),
            None,
            ProjectRequest::Action {
                action: ActionRequest::GitStatus {
                    project_id: "nope".into(),
                },
            },
        );
        assert!(matches!(answer, ProjectResponse::Error { message } if message.contains("project not found")));
    }
}
