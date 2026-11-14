//! Byte streams between the server and its clients.
//!
//! - Unix: a Unix socket (mode 0600, the peer's uid is checked).
//! - Windows (and any endpoint file ending in `.port`): a loopback TCP
//!   connection. The server writes `<port> <token>` to the endpoint file in
//!   the user's private config directory; a client proves it may connect by
//!   sending the token in an `Auth` message before anything else. The
//!   connecting side sends it, so `notmux server bridge` (SSH) authenticates
//!   on behalf of the remote client.

use super::protocol::{ClientMessage, encode_control};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

/// Endpoint files ending in `.port` select the TCP transport.
pub fn is_tcp_endpoint(endpoint: &Path) -> bool {
    endpoint.extension().is_some_and(|e| e == "port")
}

pub enum Stream {
    #[cfg(unix)]
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Stream {
    pub fn try_clone(&self) -> io::Result<Stream> {
        Ok(match self {
            #[cfg(unix)]
            Stream::Unix(s) => Stream::Unix(s.try_clone()?),
            Stream::Tcp(s) => Stream::Tcp(s.try_clone()?),
        })
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.set_read_timeout(timeout),
            Stream::Tcp(s) => s.set_read_timeout(timeout),
        }
    }

    pub fn shutdown(&self) {
        let _ = match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.shutdown(Shutdown::Both),
            Stream::Tcp(s) => s.shutdown(Shutdown::Both),
        };
    }

    pub fn shutdown_write(&self) {
        let _ = match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.shutdown(Shutdown::Write),
            Stream::Tcp(s) => s.shutdown(Shutdown::Write),
        };
    }

    #[cfg(unix)]
    pub fn as_unix(&self) -> Option<&UnixStream> {
        match self {
            Stream::Unix(s) => Some(s),
            Stream::Tcp(_) => None,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.read(buf),
            Stream::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.write(buf),
            Stream::Tcp(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.flush(),
            Stream::Tcp(s) => s.flush(),
        }
    }
}

pub enum Listener {
    #[cfg(unix)]
    Unix(UnixListener),
    Tcp { listener: TcpListener, token: String },
}

fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Write a file only the owner can read (on Unix; on Windows the user's
/// profile directory is private).
fn write_private(path: &Path, contents: &str) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

impl Listener {
    /// Listen on `endpoint` (a socket path, or a `.port` endpoint file).
    pub fn bind(endpoint: &Path) -> io::Result<Listener> {
        if is_tcp_endpoint(endpoint) {
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            let port = listener.local_addr()?.port();
            let token = new_token();
            write_private(endpoint, &format!("{port} {token}\n"))?;
            return Ok(Listener::Tcp { listener, token });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let listener = UnixListener::bind(endpoint)?;
            std::fs::set_permissions(endpoint, std::fs::Permissions::from_mode(0o600))?;
            Ok(Listener::Unix(listener))
        }
        #[cfg(not(unix))]
        {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "on this platform the server endpoint must be a .port file",
            ))
        }
    }

    pub fn accept(&self) -> io::Result<Stream> {
        match self {
            #[cfg(unix)]
            Listener::Unix(l) => Ok(Stream::Unix(l.accept()?.0)),
            Listener::Tcp { listener, .. } => {
                let (stream, _) = listener.accept()?;
                let _ = stream.set_nodelay(true);
                Ok(Stream::Tcp(stream))
            }
        }
    }

    /// The token a TCP client must present first.
    pub fn token(&self) -> Option<&str> {
        match self {
            #[cfg(unix)]
            Listener::Unix(_) => None,
            Listener::Tcp { token, .. } => Some(token),
        }
    }
}

fn read_endpoint_file(endpoint: &Path) -> io::Result<(u16, String)> {
    let text = std::fs::read_to_string(endpoint)?;
    let mut words = text.split_whitespace();
    let port = words
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad endpoint file"))?;
    let token = words
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "endpoint file has no token"))?
        .to_string();
    Ok((port, token))
}

/// Connect to the server at `endpoint`. A TCP connection is authenticated
/// right away, so what follows (a hello, or bridged bytes) is accepted.
pub fn connect(endpoint: &Path) -> io::Result<Stream> {
    if is_tcp_endpoint(endpoint) {
        let (port, token) = read_endpoint_file(endpoint)?;
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        let _ = stream.set_nodelay(true);
        let auth = encode_control(&ClientMessage::Auth { token })?;
        stream.write_all(&auth)?;
        return Ok(Stream::Tcp(stream));
    }
    #[cfg(unix)]
    {
        Ok(Stream::Unix(UnixStream::connect(endpoint)?))
    }
    #[cfg(not(unix))]
    {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "on this platform the server endpoint must be a .port file",
        ))
    }
}

/// Compare tokens without stopping at the first difference.
pub fn tokens_match(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_endpoints_select_tcp() {
        assert!(is_tcp_endpoint(Path::new("/c/server/notmux.port")));
        assert!(!is_tcp_endpoint(Path::new("/c/server/notmux.sock")));
    }

    #[test]
    fn tokens_compare_exactly() {
        assert!(tokens_match("abc", "abc"));
        assert!(!tokens_match("abc", "abd"));
        assert!(!tokens_match("abc", "abcd"));
    }

    #[test]
    fn a_tcp_endpoint_file_carries_port_and_token() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("nmx-transport-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let endpoint = dir.join("notmux.port");
        let listener = Listener::bind(&endpoint)?;
        let (port, token) = read_endpoint_file(&endpoint)?;
        assert!(port > 0);
        assert_eq!(Some(token.as_str()), listener.token());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
