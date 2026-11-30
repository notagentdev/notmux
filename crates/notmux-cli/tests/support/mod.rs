//! What the end-to-end tests share, as herdr's `tests/support`: a real
//! `notmux server run` process in a temporary config directory, clients on
//! its socket, the `notmux` CLI pointed at it, and waiting helpers.
//!
//! Every test binary uses a part of it.
#![allow(dead_code)]

use anyhow::{Context, Result};
use notmux_terminal::pty_server::protocol::ExactCommand;
use notmux_terminal::pty_server::{ClientEvent, LocalServer, ServerClient, ShownTerminal, SpawnSpec, TermSize};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

pub const BINARY: &str = env!("CARGO_BIN_EXE_notmux");
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// A `notmux server run` process in a temporary config directory.
pub struct TestServer {
    pub dir: PathBuf,
    pub config: PathBuf,
    pub socket: PathBuf,
    pub child: Child,
}

impl TestServer {
    /// A server on a socket of its own; the CLI does not find it.
    pub fn start(name: &str) -> Result<Self> {
        let dir = Self::fresh_dir(name)?;
        let socket = dir.join("s.sock");
        Self::start_on(dir, socket)
    }

    /// A server on its config directory's socket, where the `notmux` CLI
    /// with `NOTMUX_CONFIG_DIR` finds it.
    pub fn start_for_cli(name: &str) -> Result<Self> {
        let dir = Self::fresh_dir(name)?;
        let socket = notmux_terminal::pty_server::socket_in(&dir.join("config"));
        Self::start_on(dir, socket)
    }

    fn fresh_dir(name: &str) -> Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("nmx-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config"))?;
        Ok(dir)
    }

    fn start_on(dir: PathBuf, socket: PathBuf) -> Result<Self> {
        let config = dir.join("config");
        let child = Self::spawn_process(&dir, &socket)?;
        let server = Self {
            dir,
            config,
            socket,
            child,
        };
        server.wait_until_listening()?;
        Ok(server)
    }

    /// Start a server process on the same directory again (after a stop).
    pub fn restart(&mut self) -> Result<()> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = Self::spawn_process(&self.dir, &self.socket)?;
        self.wait_until_listening()
    }

    /// A `notmux server run` process for `socket`, logging to the
    /// directory's `server.log`.
    pub fn spawn_process(dir: &Path, socket: &Path) -> Result<Child> {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("server.log"))?;
        Command::new(BINARY)
            .args(["server", "run", "--socket"])
            .arg(socket)
            .args(["--idle-exit", "120"])
            .env("NOTMUX_CONFIG_DIR", dir.join("config"))
            .env_remove("NOTMUX_TERMINAL_ID")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()
            .context("start notmux server run")
    }

    pub fn wait_until_listening(&self) -> Result<()> {
        wait_until("the server listens", || self.local().connect("probe", Box::new(|_| {})).is_ok()).map_err(|e| {
            // The log goes with the directory when the server is dropped.
            e.context(format!("server log:\n{}", self.log()))
        })
    }

    pub fn local(&self) -> LocalServer {
        LocalServer {
            socket: self.socket.clone(),
            executable: PathBuf::from(BINARY),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    /// A client with its event stream.
    pub fn connect(&self, name: &str) -> Result<(Arc<ServerClient>, Receiver<ClientEvent>)> {
        let (tx, rx) = channel();
        let client = self.local().connect(
            name,
            Box::new(move |event| {
                let _ = tx.send(event);
            }),
        )?;
        Ok((client, rx))
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("server.log")).unwrap_or_default()
    }

    /// The `notmux` CLI, run as from outside any pane, against this
    /// server (needs [`TestServer::start_for_cli`]).
    pub fn cli(&self, args: &[&str]) -> Result<Output> {
        Command::new(BINARY)
            .args(args)
            .env("NOTMUX_CONFIG_DIR", &self.config)
            .env_remove("NOTMUX_TERMINAL_ID")
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("run notmux {args:?}"))
    }

    /// A CLI call that must succeed; its JSON answer.
    pub fn cli_json(&self, args: &[&str]) -> Result<serde_json::Value> {
        let out = self.cli(args)?;
        anyhow::ensure!(
            out.status.success(),
            "notmux {args:?} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout)
            .with_context(|| format!("notmux {args:?} printed {}", String::from_utf8_lossy(&out.stdout)))
    }

    /// A CLI call that must fail: its exit status and its JSON error.
    pub fn cli_error(&self, args: &[&str]) -> Result<(Option<i32>, serde_json::Value)> {
        let out = self.cli(args)?;
        anyhow::ensure!(
            !out.status.success(),
            "notmux {args:?} succeeded: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let error = serde_json::from_slice(&out.stderr)
            .with_context(|| format!("notmux {args:?} wrote {}", String::from_utf8_lossy(&out.stderr)))?;
        Ok((out.status.code(), error))
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        // The server running now may be a successor (handoff): stop it over
        // the socket, then make sure the first process is gone too.
        if let Ok(client) = self.local().connect("cleanup", Box::new(|_| {})) {
            let _ = client.stop_server();
            std::thread::sleep(Duration::from_millis(300));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn wait_until(what: &str, done: impl FnMut() -> bool) -> Result<()> {
    wait_until_for(TIMEOUT, what, done)
}

pub fn wait_until_for(timeout: Duration, what: &str, mut done: impl FnMut() -> bool) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while !done() {
        anyhow::ensure!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn shell(script: &str) -> SpawnSpec {
    SpawnSpec::Exact {
        command: ExactCommand {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into()), ("TERM".into(), "xterm-256color".into())],
            cwd: Some("/".into()),
        },
    }
}

pub fn size(cols: u16, rows: u16) -> TermSize {
    TermSize { cols, rows }
}

pub fn screen_text(term: &ShownTerminal) -> String {
    term.with_surface(|s| (0..s.rows).map(|r| s.row_text(r)).collect::<Vec<_>>().join("\n"))
}

/// Apply the surfaces arriving for `term` until `done` holds for it. A
/// patch that does not follow is an error: the server must never skip one.
pub fn wait_screen(
    rx: &Receiver<ClientEvent>,
    term: &ShownTerminal,
    mut done: impl FnMut(&ShownTerminal) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    let mut seen: Vec<String> = Vec::new();
    let mut frames = 0;
    loop {
        if done(term) {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let event = rx.recv_timeout(left).map_err(|_| {
            anyhow::anyhow!(
                "timed out after {frames} surfaces; other events: {seen:?}; screen so far: {:?}",
                screen_text(term)
            )
        })?;
        match event {
            ClientEvent::Surface(frame) if frame.terminal_id == term.terminal_id() => {
                frames += 1;
                anyhow::ensure!(term.apply(frame), "a surface patch did not follow its revision");
            }
            other => seen.push(format!("{other:?}").chars().take(120).collect()),
        }
    }
}

pub fn contains(term: &ShownTerminal, text: &str) -> bool {
    screen_text(term).contains(text)
}

/// Whether a process with this pid still exists.
pub fn process_exists(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
