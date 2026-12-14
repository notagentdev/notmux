//! File descriptors of the session server (Unix).
//!
//! Every descriptor the server keeps is close-on-exec (herdr's
//! `set_cloexec`): otherwise each program it starts — `ps` for every
//! listing, the next server at an upgrade — inherits the PTY masters, and
//! upgrade after upgrade the inherited ones pile up until the server runs
//! out of descriptors (then `ps` fails and agents vanish from listings).

use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// herdr's `SERVER_NOFILE_LIMIT_TARGET`.
const NOFILE_TARGET: libc::rlim_t = 8192;

/// Mark `fd` close-on-exec.
pub fn set_cloexec(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: fcntl only reads and sets the descriptor flags of `fd`.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A close-on-exec duplicate of `fd`.
pub fn dup_cloexec(fd: RawFd) -> std::io::Result<OwnedFd> {
    // SAFETY: F_DUPFD_CLOEXEC on a descriptor we own creates a new one.
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if new < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `new` is a freshly created, valid descriptor nobody else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

/// At server start: what an earlier server leaked to us (descriptors it
/// did not mark close-on-exec) is not passed on to anything we start.
/// Returns how many descriptors were marked.
pub fn cloexec_inherited() -> usize {
    let Ok(dir) = std::fs::read_dir("/dev/fd") else {
        return 0;
    };
    let fds: Vec<RawFd> = dir
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    // The directory's own descriptor is closed by now: it fails, uncounted.
    fds.into_iter().filter(|fd| set_cloexec(*fd).is_ok()).count()
}

/// How many descriptors this process holds.
pub fn open_count() -> Option<u64> {
    let dir = std::fs::read_dir("/dev/fd").ok()?;
    // The listing's own descriptor is among them.
    Some((dir.count() as u64).saturating_sub(1))
}

/// The soft limit of open descriptors (`None`: unlimited or unknown).
pub fn soft_limit() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit fills the struct we pass.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 || limit.rlim_cur == libc::RLIM_INFINITY {
        return None;
    }
    Some(limit.rlim_cur as u64)
}

/// Whether `open` descriptors come close to `limit` (four fifths): time to
/// warn before programs and clients start failing.
pub fn near_limit(open: u64, limit: u64) -> bool {
    open.saturating_mul(5) >= limit.saturating_mul(4)
}

/// Log once per crossing when the server comes close to its descriptor
/// limit, and again when it is back below.
pub fn warn_near_limit() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    let (Some(open), Some(limit)) = (open_count(), soft_limit()) else {
        return;
    };
    let near = near_limit(open, limit);
    if near != WARNED.swap(near, Ordering::SeqCst) {
        if near {
            log::warn!("server: {open} of {limit} file descriptors open; at the limit no program starts and no client connects");
        } else {
            log::info!("server: file descriptors back to {open} of {limit}");
        }
    }
}

/// Raise the soft limit of open descriptors (herdr's
/// `raise_server_nofile_limit`; macOS starts at 256). Returns the old and
/// new limit when it changed.
pub fn raise_nofile_limit() -> std::io::Result<Option<(u64, u64)>> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit fills the struct we pass.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let Some(target) = nofile_target(limit.rlim_cur, limit.rlim_max) else {
        return Ok(None);
    };
    let previous = limit.rlim_cur;
    limit.rlim_cur = target;
    // SAFETY: setrlimit reads the struct we pass.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some((previous as u64, target as u64)))
}

/// herdr's `target_nofile_soft_limit`.
fn nofile_target(current: libc::rlim_t, hard: libc::rlim_t) -> Option<libc::rlim_t> {
    let target = if hard == libc::RLIM_INFINITY {
        NOFILE_TARGET
    } else {
        NOFILE_TARGET.min(hard)
    };
    (current < target).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    fn cloexec(fd: RawFd) -> bool {
        // SAFETY: fcntl only reads the descriptor flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        flags >= 0 && flags & libc::FD_CLOEXEC != 0
    }

    #[test]
    fn duplicates_are_close_on_exec() -> std::io::Result<()> {
        let file = std::fs::File::open("/dev/null")?;
        let copy = dup_cloexec(file.as_raw_fd())?;
        assert!(cloexec(copy.as_raw_fd()));
        Ok(())
    }

    #[test]
    fn inherited_descriptors_get_close_on_exec() -> std::io::Result<()> {
        let file = std::fs::File::open("/dev/null")?;
        // SAFETY: plain dup, as an old server did; owned right below.
        let raw = unsafe { libc::dup(file.as_raw_fd()) };
        assert!(raw > 2);
        // SAFETY: `raw` is a fresh descriptor owned only here.
        let leaked = unsafe { OwnedFd::from_raw_fd(raw) };
        assert!(!cloexec(leaked.as_raw_fd()));
        assert!(cloexec_inherited() >= 1);
        assert!(cloexec(leaked.as_raw_fd()));
        Ok(())
    }

    #[test]
    fn open_descriptors_are_counted_and_judged_against_the_limit() -> std::io::Result<()> {
        // Other tests open and close descriptors meanwhile: only what is
        // sure is checked, stdin, stdout, stderr and this file.
        let file = std::fs::File::open("/dev/null")?;
        assert!(open_count().is_some_and(|n| n >= 4));
        drop(file);
        assert!(!near_limit(9, 8192));
        assert!(!near_limit(204, 256));
        assert!(near_limit(205, 256));
        assert!(near_limit(255, 256));
        Ok(())
    }

    #[test]
    fn the_limit_rises_to_herdrs_target_within_the_hard_limit() {
        assert_eq!(nofile_target(256, libc::RLIM_INFINITY), Some(8192));
        assert_eq!(nofile_target(256, 1024), Some(1024));
        assert_eq!(nofile_target(10240, libc::RLIM_INFINITY), None);
    }
}
