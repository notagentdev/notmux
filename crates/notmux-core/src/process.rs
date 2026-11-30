/// The file name of the `notmux` CLI binary (CLI, TUI and session server).
pub const CLI_BINARY: &str = if cfg!(windows) { "notmux.exe" } else { "notmux" };

/// The `notmux` CLI binary: this executable when it is the CLI, else the
/// `notmux` next to it. The `notmux-app` GUI ships it beside itself (app
/// bundle, Linux archive, Windows folder, `target/<profile>`), so hooks and
/// the session server never start the GUI.
pub fn notmux_binary() -> std::path::PathBuf {
    match std::env::current_exe() {
        Ok(exe) if exe.file_name().is_some_and(|name| name == CLI_BINARY) => exe,
        Ok(exe) => exe.with_file_name(CLI_BINARY),
        Err(_) => std::path::PathBuf::from(CLI_BINARY),
    }
}

/// Create a [`std::process::Command`] that does **not** flash a console
/// window on Windows.  On other platforms this is identical to
/// `std::process::Command::new(program)`.
pub fn command(program: &str) -> std::process::Command {
    #![allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Run `Command::output()` while catching panics from the standard library's
/// internal `read2().unwrap()`, which can panic with EBADF under rare race
/// conditions (e.g. FD pressure during PTY shutdown). Converts the panic
/// into a normal `io::Error` so callers handle it gracefully.
pub fn safe_output(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cmd.output())) {
        Ok(result) => result,
        Err(panic) => {
            let msg = if let Some(s) = panic.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = panic.downcast_ref::<&str>() {
                s.to_string()
            } else {
                "unknown panic".to_string()
            };
            log::error!("Command::output() panicked: {}", msg);
            Err(std::io::Error::other(format!(
                "Command::output() panicked: {}",
                msg
            )))
        }
    }
}

/// Like [`safe_output`] but kills the child process if it does not finish
/// within `timeout`.  Useful for Docker CLI calls that can hang when the
/// daemon is not running.
pub fn safe_output_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    // Spawn the child so we can kill it on timeout.
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    // Drain both pipes on background threads WHILE the process runs. Reading
    // only after exit deadlocks: a child that fills a pipe (e.g. a large
    // `docker compose config`) blocks on write, never exits, and would run
    // into the timeout even though it works fine.
    let drain = |stream: Option<std::process::ChildStdout>| {
        stream.map(|mut s| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                std::io::Read::read_to_end(&mut s, &mut buf).ok();
                buf
            })
        })
    };
    let stdout_thread = drain(child.stdout.take());
    let stderr_thread = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut s, &mut buf).ok();
            buf
        })
    });

    let deadline = std::time::Instant::now() + timeout;
    // Poll in short intervals instead of blocking the thread for the full
    // timeout duration.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // Process finished – the drain threads see EOF and return.
                let stdout = stdout_thread
                    .and_then(|t| t.join().ok())
                    .unwrap_or_default();
                let stderr = stderr_thread
                    .and_then(|t| t.join().ok())
                    .unwrap_or_default();
                return Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    // Killing closes the pipes, so the drain threads
                    // terminate on their own — no need to join them.
                    let _ = child.kill();
                    let _ = child.wait(); // reap
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "process timed out",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Open a URL in the default browser. Fire-and-forget (spawn, don't wait).
pub fn open_url(url: &str) {
    #[cfg(target_os = "linux")]
    {
        let _ = command("xdg-open").arg(url).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = command("open").arg(url).spawn();
    }
    #[cfg(windows)]
    {
        let _ = command("cmd").args(["/c", "start", url]).spawn();
    }
}
