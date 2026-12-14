//! Agent orchestration inside the session server (`notmux server`), as
//! notherdr runs it inside the herdr server: the runtime, its store and the
//! launched processes live here, beside the terminals, and work the same
//! for the app and for `notmux tui`. Clients only show what the server tells
//! them: a pane to insert or remove and the state of every run.
//!
//! Requests arrive as server `Extension` requests ([`ServerRequest`] JSON),
//! each on its own thread, so `wait` and `next` block without holding up
//! anything else. Project lookups read the app's `workspace.json`; a pane
//! that belongs to no app project (a `notmux tui` workspace) counts as the
//! project of its working directory (`dir:<path>`).

use super::harness::PreparedLaunch;
use super::layouts::{LayoutStore, WorkerPane};
use super::runtime::{Host, Plan, Runtime};
use notmux_layout::shared::{self as layout_shared, LayoutEnvelope, LayoutRequest, LayoutResponse};
use notmux_state::registry::{ProjectOp, RegistryEnvelope, RegistryRequest, RegistryResponse};
use std::sync::Arc;
use notmux_core::board::{BoardRequest, TicketRecord};
use notmux_core::orchestration::*;
use notmux_terminal::pty_manager::{PtyManager, build_terminal_env};
use notmux_terminal::pty_server::host::{ServerContext, ServerExtension, scrub_environment};
use notmux_terminal::pty_server::protocol::ExactCommand;
use notmux_terminal::pty_server::{TermSize, TerminalInfo};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Project id prefix for panes outside the app's projects.
const DIR_PROJECT: &str = "dir:";

/// A worker typed into a borrowed pane counts as ended once that pane's
/// shell is back at its prompt, but only after this start grace (notherdr's
/// `ADOPTED_PANE_START_GRACE_MS`): the agent may not be in front yet.
const ADOPTED_PANE_START_GRACE_MS: i64 = 15_000;

/// Interactive shells a worker may be typed into.
const PANE_SHELLS: &[&str] = &["sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "tcsh", "csh", "nu", "elvish", "xonsh"];

/// The program name of a command line: its first word without directory
/// and login-shell dash.
pub(super) fn program_of(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or_default();
    first.rsplit('/').next().unwrap_or(first).trim_start_matches('-').to_string()
}

/// Whether the terminal's shell itself waits at its prompt (it leads the
/// foreground process group) and no agent runs in it.
pub(super) fn at_idle_shell(info: &TerminalInfo) -> bool {
    info.agent_kind.is_none()
        && info.pid.is_some()
        && info.foreground_pid == info.pid
        && info
            .foreground
            .as_deref()
            .is_some_and(|command| PANE_SHELLS.contains(&program_of(command).as_str()))
}

/// POSIX shell quoting as notherdr does it: plain words stay, anything else
/// goes into single quotes.
fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '%' | '_' | '+' | '=' | ':' | ',' | '.' | '/' | '-'))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// notherdr's `interactive_unix_launch_command`: start `argv` from an
/// interactive shell in `cwd` with `env` added, without leaving the
/// directory or the variables behind in that shell.
pub(super) fn interactive_launch_command(argv: &[String], env: &[(String, String)], cwd: &str) -> Option<String> {
    if argv.is_empty() || env.iter().any(|(key, _)| key.is_empty() || key.contains('=')) {
        return None;
    }
    let mut wrapped = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "cd -- \"$0\" && exec \"$@\"".to_string(),
        cwd.to_string(),
        "env".to_string(),
    ];
    wrapped.extend(env.iter().map(|(key, value)| format!("{key}={value}")));
    wrapped.extend(argv.iter().cloned());
    Some(wrapped.iter().map(|part| shell_quote(part)).collect::<Vec<_>>().join(" "))
}

/// The app's saved workspace, taken into the server's project list once
/// ([`LayoutStore::import_workspace`]); afterwards the server keeps it.
fn saved_workspace() -> Option<notmux_state::WorkspaceData> {
    let settings = notmux_config::settings::load_settings();
    match notmux_config::persistence::load_active_workspace(&settings) {
        // A default the load fell back to while a backup waits is no
        // project list: taking it would empty the app's for good.
        Ok(_) if notmux_config::persistence::loaded_from_default() => {
            log::warn!("registry: the app's workspace is missing or unreadable (a backup exists), the project list waits");
            None
        }
        Ok(data) => Some(data),
        Err(e) => {
            log::warn!("registry: the app's workspace is not readable, the project list waits: {e:#}");
            None
        }
    }
}

/// The project list change an app action asks for (an app on another
/// machine over `notmux server bridge`): the server carries it out.
fn registry_op_of(action: &notmux_core::api::ActionRequest) -> Option<ProjectOp> {
    use notmux_core::api::ActionRequest as A;
    Some(match action {
        A::AddProject { name, path } => ProjectOp::Add {
            path: path.clone(),
            name: Some(name.clone()),
        },
        A::DeleteProject { project_id } => ProjectOp::Delete {
            project: project_id.clone(),
        },
        A::RenameProject { project_id, name } => ProjectOp::Rename {
            project: project_id.clone(),
            name: name.clone(),
        },
        A::CreateWorktree { project_id, branch, .. } => ProjectOp::CreateWorktree {
            project: project_id.clone(),
            branch: branch.clone(),
        },
        A::CloseWorktree { project_id, merge } => ProjectOp::CloseWorktree {
            project: project_id.clone(),
            merge: *merge,
        },
        A::RemoveWorktreeProject { project_id, force } => ProjectOp::RemoveWorktree {
            project: project_id.clone(),
            force: *force,
        },
        A::SetProjectColor { project_id, color } => ProjectOp::SetColor {
            project: project_id.clone(),
            color: *color,
        },
        A::RenameProjectDirectory { project_id, new_name } => ProjectOp::RenameDirectory {
            project: project_id.clone(),
            name: new_name.clone(),
        },
        A::CreateFolder { name } => ProjectOp::CreateFolder { name: name.clone() },
        A::DeleteFolder { folder_id } => ProjectOp::DeleteFolder {
            folder: folder_id.clone(),
        },
        A::RenameFolder { folder_id, name } => ProjectOp::RenameFolder {
            folder: folder_id.clone(),
            name: name.clone(),
        },
        A::SetFolderColor { folder_id, color } => ProjectOp::SetFolderColor {
            folder: folder_id.clone(),
            color: *color,
        },
        A::MoveProjectToFolder {
            project_id,
            folder_id,
            position,
        } => ProjectOp::MoveToFolder {
            project: project_id.clone(),
            folder: folder_id.clone(),
            position: *position,
        },
        A::MoveProjectOutOfFolder {
            project_id,
            top_level_index,
        } => ProjectOp::MoveOutOfFolder {
            project: project_id.clone(),
            index: *top_level_index,
        },
        A::ReorderProjectInFolder {
            folder_id,
            project_id,
            new_index,
        } => ProjectOp::ReorderInFolder {
            folder: folder_id.clone(),
            project: project_id.clone(),
            index: *new_index,
        },
        _ => return None,
    })
}

/// Take the app's saved workspace into the project list when the server
/// keeps none yet (its first start; a workspace that was unreadable).
fn ensure_registry(layouts: &LayoutStore, context: &ServerContext) {
    if !layouts.registry_ready()
        && let Some(data) = saved_workspace()
    {
        layouts.import_workspace(context, &data);
    }
}

/// A terminal running `command` (a hook's terminal action) in `cwd`, with
/// the app's terminal environment and `env`.
fn spawn_command(context: &ServerContext, cwd: &str, command: &str, env: &HashMap<String, String>) -> Result<String, String> {
    let settings = notmux_config::settings::load_settings();
    let terminal_id = uuid::Uuid::new_v4().to_string();
    let mut terminal_env = settings.terminal_env.clone();
    terminal_env.extend(env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let shell = notmux_terminal::shell_config::ShellType::for_command(command.to_string());
    let builder = PtyManager::shell_command(&terminal_id, &shell, cwd, &terminal_env).map_err(|e| e.to_string())?;
    let exact = exact_command(&terminal_id, &builder, &terminal_env, &[]);
    context
        .spawn(&terminal_id, exact, false, TermSize::default())
        .map_err(|e| format!("{e:#}"))?;
    Ok(terminal_id)
}

/// The exact command for the server: the server's own environment without
/// what belongs to whoever started it, then the terminal's (`env`, the app's
/// terminal settings) and the run's own variables.
fn exact_command(
    terminal_id: &str,
    command: &portable_pty::CommandBuilder,
    env: &HashMap<String, String>,
    own: &[(String, String)],
) -> ExactCommand {
    let mut exact = ExactCommand::from_builder(command);
    let mut full: Vec<(String, String)> = scrub_environment(&exact.env);
    let explicit: Vec<(String, String)> = build_terminal_env(terminal_id, env)
        .into_iter()
        .chain(own.iter().cloned())
        .collect();
    full.retain(|(key, _)| !explicit.iter().any(|(k, _)| k == key));
    full.extend(explicit);
    exact.env = full;
    exact
}

/// Start a shell pane on the server (`notmux pane split`), with the app's
/// default shell and terminal environment. Returns its terminal id.
fn spawn_shell(context: &ServerContext, cwd: &str) -> Result<String, String> {
    let settings = notmux_config::settings::load_settings();
    let terminal_id = uuid::Uuid::new_v4().to_string();
    let command = PtyManager::shell_command(&terminal_id, &settings.default_shell, cwd, &settings.terminal_env)
        .map_err(|e| e.to_string())?;
    let exact = exact_command(&terminal_id, &command, &settings.terminal_env, &[]);
    context
        .spawn(&terminal_id, exact, false, TermSize::default())
        .map_err(|e| format!("{e:#}"))?;
    Ok(terminal_id)
}

/// The pane arrangement's drop zone of a spawn's place.
fn zone_of(zone: PlaceZone) -> layout_shared::Zone {
    match zone {
        PlaceZone::Stack => layout_shared::Zone::Stack,
        PlaceZone::Left => layout_shared::Zone::Left,
        PlaceZone::Right => layout_shared::Zone::Right,
        PlaceZone::Up => layout_shared::Zone::Up,
        PlaceZone::Down => layout_shared::Zone::Down,
    }
}

/// The [`Host`] of one request: terminals through the server, panes and
/// run states as events sent to every client once the request is done.
pub struct ServerHost {
    context: ServerContext,
    /// The caller's terminal: `lead` without `--project` opens in its project.
    caller_terminal: Option<String>,
    events: Vec<OrchestrationEvent>,
    /// The server's pane arrangement: launched panes are placed in it.
    layouts: Option<Arc<LayoutStore>>,
    /// Where the spawn of this request puts its pane (`spawn --target`).
    place: Option<PanePlace>,
}

impl ServerHost {
    fn new(context: ServerContext, caller_terminal: Option<String>, layouts: Option<Arc<LayoutStore>>) -> Self {
        Self {
            context,
            caller_terminal,
            events: Vec::new(),
            layouts,
            place: None,
        }
    }

    /// Place a launched run's pane in the server's arrangement: beside its
    /// root, below the root's previous worker still shown (notherdr).
    fn place(&self, runtime: &Runtime, placement: &PanePlacement) {
        let Some(layouts) = &self.layouts else {
            return;
        };
        let root = placement.root_terminal_id.as_deref();
        let previous = root.and_then(|root| {
            runtime
                .placements()
                .into_iter()
                .filter(|p| {
                    p.root_terminal_id.as_deref() == Some(root)
                        && p.terminal_id != placement.terminal_id
                        && layouts.shows(&placement.project_id, &p.terminal_id)
                })
                .map(|p| p.terminal_id)
                .next_back()
        });
        let path = self
            .project_path(&placement.project_id)
            .unwrap_or_else(|| placement.cwd.clone());
        layouts.place_worker(
            &self.context,
            WorkerPane {
                project_id: &placement.project_id,
                slot_id: &placement.slot_id,
                terminal_id: &placement.terminal_id,
                run_id: &placement.run_id,
                name: &placement.name,
                root,
                previous: previous.as_deref(),
                focus: placement.focus,
                at: self
                    .place
                    .as_ref()
                    .filter(|_| placement.root_terminal_id.is_some())
                    .map(|p| (p.target.as_str(), zone_of(p.zone))),
            },
            &path,
        );
    }

    fn terminal(&self, terminal_id: &str) -> Option<TerminalInfo> {
        self.context
            .list()
            .into_iter()
            .find(|t| t.terminal_id == terminal_id)
    }

    /// Send the collected events, completed from the store (the root's
    /// terminal, known only after the request committed; the terminal of a
    /// removed slot).
    fn flush(&mut self, runtime: &Runtime) {
        let events: Vec<OrchestrationEvent> = self.events.drain(..).collect();
        for mut event in events {
            match &mut event {
                OrchestrationEvent::PaneInserted { placement } => {
                    runtime.complete_placement(placement);
                    self.place(runtime, placement);
                }
                OrchestrationEvent::PaneRemoved {
                    project_id,
                    slot_id,
                    terminal_id,
                } => {
                    if terminal_id.is_none() {
                        *terminal_id = runtime.terminal_of_slot(slot_id);
                    }
                    if let Some(layouts) = &self.layouts {
                        layouts.remove_slot(&self.context, project_id, slot_id);
                    }
                }
                _ => {}
            }
            match serde_json::to_string(&event) {
                Ok(body) => self.context.broadcast(body),
                Err(e) => log::error!("orchestration: cannot encode event: {e}"),
            }
        }
    }
}

impl Host for ServerHost {
    fn project_for_terminal(&self, terminal_id: &str) -> Option<(String, String)> {
        if let Some(found) = self.layouts.as_ref().and_then(|l| l.project_of_pane(terminal_id)) {
            return Some(found);
        }
        let cwd = self.terminal(terminal_id)?.cwd?;
        Some((format!("{DIR_PROJECT}{cwd}"), cwd))
    }

    fn project_path(&self, project_id: &str) -> Option<String> {
        if let Some(dir) = project_id.strip_prefix(DIR_PROJECT) {
            return Some(dir.to_string());
        }
        self.layouts.as_ref().and_then(|l| l.project_path(project_id))
    }

    fn focused_project(&self) -> Option<String> {
        let terminal = self.caller_terminal.as_deref()?;
        self.project_for_terminal(terminal).map(|(id, _)| id)
    }

    fn terminal_env(&self) -> HashMap<String, String> {
        notmux_config::settings::load_settings().terminal_env
    }

    fn launch(
        &mut self,
        terminal_id: &str,
        cwd: &str,
        launch: &PreparedLaunch,
        env: &HashMap<String, String>,
    ) -> Result<(), String> {
        let mut env = env.clone();
        for (key, value) in &launch.extra_env {
            env.insert(key.clone(), value.clone());
        }
        let command = PtyManager::managed_command(terminal_id, &launch.executable, &launch.args, cwd, &env, &launch.env)
            .map_err(|e| e.to_string())?;
        let exact = exact_command(terminal_id, &command, &env, &launch.env);
        self.context
            .spawn(terminal_id, exact, true, TermSize::default())
            .map(|_| ())
            .map_err(|e| format!("{e:#}"))
    }

    fn insert_pane(
        &mut self,
        project_id: &str,
        slot_id: &str,
        terminal_id: &str,
        run_id: &str,
        name: &str,
        focus: bool,
    ) -> Result<(), String> {
        self.events.push(OrchestrationEvent::PaneInserted {
            placement: PanePlacement {
                project_id: project_id.to_string(),
                slot_id: slot_id.to_string(),
                terminal_id: terminal_id.to_string(),
                run_id: run_id.to_string(),
                name: name.to_string(),
                cwd: String::new(),
                root_terminal_id: None,
                focus,
            },
        });
        Ok(())
    }

    fn remove_pane(&mut self, project_id: &str, slot_id: &str) {
        self.events.push(OrchestrationEvent::PaneRemoved {
            project_id: project_id.to_string(),
            slot_id: slot_id.to_string(),
            terminal_id: None,
        });
    }

    fn adoptable_pane(&self, terminal_id: &str) -> Result<Option<String>, AgentError> {
        let info = self
            .terminal(terminal_id)
            .filter(|t| !t.exited)
            .ok_or_else(|| AgentError::new(AgentErrorCode::PaneNotFound, format!("pane {terminal_id} not found")))?;
        let busy = |why: &str| AgentError::new(AgentErrorCode::PaneBusy, format!("pane {terminal_id} {why}"));
        if info.managed || info.agent_kind.is_some() {
            return Err(busy("hosts an agent"));
        }
        if !at_idle_shell(&info) {
            return Err(busy("is not at an idle shell prompt"));
        }
        Ok(info.cwd)
    }

    fn launch_in_pane(
        &mut self,
        terminal_id: &str,
        cwd: &str,
        launch: &PreparedLaunch,
        _env: &HashMap<String, String>,
    ) -> Result<(), String> {
        let argv: Vec<String> = std::iter::once(launch.executable.to_string_lossy().into_owned())
            .chain(launch.args.iter().cloned())
            .collect();
        // The shell has the terminal's environment already; the run adds
        // its own variables.
        let env: Vec<(String, String)> = launch
            .env
            .iter()
            .cloned()
            .chain(launch.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())))
            .collect();
        if !cfg!(unix) {
            return Err("starting a worker in an existing pane is not supported on this platform".into());
        }
        let command = interactive_launch_command(&argv, &env, cwd)
            .ok_or_else(|| "the launch cannot be typed into a shell".to_string())?;
        self.context
            .send_input(terminal_id, format!("{command}\r").as_bytes())
            .map_err(|e| format!("cannot type into the pane: {e:#}"))
    }

    fn kill_terminal(&mut self, terminal_id: &str) {
        self.context.kill(terminal_id);
    }

    fn publish_run(&mut self, run: &RunRecord, task_state: Option<AssignmentState>) {
        self.events.push(OrchestrationEvent::Run {
            view: RunView {
                run: run.clone(),
                task_state,
            },
        });
    }
}

/// The orchestration as the session server's extension.
#[derive(Default)]
pub struct ServerOrchestration {
    context: OnceLock<ServerContext>,
    runtime: OnceLock<Runtime>,
    /// `notmux agent …` (notherdr's agent automation).
    automation: OnceLock<std::sync::Arc<super::automation::Automation>>,
    /// Why the store could not be opened; every request answers with it.
    failure: Mutex<Option<String>>,
    /// The pane arrangement every client shows.
    layouts: OnceLock<Arc<LayoutStore>>,
    /// Requests for this machine's projects from apps on other machines.
    projects: super::remote_projects::Forwarder,
}

fn unavailable(message: impl Into<String>) -> AgentError {
    AgentError::new(AgentErrorCode::StorageFailed, message)
}

/// Whether a `wait`/`next` answer says "nothing yet".
fn is_empty(response: &AgentResponse) -> bool {
    match response {
        AgentResponse::Events { reason, .. } => *reason == WaitReason::Timeout,
        AgentResponse::Next(n) => n.timed_out,
        _ => false,
    }
}

/// A worker typed into a borrowed pane has no process of its own to exit:
/// once the pane's shell is back at its prompt (after the start grace) the
/// worker ended, and the shell stays (notherdr's adopted panes).
fn watch_adopted_panes(runtime: Runtime, context: ServerContext, layouts: Arc<LayoutStore>) {
    let spawned = std::thread::Builder::new()
        .name("orchestration-adopted-panes".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let adopted = runtime.adopted_runs(ADOPTED_PANE_START_GRACE_MS);
                if adopted.is_empty() {
                    continue;
                }
                let terminals = context.list();
                for (_, terminal_id) in adopted {
                    let back_at_prompt = terminals
                        .iter()
                        .find(|t| t.terminal_id == terminal_id)
                        .is_some_and(at_idle_shell);
                    if back_at_prompt {
                        let mut host = ServerHost::new(context.clone(), None, Some(layouts.clone()));
                        runtime.on_terminal_exit(&terminal_id, None, &mut host);
                        host.flush(&runtime);
                    }
                }
            }
        });
    if let Err(e) = spawned {
        log::error!("orchestration: adopted panes are not watched: {e}");
    }
}

/// Ask until the answer is not empty or the timeout passes, sleeping until
/// the runtime reports a change in between (never spinning on its own
/// notifications). Returns the last answer and how often it asked.
fn wait_loop(
    runtime: &Runtime,
    timeout: Duration,
    mut ask: impl FnMut() -> Result<AgentResponse, AgentError>,
) -> Result<(AgentResponse, usize), AgentError> {
    let sleeper = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|e| unavailable(format!("cannot wait: {e}")))?;
    let deadline = Instant::now() + timeout;
    let mut changes = runtime.subscribe();
    let mut asked = 0usize;
    loop {
        // Mark what was seen before asking, so a change between the answer
        // and the sleep is not missed.
        changes.borrow_and_update();
        let response = ask()?;
        asked += 1;
        let now = Instant::now();
        if !is_empty(&response) || now >= deadline {
            return Ok((response, asked));
        }
        let _ = sleeper.block_on(async { tokio::time::timeout(deadline - now, changes.changed()).await });
    }
}

impl ServerOrchestration {
    fn parts(&self) -> Result<(Runtime, ServerContext), AgentError> {
        if let Some(reason) = self.failure.lock().unwrap_or_else(|p| p.into_inner()).clone() {
            return Err(unavailable(format!("agent orchestration is not available: {reason}")));
        }
        match (self.runtime.get(), self.context.get()) {
            (Some(runtime), Some(context)) => Ok((runtime.clone(), context.clone())),
            _ => Err(unavailable("agent orchestration is still starting")),
        }
    }

    fn agent(&self, envelope: AgentEnvelope) -> Result<AgentResponse, AgentError> {
        let (runtime, context) = self.parts()?;
        let AgentEnvelope { caller, request } = envelope;
        request.validate()?;
        let mut host = ServerHost::new(context, caller.terminal_id.clone(), self.layouts.get().cloned());
        if let AgentRequest::Spawn { place, .. } = &request {
            host.place = place.clone();
        }
        let result = match &request {
            AgentRequest::Spawn { .. } | AgentRequest::Lead { .. } => {
                // Trust files may block: bounded by the launch deadline.
                match runtime.plan(&caller, &request, &mut host) {
                    Ok(Plan::Replay(response)) => Ok(response),
                    Ok(Plan::Launch(plan)) => runtime
                        .prepare_bounded(plan, Duration::from_millis(LAUNCH_DEADLINE_MS))
                        .and_then(|prepared| runtime.commit(prepared, &mut host)),
                    Err(e) => Err(e),
                }
            }
            AgentRequest::Wait { timeout_ms, .. } | AgentRequest::Next { timeout_ms, .. } => {
                let timeout = Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(MAX_WAIT_TIMEOUT_MS));
                self.wait(&runtime, &mut host, &caller, &request, timeout)
            }
            _ => runtime.handle(&caller, request.clone(), &mut host),
        };
        host.flush(&runtime);
        result
    }

    /// A pane arrangement request (clients, `notmux pane …`).
    fn layout(&self, request: LayoutRequest) -> LayoutResponse {
        let (Some(layouts), Some(context)) = (self.layouts.get(), self.context.get()) else {
            return LayoutResponse::Error {
                code: "unavailable".into(),
                message: "the pane arrangement is still starting".into(),
            };
        };
        match request {
            LayoutRequest::List => {
                ensure_registry(layouts, context);
                layouts.list()
            }
            LayoutRequest::Push { project, base } => layouts.push(context, project, base),
            LayoutRequest::Remove { project_id } => {
                layouts.remove(context, &project_id);
                LayoutResponse::Done { pane: None }
            }
            LayoutRequest::Focus { focus } => {
                layouts.focus(context, focus);
                LayoutResponse::Done { pane: None }
            }
            LayoutRequest::Panes => layouts.panes(),
            LayoutRequest::Order { order } => {
                layouts.set_order(context, order);
                LayoutResponse::Done { pane: None }
            }
            LayoutRequest::Collapsed { groups } => {
                layouts.set_collapsed(context, groups);
                LayoutResponse::Done { pane: None }
            }
            LayoutRequest::Op { op } => match layouts.op(context, op, |cwd| spawn_shell(context, cwd), |t| context.kill(t)) {
                Ok(pane) => LayoutResponse::Done { pane },
                Err(e) => LayoutResponse::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
        }
    }

    /// A project list request (clients, the CLI).
    fn registry(&self, request: RegistryRequest) -> RegistryResponse {
        let (Some(layouts), Some(context)) = (self.layouts.get(), self.context.get()) else {
            return RegistryResponse::Error {
                code: "unavailable".into(),
                message: "the project list is still starting".into(),
            };
        };
        ensure_registry(layouts, context);
        match request {
            RegistryRequest::Get => RegistryResponse::Registry {
                registry: layouts.registry(),
            },
            RegistryRequest::Push { registry, base } => layouts.push_registry(context, registry, base),
            RegistryRequest::Op { op } => {
                let shell = |cwd: &str| spawn_shell(context, cwd);
                let command = |cwd: &str, command: &str, env: &HashMap<String, String>| spawn_command(context, cwd, command, env);
                let kill = |terminal: &str| context.kill(terminal);
                let terminals = super::project_ops::Terminals {
                    shell: &shell,
                    command: &command,
                    kill: &kill,
                };
                super::project_ops::execute(layouts, context, op, &terminals)
            }
        }
    }

    /// A board request: show a project's board, plan and order tickets,
    /// hand one out.
    fn board(&self, caller: Caller, request: BoardRequest) -> Result<ServerResponse, AgentError> {
        let (runtime, context) = self.parts()?;
        request.validate()?;
        let host = ServerHost::new(context.clone(), caller.terminal_id.clone(), self.layouts.get().cloned());
        let project_of_caller = || {
            caller
                .terminal_id
                .as_deref()
                .and_then(|t| host.project_for_terminal(t))
                .map(|(project, _)| project)
                .ok_or_else(|| AgentError::usage("give --project: this terminal belongs to no project"))
        };
        let planner = || runtime.store().read(|m| m.planner_of(&caller));
        // The board belongs to the project, not to one of its worktrees.
        let board_owner = |project_id: String| match self.layouts.get() {
            Some(layouts) => layouts.main_project_of(&project_id),
            None => project_id,
        };
        let broadcast = |project_id: &str| {
            let event = OrchestrationEvent::Board {
                project_id: project_id.to_string(),
            };
            match serde_json::to_string(&event) {
                Ok(body) => context.broadcast(body),
                Err(e) => log::error!("orchestration: cannot encode event: {e}"),
            }
        };
        let changed = |ticket: TicketRecord| {
            runtime.notify_changed();
            broadcast(&ticket.project_id);
            Ok(ServerResponse::Ticket { ticket })
        };
        match request {
            BoardRequest::Show { project_id } => {
                let project_id = board_owner(match project_id {
                    Some(p) => p,
                    None => project_of_caller()?,
                });
                Ok(ServerResponse::Board {
                    board: runtime.store().read(|m| m.board(&project_id)),
                })
            }
            BoardRequest::Add {
                project_id,
                title,
                body,
                index,
                ticket_id,
            } => {
                let project_id = board_owner(match project_id {
                    Some(p) => p,
                    None => project_of_caller()?,
                });
                let planner = planner()?;
                let id = ticket_id.unwrap_or_else(super::new_id);
                let ticket = runtime.store().mutate(move |m| {
                    m.add_ticket(&planner, &id, &project_id, &title, &body, index, super::now_ms())
                })?;
                changed(ticket)
            }
            BoardRequest::Edit { ticket_id, title, body } => {
                let planner = planner()?;
                let ticket = runtime.store().mutate(move |m| {
                    m.edit_ticket(&planner, &ticket_id, title.as_deref(), body.as_deref(), super::now_ms())
                })?;
                changed(ticket)
            }
            BoardRequest::Move { ticket_id, index } => {
                let planner = planner()?;
                let ticket = runtime
                    .store()
                    .mutate(move |m| m.move_ticket(&planner, &ticket_id, index, super::now_ms()))?;
                changed(ticket)
            }
            BoardRequest::Remove { ticket_id } => {
                let planner = planner()?;
                let ticket = runtime.store().mutate(move |m| m.remove_ticket(&planner, &ticket_id))?;
                changed(ticket)
            }
            BoardRequest::Hold { ticket_id, hold } => {
                let planner = planner()?;
                let ticket = runtime
                    .store()
                    .mutate(move |m| m.hold_ticket(&planner, &ticket_id, hold, super::now_ms()))?;
                changed(ticket)
            }
            BoardRequest::Retry { task_id, index } => {
                let planner = planner()?;
                let id = super::new_id();
                let ticket = runtime
                    .store()
                    .mutate(move |m| m.retry_card(&planner, &id, &task_id, index, super::now_ms()))?;
                changed(ticket)
            }
            BoardRequest::Stop { task_id } => {
                let planner = planner()?;
                let termination = runtime
                    .store()
                    .mutate(move |m| m.stop_card(&planner, &task_id, super::now_ms()))?;
                let mut killer = ServerHost::new(context.clone(), caller.terminal_id.clone(), self.layouts.get().cloned());
                runtime.kill_runs(&termination.kill_run_ids, &mut killer);
                killer.flush(&runtime);
                runtime.notify_changed();
                let project_id = termination.run.project_id;
                broadcast(&project_id);
                Ok(ServerResponse::Board {
                    board: runtime.store().read(|m| m.board(&project_id)),
                })
            }
            BoardRequest::Cancel { task_id } => {
                let planner = planner()?;
                let task = runtime
                    .store()
                    .mutate(move |m| m.cancel_card(&planner, &task_id, super::now_ms()))?;
                let project_id = runtime
                    .store()
                    .read(|m| m.run(&task.worker_id).map(|w| w.project_id.clone()))?;
                runtime.notify_changed();
                broadcast(&project_id);
                Ok(ServerResponse::Board {
                    board: runtime.store().read(|m| m.board(&project_id)),
                })
            }
            BoardRequest::Pause { worker_id, paused } => {
                let planner = planner()?;
                let worker = runtime
                    .store()
                    .mutate(move |m| m.pause_queue(&planner, &worker_id, paused))?;
                // A resumed worker blocked in `next` takes its queue now.
                runtime.notify_changed();
                broadcast(&worker.project_id);
                Ok(ServerResponse::Board {
                    board: runtime.store().read(|m| m.board(&worker.project_id)),
                })
            }
            BoardRequest::Assign {
                ticket_id,
                worker_id,
                request_id,
            } => {
                let planner = planner()?;
                let id = ticket_id.clone();
                runtime.store().mutate(move |m| {
                    m.assign_ticket(&planner, &request_id, &id, &worker_id, super::now_ms())
                })?;
                let ticket = runtime
                    .store()
                    .read(|m| m.tickets.get(&ticket_id).cloned())
                    .ok_or_else(|| AgentError::new(AgentErrorCode::NotFound, "the ticket vanished"))?;
                changed(ticket)
            }
            BoardRequest::Spawn { ticket_id, spawn } => {
                let root_id = self.root_of(&runtime, &caller)?;
                let ticket = runtime.store().read(|m| m.ticket_for_root(&root_id, &ticket_id))?;
                let mut spawn = *spawn;
                if let AgentRequest::Spawn { name, task, .. } = &mut spawn {
                    if name.trim().is_empty() {
                        *name = ticket.title.clone();
                    }
                    *task = notmux_core::board::ticket_task(&ticket);
                }
                let response = self.agent(AgentEnvelope {
                    caller: caller.clone(),
                    request: spawn,
                })?;
                let AgentResponse::Run(worker) = response else {
                    return Err(AgentError::new(AgentErrorCode::LaunchFailed, "the spawn answered without a worker"));
                };
                let worker_id = worker.id.clone();
                let id = ticket_id.clone();
                runtime.store().mutate(move |m| {
                    let task_id = m
                        .assignments
                        .values()
                        .find(|a| a.worker_id == worker_id && a.sequence == 1)
                        .map(|a| a.id.clone())
                        .ok_or_else(|| AgentError::new(AgentErrorCode::NotFound, "the worker has no first assignment"))?;
                    m.link_ticket(&id, &task_id, super::now_ms())
                })?;
                let ticket = runtime
                    .store()
                    .read(|m| m.tickets.get(&ticket_id).cloned())
                    .ok_or_else(|| AgentError::new(AgentErrorCode::NotFound, "the ticket vanished"))?;
                changed(ticket)
            }
        }
    }

    /// The caller's run, which must be an active root.
    fn root_of(&self, runtime: &Runtime, caller: &Caller) -> Result<String, AgentError> {
        runtime.store().read(|m| {
            let run = m.resolve_caller(caller)?;
            m.require_active_root(&run.id).map(|r| r.id.clone())
        })
    }

    /// `wait` / `next`: ask until something arrives or the timeout passes.
    fn wait(
        &self,
        runtime: &Runtime,
        host: &mut ServerHost,
        caller: &Caller,
        request: &AgentRequest,
        timeout: Duration,
    ) -> Result<AgentResponse, AgentError> {
        let (response, _asked) = wait_loop(runtime, timeout, || {
            let response = runtime.handle(caller, request.clone(), host);
            host.flush(runtime);
            response
        })?;
        if is_empty(&response)
            && matches!(request, AgentRequest::Next { .. })
            && let Ok(run) = runtime.store().read(|m| m.resolve_caller(caller).cloned())
        {
            runtime.wait_ended(&run.id);
        }
        Ok(response)
    }
}

impl ServerExtension for ServerOrchestration {
    fn started(&self, context: ServerContext) {
        let layouts = Arc::new(LayoutStore::open(Some(super::orchestration_dir().join("layouts.json"))));
        let alive = context.clone();
        layouts.set_liveness(move |terminal| alive.is_live(terminal));
        // A project made for a new pane (the TUI's "new") runs the app's
        // on_project_open hook, as the app's "Add Project".
        layouts.set_new_project_hook(|record| {
            let global = notmux_config::settings::load_settings().hooks;
            notmux_hooks::fire_on_project_open_in(
                &record.hooks,
                &record.id,
                &record.name,
                &record.path,
                None,
                None,
                &global,
                None,
                None,
            );
        });
        ensure_registry(&layouts, &context);
        // The TUI's former workspaces (`tui:` projects) are listed projects
        // now; their terminals keep running. Only into a list the server
        // keeps (else at a later start).
        if layouts.registry_ready() {
            let listing = context.clone();
            layouts.fold_own_projects(&context, &|terminal| {
                listing
                    .list()
                    .into_iter()
                    .find(|t| t.terminal_id == terminal)
                    .and_then(|t| t.cwd)
            });
        }
        let _ = self.layouts.set(layouts.clone());
        // Runs whose terminal survived (an upgrade, an app restart) keep
        // running; the others were interrupted.
        let live: HashSet<String> = context
            .list()
            .into_iter()
            .filter(|t| !t.exited)
            .map(|t| t.terminal_id)
            .collect();
        match super::install_keeping(&|id| live.contains(id)) {
            Ok(runtime) => {
                watch_adopted_panes(runtime.clone(), context.clone(), layouts);
                let _ = self.runtime.set(runtime);
            }
            Err(e) => {
                log::error!("orchestration: unavailable in this server: {e}");
                *self.failure.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
            }
        }
        let _ = self.automation.set(super::automation::Automation::start(context.clone()));
        let _ = self.context.set(context);
    }

    fn handle(&self, body: &str) -> String {
        if let Ok(envelope) = serde_json::from_str::<LayoutEnvelope>(body)
            && envelope.kind == layout_shared::REQUEST_KIND
        {
            let response = self.layout(envelope.request);
            return serde_json::to_string(&response).unwrap_or_else(|e| {
                format!(r#"{{"type":"error","code":"internal","message":"cannot encode the answer: {e}"}}"#)
            });
        }
        if let Ok(envelope) = serde_json::from_str::<RegistryEnvelope>(body)
            && envelope.kind == notmux_state::registry::REQUEST_KIND
        {
            let response = self.registry(envelope.request);
            return serde_json::to_string(&response).unwrap_or_else(|e| {
                format!(r#"{{"type":"error","code":"internal","message":"cannot encode the answer: {e}"}}"#)
            });
        }
        if let Ok(envelope) = serde_json::from_str::<notmux_core::remote_project::ProjectEnvelope>(body)
            && envelope.kind == notmux_core::remote_project::REQUEST_KIND
        {
            // Changes of the project list are the server's (as for local
            // clients), not the app's.
            if let notmux_core::remote_project::ProjectRequest::Action { action } = &envelope.request
                && let Some(op) = registry_op_of(action)
            {
                // The app's answers name a new folder `folder_id`.
                let key = if matches!(op, ProjectOp::CreateFolder { .. }) { "folder_id" } else { "project_id" };
                let response = match self.registry(RegistryRequest::Op { op }) {
                    RegistryResponse::Done { project } => notmux_core::remote_project::ProjectResponse::Ok {
                        value: project.map(|id| serde_json::json!({ key: id })),
                    },
                    RegistryResponse::Error { message, .. } => {
                        notmux_core::remote_project::ProjectResponse::Error { message }
                    }
                    _ => notmux_core::remote_project::ProjectResponse::Ok { value: None },
                };
                return serde_json::to_string(&response).unwrap_or_else(|e| {
                    format!(r#"{{"type":"error","message":"cannot encode the answer: {e}"}}"#)
                });
            }
            let response = super::remote_projects::handle(
                &self.projects,
                self.layouts.get().map(|l| l.as_ref()),
                self.context.get(),
                envelope.request,
            );
            return serde_json::to_string(&response).unwrap_or_else(|e| {
                format!(r#"{{"type":"error","message":"cannot encode the answer: {e}"}}"#)
            });
        }
        let response = match serde_json::from_str::<ServerRequest>(body) {
            Err(e) => ServerResponse::Error {
                error: AgentError::usage(format!("invalid request: {e}")),
            },
            Ok(ServerRequest::Panes) => match self.parts() {
                Ok((runtime, _)) => ServerResponse::Panes {
                    panes: runtime.placements(),
                    runs: runtime.run_views(),
                },
                Err(error) => ServerResponse::Error { error },
            },
            Ok(ServerRequest::Agent { envelope }) => match self.agent(envelope) {
                Ok(response) => ServerResponse::Ok { response },
                Err(error) => ServerResponse::Error { error },
            },
            Ok(ServerRequest::Board { caller, request }) => match self.board(caller, request) {
                Ok(response) => response,
                Err(error) => ServerResponse::Error { error },
            },
            Ok(ServerRequest::Automation {
                request,
                caller_terminal,
            }) => match self.automation.get() {
                Some(automation) => match automation.handle(request, caller_terminal) {
                    Ok(result) => ServerResponse::Automation { result },
                    Err(error) => ServerResponse::AutomationError { error },
                },
                None => ServerResponse::AutomationError {
                    error: notmux_core::automation::AutomationError::new(
                        notmux_core::automation::codes::UNSUPPORTED,
                        "agent automation is still starting",
                    ),
                },
            },
        };
        serde_json::to_string(&response).unwrap_or_else(|e| {
            format!(r#"{{"kind":"error","error":{{"code":"storage_failed","message":"cannot encode the answer: {e}"}}}}"#)
        })
    }

    fn terminal_exited(&self, terminal_id: &str, exit_code: Option<u32>) {
        let Ok((runtime, context)) = self.parts() else {
            return;
        };
        let mut host = ServerHost::new(context.clone(), None, self.layouts.get().cloned());
        runtime.on_terminal_exit(terminal_id, exit_code, &mut host);
        host.flush(&runtime);
        // An ended agent's pane closes, in every client (notherdr closes a
        // worker's pane with its process).
        if let Some(layouts) = self.layouts.get()
            && let Some((project, slot)) = layouts.managed_slot_of(terminal_id)
        {
            layouts.remove_slot(&context, &project, &slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::test_support::{fake_exe, vendor_paths};
    use crate::new_id;
    use crate::runtime::test_support::FakeHost;
    use std::sync::Arc;

    /// A worktree's board is its main project's; other projects and unknown
    /// ids keep their own.
    #[test]
    fn a_worktree_uses_its_main_projects_board() -> Result<(), String> {
        let data: notmux_state::WorkspaceData = serde_json::from_str(
            r#"{"version": 1, "projects": [
                {"id": "shop", "name": "shop", "path": "/s", "worktree_ids": ["wt"]},
                {"id": "wt", "name": "wt", "path": "/w", "worktree_info": {"parent_project_id": "shop"}}
            ], "project_order": ["shop"]}"#,
        )
        .map_err(|e| e.to_string())?;
        let layouts = LayoutStore::open(None);
        layouts.import_workspace(&ServerContext::detached(), &data);
        assert_eq!(layouts.main_project_of("wt"), "shop");
        assert_eq!(layouts.main_project_of("shop"), "shop");
        assert_eq!(layouts.main_project_of("dir:/tmp"), "dir:/tmp");
        Ok(())
    }

    struct Setup {
        _dir: tempfile::TempDir,
        runtime: Runtime,
        host: Arc<Mutex<FakeHost>>,
        root: RunRecord,
        worker: RunRecord,
    }

    fn setup() -> Result<Setup, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).map_err(|e| e.to_string())?;
        fake_exe(&bin, "runner");
        let work = dir.path().join("w");
        std::fs::create_dir(&work).map_err(|e| e.to_string())?;
        let (runtime, _) = Runtime::open(&dir.path().join("orch"), vendor_paths(dir.path()), bin.to_string_lossy().into_owned())
            .map_err(|e| e.message)?;
        let mut host = FakeHost::default();
        host.projects.insert("p".into(), work.to_string_lossy().into_owned());
        host.terminals.insert("t".into(), "p".into());
        let by_term = Caller {
            run_id: None,
            terminal_id: Some("t".into()),
        };
        let AgentResponse::Run(root) = runtime
            .handle(&by_term, AgentRequest::Register { harness: HarnessKind::Notagent, total_start_budget: Some(2) }, &mut host)
            .map_err(|e| e.message)?
        else {
            return Err("register answered something else".into());
        };
        let spawn = AgentRequest::Spawn {
            request_id: new_id(),
            name: "w".into(),
            harness: HarnessKind::Generic,
            task: "t".into(),
            cwd: None,
            executable: None,
            argv: vec!["runner".into()],
            completion: None,
            agent_args: vec![],
            pane_id: None,
            place: None,
        };
        let AgentResponse::Run(worker) = runtime.handle(&by_term, spawn, &mut host).map_err(|e| e.message)? else {
            return Err("spawn answered something else".into());
        };
        Ok(Setup {
            _dir: dir,
            runtime,
            host: Arc::new(Mutex::new(host)),
            root,
            worker,
        })
    }

    fn ask(s: &Setup, caller: &Caller, request: &AgentRequest) -> Result<AgentResponse, AgentError> {
        let mut host = s.host.lock().unwrap_or_else(|p| p.into_inner());
        s.runtime.handle(caller, request.clone(), &mut *host)
    }

    /// An empty `next` sleeps until something changes instead of waking
    /// itself and spinning: over half a second it asks at most a few times
    /// (the first empty answer marks the worker as waiting, a real change;
    /// after that nothing wakes it).
    #[test]
    fn an_empty_next_sleeps_instead_of_spinning() -> Result<(), String> {
        let s = setup()?;
        let task = s.worker.current_task_id.clone().ok_or("no task")?;
        let caller = Caller {
            run_id: Some(s.worker.id.clone()),
            terminal_id: None,
        };
        let request = AgentRequest::Next {
            request_id: new_id(),
            after_task_id: Some(task),
            timeout_ms: Some(500),
        };
        let started = Instant::now();
        let (response, asked) =
            wait_loop(&s.runtime, Duration::from_millis(500), || ask(&s, &caller, &request)).map_err(|e| e.message)?;
        assert!(is_empty(&response));
        assert!(started.elapsed() >= Duration::from_millis(450), "it waited for the timeout");
        assert!(asked <= 3, "asked {asked} times: the waiter spun on its own notifications");
        Ok(())
    }

    /// A real change (a message for the worker) ends the wait promptly.
    #[test]
    fn a_message_wakes_the_waiting_worker() -> Result<(), String> {
        let s = setup()?;
        let task = s.worker.current_task_id.clone().ok_or("no task")?;
        let worker = Caller {
            run_id: Some(s.worker.id.clone()),
            terminal_id: None,
        };
        let root = Caller {
            run_id: Some(s.root.id.clone()),
            terminal_id: None,
        };
        let request = AgentRequest::Next {
            request_id: new_id(),
            after_task_id: Some(task),
            timeout_ms: Some(5_000),
        };
        let message = AgentRequest::Message {
            request_id: new_id(),
            recipient_id: s.worker.id.clone(),
            body: "answer".into(),
        };
        let (runtime, host) = (s.runtime.clone(), Arc::clone(&s.host));
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let mut host = host.lock().unwrap_or_else(|p| p.into_inner());
            runtime.handle(&root, message, &mut *host).map(|_| ())
        });
        let started = Instant::now();
        let (response, asked) =
            wait_loop(&s.runtime, Duration::from_millis(5_000), || ask(&s, &worker, &request)).map_err(|e| e.message)?;
        sender
            .join()
            .map_err(|_| "sender panicked".to_string())?
            .map_err(|e| e.message)?;
        let AgentResponse::Next(next) = response else {
            return Err("next answered something else".into());
        };
        assert_eq!(next.messages.len(), 1);
        assert!(started.elapsed() < Duration::from_secs(2), "woken by the change, not the timeout");
        assert!(asked <= 3, "asked {asked} times");
        Ok(())
    }

    /// notherdr's interactive launch: directory and variables only for the
    /// started program, never left behind in the shell.
    #[test]
    fn interactive_launch_command_sets_cwd_and_env_without_touching_the_shell() {
        let argv = vec!["claude".to_string(), "--model".to_string(), "a b".to_string()];
        let env = vec![("NOTMUX_RUN_ID".to_string(), "run 1".to_string())];
        assert_eq!(
            interactive_launch_command(&argv, &env, "/tmp/w d").as_deref(),
            Some("/bin/sh -c 'cd -- \"$0\" && exec \"$@\"' '/tmp/w d' env 'NOTMUX_RUN_ID=run 1' claude --model 'a b'")
        );
        assert!(interactive_launch_command(&argv, &[("A=B".to_string(), "c".to_string())], "/tmp").is_none());
    }

    #[test]
    fn only_a_shell_leading_its_foreground_counts_as_idle() {
        let shell = TerminalInfo {
            pid: Some(10),
            foreground_pid: Some(10),
            foreground: Some("-zsh".into()),
            ..TerminalInfo::default()
        };
        assert!(at_idle_shell(&shell));
        let running = TerminalInfo {
            foreground_pid: Some(11),
            foreground: Some("vim notes".into()),
            ..shell.clone()
        };
        assert!(!at_idle_shell(&running));
        let agent = TerminalInfo {
            agent_kind: Some("claude".into()),
            ..shell
        };
        assert!(!at_idle_shell(&agent));
    }

    #[test]
    fn launched_runs_are_listed_as_placements_with_their_root() -> Result<(), String> {
        let s = setup()?;
        let placements = s.runtime.placements();
        assert_eq!(placements.len(), 1, "the registered root has no pane of ours");
        let placement = &placements[0];
        assert_eq!(placement.run_id, s.worker.id);
        assert_eq!(placement.root_terminal_id.as_deref(), Some("t"));
        assert_eq!(s.runtime.terminal_of_slot(&placement.slot_id).as_deref(), Some(placement.terminal_id.as_str()));
        Ok(())
    }
}
