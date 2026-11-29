use crate::pty_manager::PtyManager;
use crate::shell_config::ShellType;
use crate::terminal::TerminalTransport;
use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Terminal lifecycle management trait.
/// Used by TerminalPane and LayoutContainer.
pub trait TerminalBackend: Send + Sync {
    fn transport(&self) -> Arc<dyn TerminalTransport>;
    fn create_terminal(&self, cwd: &str, shell: Option<&ShellType>) -> Result<String>;
    fn create_terminal_with_env(
        &self,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> Result<String> {
        let _ = env;
        self.create_terminal(cwd, shell)
    }
    fn reconnect_terminal(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&ShellType>,
    ) -> Result<String>;
    fn reconnect_terminal_with_env(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> Result<String> {
        let _ = env;
        self.reconnect_terminal(terminal_id, cwd, shell)
    }
    /// Start an executable directly in a new PTY for a managed agent run
    /// (see `PtyManager::create_managed_terminal`). Remote backends do not
    /// support it.
    fn create_managed_terminal(
        &self,
        terminal_id: &str,
        executable: &std::path::Path,
        args: &[String],
        cwd: &str,
        env: &HashMap<String, String>,
        reserved_env: &[(String, String)],
    ) -> Result<()> {
        let _ = (terminal_id, executable, args, cwd, env, reserved_env);
        anyhow::bail!("managed launches are only supported on the local backend")
    }
    /// Whether the terminal was started through `create_managed_terminal`.
    fn is_managed(&self, terminal_id: &str) -> bool {
        let _ = terminal_id;
        false
    }
    fn kill(&self, terminal_id: &str);
    fn capture_buffer(&self, terminal_id: &str) -> Option<PathBuf>;
    fn supports_buffer_capture(&self) -> bool;
    fn is_remote(&self) -> bool;
    fn get_shell_pid(&self, terminal_id: &str) -> Option<u32>;
    /// Get the real foreground shell pid. With session backends this walks
    /// through dtach / tmux proxies to return the actual shell process; for
    /// plain PTYs it is the same as `get_shell_pid`. Callers inspecting
    /// running children (e.g. for the click-to-cursor guard) should use this.
    fn get_foreground_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        self.get_shell_pid(terminal_id)
    }
    /// Get root PIDs for port detection. With session backends (dtach/tmux),
    /// this returns the daemon/pane PID instead of the attach client PID.
    fn get_service_pids(&self, terminal_id: &str) -> Vec<u32>;
    /// Batch version of `get_service_pids` — returns root PIDs for multiple terminals at once.
    /// On Linux with dtach, this reads `/proc` once instead of spawning `lsof` per terminal.
    fn get_batch_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        terminal_ids
            .iter()
            .map(|tid| (tid.to_string(), self.get_service_pids(tid)))
            .collect()
    }
    /// The terminal was re-attached to a live process whose recent output
    /// the backend replays itself (the session server), so a saved
    /// scrollback snapshot must not be replayed on top of it.
    fn replays_history_on_reattach(&self, _terminal_id: &str) -> bool {
        false
    }
    /// Attach to the terminal if its process is still running (in the
    /// session server); never starts anything. Used for managed agent panes,
    /// which must never be respawned as shells.
    fn reattach_existing(&self, _terminal_id: &str) -> bool {
        false
    }
    /// The session server restored this terminal (started it again from its
    /// state after a server restart or stop) and typed the recorded agent's
    /// resume command itself; the app must not type it a second time.
    fn server_resumes_agents(&self, _terminal_id: &str) -> bool {
        false
    }
}

/// Local backend wrapping PtyManager for local terminal processes.
pub struct LocalBackend {
    pty_manager: Arc<PtyManager>,
}

impl LocalBackend {
    pub fn new(pty_manager: Arc<PtyManager>) -> Self {
        Self { pty_manager }
    }
}

impl TerminalBackend for LocalBackend {
    fn transport(&self) -> Arc<dyn TerminalTransport> {
        self.pty_manager.clone()
    }

    fn create_terminal(&self, cwd: &str, shell: Option<&ShellType>) -> Result<String> {
        self.pty_manager.create_terminal_with_shell(cwd, shell)
    }

    fn create_terminal_with_env(
        &self,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> Result<String> {
        self.pty_manager
            .create_terminal_with_shell_and_env(cwd, shell, env)
    }

    fn reconnect_terminal(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&ShellType>,
    ) -> Result<String> {
        self.pty_manager
            .create_or_reconnect_terminal_with_shell(Some(terminal_id), cwd, shell)
    }

    fn reconnect_terminal_with_env(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&ShellType>,
        env: &HashMap<String, String>,
    ) -> Result<String> {
        self.pty_manager
            .create_or_reconnect_terminal_with_shell_and_env(Some(terminal_id), cwd, shell, env)
    }

    fn create_managed_terminal(
        &self,
        terminal_id: &str,
        executable: &std::path::Path,
        args: &[String],
        cwd: &str,
        env: &HashMap<String, String>,
        reserved_env: &[(String, String)],
    ) -> Result<()> {
        self.pty_manager
            .create_managed_terminal(terminal_id, executable, args, cwd, env, reserved_env)
    }

    fn is_managed(&self, terminal_id: &str) -> bool {
        self.pty_manager.is_managed(terminal_id)
    }

    fn kill(&self, terminal_id: &str) {
        self.pty_manager.kill(terminal_id)
    }

    fn capture_buffer(&self, terminal_id: &str) -> Option<PathBuf> {
        self.pty_manager.capture_buffer(terminal_id)
    }

    fn supports_buffer_capture(&self) -> bool {
        self.pty_manager.supports_buffer_capture()
    }

    fn is_remote(&self) -> bool {
        false
    }

    fn get_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        self.pty_manager.get_shell_pid(terminal_id)
    }

    fn get_foreground_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        self.pty_manager.get_foreground_shell_pid(terminal_id)
    }

    fn get_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        self.pty_manager.get_service_pids(terminal_id)
    }

    fn get_batch_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        self.pty_manager.get_batch_service_pids(terminal_ids)
    }

    fn replays_history_on_reattach(&self, terminal_id: &str) -> bool {
        self.pty_manager.replays_history_on_reattach(terminal_id)
    }

    fn reattach_existing(&self, terminal_id: &str) -> bool {
        self.pty_manager.reattach_existing(terminal_id)
    }

    fn server_resumes_agents(&self, terminal_id: &str) -> bool {
        self.pty_manager.server_resumes_agents(terminal_id)
    }
}
