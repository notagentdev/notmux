//! Hand running terminals to a newer server: the old server passes each
//! PTY master descriptor (SCM_RIGHTS over a Unix socket) together with the
//! terminal's metadata and recent output. The programs in the terminals
//! keep running and never see a hangup.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

const HANDOFF_VERSION: u32 = 1;
const MAX_HEADER: usize = 16 * 1024 * 1024;
const MAX_REPLAY: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandoffTerminal {
    pub terminal_id: String,
    pub pid: Option<u32>,
    pub managed: bool,
    pub cols: u16,
    pub rows: u16,
    pub seq: u64,
    pub command: String,
    pub cwd: Option<String>,
    pub argv: Vec<String>,
    /// Byte offset of the first byte of the replay that follows.
    pub replay_start: u64,
    pub replay_len: usize,
    /// Reported metadata values.
    #[serde(default)]
    pub metadata: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandoffHeader {
    pub version: u32,
    pub from_version: String,
    pub next_seq: u64,
    pub terminals: Vec<HandoffTerminal>,
}

impl HandoffHeader {
    pub fn new(from_version: String, next_seq: u64, terminals: Vec<HandoffTerminal>) -> Self {
        Self {
            version: HANDOFF_VERSION,
            from_version,
            next_seq,
            terminals,
        }
    }
}

fn write_block(stream: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "block too large"))?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(bytes)
}

fn read_block(stream: &mut UnixStream, limit: usize) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "handoff block too large"));
    }
    let mut bytes = vec![0u8; len];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Send one descriptor with a one-byte payload.
fn send_fd(stream: &UnixStream, fd: RawFd) -> io::Result<()> {
    let mut byte = [b'F'];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: CMSG_SPACE/CMSG_LEN are pure size computations.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    // SAFETY: zeroed msghdr is a valid "empty" value; fields set below.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: msg_control points at `space` bytes, enough for one cmsg
    // carrying one descriptor; CMSG_FIRSTHDR is therefore non-null.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("no room for the control message"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>(), fd);
        if libc::sendmsg(stream.as_raw_fd(), &msg, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Receive one descriptor sent by `send_fd`.
fn recv_fd(stream: &UnixStream) -> io::Result<OwnedFd> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: pure size computation.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    // SAFETY: zeroed msghdr is a valid "empty" value; fields set below.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: buffers above outlive the call; the received cmsg is checked
    // for level, type and length before its data is read.
    unsafe {
        let n = libc::recvmsg(stream.as_raw_fd(), &mut msg, 0);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if msg.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "control message truncated"));
        }
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null()
            || (*cmsg).cmsg_level != libc::SOL_SOCKET
            || (*cmsg).cmsg_type != libc::SCM_RIGHTS
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "no descriptor received"));
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>());
        if fd < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid descriptor"));
        }
        let fd = OwnedFd::from_raw_fd(fd);
        // macOS has no MSG_CMSG_CLOEXEC: mark it afterwards.
        super::fds::set_cloexec(fd.as_raw_fd())?;
        Ok(fd)
    }
}

/// Old server: send the header, every terminal's replay, then every
/// descriptor, in header order.
pub fn send(
    stream: &mut UnixStream,
    header: &HandoffHeader,
    replays: &[Vec<u8>],
    fds: &[OwnedFd],
) -> io::Result<()> {
    if replays.len() != header.terminals.len() || fds.len() != header.terminals.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "handoff parts do not match"));
    }
    let json = serde_json::to_vec(header).map_err(io::Error::other)?;
    write_block(stream, &json)?;
    for replay in replays {
        write_block(stream, replay)?;
    }
    stream.flush()?;
    for fd in fds {
        send_fd(stream, fd.as_raw_fd())?;
    }
    Ok(())
}

/// New server: the counterpart of `send`.
pub fn receive(stream: &mut UnixStream) -> io::Result<(HandoffHeader, Vec<Vec<u8>>, Vec<OwnedFd>)> {
    let header: HandoffHeader = serde_json::from_slice(&read_block(stream, MAX_HEADER)?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if header.version != HANDOFF_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("handoff version {} is not {HANDOFF_VERSION}", header.version),
        ));
    }
    let mut replays = Vec::with_capacity(header.terminals.len());
    for _ in &header.terminals {
        replays.push(read_block(stream, MAX_REPLAY)?);
    }
    let mut fds = Vec::with_capacity(header.terminals.len());
    for _ in &header.terminals {
        fds.push(recv_fd(stream)?);
    }
    Ok((header, replays, fds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_and_data_cross_the_socket() -> io::Result<()> {
        let (mut a, mut b) = UnixStream::pair()?;
        // A pipe: what is written to the sent write end must come out of
        // the read end kept here, proving the descriptor is the same file.
        let mut fds = [0 as RawFd; 2];
        // SAFETY: pipe fills two descriptors into a valid array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both descriptors were just created and are owned here.
        let (read_end, write_end) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let header = HandoffHeader::new(
            "0.0.1".into(),
            7,
            vec![HandoffTerminal {
                terminal_id: "t1".into(),
                pid: Some(1),
                managed: false,
                cols: 80,
                rows: 24,
                seq: 3,
                command: "zsh".into(),
                cwd: None,
                argv: Vec::new(),
                replay_start: 10,
                replay_len: 5,
                metadata: [("model".to_string(), "opus".to_string())].into(),
            }],
        );
        send(&mut a, &header, &[b"hello".to_vec()], &[write_end])?;
        let (got, replays, received) = receive(&mut b)?;
        assert_eq!(got, header);
        assert_eq!(replays, vec![b"hello".to_vec()]);
        let mut writer = std::fs::File::from(received.into_iter().next().ok_or_else(|| io::Error::other("no fd"))?);
        writer.write_all(b"via-fd")?;
        drop(writer);
        let mut out = String::new();
        std::fs::File::from(read_end).read_to_string(&mut out)?;
        assert_eq!(out, "via-fd");
        Ok(())
    }
}
