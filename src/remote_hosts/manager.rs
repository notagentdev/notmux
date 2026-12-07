//! The REMOTE section's machines: one SSH connection per host to its
//! session server (`ssh <host> notmux server bridge`, as `notmux tui
//! --ssh` connects), the host's projects from the server's arrangement and
//! its NotMux app, shown as remote projects in the workspace.

use super::link::{HostLink, SshBackend};
use super::ops::{Plan, Step, plan};
use super::view::{LOOSE_TERMINALS_ID, connection_id, host_view, prefix, strip};
use crate::remote::types::ActionRequest;
use crate::terminal::backend::TerminalBackend;
use crate::views::panels::toast::ToastManager;
use crate::views::root::TerminalsRegistry;
use crate::workspace::state::{LayoutNode, Workspace};
use gpui::*;
use notmux_core::api::StateResponse;
use notmux_core::remote_project::{ActionTransport, ProjectEvent};
use notmux_layout::shared::{LayoutEnvelope, LayoutEvent, LayoutRequest, LayoutResponse, SharedProject};
use notmux_state::registry::{Registry, RegistryEnvelope, RegistryEvent, RegistryRequest, RegistryResponse};
use notmux_terminal::pty_server::client::connect_over_ssh;
use notmux_terminal::pty_server::{ClientEvent, ServerClient, SpawnSpec, TermSize, TerminalInfo};
use notmux_views_sidebar::{RemoteHostSnapshot, RemoteHostStatus};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Client name in the host's `notmux server status`.
const CLIENT_NAME: &str = "notmux-app (remote)";
const LAYOUT_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest wait between two connection attempts.
const MAX_RETRY: Duration = Duration::from_secs(60);
/// Seconds between two listings of a connected host's terminals (the
/// "Terminals" entry follows them).
const LISTING_EVERY_TICKS: u32 = 3;

enum EventKind {
    Extension(String),
    Exited,
    Reconnected,
    Disconnected,
}

struct HostEvent {
    conn: String,
    generation: u64,
    kind: EventKind,
}

struct Host {
    conn: String,
    host: String,
    remote_command: String,
    status: RemoteHostStatus,
    link: Arc<HostLink>,
    /// Raised by every connection attempt; events and answers of older
    /// attempts are dropped.
    generation: u64,
    /// The connection worked before (a loss shows as reconnecting).
    was_connected: bool,
    failures: u32,
    projects: Vec<SharedProject>,
    /// The host server's project list (`None`: a server older than this
    /// app) and its sidebar order when listed.
    registry: Option<Registry>,
    order: Vec<String>,
    terminals: Vec<TerminalInfo>,
    /// The host's NotMux app state, for its services and git status
    /// (`None`: no app runs there).
    state: Option<StateResponse>,
    state_busy: bool,
    state_again: bool,
}

/// What a connection attempt brought back.
struct Connected {
    client: Arc<ServerClient>,
    ssh: notmux_terminal::pty_server::SshLink,
    projects: Vec<SharedProject>,
    registry: Option<Registry>,
    order: Vec<String>,
    terminals: Vec<TerminalInfo>,
    state: Option<StateResponse>,
}

pub struct RemoteHosts {
    workspace: Entity<Workspace>,
    terminals: TerminalsRegistry,
    hosts: Vec<Host>,
    events: async_channel::Sender<HostEvent>,
    ticks: u32,
}

fn layout_request(client: &ServerClient, request: LayoutRequest) -> Result<LayoutResponse, String> {
    let body = serde_json::to_string(&LayoutEnvelope::new(request)).map_err(|e| e.to_string())?;
    let answer = client.extension(&body, LAYOUT_TIMEOUT).map_err(|e| format!("{e:#}"))?;
    serde_json::from_str(&answer).map_err(|e| format!("unexpected answer of the notmux server: {e}"))
}

fn server_projects(client: &ServerClient) -> Result<Vec<SharedProject>, String> {
    server_listing(client).map(|(projects, _)| projects)
}

/// The host server's trees and sidebar order.
fn server_listing(client: &ServerClient) -> Result<(Vec<SharedProject>, Vec<String>), String> {
    match layout_request(client, LayoutRequest::List)? {
        LayoutResponse::Projects { projects, order, .. } => Ok((projects, order)),
        LayoutResponse::Error { message, .. } => Err(message),
        other => Err(format!("unexpected answer to the listing: {other:?}")),
    }
}

/// The host server's project list (`None`: a server older than this app).
fn server_registry(client: &ServerClient) -> Option<Registry> {
    let body = serde_json::to_string(&RegistryEnvelope::new(RegistryRequest::Get)).ok()?;
    let answer = client.extension(&body, LAYOUT_TIMEOUT).ok()?;
    match serde_json::from_str::<RegistryResponse>(&answer) {
        Ok(RegistryResponse::Registry { registry }) => Some(registry),
        _ => None,
    }
}

fn server_project(client: &ServerClient, id: &str) -> Result<SharedProject, String> {
    server_projects(client)?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| "the project is gone on the host".to_string())
}

/// Push a changed project; a stale base is retried once on the current one.
fn push_project(client: &ServerClient, id: &str, change: impl Fn(&mut SharedProject)) -> Result<(), String> {
    let mut project = server_project(client, id)?;
    for _ in 0..2 {
        let base = project.revision;
        change(&mut project);
        match layout_request(client, LayoutRequest::Push { project: project.clone(), base })? {
            LayoutResponse::Accepted { .. } => return Ok(()),
            LayoutResponse::Stale { project: current } => project = current,
            LayoutResponse::Error { message, .. } => return Err(message),
            other => return Err(format!("unexpected answer to the change: {other:?}")),
        }
    }
    Err("the project kept changing on the host; try again".to_string())
}

fn run_op(client: &ServerClient, op: notmux_layout::shared::PaneOp) -> Result<(), String> {
    match layout_request(client, LayoutRequest::Op { op })? {
        LayoutResponse::Done { .. } => Ok(()),
        LayoutResponse::Error { message, .. } => Err(message),
        other => Err(format!("unexpected answer to the operation: {other:?}")),
    }
}

fn new_shell(client: &ServerClient, cwd: Option<String>) -> Result<String, String> {
    let terminal_id = uuid::Uuid::new_v4().to_string();
    let spec = SpawnSpec::Shell {
        cwd,
        argv: Vec::new(),
        env: Vec::new(),
    };
    client
        .spawn(&terminal_id, spec, false, TermSize::default())
        .map_err(|e| format!("{e:#}"))?;
    Ok(terminal_id)
}

/// Carry out the server steps of an action, in order.
fn run_steps(client: &ServerClient, project_id: &str, path: Option<String>, steps: Vec<Step>) -> Result<(), String> {
    for step in steps {
        match step {
            Step::Op(op) => run_op(client, op)?,
            Step::CloseLast { pane } => {
                client.kill(&pane);
                push_project(client, project_id, |p| {
                    p.layout = None;
                    p.terminal_names.remove(&pane);
                })?;
            }
            Step::FirstTerminal => {
                let terminal = new_shell(client, path.clone())?;
                let slot = uuid::Uuid::new_v4().to_string();
                let leaf = LayoutNode::new_terminal_with_ids(slot, terminal.clone());
                if let Err(e) = push_project(client, project_id, |p| p.layout = Some(leaf.clone())) {
                    client.kill(&terminal);
                    return Err(e);
                }
            }
            Step::Rename { terminal_id, name } => {
                push_project(client, project_id, |p| {
                    if name.trim().is_empty() {
                        p.terminal_names.remove(&terminal_id);
                    } else {
                        p.terminal_names.insert(terminal_id.clone(), name.clone());
                    }
                })?;
            }
        }
    }
    Ok(())
}

impl RemoteHosts {
    pub fn new(workspace: Entity<Workspace>, terminals: TerminalsRegistry, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<HostEvent>();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Ok(event) = rx.recv().await {
                if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            workspace,
            terminals,
            hosts: Vec::new(),
            events: tx,
            ticks: 0,
        };
        for (host, command) in super::machines::load() {
            this.insert(host, command, cx);
        }
        this
    }

    fn insert(&mut self, host: String, remote_command: String, cx: &mut Context<Self>) {
        let conn = connection_id(&host);
        if self.hosts.iter().any(|h| h.conn == conn) {
            return;
        }
        let link = HostLink::new(conn.clone(), host.clone(), self.terminals.clone());
        self.hosts.push(Host {
            conn: conn.clone(),
            host,
            remote_command,
            status: RemoteHostStatus::Connecting,
            link,
            generation: 0,
            was_connected: false,
            failures: 0,
            projects: Vec::new(),
            registry: None,
            order: Vec::new(),
            terminals: Vec::new(),
            state: None,
            state_busy: false,
            state_again: false,
        });
        self.connect(&conn, cx);
    }

    fn host(&self, conn: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.conn == conn)
    }

    fn host_mut(&mut self, conn: &str) -> Option<&mut Host> {
        self.hosts.iter_mut().find(|h| h.conn == conn)
    }

    /// The machines for the sidebar.
    pub fn snapshots(&self) -> Vec<RemoteHostSnapshot> {
        self.hosts
            .iter()
            .map(|h| RemoteHostSnapshot {
                id: h.conn.clone(),
                host: h.host.clone(),
                status: h.status.clone(),
            })
            .collect()
    }

    /// Connected hosts: `(connection id, host)`.
    pub fn connected_hosts(&self) -> Vec<(String, String)> {
        self.hosts
            .iter()
            .filter(|h| h.status == RemoteHostStatus::Connected)
            .map(|h| (h.conn.clone(), h.host.clone()))
            .collect()
    }

    pub fn backend_for(&self, conn: &str) -> Option<Arc<dyn TerminalBackend>> {
        let link = self.host(conn)?.link.clone();
        Some(Arc::new(SshBackend { link }))
    }

    pub fn transport_for(&self, conn: &str) -> Option<Arc<dyn ActionTransport>> {
        let link: Arc<dyn ActionTransport> = self.host(conn)?.link.clone();
        Some(link)
    }

    /// The host's folder of one of its projects (app id), for reordering.
    pub fn folder_of(&self, conn: &str, project_id: &str) -> Option<String> {
        let id = strip(conn, project_id)?;
        self.host(conn)?
            .registry
            .as_ref()?
            .folders
            .iter()
            .find(|f| f.project_ids.iter().any(|p| p == id))
            .map(|f| f.id.clone())
    }

    /// Add a machine (also for `notmux tui`) and connect to it.
    pub fn add(&mut self, host: &str, remote_command: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let host = host.trim();
        let remote_command = remote_command.trim();
        if host.is_empty() {
            return Err("Enter a host".to_string());
        }
        if host.starts_with('-') || host.contains(char::is_whitespace) || host.contains('#') {
            return Err(format!("\"{host}\" is not an ssh host"));
        }
        if remote_command.contains('#') {
            return Err("The notmux path must not contain '#'".to_string());
        }
        if self.host(&connection_id(host)).is_some() {
            return Err(format!("{host} is already in the list"));
        }
        let command = if remote_command.is_empty() {
            super::machines::DEFAULT_REMOTE_COMMAND
        } else {
            remote_command
        };
        super::machines::add(host, command).map_err(|e| format!("Cannot save the machine list: {e}"))?;
        self.insert(host.to_string(), command.to_string(), cx);
        cx.notify();
        Ok(())
    }

    /// Remove a machine (also from `notmux tui`); its terminals keep running.
    pub fn remove(&mut self, conn: &str, cx: &mut Context<Self>) {
        let Some(index) = self.hosts.iter().position(|h| h.conn == conn) else {
            return;
        };
        let host = self.hosts.remove(index);
        if let Err(e) = super::machines::remove(&host.host) {
            ToastManager::error(format!("Cannot save the machine list: {e}"), cx);
        }
        host.link.close();
        host.link.drop_terminals();
        self.sync_workspace(cx);
        cx.notify();
    }

    /// Drop the connection and connect again.
    pub fn reconnect(&mut self, conn: &str, cx: &mut Context<Self>) {
        if let Some(host) = self.host(conn) {
            host.link.close();
        }
        self.connect(conn, cx);
    }

    fn connect(&mut self, conn: &str, cx: &mut Context<Self>) {
        let events = self.events.clone();
        let Some(host) = self.host_mut(conn) else {
            return;
        };
        host.generation += 1;
        host.status = if host.was_connected {
            RemoteHostStatus::Reconnecting
        } else {
            RemoteHostStatus::Connecting
        };
        let generation = host.generation;
        let (name, command, link) = (host.host.clone(), host.remote_command.clone(), host.link.clone());
        let conn_for_events = conn.to_string();
        let attempt = cx.background_executor().spawn(async move {
            let send = move |kind: EventKind| {
                let _ = events.send_blocking(HostEvent {
                    conn: conn_for_events.clone(),
                    generation,
                    kind,
                });
            };
            let reader_link = link.clone();
            let on_event = Box::new(move |event: ClientEvent| match event {
                ClientEvent::Data {
                    terminal_id,
                    bytes,
                    replay,
                } => reader_link.on_data(&terminal_id, &bytes, replay),
                ClientEvent::Resized { terminal_id, size } => reader_link.on_resized(&terminal_id, size),
                // The app attaches with the raw output; it never subscribes.
                ClientEvent::Surface(_) | ClientEvent::Image { .. } => {}
                ClientEvent::Exited { .. } => send(EventKind::Exited),
                ClientEvent::Reconnected => send(EventKind::Reconnected),
                ClientEvent::Disconnected => send(EventKind::Disconnected),
                ClientEvent::Extension { body } => send(EventKind::Extension(body)),
            });
            let version = env!("CARGO_PKG_VERSION");
            let (client, ssh) =
                connect_over_ssh(&name, &command, CLIENT_NAME, version, on_event).map_err(|e| format!("{e:#}"))?;
            let (projects, order) = match server_listing(&client) {
                Ok(listing) => listing,
                Err(e) => {
                    ssh.close();
                    return Err(e);
                }
            };
            let registry = server_registry(&client);
            let terminals = client.list().unwrap_or_default();
            let state = super::link::app_state(&client, &link.host);
            Ok(Connected {
                client,
                ssh,
                projects,
                registry,
                order,
                terminals,
                state,
            })
        });
        let conn = conn.to_string();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = attempt.await;
            let _ = this.update(cx, |this, cx| this.on_connected(&conn, generation, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn on_connected(&mut self, conn: &str, generation: u64, result: Result<Connected, String>, cx: &mut Context<Self>) {
        let Some(host) = self.host_mut(conn) else {
            if let Ok(connected) = result {
                connected.ssh.close();
            }
            return;
        };
        if host.generation != generation {
            if let Ok(connected) = result {
                connected.ssh.close();
            }
            return;
        }
        match result {
            Ok(connected) => {
                log::info!(
                    "remote {}: connected to notmux server {}",
                    host.host,
                    connected.client.identity().version
                );
                host.link.set(connected.client, connected.ssh);
                host.status = RemoteHostStatus::Connected;
                host.was_connected = true;
                host.failures = 0;
                host.projects = connected.projects;
                host.registry = connected.registry;
                host.order = connected.order;
                host.terminals = connected.terminals;
                host.state = connected.state;
                // Terminals shown from an earlier connection: their history
                // comes again in full and replaces what they show.
                let link = host.link.clone();
                for app_id in link.shown_terminals() {
                    link.attach(app_id, true);
                }
            }
            Err(message) => {
                log::warn!("remote {}: {message}", host.host);
                host.status = RemoteHostStatus::Error(message);
                host.failures += 1;
                let delay = Duration::from_secs(5u64.saturating_mul(1 << host.failures.min(4).saturating_sub(1)))
                    .min(MAX_RETRY);
                let conn = conn.to_string();
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.host(&conn).is_some_and(|h| h.generation == generation) {
                            this.connect(&conn, cx);
                        }
                    });
                })
                .detach();
            }
        }
        self.sync_workspace(cx);
        cx.notify();
    }

    fn on_event(&mut self, event: HostEvent, cx: &mut Context<Self>) {
        let Some(host) = self.host_mut(&event.conn) else {
            return;
        };
        if host.generation != event.generation {
            return;
        }
        match event.kind {
            EventKind::Extension(body) => {
                if let Ok(layout) = serde_json::from_str::<LayoutEvent>(&body) {
                    match layout {
                        LayoutEvent::LayoutChanged { project } => {
                            match host.projects.iter_mut().find(|p| p.id == project.id) {
                                Some(known) => *known = project,
                                None => host.projects.push(project),
                            }
                            self.sync_workspace(cx);
                        }
                        LayoutEvent::LayoutRemoved { project_id } => {
                            host.projects.retain(|p| p.id != project_id);
                            self.sync_workspace(cx);
                        }
                        // The host's sidebar order (its server's).
                        LayoutEvent::OrderChanged { order } => {
                            host.order = order;
                            self.sync_workspace(cx);
                        }
                        // Each app keeps its own focus and folded worktrees
                        // of a remote machine's projects, and its own zoom
                        // and right-click settings.
                        LayoutEvent::LayoutFocus { .. }
                        | LayoutEvent::CollapsedChanged { .. }
                        | LayoutEvent::ZoomChanged { .. }
                        | LayoutEvent::RightClickChanged { .. } => {}
                    }
                } else if let Ok(RegistryEvent::RegistryChanged { registry }) =
                    serde_json::from_str::<RegistryEvent>(&body)
                {
                    host.registry = Some(registry);
                    self.sync_workspace(cx);
                } else if let Ok(ProjectEvent::AppStateChanged) = serde_json::from_str::<ProjectEvent>(&body) {
                    let conn = event.conn.clone();
                    self.fetch_state(&conn, cx);
                }
            }
            EventKind::Exited => {
                // Exits reported while the connection is gone are not real.
                if host.link.client().is_some() {
                    let conn = event.conn.clone();
                    self.refresh_listing(&conn, cx);
                }
            }
            EventKind::Reconnected => {
                host.status = RemoteHostStatus::Connected;
                let conn = event.conn.clone();
                self.refresh_all(&conn, cx);
            }
            EventKind::Disconnected => {
                // The connection could not be re-established by itself.
                host.status = RemoteHostStatus::Reconnecting;
                host.link.close();
                let conn = event.conn.clone();
                let generation = event.generation;
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.host(&conn).is_some_and(|h| h.generation == generation) {
                            this.connect(&conn, cx);
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Every second: follow the connection state; now and then the host's
    /// terminals.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticks = self.ticks.wrapping_add(1);
        let mut changed = false;
        let mut listings = Vec::new();
        for host in &mut self.hosts {
            let Some(client) = host.link.any_client() else {
                continue;
            };
            let up = client.is_connected();
            match (&host.status, up) {
                (RemoteHostStatus::Connected, false) => {
                    host.status = RemoteHostStatus::Reconnecting;
                    changed = true;
                }
                (RemoteHostStatus::Reconnecting, true) => {
                    host.status = RemoteHostStatus::Connected;
                    changed = true;
                }
                _ => {}
            }
            if up && self.ticks.is_multiple_of(LISTING_EVERY_TICKS) {
                listings.push(host.conn.clone());
            }
        }
        for conn in listings {
            self.refresh_listing(&conn, cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// List the host's terminals again; the "Terminals" entry follows.
    fn refresh_listing(&mut self, conn: &str, cx: &mut Context<Self>) {
        let Some(host) = self.host(conn) else {
            return;
        };
        let Some(client) = host.link.client() else {
            return;
        };
        let generation = host.generation;
        let listing = cx.background_executor().spawn(async move { client.list() });
        let conn = conn.to_string();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let Ok(terminals) = listing.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let Some(host) = this.host_mut(&conn) else {
                    return;
                };
                if host.generation != generation {
                    return;
                }
                let key = |t: &[TerminalInfo]| -> Vec<(String, bool, bool)> {
                    t.iter().map(|i| (i.terminal_id.clone(), i.exited, i.dormant)).collect()
                };
                if key(&host.terminals) != key(&terminals) {
                    host.terminals = terminals;
                    this.sync_workspace(cx);
                }
            });
        })
        .detach();
    }

    /// Ask for the host app's state again (coalesced).
    fn fetch_state(&mut self, conn: &str, cx: &mut Context<Self>) {
        let Some(host) = self.host_mut(conn) else {
            return;
        };
        if host.state_busy {
            host.state_again = true;
            return;
        }
        host.state_busy = true;
        let link = host.link.clone();
        let generation = host.generation;
        let fetch = cx.background_executor().spawn(async move { link.app_state() });
        let conn = conn.to_string();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let state = fetch.await;
            let _ = this.update(cx, |this, cx| {
                let Some(host) = this.host_mut(&conn) else {
                    return;
                };
                host.state_busy = false;
                if host.generation == generation {
                    host.state = state;
                    this.sync_workspace(cx);
                }
                let again = this.host_mut(&conn).is_some_and(|h| std::mem::take(&mut h.state_again));
                if again {
                    this.fetch_state(&conn, cx);
                }
            });
        })
        .detach();
    }

    /// Fetch arrangement, terminals and app state again (after the
    /// connection re-established itself).
    fn refresh_all(&mut self, conn: &str, cx: &mut Context<Self>) {
        let Some(host) = self.host(conn) else {
            return;
        };
        let Some(client) = host.link.client() else {
            return;
        };
        let generation = host.generation;
        let fetch = cx
            .background_executor()
            .spawn(async move { (server_listing(&client), server_registry(&client), client.list()) });
        let conn = conn.to_string();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let (listing, registry, terminals) = fetch.await;
            let _ = this.update(cx, |this, cx| {
                let Some(host) = this.host_mut(&conn) else {
                    return;
                };
                if host.generation != generation {
                    return;
                }
                if let Ok((projects, order)) = listing {
                    host.projects = projects;
                    host.order = order;
                }
                if registry.is_some() {
                    host.registry = registry;
                }
                if let Ok(terminals) = terminals {
                    host.terminals = terminals;
                }
                this.sync_workspace(cx);
                this.fetch_state(&conn, cx);
            });
        })
        .detach();
    }

    /// Show every host's projects in the workspace (a host that is not
    /// connected shows none; one that reconnects keeps them).
    fn sync_workspace(&mut self, cx: &mut Context<Self>) {
        let views: Vec<(String, Option<super::view::HostView>)> = self
            .hosts
            .iter()
            .map(|h| {
                let shown = matches!(h.status, RemoteHostStatus::Connected | RemoteHostStatus::Reconnecting)
                    && h.was_connected;
                let view = shown.then(|| {
                    host_view(
                        &h.conn,
                        &h.host,
                        &h.projects,
                        h.registry.as_ref(),
                        &h.order,
                        &h.terminals,
                        h.state.as_ref(),
                    )
                });
                (h.conn.clone(), view)
            })
            .collect();
        let known: HashSet<String> = self.hosts.iter().map(|h| prefix(&h.conn)).collect();
        self.workspace.update(cx, |ws, cx| {
            // New terminals of projects waiting for one get the focus.
            let waiting: HashMap<String, Vec<String>> = ws
                .remote_sync
                .pending_focus()
                .iter()
                .map(|pid| {
                    let ids = ws
                        .project(pid)
                        .and_then(|p| p.layout.as_ref())
                        .map(|l| l.collect_terminal_ids())
                        .unwrap_or_default();
                    (pid.clone(), ids)
                })
                .collect();

            for (conn, view) in views {
                let pre = prefix(&conn);
                let Some(view) = view else {
                    ws.data.projects.retain(|p| !p.id.starts_with(&pre));
                    ws.data.folders.retain(|f| !f.id.starts_with(&pre));
                    ws.data.project_order.retain(|id| !id.starts_with(&pre));
                    ws.remote_sync.retain_not_starting_with(&pre);
                    continue;
                };
                let ids: HashSet<String> = view.projects.iter().map(|p| p.id.clone()).collect();
                ws.data.projects.retain(|p| !p.id.starts_with(&pre) || ids.contains(&p.id));
                for mut project in view.projects {
                    match ws.data.projects.iter_mut().find(|p| p.id == project.id) {
                        Some(existing) => {
                            // Split sizes, minimized panes and shown tabs
                            // are this app's own.
                            if let (Some(local), Some(server)) = (&existing.layout, &project.layout) {
                                project.layout = Some(LayoutNode::merge_visual_state(server, local));
                            }
                            project.hidden_terminals = std::mem::take(&mut existing.hidden_terminals);
                            *existing = project;
                        }
                        None => ws.data.projects.push(project),
                    }
                }
                let collapsed: HashSet<String> = ws
                    .data
                    .folders
                    .iter()
                    .filter(|f| f.id.starts_with(&pre) && f.collapsed)
                    .map(|f| f.id.clone())
                    .collect();
                ws.data.folders.retain(|f| !f.id.starts_with(&pre));
                for mut folder in view.folders {
                    folder.collapsed = collapsed.contains(&folder.id);
                    ws.data.folders.push(folder);
                }
                ws.data.project_order.retain(|id| !id.starts_with(&pre));
                ws.data.project_order.extend(view.order);
                ws.remote_sync.retain_not_starting_with(&pre);
                for (id, snapshot) in view.snapshots {
                    ws.remote_sync.set_snapshot(&id, snapshot);
                }
            }
            // Machines removed from the list.
            let gone = |id: &str| id.starts_with("remote:") && !known.iter().any(|pre| id.starts_with(pre));
            ws.data.projects.retain(|p| !(p.is_remote && gone(&p.id)));
            ws.data.folders.retain(|f| !gone(&f.id));
            ws.data.project_order.retain(|id| !gone(id));

            if !waiting.is_empty() {
                for pid in ws.drain_pending_remote_focus() {
                    let Some(old) = waiting.get(&pid) else {
                        continue;
                    };
                    let Some(layout) = ws.project(&pid).and_then(|p| p.layout.as_ref()) else {
                        // Still waiting for the new tree.
                        ws.queue_pending_remote_focus(&pid);
                        continue;
                    };
                    let new_id = layout.collect_terminal_ids().into_iter().find(|id| !old.contains(id));
                    match new_id.and_then(|id| layout.find_terminal_path(&id)) {
                        Some(path) => ws.set_focused_terminal(pid.clone(), path, cx),
                        None => ws.queue_pending_remote_focus(&pid),
                    }
                }
            }
            ws.notify_ui_only(cx);
        });
    }

    /// Carry out an action on a remote project (`project_id`: app id).
    /// Visual actions never get here (the dispatcher keeps them local).
    pub fn dispatch(&mut self, conn: &str, action: ActionRequest, cx: &mut Context<Self>) {
        let project_id = action_project(&action).map(str::to_string);
        if let Some(project_id) = &project_id
            && strip(conn, project_id) == Some(LOOSE_TERMINALS_ID)
        {
            self.dispatch_loose(conn, project_id, action, cx);
            return;
        }
        let tree = project_id
            .as_deref()
            .and_then(|id| self.workspace.read(cx).project(id))
            .and_then(|p| p.layout.clone());
        match plan(conn, &action, tree.as_ref()) {
            Err(message) => ToastManager::warning(message, cx),
            Ok(Plan::Local) => {}
            Ok(Plan::Forward) => self.send_action(conn, action, cx),
            Ok(Plan::Steps(steps)) => {
                let Some(project_id) = project_id else {
                    return;
                };
                if matches!(
                    action,
                    ActionRequest::CreateTerminal { .. } | ActionRequest::SplitTerminal { .. } | ActionRequest::AddTab { .. }
                ) {
                    self.workspace.update(cx, |ws, _| ws.queue_pending_remote_focus(&project_id));
                }
                let Some(host) = self.host(conn) else {
                    return;
                };
                let Some(client) = host.link.client() else {
                    ToastManager::warning(format!("Not connected to {}", host.host), cx);
                    return;
                };
                let host_project = strip(conn, &project_id).unwrap_or(&project_id).to_string();
                let path = host
                    .projects
                    .iter()
                    .find(|p| p.id == host_project)
                    .map(|p| p.path.clone())
                    .filter(|p| !p.is_empty());
                let work = cx
                    .background_executor()
                    .spawn(async move { run_steps(&client, &host_project, path, steps) });
                let name = host.host.clone();
                cx.spawn(async move |_this: WeakEntity<Self>, cx| {
                    if let Err(message) = work.await {
                        let _ = cx.update(|cx| ToastManager::warning(format!("{name}: {message}"), cx));
                    }
                })
                .detach();
            }
        }
    }

    /// The "Terminals" entry: new terminals are new shells of the host,
    /// closing kills; there is no arrangement to change.
    fn dispatch_loose(&mut self, conn: &str, project_id: &str, action: ActionRequest, cx: &mut Context<Self>) {
        let Some(host) = self.host(conn) else {
            return;
        };
        let Some(client) = host.link.client() else {
            ToastManager::warning(format!("Not connected to {}", host.host), cx);
            return;
        };
        match action {
            ActionRequest::CreateTerminal { .. } | ActionRequest::SplitTerminal { .. } | ActionRequest::AddTab { .. } => {
                self.workspace.update(cx, |ws, _| ws.queue_pending_remote_focus(project_id));
                let work = cx.background_executor().spawn(async move { new_shell(&client, None) });
                let conn = conn.to_string();
                let name = host.host.clone();
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    let result = work.await;
                    let _ = this.update(cx, |this, cx| match result {
                        Ok(_) => this.refresh_listing(&conn, cx),
                        Err(message) => ToastManager::warning(format!("{name}: {message}"), cx),
                    });
                })
                .detach();
            }
            ActionRequest::CloseTerminal { terminal_id, .. } => {
                if let Some(id) = strip(conn, &terminal_id) {
                    client.kill(id);
                }
                let conn = conn.to_string();
                self.refresh_listing(&conn, cx);
            }
            ActionRequest::CloseTerminals { terminal_ids, .. } => {
                for terminal_id in &terminal_ids {
                    if let Some(id) = strip(conn, terminal_id) {
                        client.kill(id);
                    }
                }
                let conn = conn.to_string();
                self.refresh_listing(&conn, cx);
            }
            _ => ToastManager::warning(
                "Terminals that belong to no project cannot be arranged or renamed".to_string(),
                cx,
            ),
        }
    }

    /// Send an action to the host as it is (its ids stripped): git and
    /// files run in the host's server, the rest in the host's app.
    pub fn send_action(&mut self, conn: &str, action: ActionRequest, cx: &mut Context<Self>) {
        let Some(host) = self.host(conn) else {
            return;
        };
        let action = crate::action_dispatch::strip_remote_ids(action, conn);
        let link = host.link.clone();
        let name = host.host.clone();
        let work = cx.background_executor().spawn(async move { link.post_action(action) });
        let conn = conn.to_string();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => this.fetch_state(&conn, cx),
                Err(message) => ToastManager::warning(format!("{name}: {message}"), cx),
            });
        })
        .detach();
    }
}

/// The project an action works on, if any.
fn action_project(action: &ActionRequest) -> Option<&str> {
    match action {
        ActionRequest::CreateTerminal { project_id }
        | ActionRequest::SplitTerminal { project_id, .. }
        | ActionRequest::AddTab { project_id, .. }
        | ActionRequest::CloseTerminal { project_id, .. }
        | ActionRequest::CloseTerminals { project_id, .. }
        | ActionRequest::MovePaneTo { project_id, .. }
        | ActionRequest::MoveTerminalToTabGroup { project_id, .. }
        | ActionRequest::MoveTab { project_id, .. }
        | ActionRequest::RenameTerminal { project_id, .. } => Some(project_id),
        _ => None,
    }
}
