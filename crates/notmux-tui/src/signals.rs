//! Termination signals (SIGTERM, SIGHUP, SIGINT) end the client like a
//! detach: the run loop sees the flag, saves the layout and returns, and the
//! terminal is restored on the normal path. Without this a `kill` or a closed
//! window left the outer terminal in raw mode on the alternate screen.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Register the handlers (once). Failures are logged; the client then just
/// lacks the clean exit on signals.
pub fn install() {
    let flag = FLAG.get_or_init(|| Arc::new(AtomicBool::new(false)));
    #[cfg(unix)]
    for signal in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
    ] {
        if let Err(e) = signal_hook::flag::register(signal, Arc::clone(flag)) {
            log::warn!("signal {signal} handler not installed: {e}");
        }
    }
    #[cfg(not(unix))]
    let _ = flag;
}

/// A termination signal arrived.
pub fn requested() -> bool {
    FLAG.get().is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// The terminal on stdin hung up (its window or pane is gone). Without a
/// SIGHUP to go with it the client would otherwise keep polling a dead tty
/// forever; herdr's stdin reader likewise stops on EOF.
#[cfg(unix)]
pub fn terminal_hung_up() -> bool {
    let fd = libc::STDIN_FILENO;
    // SAFETY: isatty/poll only inspect the descriptor; the pollfd lives on
    // this stack frame for the duration of the call.
    unsafe {
        if libc::isatty(fd) != 1 {
            return false;
        }
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        libc::poll(&mut pollfd, 1, 0) > 0
            && pollfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
    }
}

#[cfg(not(unix))]
pub fn terminal_hung_up() -> bool {
    false
}
