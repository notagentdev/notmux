//! PTYs owned by the server.
//!
//! - Unix: held as raw master file descriptors, so a running terminal can be
//!   handed to a newer server process (see `handoff`) without its program
//!   noticing.
//! - Elsewhere (Windows, ConPTY): through portable-pty's master. A pseudo
//!   console cannot move to another process, so there is no handoff there.
//!   This variant also builds and is tested on Unix.

#[cfg(unix)]
use anyhow::Context;
use anyhow::Result;
use parking_lot::Mutex;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
#[cfg(unix)]
use std::fs::File;
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Something a PTY reported, delivered to the server's event loop.
pub enum PtyEvent {
    Output { terminal_id: String, bytes: Vec<u8> },
    Exited { terminal_id: String, exit_code: Option<u32> },
    /// Answered by the event loop once everything queued before it is
    /// processed (used to drain output before a handoff).
    Barrier(mpsc::Sender<()>),
}

/// How long a reader that saw EOF waits for the exit status.
const EXIT_STATUS_GRACE: Duration = Duration::from_secs(2);
/// Managed launches: how long after the process exited the waiter lets the
/// reader drain output before it reports the exit itself (a grandchild may
/// keep the PTY open).
const MANAGED_DRAIN_GRACE: Duration = Duration::from_secs(3);

/// Lets the server stop all readers at a byte boundary before a handoff, so
/// no output is read by the old process after its state was captured.
#[derive(Default)]
pub struct Freeze {
    frozen: AtomicBool,
}

impl Freeze {
    pub fn freeze(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }

    pub fn thaw(&self) {
        self.frozen.store(false, Ordering::SeqCst);
    }

    #[cfg(unix)]
    fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::SeqCst)
    }
}

struct Shared {
    terminal_id: String,
    shutdown: AtomicBool,
    /// The reader is parked by a freeze and reads nothing more (Unix
    /// descriptor PTYs only).
    #[cfg_attr(not(unix), allow(dead_code))]
    parked: AtomicBool,
    exit_reported: AtomicBool,
    exit_status: Mutex<Option<Option<u32>>>,
}

impl Shared {
    fn new(terminal_id: &str) -> Arc<Self> {
        Arc::new(Self {
            terminal_id: terminal_id.to_string(),
            shutdown: AtomicBool::new(false),
            parked: AtomicBool::new(false),
            exit_reported: AtomicBool::new(false),
            exit_status: Mutex::new(None),
        })
    }

    fn report_exit(&self, tx: &mpsc::SyncSender<PtyEvent>, exit_code: Option<u32>) {
        if !self.exit_reported.swap(true, Ordering::SeqCst) {
            let _ = tx.send(PtyEvent::Exited {
                terminal_id: self.terminal_id.clone(),
                exit_code,
            });
        }
    }

    fn wait_status(&self, limit: Duration) -> Option<Option<u32>> {
        let start = Instant::now();
        loop {
            if let Some(status) = *self.exit_status.lock() {
                return Some(status);
            }
            if start.elapsed() >= limit {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// After the output ended: report the exit with the status, if the
    /// waiter has it in time.
    fn finish(&self, events: &mpsc::SyncSender<PtyEvent>) {
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let status = self.wait_status(EXIT_STATUS_GRACE).flatten();
        self.report_exit(events, status);
    }
}

enum Master {
    #[cfg(unix)]
    Fd(OwnedFd),
    Portable {
        master: Mutex<Box<dyn MasterPty + Send>>,
        killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    },
}

pub struct HostPty {
    master: Master,
    pid: Option<u32>,
    input: mpsc::Sender<Vec<u8>>,
    shared: Arc<Shared>,
}

#[cfg(unix)]
fn dup_fd(fd: RawFd) -> std::io::Result<OwnedFd> {
    // Close-on-exec: programs we start must not inherit the master.
    super::fds::dup_cloexec(fd)
}

fn short(terminal_id: &str) -> &str {
    &terminal_id[..8.min(terminal_id.len())]
}

/// The waiter reaps the child and records its status for the reader; for
/// managed launches it reports the exit itself if the PTY stays open.
fn spawn_waiter(
    terminal_id: &str,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    shared: Arc<Shared>,
    managed: bool,
    events: mpsc::SyncSender<PtyEvent>,
) -> Result<()> {
    std::thread::Builder::new()
        .name(format!("srv-wait-{}", short(terminal_id)))
        .spawn(move || {
            let status = match child.wait() {
                Ok(status) if status.signal().is_some() => None,
                Ok(status) => Some(status.exit_code()),
                Err(_) => None,
            };
            *shared.exit_status.lock() = Some(status);
            if managed {
                let start = Instant::now();
                while start.elapsed() < MANAGED_DRAIN_GRACE {
                    if shared.exit_reported.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                shared.report_exit(&events, status);
            }
        })?;
    Ok(())
}

fn spawn_writer(
    terminal_id: &str,
    mut writer: Box<dyn Write + Send>,
    shared: Arc<Shared>,
) -> Result<mpsc::Sender<Vec<u8>>> {
    let (input, input_rx) = mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new()
        .name(format!("srv-write-{}", short(terminal_id)))
        .spawn(move || {
            while let Ok(first) = input_rx.recv() {
                let mut batch = first;
                while let Ok(more) = input_rx.try_recv() {
                    batch.extend(more);
                }
                if shared.shutdown.load(Ordering::SeqCst)
                    || writer.write_all(&batch).is_err()
                    || writer.flush().is_err()
                {
                    break;
                }
            }
        })?;
    Ok(input)
}

impl HostPty {
    /// Start `command` in a new PTY of `size`: descriptor-based on Unix
    /// (handoff-capable), portable-pty elsewhere.
    pub fn spawn(
        terminal_id: &str,
        command: CommandBuilder,
        size: PtySize,
        managed: bool,
        events: mpsc::SyncSender<PtyEvent>,
        freeze: Arc<Freeze>,
    ) -> Result<Self> {
        #[cfg(unix)]
        {
            Self::spawn_fd(terminal_id, command, size, managed, events, freeze)
        }
        #[cfg(not(unix))]
        {
            let _ = freeze;
            Self::spawn_portable(terminal_id, command, size, managed, events)
        }
    }

    /// Through portable-pty's master (ConPTY on Windows). No handoff.
    pub fn spawn_portable(
        terminal_id: &str,
        command: CommandBuilder,
        size: PtySize,
        managed: bool,
        events: mpsc::SyncSender<PtyEvent>,
    ) -> Result<Self> {
        let pair = native_pty_system().openpty(size)?;
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let pid = child.process_id();
        let killer = child.clone_killer();
        let shared = Shared::new(terminal_id);
        spawn_waiter(terminal_id, child, shared.clone(), managed, events.clone())?;

        let mut reader = pair.master.try_clone_reader()?;
        let reader_shared = shared.clone();
        let reader_events = events;
        std::thread::Builder::new()
            .name(format!("srv-read-{}", short(terminal_id)))
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    if reader_shared.shutdown.load(Ordering::SeqCst) {
                        return;
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let event = PtyEvent::Output {
                                terminal_id: reader_shared.terminal_id.clone(),
                                bytes: buf[..n].to_vec(),
                            };
                            if reader_events.send(event).is_err() {
                                return;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                reader_shared.finish(&reader_events);
            })?;

        let writer = pair.master.take_writer()?;
        let input = spawn_writer(terminal_id, writer, shared.clone())?;
        Ok(Self {
            master: Master::Portable {
                master: Mutex::new(pair.master),
                killer: Mutex::new(killer),
            },
            pid,
            input,
            shared,
        })
    }

    #[cfg(unix)]
    fn spawn_fd(
        terminal_id: &str,
        command: CommandBuilder,
        size: PtySize,
        managed: bool,
        events: mpsc::SyncSender<PtyEvent>,
        freeze: Arc<Freeze>,
    ) -> Result<Self> {
        let pair = native_pty_system().openpty(size)?;
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let raw = pair.master.as_raw_fd().context("the PTY has no file descriptor")?;
        // Keep our own descriptor; portable-pty's master is closed below.
        let master = dup_fd(raw)?;
        drop(pair.master);
        let pid = child.process_id();
        let pty = Self::start_fd(terminal_id, master, pid, events.clone(), freeze)?;
        spawn_waiter(terminal_id, child, pty.shared.clone(), managed, events)?;
        Ok(pty)
    }

    /// Take over a PTY handed over by a previous server. Its process is not
    /// our child, so an exit is noticed at end of output, without a code.
    #[cfg(unix)]
    pub fn adopt(
        terminal_id: &str,
        master: OwnedFd,
        pid: Option<u32>,
        events: mpsc::SyncSender<PtyEvent>,
        freeze: Arc<Freeze>,
    ) -> Result<Self> {
        let pty = Self::start_fd(terminal_id, master, pid, events, freeze)?;
        *pty.shared.exit_status.lock() = Some(None);
        Ok(pty)
    }

    #[cfg(unix)]
    fn start_fd(
        terminal_id: &str,
        master: OwnedFd,
        pid: Option<u32>,
        events: mpsc::SyncSender<PtyEvent>,
        freeze: Arc<Freeze>,
    ) -> Result<Self> {
        let shared = Shared::new(terminal_id);
        let reader_fd = dup_fd(master.as_raw_fd())?;
        let reader_shared = shared.clone();
        let reader_events = events;
        std::thread::Builder::new()
            .name(format!("srv-read-{}", short(terminal_id)))
            .spawn(move || read_fd_loop(reader_fd, reader_shared, reader_events, freeze))?;
        let writer = File::from(dup_fd(master.as_raw_fd())?);
        let input = spawn_writer(terminal_id, Box::new(writer), shared.clone())?;
        Ok(Self {
            master: Master::Fd(master),
            pid,
            input,
            shared,
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// A handle that writes to the program like [`HostPty::write`], for the
    /// server's emulator (its answers to queries, clients' operations).
    pub fn input(&self) -> mpsc::Sender<Vec<u8>> {
        self.input.clone()
    }

    pub fn write(&self, bytes: &[u8]) {
        let _ = self.input.send(bytes.to_vec());
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        match &self.master {
            #[cfg(unix)]
            Master::Fd(fd) => {
                let size = libc::winsize {
                    ws_row: rows,
                    ws_col: cols,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                };
                // SAFETY: TIOCSWINSZ reads a winsize struct from a valid
                // pointer on a descriptor we own.
                unsafe {
                    libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &size);
                }
            }
            Master::Portable { master, .. } => {
                let _ = master.lock().resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
        }
    }

    /// Leader of the foreground process group: the program in front.
    pub fn foreground_pid(&self) -> Option<u32> {
        match &self.master {
            #[cfg(unix)]
            Master::Fd(fd) => {
                // SAFETY: tcgetpgrp only reads from a descriptor we own.
                let pgrp = unsafe { libc::tcgetpgrp(fd.as_raw_fd()) };
                u32::try_from(pgrp).ok().filter(|p| *p > 0)
            }
            #[cfg(unix)]
            Master::Portable { master, .. } => master
                .lock()
                .process_group_leader()
                .and_then(|p| u32::try_from(p).ok()),
            #[cfg(not(unix))]
            Master::Portable { .. } => None,
        }
    }

    /// End the terminal's program: on Unix SIGHUP to its process group and
    /// SIGKILL a moment later; with portable-pty its killer.
    pub fn kill(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        match &self.master {
            #[cfg(unix)]
            Master::Fd(_) => {
                let Some(pid) = self.pid.and_then(|p| i32::try_from(p).ok()) else {
                    return;
                };
                signal_group(pid, libc::SIGHUP);
                let _ = std::thread::Builder::new()
                    .name("srv-kill".into())
                    .spawn(move || {
                        if !wait_gone(pid, KILL_GRACE) {
                            signal_group(pid, libc::SIGKILL);
                        }
                    });
            }
            Master::Portable { killer, .. } => {
                let _ = killer.lock().kill();
            }
        }
    }

    /// End the terminal's program and wait until it is gone: SIGHUP to its
    /// process group, SIGKILL when it is still there after the grace time.
    /// False when it outlived the wait (with portable-pty: when its waiter
    /// has no exit status in time).
    pub fn terminate(&self) -> bool {
        // The reader keeps reading until the end: a program's exit waits
        // for its unread output to drain (the server drops the events of a
        // killed terminal).
        let gone = self.end_and_wait();
        self.shared.shutdown.store(true, Ordering::SeqCst);
        gone
    }

    fn end_and_wait(&self) -> bool {
        match &self.master {
            #[cfg(unix)]
            Master::Fd(_) => {
                let Some(pid) = self.pid.and_then(|p| i32::try_from(p).ok()) else {
                    return true;
                };
                signal_group(pid, libc::SIGHUP);
                if wait_gone(pid, KILL_GRACE) {
                    return true;
                }
                signal_group(pid, libc::SIGKILL);
                wait_gone(pid, KILLED_WAIT)
            }
            Master::Portable { killer, .. } => {
                let _ = killer.lock().kill();
                self.shared.wait_status(KILL_GRACE + KILLED_WAIT).is_some()
            }
        }
    }

    /// The reader stopped reading because of a freeze (portable PTYs are
    /// never handed over and count as parked).
    pub fn is_parked(&self) -> bool {
        match &self.master {
            #[cfg(unix)]
            Master::Fd(_) => {
                self.shared.parked.load(Ordering::SeqCst)
                    || self.shared.exit_reported.load(Ordering::SeqCst)
            }
            Master::Portable { .. } => true,
        }
    }

    /// A duplicate of the master descriptor, for a handoff.
    #[cfg(unix)]
    pub fn dup_master(&self) -> std::io::Result<OwnedFd> {
        match &self.master {
            Master::Fd(fd) => dup_fd(fd.as_raw_fd()),
            Master::Portable { .. } => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "this terminal cannot be handed over",
            )),
        }
    }
}

/// How long a terminated program has to end after SIGHUP.
const KILL_GRACE: Duration = Duration::from_secs(2);
/// How long to wait for the program to vanish after SIGKILL.
const KILLED_WAIT: Duration = Duration::from_secs(2);

/// Send `signal` to the process group led by `pid` and to `pid` itself.
#[cfg(unix)]
fn signal_group(pid: i32, signal: libc::c_int) {
    // SAFETY: plain signal delivery; the pid was ours (or handed to us).
    unsafe {
        libc::kill(-pid, signal);
        libc::kill(pid, signal);
    }
}

/// Whether neither `pid` nor any member of its process group exists any
/// more: signal 0 only checks existence and fails with ESRCH then.
#[cfg(unix)]
fn is_gone(pid: i32) -> bool {
    let gone = |target: i32| {
        // SAFETY: signal 0 delivers nothing.
        let r = unsafe { libc::kill(target, 0) };
        r == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    };
    gone(pid) && gone(-pid)
}

/// Poll until `pid` and its group are gone, at most `limit`.
#[cfg(unix)]
fn wait_gone(pid: i32, limit: Duration) -> bool {
    let start = Instant::now();
    loop {
        if is_gone(pid) {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Drop for HostPty {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
    }
}

#[cfg(unix)]
fn read_fd_loop(fd: OwnedFd, shared: Arc<Shared>, events: mpsc::SyncSender<PtyEvent>, freeze: Arc<Freeze>) {
    let raw = fd.as_raw_fd();
    let mut file = File::from(fd);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            return;
        }
        if freeze.is_frozen() {
            shared.parked.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        shared.parked.store(false, Ordering::SeqCst);
        let mut poll = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for a descriptor we own.
        let ready = unsafe { libc::poll(&mut poll, 1, 100) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if ready == 0 {
            continue;
        }
        // A freeze that started while polling: read nothing more.
        if freeze.is_frozen() {
            continue;
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if events
                    .send(PtyEvent::Output {
                        terminal_id: shared.terminal_id.clone(),
                        bytes: buf[..n].to_vec(),
                    })
                    .is_err()
                {
                    return;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            // EIO: the last process holding the terminal is gone.
            Err(_) => break,
        }
    }
    shared.finish(&events);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size() -> PtySize {
        PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    /// The descriptors this process holds for the master of the terminal
    /// `tty` (other tests open terminals at the same time).
    #[cfg(unix)]
    fn pty_masters_of(tty: &str) -> Vec<RawFd> {
        let Ok(dir) = std::fs::read_dir("/dev/fd") else {
            return Vec::new();
        };
        let fds: Vec<RawFd> = dir
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect();
        fds.into_iter()
            .filter(|fd| {
                // SAFETY: ptsname only reads `fd` and answers for masters
                // alone; its buffer is copied before the next call.
                let name = unsafe { libc::ptsname(*fd) };
                !name.is_null() && unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy() == tty
            })
            .collect()
    }

    /// No program the server starts (`ps`, the next server at an upgrade)
    /// inherits a terminal's master: otherwise they pile up upgrade after
    /// upgrade until the server runs out of descriptors.
    #[cfg(unix)]
    #[test]
    fn a_terminals_descriptors_are_not_inherited() -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(64);
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "echo \"tty=$(tty);\"; sleep 5"]);
        let pty = HostPty::spawn("c", command, size(), false, tx, Arc::new(Freeze::default()))?;
        let output = wait_for_output(&rx, ";")?;
        let tty = output
            .split("tty=")
            .nth(1)
            .and_then(|rest| rest.split(';').next())
            .context("no tty in the output")?;
        let new = pty_masters_of(tty);
        assert!(new.len() >= 3, "master, reader and writer of {tty}: {new:?}");
        for fd in new {
            // SAFETY: fcntl only reads the descriptor flags.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0, "descriptor {fd} is inherited");
        }
        pty.kill();
        Ok(())
    }

    /// The portable (Windows) variant, exercised here on Unix: output,
    /// input, resize and the exit code.
    #[test]
    fn a_portable_pty_runs_echoes_and_reports_its_exit() -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(64);
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "read line; echo \"got:$line\"; exit 7"]);
        let pty = HostPty::spawn_portable("p", command, size(), false, tx)?;
        assert!(pty.is_parked());
        pty.resize(100, 30);
        pty.write(b"hello\r");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(PtyEvent::Output { bytes, .. }) => seen.extend(bytes),
                Ok(PtyEvent::Exited { exit_code, .. }) => {
                    let text = String::from_utf8_lossy(&seen);
                    assert!(text.contains("got:hello"), "{text:?}");
                    assert_eq!(exit_code, Some(7));
                    return Ok(());
                }
                _ => {}
            }
        }
        anyhow::bail!("no exit; output {:?}", String::from_utf8_lossy(&seen))
    }

    /// Wait for `marker` in the terminal's output; the output so far.
    #[cfg(unix)]
    fn wait_for_output(rx: &mpsc::Receiver<PtyEvent>, marker: &str) -> Result<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            if let Ok(PtyEvent::Output { bytes, .. }) = rx.recv_timeout(Duration::from_millis(100)) {
                seen.extend(bytes);
                let text = String::from_utf8_lossy(&seen);
                if text.contains(marker) {
                    return Ok(text.into_owned());
                }
            }
        }
        anyhow::bail!("no {marker:?}; output {:?}", String::from_utf8_lossy(&seen))
    }

    /// A stopped terminal's program is gone when `terminate` returns, also
    /// one that ignores SIGHUP (it gets SIGKILL after the grace time):
    /// whoever stopped it may reuse its worktree right away.
    #[cfg(unix)]
    #[test]
    fn terminate_returns_once_the_program_is_gone() -> Result<()> {
        for (script, stubborn) in [("echo ready; sleep 30", false), ("trap '' HUP; echo ready; sleep 30", true)] {
            let (tx, rx) = mpsc::sync_channel(256);
            let mut command = CommandBuilder::new("/bin/sh");
            command.args(["-c", script]);
            let pty = HostPty::spawn("t", command, size(), false, tx, Arc::new(Freeze::default()))?;
            wait_for_output(&rx, "ready")?;
            let pid = pty.pid().and_then(|p| i32::try_from(p).ok()).context("no pid")?;
            let start = Instant::now();
            assert!(pty.terminate(), "{script}: still running");
            assert!(is_gone(pid), "{script}: process {pid} remains");
            assert_eq!(start.elapsed() >= KILL_GRACE, stubborn, "{script}: {:?}", start.elapsed());
        }
        Ok(())
    }

    /// A program that writes without pause (an agent redrawing) ends on
    /// SIGHUP at once: its output keeps being read meanwhile, otherwise its
    /// exit waits for the terminal's full output buffer to drain.
    #[cfg(unix)]
    #[test]
    fn a_busy_writer_ends_without_waiting_for_its_output() -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(256);
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "echo ready; exec yes"]);
        let pty = HostPty::spawn("y", command, size(), false, tx, Arc::new(Freeze::default()))?;
        wait_for_output(&rx, "ready")?;
        // The server drops a killed terminal's events; its channel stays.
        std::thread::spawn(move || while rx.recv().is_ok() {});
        std::thread::sleep(Duration::from_millis(300));
        let start = Instant::now();
        assert!(pty.terminate(), "still running after {:?}", start.elapsed());
        assert!(start.elapsed() < KILL_GRACE, "took {:?}", start.elapsed());
        Ok(())
    }
}
