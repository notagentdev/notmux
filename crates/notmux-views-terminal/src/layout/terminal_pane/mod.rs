//! Terminal pane view - composition of child entity views.

pub(crate) mod actions;
mod content;
mod navigation;
mod render;
mod scrollbar;
mod search_bar;
pub mod url_detector;
mod zoom;

use content::TerminalContentEvent;
use search_bar::{SearchBar, SearchBarEvent};

pub use content::TerminalContent;

use crate::ActionDispatch;
use crate::terminal_view_settings;
use gpui::*;
use std::sync::Arc;
use std::time::Duration;
use notmux_terminal::TerminalsRegistry;
use notmux_terminal::backend::TerminalBackend;
use notmux_terminal::shell_config::ShellType;
use notmux_terminal::terminal::{Terminal, TerminalSize};
use notmux_workspace::hooks;
use notmux_workspace::request_broker::RequestBroker;
use notmux_workspace::state::Workspace;

/// A terminal pane view composed of child entity views.
pub struct TerminalPane<D: ActionDispatch> {
    // Identity
    workspace: Entity<Workspace>,
    request_broker: Entity<RequestBroker>,
    project_id: String,
    project_path: String,
    layout_path: Vec<usize>,
    slot_id: String,

    // Terminal state
    terminal: Option<Arc<Terminal>>,
    terminal_id: Option<String>,
    backend: Arc<dyn TerminalBackend>,
    terminals: TerminalsRegistry,

    // Child views
    content: Entity<TerminalContent>,
    search_bar: Entity<SearchBar>,

    // Focus
    focus_handle: FocusHandle,
    pending_focus: bool,

    // State
    minimized: bool,
    detached: bool,
    cursor_visible: bool,
    shell_type: ShellType,
    was_focused: bool,
    /// Start of the bell double-blink ring (set on the has_bell rising edge).
    pub(super) bell_flash_start: Option<std::time::Instant>,
    /// Previous has_bell, to detect the rising edge in render.
    pub(super) had_bell: bool,

    // Action dispatcher (local or remote)
    pub(super) action_dispatcher: Option<D>,
}

impl<D: ActionDispatch + Send + Sync> TerminalPane<D> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        workspace: Entity<Workspace>,
        request_broker: Entity<RequestBroker>,
        project_id: String,
        project_path: String,
        layout_path: Vec<usize>,
        slot_id: String,
        terminal_id: Option<String>,
        minimized: bool,
        detached: bool,
        backend: Arc<dyn TerminalBackend>,
        terminals: TerminalsRegistry,
        action_dispatcher: Option<D>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();

        let shell_type = workspace
            .read(cx)
            .get_terminal_shell(&project_id, &layout_path)
            .unwrap_or(ShellType::Default);

        let content = cx.new(|cx| {
            TerminalContent::new(
                focus_handle.clone(),
                project_id.clone(),
                layout_path.clone(),
                workspace.clone(),
                cx,
            )
        });

        let search_bar = cx.new(|cx| SearchBar::new(workspace.clone(), cx));

        cx.subscribe(&search_bar, Self::handle_search_bar_event)
            .detach();
        cx.subscribe(&content, Self::handle_content_event).detach();

        let mut pane = Self {
            workspace,
            request_broker,
            project_id,
            project_path,
            layout_path,
            slot_id,
            terminal: None,
            terminal_id,
            backend,
            terminals,
            content,
            search_bar,
            focus_handle,
            pending_focus: false,
            minimized,
            detached,
            cursor_visible: true,
            shell_type,
            was_focused: false,
            bell_flash_start: None,
            had_bell: false,
            action_dispatcher,
        };

        if let Some(ref id) = pane.terminal_id {
            pane.create_terminal_for_existing_pty(id.clone(), cx);
        } else {
            pane.create_new_terminal(cx);
        }

        // Seed the bell edge-detector from the terminal's current state. The
        // `Terminal` outlives its pane (it lives in the shared registry, keyed
        // by terminal id) and a finished agent keeps `has_bell` set until its
        // next prompt, while panes are rebuilt whenever layout paths shift
        // (e.g. `add_terminal` wraps the whole tree in a new split). Starting
        // at `false` would read as a rising edge on the first render and
        // re-fire the flash ring on every already-notified terminal.
        pane.had_bell = pane.terminal.as_ref().is_some_and(|t| t.has_bell());

        if pane
            .terminal_id
            .as_deref()
            .is_some_and(|id| id.starts_with("remote:"))
        {
            pane.start_remote_dirty_check_loop(cx);
        }
        pane.start_cursor_blink_loop(cx);
        pane.start_idle_check_loop(cx);

        pane
    }

    fn handle_search_bar_event(
        &mut self,
        _: Entity<SearchBar>,
        event: &SearchBarEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            SearchBarEvent::Closed => {
                self.content.update(cx, |content, _| {
                    content.set_search_highlights(Arc::new(Vec::new()), None);
                });
                self.pending_focus = true;
                cx.notify();
            }
            SearchBarEvent::MatchesChanged(matches, idx) => {
                self.content.update(cx, |content, _| {
                    content.set_search_highlights(matches.clone(), *idx);
                });
                cx.notify();
            }
        }
    }

    fn handle_content_event(
        &mut self,
        _: Entity<TerminalContent>,
        event: &TerminalContentEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalContentEvent::RequestContextMenu {
                position,
                has_selection,
                link_url,
            } => {
                if let Some(ref terminal_id) = self.terminal_id {
                    self.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            notmux_workspace::requests::OverlayRequest::TerminalContextMenu {
                                terminal_id: terminal_id.clone(),
                                project_id: self.project_id.clone(),
                                layout_path: self.layout_path.clone(),
                                position: *position,
                                has_selection: *has_selection,
                                link_url: link_url.clone(),
                            },
                            cx,
                        );
                    });
                }
            }
        }
    }

    fn start_remote_dirty_check_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<TerminalPane<D>>, cx| {
            let interval = Duration::from_millis(8);
            loop {
                smol::Timer::after(interval).await;
                let result = this.update(cx, |pane, cx| {
                    if pane.terminal.as_ref().is_some_and(|t| t.take_dirty()) {
                        pane.content.update(cx, |_, cx| cx.notify());
                    }
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_cursor_blink_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<TerminalPane<D>>, cx| {
            let interval = Duration::from_millis(500);
            loop {
                smol::Timer::after(interval).await;

                let result = this.update(cx, |pane, cx| {
                    if crate::terminal_view_settings(cx).cursor_blink {
                        if !pane.was_focused {
                            if !pane.cursor_visible {
                                pane.cursor_visible = true;
                                pane.content.update(cx, |content, _| {
                                    content.set_cursor_visible(true);
                                });
                            }
                            return;
                        }
                        pane.cursor_visible = !pane.cursor_visible;
                        pane.content.update(cx, |content, cx| {
                            content.set_cursor_visible(pane.cursor_visible);
                            cx.notify();
                        });
                    } else if !pane.cursor_visible {
                        pane.cursor_visible = true;
                        pane.content.update(cx, |content, cx| {
                            content.set_cursor_visible(true);
                            cx.notify();
                        });
                    }
                });

                if result.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_idle_check_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<TerminalPane<D>>, cx| {
            let interval = Duration::from_secs(2);
            let mut was_waiting = false;
            loop {
                smol::Timer::after(interval).await;

                let check_info = this.update(cx, |pane, cx| {
                    let idle_timeout = crate::terminal_view_settings(cx).idle_timeout_secs;
                    if idle_timeout == 0 {
                        return None;
                    }
                    pane.terminal.as_ref().map(|t| {
                        let idle_threshold = Duration::from_secs(idle_timeout as u64);
                        let is_idle = t.last_output_time().elapsed() >= idle_threshold;
                        let pid = t.shell_pid();
                        let had_input = t.had_user_input();
                        let has_unseen = t.has_unseen_output();
                        (t.clone(), is_idle, pid, had_input, has_unseen)
                    })
                });

                let check_info = match check_info {
                    Ok(Some(info)) => info,
                    Ok(None) => {
                        if was_waiting {
                            was_waiting = false;
                            let _ = this.update(cx, |pane, cx| {
                                if let Some(ref t) = pane.terminal {
                                    t.set_waiting_for_input(false);
                                }
                                cx.notify();
                            });
                        }
                        continue;
                    }
                    Err(_) => break,
                };

                let (terminal, is_idle, pid, had_input, has_unseen) = check_info;

                if !had_input || !has_unseen {
                    if was_waiting {
                        was_waiting = false;
                        terminal.set_waiting_for_input(false);
                        let _ = this.update(cx, |_pane, cx| {
                            cx.notify();
                        });
                    }
                    continue;
                }

                let has_children = if let Some(pid) = pid {
                    smol::unblock(move || notmux_terminal::terminal::has_child_processes(pid)).await
                } else {
                    false
                };

                let is_waiting = is_idle && !has_children;

                terminal.set_waiting_for_input(is_waiting);
                if is_waiting != was_waiting {
                    was_waiting = is_waiting;
                    let _ = this.update(cx, |_pane, cx| {
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn create_terminal_for_existing_pty(&mut self, terminal_id: String, cx: &mut Context<Self>) {
        let existing = self.terminals.lock().get(&terminal_id).cloned();
        if let Some(terminal) = existing {
            if let Some(pid) = self.backend.get_shell_pid(&terminal_id) {
                terminal.set_shell_pid(pid);
            }
            self.terminal = Some(terminal.clone());
            self.update_child_terminals(terminal, cx);
            return;
        }

        // A managed agent pane adopts the PTY the orchestration runtime
        // created. Once that process is gone the pane stays as it is: it is
        // never respawned as a shell and never fed a resume command.
        if self.workspace.read(cx).is_managed_slot(&self.slot_id) {
            // With the session server the agent may have kept running while
            // the app was closed: adopt its terminal again, never a new one.
            if self.backend.reattach_existing(&terminal_id) {
                let cwd = self.project_path.clone();
                let terminal = Arc::new(Terminal::new(
                    terminal_id.clone(),
                    TerminalSize::default(),
                    self.backend.transport(),
                    cwd,
                ));
                if let Some(pid) = self.backend.get_shell_pid(&terminal_id) {
                    terminal.set_shell_pid(pid);
                }
                self.terminals.lock().insert(terminal_id, terminal.clone());
                self.terminal = Some(terminal.clone());
                self.update_child_terminals(terminal, cx);
                return;
            }
            log::info!(
                "managed pane {} has no live terminal {}; not respawning",
                self.slot_id,
                terminal_id
            );
            return;
        }

        let settings = terminal_view_settings(cx);
        let ws = self.workspace.read(cx);
        let shell = self.shell_type.clone().resolve_default(
            ws.project(&self.project_id)
                .and_then(|p| p.default_shell.as_ref()),
            &settings.default_shell,
        );
        let first_project_path = ws
            .data()
            .projects
            .first()
            .map(|project| project.path.as_str());

        let revived_cwd = resolve_revival_cwd(
            &self.slot_id,
            &self.project_path,
            self.backend.is_remote(),
        );
        let cwd = settings
            .terminal_working_directory
            .resolve(&revived_cwd, first_project_path);
        let spawn_env = env_with_slot_id(&settings.terminal_env, &self.slot_id);
        match self
            .backend
            .reconnect_terminal_with_env(&terminal_id, &cwd, Some(&shell), &spawn_env)
        {
            Ok(_) => {
                // Auto-resume a recorded agent session (claude --resume, codex
                // resume, …) in the freshly respawned shell. Records key on the
                // layout slot id — the terminal id is cleared on load and
                // regenerated, so it never matches across restarts.
                // `take_resume_input` is one-shot per slot and skips sessions
                // whose agent process is still alive (e.g. a dtach/tmux
                // reattach), so a running agent never gets stray input typed
                // into it.
                if settings.auto_resume_agent_sessions
                    && !self.backend.is_remote()
                    && let Some(input) =
                        notmux_terminal::agent_sessions::take_resume_input(&self.slot_id)
                {
                    self.backend
                        .transport()
                        .send_input(&terminal_id, input.as_bytes());
                }
            }
            Err(e) => {
                log::error!("Failed to reconnect terminal {}: {}", terminal_id, e);
            }
        }

        let size = TerminalSize::default();
        let terminal = Arc::new(Terminal::new(
            terminal_id.clone(),
            size,
            self.backend.transport(),
            cwd,
        ));
        if let Some(pid) = self.backend.get_foreground_shell_pid(&terminal_id) {
            terminal.set_shell_pid(pid);
        }
        // The session server replays a re-attached terminal's output itself.
        if !self.backend.replays_history_on_reattach(&terminal_id) {
            replay_persisted_scrollback(
                &self.project_id,
                &self.project_path,
                &self.slot_id,
                &terminal,
                &settings,
            );
        }
        self.terminals.lock().insert(terminal_id, terminal.clone());
        self.terminal = Some(terminal.clone());
        self.update_child_terminals(terminal, cx);
    }

    fn create_new_terminal(&mut self, cx: &mut Context<Self>) {
        if self.backend.is_remote() {
            return;
        }
        if self.workspace.read(cx).is_managed_slot(&self.slot_id) {
            log::info!("managed pane {} never spawns a shell", self.slot_id);
            return;
        }

        let settings = terminal_view_settings(cx);
        let ws = self.workspace.read(cx);
        let mut shell = self.shell_type.clone().resolve_default(
            ws.project(&self.project_id)
                .and_then(|p| p.default_shell.as_ref()),
            &settings.default_shell,
        );

        // Read fresh path and project info from workspace state
        let (
            project_path,
            project_name,
            project_hooks,
            parent_hooks,
            is_worktree,
            folder_id,
            folder_name,
            first_project_path,
        ) = {
            let project = ws.project(&self.project_id);
            let path = project
                .map(|p| p.path.clone())
                .unwrap_or_else(|| self.project_path.clone());
            let name = project.map(|p| p.name.clone()).unwrap_or_default();
            let hooks_cfg = project.map(|p| p.hooks.clone()).unwrap_or_default();
            let parent = project
                .and_then(|p| p.worktree_info.as_ref())
                .and_then(|wt| ws.project(&wt.parent_project_id))
                .map(|p| p.hooks.clone());
            let is_wt = project.map(|p| p.worktree_info.is_some()).unwrap_or(false);
            let folder = ws.folder_for_project_or_parent(&self.project_id);
            let fid = folder.map(|f| f.id.clone());
            let fname = folder.map(|f| f.name.clone());
            let first_path = ws.data().projects.first().map(|p| p.path.clone());
            (path, name, hooks_cfg, parent, is_wt, fid, fname, first_path)
        };

        let env = hooks::terminal_hook_env(
            &self.project_id,
            &project_name,
            &project_path,
            is_worktree,
            folder_id.as_deref(),
            folder_name.as_deref(),
        );

        // Snapshot the small persist-scrollback flags before consuming `settings.hooks`
        // below, so the post-spawn replay call can still read them.
        let persist_scrollback = settings.persist_scrollback;
        let persist_lines = settings.persist_scrollback_lines;

        // Apply shell_wrapper if configured
        let global_hooks = settings.hooks.clone();
        if let Some(wrapper) =
            hooks::resolve_shell_wrapper(&project_hooks, parent_hooks.as_ref(), &global_hooks)
        {
            shell = hooks::apply_shell_wrapper(&shell, &wrapper, &env);
        }

        // Apply on_create: wrap shell to run command first, then exec into shell
        if let Some(cmd) = hooks::resolve_terminal_on_create_simple(
            &project_hooks,
            parent_hooks.as_ref(),
            &global_hooks,
        ) {
            shell = hooks::apply_on_create(&shell, &cmd, &env);
        }

        let revived_cwd = resolve_revival_cwd(
            &self.slot_id,
            &project_path,
            self.backend.is_remote(),
        );
        let cwd = settings
            .terminal_working_directory
            .resolve(&revived_cwd, first_project_path.as_deref());
        let spawn_env = env_with_slot_id(&settings.terminal_env, &self.slot_id);
        match self
            .backend
            .create_terminal_with_env(&cwd, Some(&shell), &spawn_env)
        {
            Ok(terminal_id) => {
                self.terminal_id = Some(terminal_id.clone());
                self.workspace.update(cx, |ws, cx| {
                    ws.set_terminal_id(
                        &self.project_id,
                        &self.layout_path,
                        terminal_id.clone(),
                        cx,
                    );
                });

                let size = TerminalSize::default();
                let terminal = Arc::new(Terminal::new(
                    terminal_id.clone(),
                    size,
                    self.backend.transport(),
                    cwd,
                ));
                if let Some(pid) = self.backend.get_shell_pid(&terminal_id) {
                    terminal.set_shell_pid(pid);
                }
                if persist_scrollback && persist_lines > 0 {
                    replay_persisted_scrollback_raw(
                        &self.project_id,
                        &project_path,
                        &self.slot_id,
                        &terminal,
                    );
                }
                // Restored panes take THIS path on backends without session
                // persistence (terminal ids are cleared on load), so the
                // agent auto-resume lives here too. A genuinely new split has
                // a fresh slot id with no record and is a no-op.
                if settings.auto_resume_agent_sessions
                    && !self.backend.is_remote()
                    && let Some(input) =
                        notmux_terminal::agent_sessions::take_resume_input(&self.slot_id)
                {
                    self.backend
                        .transport()
                        .send_input(&terminal_id, input.as_bytes());
                }
                self.terminals
                    .lock()
                    .insert(terminal_id.clone(), terminal.clone());
                self.terminal = Some(terminal.clone());

                self.update_child_terminals(terminal, cx);

                self.pending_focus = true;
                cx.notify();
            }
            Err(e) => {
                log::error!("Failed to create terminal: {}", e);
                crate::toast_error(format!("Failed to create terminal: {}", e), cx);
            }
        }
    }

    fn update_child_terminals(&mut self, terminal: Arc<Terminal>, cx: &mut Context<Self>) {
        crate::register_content_pane(terminal.terminal_id.clone(), self.content.downgrade());

        self.content.update(cx, |content, cx| {
            content.set_terminal(Some(terminal.clone()), cx);
        });
        self.search_bar.update(cx, |search_bar, _| {
            search_bar.set_terminal(Some(terminal));
        });
    }

    pub fn terminal_id(&self) -> Option<String> {
        self.terminal_id.clone()
    }

    pub fn slot_id(&self) -> &str {
        &self.slot_id
    }

    pub fn set_detached(&mut self, detached: bool, cx: &mut Context<Self>) {
        if self.detached != detached {
            self.detached = detached;
            cx.notify();
        }
    }

    pub fn set_minimized(&mut self, minimized: bool, cx: &mut Context<Self>) {
        if self.minimized != minimized {
            self.minimized = minimized;
            cx.notify();
        }
    }

    fn id_suffix(&self) -> String {
        self.terminal_id.clone().unwrap_or_else(|| {
            format!(
                "{}-{}",
                self.project_id,
                self.layout_path
                    .iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join("-")
            )
        })
    }
}

impl<D: ActionDispatch> Drop for TerminalPane<D> {
    fn drop(&mut self) {
        // Remove this pane from the spatial navigation map so stale entries
        // don't linger after a terminal is closed.
        crate::layout::navigation::deregister_pane_bounds(&self.project_id, &self.layout_path);
    }
}

impl<D: ActionDispatch + Send + Sync> gpui::Focusable for TerminalPane<D> {
    fn focus_handle(&self, _cx: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

/// The user's terminal env plus this pane's layout slot id. The slot id is the
/// restart-stable pane identity agent-session records key on (terminal ids are
/// regenerated on every app start).
fn env_with_slot_id(
    terminal_env: &std::collections::HashMap<String, String>,
    slot_id: &str,
) -> std::collections::HashMap<String, String> {
    let mut env = terminal_env.clone();
    env.insert("NOTMUX_SLOT_ID".to_string(), slot_id.to_string());
    env
}

/// Resolve the cwd to spawn the new PTY in. If a snapshot exists and
/// carries a previous-session cwd that still exists on disk, prefer that.
/// Otherwise fall back to the project path. Skipped for remote backends —
/// the path namespace there belongs to the remote host.
fn resolve_revival_cwd(
    slot_id: &str,
    fallback: &str,
    is_remote: bool,
) -> String {
    if is_remote {
        return fallback.to_string();
    }
    let dir = notmux_terminal::scrollback_snapshot::project_snapshot_dir(fallback);
    let key = notmux_terminal::scrollback_snapshot::snapshot_key(slot_id);
    let Some(meta) = notmux_terminal::scrollback_snapshot::peek_metadata(&dir, &key) else {
        return fallback.to_string();
    };
    let Some(cwd) = meta.cwd else {
        return fallback.to_string();
    };
    if std::path::Path::new(&cwd).is_dir() {
        log::info!("Reviving terminal {} cwd from snapshot: {}", key, cwd);
        cwd
    } else {
        log::warn!(
            "Snapshot cwd {} for {} no longer exists, falling back to {}",
            cwd,
            key,
            fallback
        );
        fallback.to_string()
    }
}

/// Replay a previously persisted scrollback snapshot into a freshly created
/// terminal. The bytes are moved into the terminal's restore buffer and the
/// disk snapshot is cleared so a later terminal in the same layout slot cannot
/// accidentally load stale history.
/// Snapshots are keyed by `(project_id, layout_path)` so they survive the
/// terminal_id reset that workspace persistence performs on restart when
/// no session backend is available.
///
/// The bytes are pre-rendered ANSI from the previous session and feed the
/// vte parser directly via `process_output` — the shell never sees them.
fn replay_persisted_scrollback(
    project_id: &str,
    project_path: &str,
    slot_id: &str,
    terminal: &Terminal,
    settings: &crate::TerminalViewSettings,
) {
    if !settings.persist_scrollback || settings.persist_scrollback_lines == 0 {
        return;
    }
    replay_persisted_scrollback_raw(project_id, project_path, slot_id, terminal);
}

/// Inner replay: caller has already verified the feature is enabled.
fn replay_persisted_scrollback_raw(
    _project_id: &str,
    project_path: &str,
    slot_id: &str,
    terminal: &Terminal,
) {
    let dir = notmux_terminal::scrollback_snapshot::project_snapshot_dir(project_path);
    let key = notmux_terminal::scrollback_snapshot::snapshot_key(slot_id);
    match notmux_terminal::scrollback_snapshot::load(&dir, &key) {
        Some(snap) => {
            log::info!(
                "Replaying scrollback for {} ({} bytes, original size={}x{}, from {})",
                key,
                snap.bytes.len(),
                snap.original_cols,
                snap.original_rows,
                dir.display()
            );
            // Replay PTY bytes at their capture dimensions, matching VS Code's
            // revive path. Commands like `ls` already formatted their output
            // for that width; replaying into a narrower fresh grid causes the
            // rightmost columns to wrap/shift.
            if snap.original_cols >= 2 && snap.original_rows >= 2 {
                terminal.resize_grid_only(snap.original_cols, snap.original_rows);
            }
            terminal.restore_scrollback_with_initial_text(
                &snap.bytes,
                history_restored_banner(&snap.bytes),
            );
            notmux_terminal::scrollback_snapshot::clear(&dir, &key);
        }
        None => {
            log::debug!(
                "No scrollback snapshot found for {} at {}",
                key,
                dir.display()
            );
        }
    }
}

fn history_restored_banner(_previous_bytes: &[u8]) -> &'static [u8] {
    HISTORY_RESTORED_BANNER
}

const HISTORY_RESTORED_BANNER: &[u8] =
    b"\r\n\x1b[0m\x1b[7m *  History restored \x1b[0m\r\n\r\n";

#[cfg(test)]
mod managed_pane_tests {
    use super::TerminalPane;
    use gpui::AppContext as _;
    use notmux_core::api::ActionRequest;
    use notmux_terminal::backend::TerminalBackend;
    use notmux_terminal::shell_config::ShellType;
    use notmux_terminal::terminal::TerminalTransport;
    use notmux_workspace::request_broker::RequestBroker;
    use notmux_workspace::settings::HooksConfig;
    use notmux_workspace::state::{LayoutNode, ProjectData, SplitDirection, Workspace, WorkspaceData};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A backend that only counts: any shell start or reattach is a failure.
    #[derive(Default)]
    struct CountingBackend {
        creates: AtomicUsize,
        reconnects: AtomicUsize,
    }

    struct NullTransport;
    impl TerminalTransport for NullTransport {
        fn send_input(&self, _terminal_id: &str, _data: &[u8]) {}
        fn resize(&self, _terminal_id: &str, _cols: u16, _rows: u16) {}
        fn uses_mouse_backend(&self) -> bool {
            false
        }
    }

    impl TerminalBackend for CountingBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(NullTransport)
        }
        fn create_terminal(&self, _cwd: &str, _shell: Option<&ShellType>) -> anyhow::Result<String> {
            self.creates.fetch_add(1, Ordering::SeqCst);
            Ok("spawned".into())
        }
        fn reconnect_terminal(&self, id: &str, _cwd: &str, _shell: Option<&ShellType>) -> anyhow::Result<String> {
            self.reconnects.fetch_add(1, Ordering::SeqCst);
            Ok(id.into())
        }
        fn kill(&self, _terminal_id: &str) {}
        fn capture_buffer(&self, _terminal_id: &str) -> Option<PathBuf> {
            None
        }
        fn supports_buffer_capture(&self) -> bool {
            false
        }
        fn is_remote(&self) -> bool {
            false
        }
        fn get_shell_pid(&self, _terminal_id: &str) -> Option<u32> {
            None
        }
        fn get_service_pids(&self, _terminal_id: &str) -> Vec<u32> {
            vec![]
        }
    }

    #[derive(Clone)]
    struct NoDispatch;
    impl crate::ActionDispatch for NoDispatch {
        fn dispatch(&self, _action: ActionRequest, _cx: &mut gpui::App) {}
        fn is_remote(&self) -> bool {
            false
        }
        fn split_terminal(&self, _p: &str, _l: &[usize], _d: SplitDirection, _cx: &mut gpui::App) {}
        fn add_tab(&self, _p: &str, _l: &[usize], _g: bool, _cx: &mut gpui::App) {}
    }

    fn workspace_with_managed_slot(terminal_id: Option<&str>) -> WorkspaceData {
        let mut managed_runs = HashMap::new();
        managed_runs.insert("slot-agent".to_string(), "run-1".to_string());
        let project = ProjectData {
            id: "p1".into(),
            name: "P".into(),
            path: "/tmp".into(),
            layout: Some(LayoutNode::Terminal {
                slot_id: "slot-agent".into(),
                terminal_id: terminal_id.map(str::to_string),
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
            }),
            terminal_names: HashMap::new(),
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            folder_color: Default::default(),
            hooks: HooksConfig::default(),
            is_remote: false,
            connection_id: None,
            service_terminals: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned_slots: Vec::new(),
            pinned_layout: None,
            managed_runs,
        };
        WorkspaceData {
            version: 1,
            projects: vec![project],
            project_order: vec!["p1".into()],
            project_widths: HashMap::new(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: vec![],
            focused_project_id: None,
            focus_project_individual: false,
            focused_terminal: None,
            pinned_view_active: false,
            pinned_arrangement: None,
        }
    }

    /// Building the pane of an interrupted managed run (no terminal id after
    /// a restart, or a stale one) starts no shell and reattaches nothing.
    #[gpui::test]
    fn an_inert_managed_pane_never_spawns_or_reconnects(cx: &mut gpui::TestAppContext) {
        // The settings the spawn path reads, so that without the guard the
        // pane really spawns and the counters (not a missing global) fail.
        cx.update(|cx| {
            cx.set_global(notmux_extensions::ExtensionSettingsStore::new(|_, _| None, |_, _, _| {}));
        });
        for terminal_id in [None, Some("stale-terminal")] {
            let backend = Arc::new(CountingBackend::default());
            let workspace = cx.new(|_cx| Workspace::new(workspace_with_managed_slot(terminal_id)));
            let broker = cx.new(|_cx| RequestBroker::new());
            let terminals: notmux_terminal::TerminalsRegistry = Arc::new(parking_lot::Mutex::new(HashMap::new()));
            let dyn_backend: Arc<dyn TerminalBackend> = backend.clone();
            let pane = cx.new(|cx| {
                TerminalPane::<NoDispatch>::new(
                    workspace.clone(),
                    broker.clone(),
                    "p1".into(),
                    "/tmp".into(),
                    vec![],
                    "slot-agent".into(),
                    terminal_id.map(str::to_string),
                    false,
                    false,
                    dyn_backend,
                    terminals.clone(),
                    None,
                    cx,
                )
            });
            assert_eq!(backend.creates.load(Ordering::SeqCst), 0, "no shell for {terminal_id:?}");
            assert_eq!(backend.reconnects.load(Ordering::SeqCst), 0, "no reattach for {terminal_id:?}");
            assert!(terminals.lock().is_empty());
            pane.read_with(cx, |pane, _| assert!(pane.terminal.is_none()));
        }
    }
}
