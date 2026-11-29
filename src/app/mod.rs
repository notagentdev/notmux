mod agent_detection;
mod detached_terminals;
pub mod headless;
mod board_sync;
mod layout_sync;
mod orchestration;
mod remote_commands;
mod remote_projects;

use crate::git::watcher::GitStatusWatcher;
use crate::remote::auth::AuthStore;
use crate::remote::bridge;
use crate::remote::pty_broadcaster::PtyBroadcaster;
use crate::remote::server::RemoteServer;
use crate::remote::{GlobalRemoteInfo, RemoteInfo};
use crate::remote_hosts::RemoteHosts;
use crate::services::manager::ServiceManager;
use crate::settings::{GlobalSettings, settings};
use crate::terminal::pty_manager::{PtyEvent, PtyManager};
use crate::views::panels::toast::ToastManager;
use crate::views::root::{RootView, TerminalsRegistry};
use crate::workspace::persistence;
use crate::workspace::request_broker::RequestBroker;
use crate::workspace::state::{GlobalWorkspace, Workspace, WorkspaceData};
use crate::workspace::worktree_sync::WorktreeSyncWatcher;
use async_channel::Receiver;
use gpui::*;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::watch as tokio_watch;
use notmux_core::api::ApiGitStatus;

/// Set up an observer that loads/unloads service configs when projects change.
/// Handles deferred worktrees by skipping projects whose directory doesn't exist yet.
pub(crate) fn observe_project_services<T: 'static>(
    workspace: &Entity<Workspace>,
    service_manager: &Entity<ServiceManager>,
    cx: &mut Context<T>,
) {
    let service_manager = service_manager.clone();
    let known: Arc<parking_lot::Mutex<HashSet<String>>> =
        Arc::new(parking_lot::Mutex::new(HashSet::new()));

    // Initial load
    {
        let data = workspace.read(cx).data().clone();
        sync_services(&data, &mut known.lock(), &service_manager, cx);
    }

    let known_for_observer = known.clone();
    cx.observe(workspace, move |_this, workspace: Entity<Workspace>, cx| {
        let data = workspace.read(cx).data().clone();
        sync_services(&data, &mut known_for_observer.lock(), &service_manager, cx);
    })
    .detach();
}

fn sync_services(
    data: &WorkspaceData,
    known: &mut HashSet<String>,
    service_manager: &Entity<ServiceManager>,
    cx: &mut impl AppContext,
) {
    let current_ids: HashSet<String> = data
        .projects
        .iter()
        .filter(|p| !p.is_remote)
        .map(|p| p.id.clone())
        .collect();

    for p in &data.projects {
        if p.is_remote || known.contains(&p.id) {
            continue;
        }
        // Skip projects whose directory doesn't exist yet (deferred worktrees).
        if !std::path::Path::new(&p.path).exists() {
            continue;
        }
        service_manager.update(cx, |sm, cx| {
            sm.load_project_services(&p.id, &p.path, &p.service_terminals, cx);
        });
        known.insert(p.id.clone());
    }

    let removed: Vec<String> = known.difference(&current_ids).cloned().collect();
    for id in &removed {
        service_manager.update(cx, |sm, cx| {
            sm.unload_project_services(id, cx);
        });
        known.remove(id);
    }
}

/// Main application state and view
pub struct NotMux {
    root_view: Entity<RootView>,
    pub(crate) workspace: Entity<Workspace>,
    #[allow(dead_code)]
    request_broker: Entity<RequestBroker>,
    pub(crate) pty_manager: Arc<PtyManager>,
    pub(crate) terminals: TerminalsRegistry,
    /// Track which detached windows we've already opened
    pub(crate) opened_detached_windows: HashSet<String>,
    /// Flag indicating workspace needs to be saved (for debouncing)
    /// Note: Field is read by spawned tasks, not directly
    #[allow(dead_code)]
    save_pending: Arc<AtomicBool>,
    // ── Git status watcher ────────────────────────────────────────────
    #[allow(dead_code)]
    git_watcher: Entity<GitStatusWatcher>,
    // ── Worktree sync watcher ────────────────────────────────────────
    #[allow(dead_code)]
    worktree_sync: Entity<WorktreeSyncWatcher>,
    git_status_tx: Arc<tokio_watch::Sender<HashMap<String, ApiGitStatus>>>,
    remote_subscribed_terminals: Arc<std::sync::RwLock<HashMap<u64, HashSet<String>>>>,
    next_remote_connection_id: Arc<AtomicU64>,
    // ── Remote control fields ───────────────────────────────────────────
    remote_server: Option<RemoteServer>,
    pub auth_store: Arc<AuthStore>,
    pub(crate) pty_broadcaster: Arc<PtyBroadcaster>,
    pub(crate) state_version: Arc<tokio_watch::Sender<u64>>,
    remote_info: RemoteInfo,
    listen_addr: IpAddr,
    /// Whether the listen address was forced via CLI --listen flag
    force_remote: bool,
    /// Whether the running server is announced as remote-accessible (drives the
    /// status-bar REMOTE/Pair affordance). False when it runs loopback-only for
    /// local notifications.
    server_for_remote: bool,
    /// Service manager for project-scoped background processes
    service_manager: Entity<ServiceManager>,
    /// The pane arrangement shared through the session server.
    pub(crate) layout_sync: layout_sync::LayoutSync,
}

impl NotMux {
    pub fn new(
        workspace_data: WorkspaceData,
        pty_manager: Arc<PtyManager>,
        pty_events: Receiver<PtyEvent>,
        listen_addr: Option<IpAddr>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let force_remote = listen_addr.is_some();
        let listen_addr = listen_addr.unwrap_or_else(|| {
            cx.global::<GlobalSettings>()
                .0
                .read(cx)
                .get()
                .remote_listen_address
                .parse::<IpAddr>()
                .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        });
        // Create workspace entity
        let workspace = cx.new(|_cx| Workspace::new(workspace_data));
        cx.set_global(GlobalWorkspace(workspace.clone()));
        crate::terminal::snapshot_persist::purge_stale_snapshots(cx);

        // Create request broker entity (decoupled UI request routing)
        let request_broker = cx.new(|_| RequestBroker::new());

        // Shared flag for debounced save
        let save_pending = Arc::new(AtomicBool::new(false));
        // Track last saved data_version to skip saves for UI-only changes
        let last_saved_version = Arc::new(AtomicU64::new(0));

        // Set up debounced auto-save on workspace changes
        let save_pending_for_observer = save_pending.clone();
        let last_saved_version_for_observer = last_saved_version.clone();
        let workspace_for_save = workspace.clone();
        cx.observe(&workspace, move |_this, _workspace, cx| {
            // Check if persistent data actually changed
            let current_version = _workspace.read(cx).data_version();
            if current_version == last_saved_version_for_observer.load(Ordering::Relaxed) {
                return; // UI-only change, skip save
            }

            save_pending_for_observer.store(true, Ordering::Relaxed);

            let save_pending = save_pending_for_observer.clone();
            let last_saved = last_saved_version_for_observer.clone();
            let workspace = workspace_for_save.clone();
            cx.spawn(async move |_, cx| {
                smol::Timer::after(std::time::Duration::from_millis(500)).await;

                if save_pending.swap(false, Ordering::Relaxed) {
                    let (data, version) = cx.update(|cx| {
                        let ws = workspace.read(cx);
                        (ws.data().clone(), ws.data_version())
                    });
                    let active_session = cx.update(|cx| {
                        cx.global::<GlobalSettings>()
                            .0
                            .read(cx)
                            .settings
                            .active_session
                            .clone()
                    });
                    match persistence::save_active_workspace(&data, active_session.as_deref()) {
                        Ok(()) => {
                            last_saved.store(version, Ordering::Relaxed);
                        }
                        Err(e) => {
                            log::error!("Failed to save workspace: {}", e);
                            cx.update(|cx| {
                                ToastManager::error(format!("Failed to save workspace: {}", e), cx);
                            });
                            // Don't update last_saved — next mutation will retry the save
                        }
                    }
                }
            })
            .detach();
        })
        .detach();

        // Create root view (get terminals registry from it)
        let pty_manager_clone = pty_manager.clone();
        let request_broker_clone = request_broker.clone();
        let root_view = cx.new(|cx| {
            RootView::new(
                workspace.clone(),
                request_broker_clone,
                pty_manager_clone,
                cx,
            )
        });

        // Get terminals registry from root view
        let terminals = root_view.read(cx).terminals().clone();

        // Reap terminals orphaned by project deletion: delete_project queues
        // its terminal ids; kill their PTYs and drop the registry entries so
        // running agents and their notifications don't outlive the project.
        // Every delete path (menu, sidebar, CLI, worktree removal) funnels
        // through this observer.
        let pty_for_cleanup = pty_manager.clone();
        let terminals_for_cleanup = terminals.clone();
        cx.observe(&workspace, move |_this, workspace, cx| {
            let cleanups =
                workspace.update(cx, |ws, _| ws.drain_pending_terminal_cleanup());
            if cleanups.is_empty() {
                return;
            }
            let mut reg = terminals_for_cleanup.lock();
            for c in cleanups {
                if let Some(ref slot_id) = c.slot_id {
                    crate::terminal::snapshot_persist::clear_slot_snapshot(
                        &c.project_path,
                        slot_id,
                    );
                }
                pty_for_cleanup.kill(&c.terminal_id);
                reg.remove(&c.terminal_id);
            }
        })
        .detach();

        // Create service manager for project-scoped background processes
        let local_backend_for_services: Arc<dyn crate::terminal::backend::TerminalBackend> =
            Arc::new(crate::terminal::backend::LocalBackend::new(
                pty_manager.clone(),
            ));
        let service_manager = cx
            .new(|_cx| ServiceManager::new(local_backend_for_services.clone(), terminals.clone()));
        root_view.update(cx, |rv, cx| {
            rv.set_service_manager(service_manager.clone(), cx);
        });

        // Create HookRunner for PTY-backed hook execution
        cx.set_global(crate::workspace::hooks::HookRunner::new(
            local_backend_for_services.clone(),
            terminals.clone(),
        ));

        // Machines of the REMOTE section (shared with `notmux tui`), reached
        // over SSH; connecting starts with the manager.
        let remote_manager = cx.new(|cx| RemoteHosts::new(workspace.clone(), terminals.clone(), cx));
        root_view.update(cx, |rv, cx| {
            rv.set_remote_manager(remote_manager.clone(), cx);
        });

        // Observe window bounds changes: trigger re-render and persist size/position.
        cx.observe_window_bounds(window, |_this, window, cx| {
            let bounds = window.window_bounds().get_bounds();
            let x: f32 = bounds.origin.x.into();
            let y: f32 = bounds.origin.y.into();
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            cx.global::<GlobalSettings>().0.clone().update(cx, |s, cx| {
                s.set_window_bounds(x, y, w, h, cx);
            });
            cx.notify();
        })
        .detach();

        // ── Git status watcher ─────────────────────────────────────────
        let (git_status_tx, _) = tokio_watch::channel(HashMap::new());
        let git_status_tx = Arc::new(git_status_tx);
        let remote_subscribed_terminals: Arc<std::sync::RwLock<HashMap<u64, HashSet<String>>>> =
            Arc::new(std::sync::RwLock::new(HashMap::new()));
        let next_remote_connection_id = Arc::new(AtomicU64::new(0));
        let git_watcher = cx.new({
            let workspace = workspace.clone();
            let git_status_tx = git_status_tx.clone();
            let remote_subscribed_terminals = remote_subscribed_terminals.clone();
            |cx| GitStatusWatcher::new(workspace, git_status_tx, remote_subscribed_terminals, cx)
        });

        // ── Worktree sync watcher ─────────────────────────────────────
        let worktree_sync = cx.new({
            let workspace = workspace.clone();
            |cx| WorktreeSyncWatcher::new(workspace, cx)
        });

        // Pass git_watcher to root view so ProjectColumns can observe it
        root_view.update(cx, |rv, cx| {
            rv.set_git_watcher(git_watcher.clone(), cx);
        });

        // ── Remote control setup ────────────────────────────────────────
        let auth_store = Arc::new(AuthStore::new());
        let pty_broadcaster = Arc::new(PtyBroadcaster::new());
        // Publish PTY output directly from reader threads (bypasses GPUI event loop latency)
        pty_manager.set_output_sink(pty_broadcaster.clone());
        let (state_version_tx, _) = tokio_watch::channel(0u64);
        let state_version = Arc::new(state_version_tx);
        let remote_info = RemoteInfo::new();
        cx.set_global(GlobalRemoteInfo(remote_info.clone()));

        // Bump state_version on workspace changes
        let sv = state_version.clone();
        cx.observe(&workspace, move |_this, _workspace, _cx| {
            sv.send_modify(|v| *v += 1);
        })
        .detach();

        // Create bridge channel and start command loop
        let (bridge_tx, bridge_rx) = bridge::bridge_channel();

        // Agent orchestration runs in the session server; the app shows its
        // panes (fetched once the manager exists, see below).
        let mut manager = Self {
            root_view,
            workspace: workspace.clone(),
            request_broker,
            pty_manager,
            terminals,
            opened_detached_windows: HashSet::new(),
            save_pending,
            git_watcher,
            worktree_sync,
            git_status_tx: git_status_tx.clone(),
            remote_subscribed_terminals: remote_subscribed_terminals.clone(),
            next_remote_connection_id: next_remote_connection_id.clone(),
            remote_server: None,
            auth_store: auth_store.clone(),
            pty_broadcaster: pty_broadcaster.clone(),
            state_version: state_version.clone(),
            remote_info: remote_info.clone(),
            listen_addr,
            force_remote,
            server_for_remote: false,
            service_manager: service_manager.clone(),
            layout_sync: Default::default(),
        };

        // Start PTY event loop (centralized for all windows)
        manager.start_pty_event_loop(pty_events, cx);
        // The arrangement comes from the session server (worker panes the
        // orchestration opened while the app was closed included); run
        // states of live workers.
        manager.start_layout_sync(cx);
        manager.start_board_sync(cx);
        manager.reconcile_orchestration(cx);

        // Start remote command bridge loop
        let local_backend: Arc<dyn crate::terminal::backend::TerminalBackend> = Arc::new(
            crate::terminal::backend::LocalBackend::new(manager.pty_manager.clone()),
        );
        manager.start_remote_command_loop(bridge_rx, local_backend, cx);
        // Apps on other machines reach this machine's projects through the
        // session server; this app answers what lives in its workspace.
        manager.start_remote_project_serving(&bridge_tx, cx);
        manager.start_agent_detection_loop(cx);

        // Set up observer for detached terminals
        cx.observe(&workspace, move |this, workspace, cx| {
            this.handle_detached_terminals_changed(workspace, cx);
        })
        .detach();

        // Observe workspace to load/unload service configs when projects change
        observe_project_services(&workspace, &service_manager, cx);

        // Observe service manager to sync terminal IDs back to workspace for persistence
        {
            let workspace_for_svc = workspace.clone();
            cx.observe(&service_manager, move |_this, service_manager, cx| {
                let sm = service_manager.read(cx);
                // Collect project IDs that have services
                let project_ids: Vec<String> = sm
                    .instances()
                    .keys()
                    .map(|(pid, _)| pid.clone())
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();

                let terminal_maps: Vec<(String, HashMap<String, String>)> = project_ids
                    .into_iter()
                    .map(|pid| {
                        let ids = sm.service_terminal_ids(&pid);
                        (pid, ids)
                    })
                    .collect();

                workspace_for_svc.update(cx, |ws, cx| {
                    for (project_id, terminals) in terminal_maps {
                        ws.sync_service_terminals(&project_id, terminals, cx);
                    }
                });
            })
            .detach();
        }

        // The local HTTP action server backs both the `notmux` CLI / agent
        // notifications (loopback only) and — when enabled — remote access. Run
        // it whenever notifications OR the remote server are on, binding an
        // externally-reachable address only for the remote server so the CLI
        // works locally without exposing the device. A single server serves
        // both, so the two toggles never collide.
        let settings = cx.global::<GlobalSettings>().0.clone();
        {
            let (remote_enabled, hooks_enabled, listen_address) = {
                let s = settings.read(cx).get();
                (
                    s.remote_server_enabled,
                    s.agent_hooks_enabled,
                    s.remote_listen_address.clone(),
                )
            };
            manager.sync_remote_server(&bridge_tx, remote_enabled, hooks_enabled, &listen_address);

            // Re-install the agent hook configs on every launch so the hook
            // commands stay current (the notmux binary path and hook bodies can
            // change between versions) instead of only updating on a settings
            // toggle. All agents except the shell integration — that writes to
            // the user's rc and must not churn it on every launch.
            if hooks_enabled {
                if let Err(e) = notmux_hooks::agent_hooks::install_claude() {
                    log::warn!("Claude hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_codex() {
                    log::warn!("Codex hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_notagent() {
                    log::warn!("notagent hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_notagent_lite() {
                    log::warn!("notagent-lite hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_opencode() {
                    log::warn!("OpenCode hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_pi() {
                    log::warn!("Pi hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_antigravity() {
                    log::warn!("Antigravity hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_cursor() {
                    log::warn!("Cursor hook install on startup: {e}");
                }
                if let Err(e) = notmux_hooks::agent_hooks::install_kimi() {
                    log::warn!("Kimi Code hook install on startup: {e}");
                }
            }
        }

        // Re-sync whenever either toggle (or the listen address) changes.
        let bridge_tx_for_observer = bridge_tx.clone();
        cx.observe(&settings, move |this, settings, cx| {
            let (remote_enabled, hooks_enabled, listen_address) = {
                let s = settings.read(cx).get();
                (
                    s.remote_server_enabled,
                    s.agent_hooks_enabled,
                    s.remote_listen_address.clone(),
                )
            };
            this.sync_remote_server(
                &bridge_tx_for_observer,
                remote_enabled,
                hooks_enabled,
                &listen_address,
            );
        })
        .detach();

        // Note: updater is now handled by the notmux-ext-updater extension.
        // GlobalUpdateInfo is set in main.rs via notmux_ext_updater::init().

        manager
    }

    /// Reconcile the running server with the desired state derived from the
    /// notification (`agent_hooks_enabled`) and remote (`remote_server_enabled`)
    /// toggles. One server serves both, so the two features never collide: this
    /// runs at most a single server and only rebinds when the target changes.
    fn sync_remote_server(
        &mut self,
        bridge_tx: &bridge::BridgeSender,
        remote_enabled: bool,
        hooks_enabled: bool,
        listen_address: &str,
    ) {
        let for_remote = self.force_remote || remote_enabled;
        let desired: Option<IpAddr> = if self.force_remote {
            // `--remote` / `--listen` pins the address regardless of settings.
            Some(self.listen_addr)
        } else if remote_enabled {
            Some(
                listen_address
                    .parse::<IpAddr>()
                    .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            )
        } else if hooks_enabled {
            // Local notifications only → loopback, never exposed to the network.
            Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        } else {
            None
        };

        let current = self
            .remote_server
            .as_ref()
            .map(|_| (self.listen_addr, self.server_for_remote));
        match desired {
            Some(addr) if current != Some((addr, for_remote)) => {
                if self.remote_server.is_some() {
                    self.stop_remote_server();
                }
                self.listen_addr = addr;
                self.server_for_remote = for_remote;
                self.start_remote_server(bridge_tx.clone(), for_remote);
            }
            None if self.remote_server.is_some() => {
                self.stop_remote_server();
                self.server_for_remote = false;
            }
            _ => {}
        }
    }

    /// Start the remote HTTP/WS server. `for_remote` is true only when the user
    /// enabled remote access; when false the server runs loopback-only for local
    /// notifications and stays invisible in the UI.
    fn start_remote_server(&mut self, bridge_tx: bridge::BridgeSender, for_remote: bool) {
        match RemoteServer::start(
            bridge_tx,
            self.auth_store.clone(),
            self.pty_broadcaster.clone(),
            self.state_version.clone(),
            self.listen_addr,
            self.git_status_tx.clone(),
            self.remote_subscribed_terminals.clone(),
            self.next_remote_connection_id.clone(),
        ) {
            Ok(server) => {
                let port = server.port();
                log::info!(
                    "Local control server started on {}:{}",
                    self.listen_addr,
                    port
                );

                // Only surface the REMOTE / Pair affordance (and console pairing
                // code) when remote access is actually enabled. The always-on
                // loopback server for notifications stays invisible.
                if for_remote {
                    self.remote_info.set_active(port, self.auth_store.clone());
                    if !self.listen_addr.is_loopback() {
                        let code = self.auth_store.get_or_create_code();
                        println!("Remote server listening on port {port}");
                        println!("Pairing code: {code} (expires in 60s)");
                        println!("Run `notmux pair` anytime for a fresh code.");
                    }
                } else {
                    self.remote_info.set_inactive();
                }

                self.remote_server = Some(server);
            }
            Err(e) => {
                log::error!("Failed to start remote server: {}", e);
            }
        }
    }

    /// Stop the remote server.
    fn stop_remote_server(&mut self) {
        if let Some(mut server) = self.remote_server.take() {
            server.stop();
        }
        self.remote_info.set_inactive();
    }

    /// Centralized PTY event loop - notifies all windows (main and detached)
    fn start_pty_event_loop(&mut self, pty_events: Receiver<PtyEvent>, cx: &mut Context<Self>) {
        let terminals = self.terminals.clone();
        let pty_manager = self.pty_manager.clone();

        cx.spawn(async move |this: WeakEntity<NotMux>, cx| {
            loop {
                let event = match pty_events.recv().await {
                    Ok(event) => event,
                    Err(_) => break,
                };

                // Collect exit events and track which terminals received data
                let mut exit_events: Vec<(String, Option<u32>)> = Vec::new();
                let mut dirty_terminal_ids: Vec<String> = Vec::new();
                let mut orchestration_events: Vec<Option<String>> = Vec::new();

                // Process first event (broadcasting handled by PtyOutputSink in reader threads)
                match &event {
                    PtyEvent::Orchestration { body } => orchestration_events.push(body.clone()),
                    PtyEvent::Data { terminal_id, data } => {
                        // Clone the Arc under a short lock and process the
                        // output OUTSIDE it — a slow terminal must not block
                        // everyone else needing the registry.
                        let terminal = terminals.lock().get(terminal_id).cloned();
                        if let Some(terminal) = terminal {
                            terminal.process_output(data);
                        }
                        dirty_terminal_ids.push(terminal_id.clone());
                    }
                    PtyEvent::Replay { terminal_id, data } => {
                        let terminal = terminals.lock().get(terminal_id).cloned();
                        if let Some(terminal) = terminal {
                            terminal.process_replayed_output(data);
                        }
                        dirty_terminal_ids.push(terminal_id.clone());
                    }
                    PtyEvent::Exit {
                        terminal_id,
                        exit_code,
                    } => {
                        // Clean up the PtyHandle (reader/writer threads) but don't
                        // remove the UI Terminal yet — service manager may keep it
                        // so users can see crash output.
                        pty_manager.cleanup_exited(terminal_id);
                        exit_events.push((terminal_id.clone(), *exit_code));
                    }
                }

                // Drain any additional pending events (batch processing)
                while let Ok(event) = pty_events.try_recv() {
                    match &event {
                        PtyEvent::Orchestration { body } => orchestration_events.push(body.clone()),
                        PtyEvent::Data { terminal_id, data } => {
                            // Short lock, processing outside — see above.
                            let terminal = terminals.lock().get(terminal_id).cloned();
                            if let Some(terminal) = terminal {
                                terminal.process_output(data);
                            }
                            dirty_terminal_ids.push(terminal_id.clone());
                        }
                        PtyEvent::Replay { terminal_id, data } => {
                            let terminal = terminals.lock().get(terminal_id).cloned();
                            if let Some(terminal) = terminal {
                                terminal.process_replayed_output(data);
                            }
                            dirty_terminal_ids.push(terminal_id.clone());
                        }
                        PtyEvent::Exit {
                            terminal_id,
                            exit_code,
                        } => {
                            pty_manager.cleanup_exited(terminal_id);
                            exit_events.push((terminal_id.clone(), *exit_code));
                        }
                    }
                }

                // Notify main window after processing the batch
                for (terminal_id, exit_code) in &exit_events {
                    crate::event_log::emit(
                        "terminal_exit",
                        serde_json::json!({ "terminal_id": terminal_id, "exit_code": exit_code }),
                    );
                }
                let _ = this.update(cx, |this, cx| {
                    for body in orchestration_events.drain(..) {
                        this.on_orchestration(body, cx);
                    }
                    if !exit_events.is_empty() {
                        // Managed agent runs record their exit in the session
                        // server, which owns their processes.

                        // Two-phase hook exit handling:
                        // Phase 1 (here): notify_exit unblocks any sync hook threads
                        // waiting on a PTY terminal via mpsc::Receiver. This MUST happen
                        // before handle_hook_terminal_exits (phase 2) which updates
                        // workspace status and may trigger project removal.
                        if let Some(monitor) = crate::workspace::hooks::try_monitor(cx) {
                            for (terminal_id, exit_code) in &exit_events {
                                monitor.notify_exit(terminal_id, *exit_code);
                            }
                        }

                        // Let service manager handle service terminals (may keep
                        // their UI Terminal for viewing crash output)
                        let service_tids: std::collections::HashSet<String> =
                            this.service_manager.update(cx, |sm, cx| {
                                let mut handled = std::collections::HashSet::new();
                                for (terminal_id, exit_code) in &exit_events {
                                    if sm.handle_service_exit(terminal_id, *exit_code, cx) {
                                        handled.insert(terminal_id.clone());
                                    }
                                }
                                handled
                            });

                        // Handle hook terminal exits (status updates, pending close, cleanup)
                        let hook_tids =
                            this.handle_hook_terminal_exits(&exit_events, &service_tids, cx);

                        // Fire terminal.on_close hook for user terminals (not service, not hook)
                        let terminal_close_infos: Vec<_> = {
                            let global_on_close = crate::settings::settings(cx)
                                .hooks
                                .terminal
                                .on_close
                                .is_some();
                            let ws = this.workspace.read(cx);
                            exit_events
                                .iter()
                                .filter(|(tid, _)| {
                                    !service_tids.contains(tid) && !hook_tids.contains(tid)
                                })
                                .filter_map(|(tid, exit_code)| {
                                    ws.find_project_for_terminal(tid).and_then(|p| {
                                        let parent_on_close = p
                                            .worktree_info
                                            .as_ref()
                                            .and_then(|wt| ws.project(&wt.parent_project_id))
                                            .and_then(|pp| pp.hooks.terminal.on_close.as_ref())
                                            .is_some();
                                        if global_on_close
                                            || p.hooks.terminal.on_close.is_some()
                                            || parent_on_close
                                        {
                                            let parent_hooks = p
                                                .worktree_info
                                                .as_ref()
                                                .and_then(|wt| ws.project(&wt.parent_project_id))
                                                .map(|pp| pp.hooks.clone());
                                            let terminal_name = p.terminal_names.get(tid).cloned();
                                            let is_worktree = p.worktree_info.is_some();
                                            let folder = ws.folder_for_project_or_parent(&p.id);
                                            let fid = folder.map(|f| f.id.clone());
                                            let fname = folder.map(|f| f.name.clone());
                                            Some((
                                                p.hooks.clone(),
                                                parent_hooks,
                                                p.id.clone(),
                                                p.name.clone(),
                                                p.path.clone(),
                                                tid.clone(),
                                                terminal_name,
                                                is_worktree,
                                                *exit_code,
                                                fid,
                                                fname,
                                            ))
                                        } else {
                                            None
                                        }
                                    })
                                })
                                .collect()
                        };
                        for (
                            project_hooks,
                            parent_hooks,
                            project_id,
                            project_name,
                            project_path,
                            terminal_id,
                            terminal_name,
                            is_worktree,
                            exit_code,
                            folder_id,
                            folder_name,
                        ) in terminal_close_infos
                        {
                            crate::workspace::hooks::fire_terminal_on_close(
                                &project_hooks,
                                parent_hooks.as_ref(),
                                &project_id,
                                &project_name,
                                &project_path,
                                &terminal_id,
                                terminal_name.as_deref(),
                                is_worktree,
                                exit_code,
                                folder_id.as_deref(),
                                folder_name.as_deref(),
                                &crate::settings::settings(cx).hooks,
                                cx,
                            );
                        }

                        // Kill session backends and remove UI Terminals for non-service, non-hook terminals.
                        // This is critical for dtach: the PTY exit only means the client disconnected,
                        // but the dtach daemon keeps running. kill() ensures kill_session() is called
                        // to SIGTERM the daemon and remove the socket file.
                        let slots_to_clear: Vec<_> = {
                            let ws = this.workspace.read(cx);
                            exit_events
                                .iter()
                                .filter(|(terminal_id, _)| {
                                    !service_tids.contains(terminal_id)
                                        && !hook_tids.contains(terminal_id)
                                })
                                .filter_map(|(terminal_id, _)| {
                                    let project = ws.find_project_for_terminal(terminal_id)?;
                                    let slot_id = project
                                        .layout
                                        .as_ref()?
                                        .find_terminal_slot_id(terminal_id)?;
                                    Some((project.path.clone(), slot_id))
                                })
                                .collect()
                        };

                        for (project_path, slot_id) in slots_to_clear {
                            crate::terminal::snapshot_persist::clear_slot_snapshot(
                                &project_path,
                                &slot_id,
                            );
                        }
                        {
                            let mut reg = this.terminals.lock();
                            for (terminal_id, _) in &exit_events {
                                if !service_tids.contains(terminal_id)
                                    && !hook_tids.contains(terminal_id)
                                {
                                    this.pty_manager.kill(terminal_id);
                                    reg.remove(terminal_id);
                                }
                            }
                        }
                    }
                    // Forward OSC-announced notifications (OSC 9/99/777) to the
                    // OS notification system. Always drain the once-only flag so
                    // a notification seen while the app is active (in-app ring
                    // covers it) is not re-posted later.
                    if !dirty_terminal_ids.is_empty() {
                        let native_enabled =
                            crate::settings::settings(cx).native_notifications;
                        let app_inactive = cx.active_window().is_none();
                        let mut seen = std::collections::HashSet::new();
                        let terminals_guard = this.terminals.lock();
                        for tid in &dirty_terminal_ids {
                            if !seen.insert(tid.clone()) {
                                continue;
                            }
                            if let Some(notif) = terminals_guard
                                .get(tid)
                                .and_then(|t| t.take_unposted_notification())
                            {
                                crate::event_log::emit(
                                    "notification",
                                    serde_json::json!({
                                        "source": "osc",
                                        "terminal_id": tid,
                                        "title": notif.title,
                                        "body": notif.body,
                                    }),
                                );
                                if native_enabled && app_inactive {
                                    crate::native_notify::post(&notif.title, &notif.body);
                                }
                            }
                        }
                    }

                    // Notify dirty terminal content panes directly (batched in one update).
                    // All notifications happen in the same GPUI update → single layout pass.
                    if !dirty_terminal_ids.is_empty() {
                        dirty_terminal_ids.dedup();
                        let registry = crate::views::root::content_pane_registry().lock();
                        let mut any_local_pane = false;
                        for tid in &dirty_terminal_ids {
                            if let Some(weak_content) = registry.get(tid) {
                                let _ = weak_content.update(cx, |_content, cx| {
                                    cx.notify();
                                });
                                any_local_pane = true;
                            }
                        }
                        // Remote-only terminals have no local content pane. Without
                        // cx.notify(), GPUI's draw cycle won't run and the event loop
                        // effectively stalls. Notify root_view to keep GPUI responsive
                        // for bridge commands, state queries, and other remote work.
                        if !any_local_pane {
                            this.root_view.update(cx, |_, cx| cx.notify());
                        }
                    }

                    // Check if any hook terminal reported its exit code via
                    // OSC title (__notmux_hook_exit:<code>). This happens when
                    // keep_alive hooks finish their command but the PTY stays
                    // alive as an interactive shell.
                    if !dirty_terminal_ids.is_empty() {
                        let terminals_guard = this.terminals.lock();
                        let ws = this.workspace.read(cx);
                        let mut status_updates: Vec<(
                            String,
                            crate::workspace::state::HookTerminalStatus,
                        )> = Vec::new();
                        for tid in &dirty_terminal_ids {
                            if ws.is_hook_terminal(tid).is_none() {
                                continue;
                            }
                            if let Some(terminal) = terminals_guard.get(tid)
                                && let Some(title) = terminal.title()
                                && let Some(code_str) = title.strip_prefix("__notmux_hook_exit:")
                            {
                                let exit_code = code_str.parse::<i32>().unwrap_or(-1);
                                let status = if exit_code == 0 {
                                    crate::workspace::state::HookTerminalStatus::Succeeded
                                } else {
                                    crate::workspace::state::HookTerminalStatus::Failed {
                                        exit_code,
                                    }
                                };
                                status_updates.push((tid.clone(), status));
                            }
                        }
                        drop(terminals_guard);
                        if !status_updates.is_empty() {
                            this.workspace.update(cx, |ws, cx| {
                                for (tid, status) in status_updates {
                                    ws.update_hook_terminal_status(&tid, status, cx);
                                }
                            });
                        }
                    }

                    if !exit_events.is_empty() {
                        this.root_view.update(cx, |_, cx| cx.notify());
                    }
                });
            }
        })
        .detach();
    }

    // ── Hook terminal exit handling ──────────────────────────────────────

    /// Process hook terminal exit events: update status, resolve pending worktree closes,
    /// and schedule cleanup. Returns the set of terminal IDs that were hook terminals.
    fn handle_hook_terminal_exits(
        &mut self,
        exit_events: &[(String, Option<u32>)],
        service_tids: &std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) -> std::collections::HashSet<String> {
        let hook_tids: std::collections::HashSet<String> = {
            let ws = self.workspace.read(cx);
            exit_events
                .iter()
                .filter(|(tid, _)| !service_tids.contains(tid))
                .filter(|(tid, _)| ws.is_hook_terminal(tid).is_some())
                .map(|(tid, _)| tid.clone())
                .collect()
        };

        for (terminal_id, exit_code) in exit_events {
            if !hook_tids.contains(terminal_id) {
                continue;
            }

            let success = *exit_code == Some(0);
            let tid = terminal_id.clone();

            // Update HookMonitor so the hook log shows correct status
            if let Some(monitor) = crate::workspace::hooks::try_monitor(cx) {
                monitor.finish_by_terminal_id(&tid, *exit_code);
            }

            // Single workspace.update: set hook status, then handle pending close atomically.
            let pending_data = self.workspace.update(cx, |ws, cx| {
                // Update hook terminal status
                let status = if success {
                    crate::workspace::state::HookTerminalStatus::Succeeded
                } else {
                    let code = exit_code.map(|c| c as i32).unwrap_or(-1);
                    crate::workspace::state::HookTerminalStatus::Failed { exit_code: code }
                };
                ws.update_hook_terminal_status(&tid, status, cx);

                // Check for pending worktree close tied to this hook terminal
                let pending = ws.take_pending_worktree_close(&tid)?;
                let folder = ws.folder_for_project_or_parent(&pending.project_id);
                let hook_folder_id = folder.map(|f| f.id.clone());
                let hook_folder_name = folder.map(|f| f.name.clone());
                let (project_path_for_git, hook_info) = ws
                    .project(&pending.project_id)
                    .map(|p| {
                        (
                            Some(p.path.clone()),
                            Some((p.hooks.clone(), p.name.clone(), p.path.clone())),
                        )
                    })
                    .unwrap_or((None, None));
                if success {
                    ws.remove_hook_terminal(&tid, cx);
                    // Collect remaining hook terminal IDs before deleting the project
                    let remaining_hook_tids = ws.hook_terminal_ids_for_project(&pending.project_id);
                    ws.delete_project(&pending.project_id, &settings(cx).hooks, cx);
                    Some((
                        pending,
                        project_path_for_git,
                        hook_info,
                        remaining_hook_tids,
                        hook_folder_id,
                        hook_folder_name,
                    ))
                } else {
                    ws.finish_closing_project(&pending.project_id);
                    None
                }
            });

            if let Some((
                pending,
                project_path_for_git,
                hook_info,
                remaining_hook_tids,
                folder_id,
                folder_name,
            )) = pending_data
            {
                self.handle_pending_close_result(
                    &tid,
                    pending,
                    project_path_for_git,
                    hook_info,
                    remaining_hook_tids,
                    folder_id,
                    folder_name,
                    cx,
                );
            }
            // Hook terminal persists — no auto-cleanup. User can dismiss manually or rerun.
        }

        hook_tids
    }

    /// Handle the result of a pending worktree close after hook exit (success path only).
    #[allow(clippy::too_many_arguments)]
    fn handle_pending_close_result(
        &mut self,
        tid: &str,
        pending: crate::workspace::state::PendingWorktreeClose,
        project_path_for_git: Option<String>,
        hook_info: Option<(crate::workspace::persistence::HooksConfig, String, String)>,
        remaining_hook_tids: Vec<String>,
        folder_id: Option<String>,
        folder_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        log::info!(
            "Pending worktree close: hook succeeded, removing project {}",
            pending.project_id
        );

        let global_hooks = crate::settings::settings(cx).hooks;
        let monitor = crate::workspace::hooks::try_monitor(cx);
        let runner = crate::workspace::hooks::try_runner(cx);
        // Clean up primary and any other persisted hook terminals in a single lock
        {
            let mut guard = self.terminals.lock();
            guard.remove(tid);
            for hook_tid in &remaining_hook_tids {
                guard.remove(hook_tid);
            }
        }

        // Fire lifecycle hooks
        if let Some((project_hooks, project_name, project_path)) = hook_info {
            crate::workspace::hooks::fire_on_worktree_close(
                &project_hooks,
                &pending.project_id,
                &project_name,
                &project_path,
                &pending.branch,
                folder_id.as_deref(),
                folder_name.as_deref(),
                &global_hooks,
                cx,
            );
            let _ = crate::workspace::hooks::fire_worktree_removed(
                &project_hooks,
                &global_hooks,
                &pending.project_id,
                &project_name,
                &project_path,
                &pending.branch,
                &pending.main_repo_path,
                folder_id.as_deref(),
                folder_name.as_deref(),
                monitor.as_ref(),
                runner.as_ref(),
            );
        }

        // Git worktree remove in the background
        let pending_clone = pending.clone();
        let workspace = self.workspace.clone();
        if let Some(ref path) = project_path_for_git {
            workspace.update(cx, |ws, _| {
                ws.mark_worktree_removing(path);
            });
        }
        cx.spawn(async move |_this, cx| {
            if let Some(path) = project_path_for_git {
                let main_repo = pending_clone.main_repo_path.clone();
                let path_clone = path.clone();
                let result = smol::unblock(move || {
                    crate::git::remove_worktree_fast(
                        &std::path::PathBuf::from(&path_clone),
                        &std::path::PathBuf::from(&main_repo),
                    )
                })
                .await;
                if let Err(e) = result {
                    log::error!("Background worktree remove failed: {}", e);
                }
                cx.update(|cx| {
                    workspace.update(cx, |ws, _| {
                        ws.finish_worktree_removing(&path);
                    });
                });
            }
        })
        .detach();
    }
}

impl Render for NotMux {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.root_view.clone())
    }
}
