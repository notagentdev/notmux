//! One host's live connection (`ssh <host> notmux server bridge`), shared
//! by everything that talks to the host: the terminals' transport, the
//! terminal backend of its project columns, and the git/file providers.
//! The connection behind it is replaced when the manager reconnects; the
//! views keep their handles.

use super::view::{prefixed, strip};
use crate::remote::types::ActionRequest;
use crate::terminal::backend::TerminalBackend;
use crate::terminal::shell_config::ShellType;
use crate::terminal::terminal::TerminalTransport;
use crate::views::root::TerminalsRegistry;
use notmux_core::remote_project::{ActionTransport, ProjectEnvelope, ProjectRequest, ProjectResponse};
use notmux_terminal::pty_server::client::SshLink;
use notmux_terminal::pty_server::{ServerClient, SpawnSpec, TermSize};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Git and file actions may take long (a push, a fetch, a big search).
const ACTION_TIMEOUT: Duration = Duration::from_secs(130);
/// How long an attach waits for its pane's terminal to be registered.
const REGISTRATION_WAIT: Duration = Duration::from_secs(3);

/// Full reset (RIS): clears screen and scrollback before a terminal's
/// history is replayed again on a new connection.
const RESET: &[u8] = b"\x1bc";

pub struct HostLink {
    pub conn: String,
    pub host: String,
    client: Mutex<Option<Arc<ServerClient>>>,
    ssh: Mutex<Option<SshLink>>,
    terminals: TerminalsRegistry,
}

impl HostLink {
    pub fn new(conn: String, host: String, terminals: TerminalsRegistry) -> Arc<Self> {
        Arc::new(Self {
            conn,
            host,
            client: Mutex::new(None),
            ssh: Mutex::new(None),
            terminals,
        })
    }

    /// The connection, while it is up.
    pub fn client(&self) -> Option<Arc<ServerClient>> {
        self.client.lock().clone().filter(|c| c.is_connected())
    }

    /// The connection, also while it re-establishes itself.
    pub fn any_client(&self) -> Option<Arc<ServerClient>> {
        self.client.lock().clone()
    }

    /// Use a new connection; the previous ssh process ends.
    pub fn set(&self, client: Arc<ServerClient>, ssh: SshLink) {
        *self.client.lock() = Some(client);
        if let Some(old) = self.ssh.lock().replace(ssh) {
            old.close();
        }
    }

    /// End the connection (the host's terminals keep running).
    pub fn close(&self) {
        *self.client.lock() = None;
        if let Some(ssh) = self.ssh.lock().take() {
            ssh.close();
        }
    }

    /// Output of a host terminal, from the connection's reader thread.
    pub fn on_data(&self, terminal_id: &str, bytes: &[u8], replay: bool) {
        let terminal = self.terminals.lock().get(&prefixed(&self.conn, terminal_id)).cloned();
        if let Some(terminal) = terminal {
            if replay {
                terminal.process_replayed_output(bytes);
            } else {
                terminal.process_output(bytes);
            }
        }
    }

    /// The host terminal's size changed (another client resized it).
    pub fn on_resized(&self, terminal_id: &str, size: TermSize) {
        let terminal = self.terminals.lock().get(&prefixed(&self.conn, terminal_id)).cloned();
        if let Some(terminal) = terminal {
            terminal.resize_grid_only(size.cols, size.rows);
        }
    }

    /// The app ids of this host's terminals shown here.
    pub fn shown_terminals(&self) -> Vec<String> {
        let prefix = super::view::prefix(&self.conn);
        self.terminals
            .lock()
            .keys()
            .filter(|id| id.starts_with(&prefix))
            .cloned()
            .collect()
    }

    /// Forget this host's terminals (the host was removed).
    pub fn drop_terminals(&self) {
        let prefix = super::view::prefix(&self.conn);
        self.terminals.lock().retain(|id, _| !id.starts_with(&prefix));
    }

    /// Receive a host terminal's output (with its history) in the app
    /// terminal `app_id`, once its pane registered it; a terminal left over
    /// from a restart of the host is started again. `reset`: the terminal
    /// shows output of an earlier connection, which the history replaces.
    pub fn attach(self: &Arc<Self>, app_id: String, reset: bool) {
        let Some(client) = self.client() else {
            return;
        };
        let Some(host_id) = strip(&self.conn, &app_id).map(str::to_string) else {
            return;
        };
        let link = self.clone();
        let spawned = std::thread::Builder::new().name("remote-attach".into()).spawn(move || {
            // The pane registers its terminal right after asking for it; the
            // history must not arrive before.
            let deadline = Instant::now() + REGISTRATION_WAIT;
            let terminal = loop {
                if let Some(terminal) = link.terminals.lock().get(&app_id).cloned() {
                    break terminal;
                }
                if Instant::now() >= deadline {
                    log::warn!("remote {}: no pane registered terminal {app_id}", link.host);
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            if reset {
                terminal.process_replayed_output(RESET);
            }
            match client.attach(&host_id) {
                Ok(Some(info)) if !info.exited => {}
                Ok(Some(info)) if info.dormant => {
                    let spec = SpawnSpec::Shell {
                        cwd: info.cwd.clone(),
                        argv: info.argv.clone(),
                        env: Vec::new(),
                    };
                    if let Err(e) = client.spawn(&host_id, spec, false, info.size) {
                        log::warn!("remote {}: restoring terminal {host_id} failed: {e:#}", link.host);
                    }
                }
                Ok(_) => log::info!("remote {}: terminal {host_id} no longer runs", link.host),
                Err(e) => log::warn!("remote {}: attaching terminal {host_id} failed: {e:#}", link.host),
            }
        });
        if let Err(e) = spawned {
            log::error!("remote: cannot start an attach thread: {e}");
        }
    }

    /// The workspace state of the host's NotMux app (`None`: no app runs
    /// there, or it could not be asked).
    pub fn app_state(&self) -> Option<notmux_core::api::StateResponse> {
        app_state(self.client()?.as_ref(), &self.host)
    }
}

/// One remote-project request to the server on `host`.
fn project_request(
    client: &ServerClient,
    host: &str,
    request: ProjectRequest,
    timeout: Duration,
) -> Result<Option<serde_json::Value>, String> {
    let body = serde_json::to_string(&ProjectEnvelope::new(request)).map_err(|e| e.to_string())?;
    let answer = client.extension(&body, timeout).map_err(|e| format!("{e:#}"))?;
    let response: ProjectResponse = serde_json::from_str(&answer)
        .map_err(|_| format!("the notmux server on {host} does not know remote projects; update NotMux there"))?;
    response.into_result()
}

/// The workspace state of the NotMux app on `host` (`None`: no app runs
/// there, or it could not be asked).
pub fn app_state(client: &ServerClient, host: &str) -> Option<notmux_core::api::StateResponse> {
    match project_request(client, host, ProjectRequest::State, Duration::from_secs(25)) {
        Ok(Some(value)) => serde_json::from_value(value)
            .map_err(|e| log::warn!("remote {host}: unreadable app state: {e}"))
            .ok(),
        Ok(None) => None,
        Err(e) => {
            log::debug!("remote {host}: no app state: {e}");
            None
        }
    }
}

impl ActionTransport for HostLink {
    fn post_action(&self, action: ActionRequest) -> Result<Option<serde_json::Value>, String> {
        let client = self
            .client()
            .ok_or_else(|| format!("not connected to {}", self.host))?;
        project_request(&client, &self.host, ProjectRequest::Action { action }, ACTION_TIMEOUT)
    }
}

impl TerminalTransport for HostLink {
    fn send_input(&self, terminal_id: &str, data: &[u8]) {
        if let (Some(client), Some(id)) = (self.any_client(), strip(&self.conn, terminal_id)) {
            client.send_input(id, data);
        }
    }

    fn resize(&self, terminal_id: &str, cols: u16, rows: u16) {
        if let (Some(client), Some(id)) = (self.any_client(), strip(&self.conn, terminal_id)) {
            client.resize(id, TermSize { cols, rows });
        }
    }

    fn uses_mouse_backend(&self) -> bool {
        false
    }

    fn resize_debounce_ms(&self) -> u64 {
        150
    }
}

/// The terminal backend of a remote project's column: its terminals live
/// in the host's session server.
pub struct SshBackend {
    pub link: Arc<HostLink>,
}

impl TerminalBackend for SshBackend {
    fn transport(&self) -> Arc<dyn TerminalTransport> {
        self.link.clone()
    }

    fn create_terminal(&self, _cwd: &str, _shell: Option<&ShellType>) -> anyhow::Result<String> {
        anyhow::bail!("terminals of a remote project are started by its host")
    }

    fn reconnect_terminal(&self, terminal_id: &str, _cwd: &str, _shell: Option<&ShellType>) -> anyhow::Result<String> {
        self.link.attach(terminal_id.to_string(), false);
        Ok(terminal_id.to_string())
    }

    fn kill(&self, terminal_id: &str) {
        if let (Some(client), Some(id)) = (self.link.client(), strip(&self.link.conn, terminal_id)) {
            client.kill(id);
        }
    }

    fn capture_buffer(&self, _terminal_id: &str) -> Option<PathBuf> {
        None
    }

    fn supports_buffer_capture(&self) -> bool {
        false
    }

    fn is_remote(&self) -> bool {
        true
    }

    fn get_shell_pid(&self, _terminal_id: &str) -> Option<u32> {
        None
    }

    fn get_service_pids(&self, _terminal_id: &str) -> Vec<u32> {
        Vec::new()
    }

    fn replays_history_on_reattach(&self, _terminal_id: &str) -> bool {
        true
    }

    fn reattach_existing(&self, terminal_id: &str) -> bool {
        if self.link.client().is_none() {
            return false;
        }
        self.link.attach(terminal_id.to_string(), false);
        true
    }
}
