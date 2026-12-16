//! Per-session dev-state snapshot handoff for `rune dev` (`App::dev_state`).
//!
//! Creates a per-session `RUNE_DEV_STATE_FILE` path (or preserves one already set by the caller)
//! and listens on an ephemeral loopback `RUNE_DEV_STATE_CONTROL` socket. Before restarting the
//! child process after an edit, [`DevStateHandoff::request_save`] asks any connected app to flush
//! its snapshot and waits briefly for `OK\n` before the process group is stopped.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const STATE_FILE_ENV: &str = "RUNE_DEV_STATE_FILE";
pub const STATE_CONTROL_ENV: &str = "RUNE_DEV_STATE_CONTROL";

const DEFAULT_SAVE_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound passed to `SO_RCVTIMEO` (`i32::MAX` ms, ~24.8 days) so `Duration::MAX`
/// stays within platform socket-option limits.
const MAX_SOCKET_TIMEOUT: Duration = Duration::from_secs(i32::MAX as u64 / 1000);

/// Maximum line length (including trailing newline) accepted on loopback `rune dev` control sockets.
pub(crate) const MAX_CONTROL_LINE_BYTES: usize = 4096;

/// Reads a single line of at most `limit` bytes (including a trailing `'\n'`) using bounded
/// `BufRead::fill_buf` chunks so an oversized unterminated peer does not grow the buffer further.
/// Returns `Ok(None)` on EOF before any byte is read.
pub(crate) fn read_control_line<R: BufRead>(
    reader: &mut R,
    limit: usize,
) -> io::Result<Option<String>> {
    read_control_line_inner(reader, limit, |_| Ok(()))
}

fn read_control_line_inner<R: BufRead>(
    reader: &mut R,
    limit: usize,
    mut before_fill: impl FnMut(&R) -> io::Result<()>,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        before_fill(reader)?;
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if chunk.is_empty() {
            break;
        }
        let newline = chunk.iter().position(|&b| b == b'\n');
        let take = newline.map_or(chunk.len(), |n| n + 1);
        if buf.len().saturating_add(take) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "control line exceeds maximum length",
            ));
        }
        buf.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    if buf.is_empty() {
        return Ok(None);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 control line"))
}

/// Host-only monotonic clock helper (`rune-cli` does not depend on `rune-core`).
#[allow(clippy::disallowed_methods)]
fn monotonic_now() -> Instant {
    Instant::now()
}

struct Inner {
    clients: Mutex<Vec<TcpStream>>,
    closed: AtomicBool,
}

/// Manages a per-session snapshot file and loopback save-request listener across restarts.
pub struct DevStateHandoff {
    state_file: PathBuf,
    owned_dir: Option<PathBuf>,
    control_addr: SocketAddr,
    inner: Arc<Inner>,
}

impl DevStateHandoff {
    /// Creates a new handoff session, honouring an existing `RUNE_DEV_STATE_FILE` if set.
    pub fn from_env() -> std::io::Result<Self> {
        let preset = std::env::var_os(STATE_FILE_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::new_with_path(preset)
    }

    pub fn new_with_path(preset: Option<PathBuf>) -> std::io::Result<Self> {
        let (state_file, owned_dir) = match preset {
            Some(path) => (path, None),
            None => {
                let dir = create_session_dir()?;
                let file = dir.join("dev-state.bin");
                (file, Some(dir))
            }
        };

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let control_addr = listener.local_addr()?;
        let inner = Arc::new(Inner {
            clients: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        });
        let accept_inner = Arc::clone(&inner);
        thread::Builder::new()
            .name("rune-cli-dev-state".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if accept_inner.closed.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        break;
                    };
                    stream.set_nodelay(true).ok();
                    let rejected = {
                        let Ok(mut guard) = accept_inner.clients.lock() else {
                            continue;
                        };
                        if accept_inner.closed.load(Ordering::Acquire) {
                            Some(stream)
                        } else {
                            guard.push(stream);
                            None
                        }
                    };
                    if rejected.is_some() {
                        break;
                    }
                }
            })
            .ok();

        Ok(Self {
            state_file,
            owned_dir,
            control_addr,
            inner,
        })
    }

    /// Exports `RUNE_DEV_STATE_FILE` and `RUNE_DEV_STATE_CONTROL` onto `cmd`.
    pub fn apply_env(&self, cmd: &mut Command) {
        cmd.env(STATE_FILE_ENV, &self.state_file)
            .env(STATE_CONTROL_ENV, self.control_addr.to_string());
    }

    #[cfg(test)]
    pub fn state_file(&self) -> &Path {
        &self.state_file
    }

    #[cfg(test)]
    pub fn control_addr(&self) -> SocketAddr {
        self.control_addr
    }

    /// Requests a snapshot save from every connected app, waiting up to the default timeout.
    pub fn request_save(&self) -> bool {
        self.request_save_with_timeout(DEFAULT_SAVE_TIMEOUT)
    }

    /// Requests a snapshot save from every connected app, waiting at most `timeout` overall.
    pub fn request_save_with_timeout(&self, timeout: Duration) -> bool {
        let clients = {
            let Ok(mut guard) = self.inner.clients.lock() else {
                return false;
            };
            std::mem::take(&mut *guard)
        };
        if clients.is_empty() {
            return false;
        }
        let start = monotonic_now();
        let mut saved = false;
        for mut stream in clients {
            let Some(remaining) = timeout
                .checked_sub(start.elapsed())
                .filter(|rem| !rem.is_zero())
            else {
                break;
            };
            stream.set_write_timeout(Some(remaining)).ok();
            if stream.write_all(b"SAVE\n").is_err() || stream.flush().is_err() {
                continue;
            }
            let mut reader = BufReader::with_capacity(MAX_CONTROL_LINE_BYTES + 1, stream);
            let reply = read_control_line_inner(
                &mut reader,
                MAX_CONTROL_LINE_BYTES,
                |r: &BufReader<TcpStream>| {
                    let Some(rem) = timeout
                        .checked_sub(start.elapsed())
                        .filter(|rem| !rem.is_zero())
                    else {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "control line read timed out",
                        ));
                    };
                    r.get_ref()
                        .set_read_timeout(Some(rem.min(MAX_SOCKET_TIMEOUT)))
                },
            );
            if let Ok(Some(reply)) = reply
                && reply.starts_with("OK")
            {
                saved = true;
            }
        }
        saved
    }
}

impl Drop for DevStateHandoff {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::Release);
        let dropped = self
            .inner
            .clients
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .ok();
        drop(dropped);
        // Wake the blocked accept() thread so it observes `closed` and exits promptly.
        TcpStream::connect_timeout(&self.control_addr, Duration::from_millis(50)).ok();
        if let Some(dir) = self.owned_dir.take() {
            std::fs::remove_dir_all(dir).ok();
        }
    }
}

fn create_session_dir() -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    for _ in 0..32 {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("rune-dev-state-{}-{seq}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create unique rune-dev-state directory",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_returns_immediately_without_clients_and_completes_save_handshake() {
        let handoff = DevStateHandoff::new_with_path(None).unwrap();
        let state_file = handoff.state_file().to_path_buf();
        let dir = state_file.parent().unwrap().to_path_buf();
        assert!(dir.is_dir());
        assert!(handoff.control_addr().ip().is_loopback());

        // No connected app returns false immediately.
        assert!(!handoff.request_save_with_timeout(Duration::from_millis(200)));

        let addr = handoff.control_addr();
        let write_path = state_file.clone();
        let fake_app = thread::spawn(move || {
            let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "SAVE\n");
            std::fs::write(&write_path, b"saved-state").unwrap();
            stream.write_all(b"OK\n").unwrap();
            stream.flush().unwrap();
        });

        // Wait briefly for the accept loop to record the client.
        let deadline = monotonic_now() + Duration::from_secs(2);
        while monotonic_now() < deadline {
            if !handoff.inner.clients.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        assert!(handoff.request_save_with_timeout(Duration::from_secs(2)));
        fake_app.join().unwrap();
        assert_eq!(std::fs::read(&state_file).unwrap(), b"saved-state");

        drop(handoff);
        assert!(!dir.exists(), "owned session temp dir must be removed on drop");
    }

    #[test]
    fn handoff_times_out_cleanly_when_client_does_not_reply() {
        let handoff = DevStateHandoff::new_with_path(None).unwrap();
        let _stuck = TcpStream::connect_timeout(&handoff.control_addr(), Duration::from_secs(2)).unwrap();
        let deadline = monotonic_now() + Duration::from_secs(2);
        while monotonic_now() < deadline {
            if !handoff.inner.clients.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!handoff.request_save_with_timeout(Duration::from_millis(50)));
    }

    #[test]
    fn handoff_handles_max_timeout_and_rejects_oversized_unterminated_reply() {
        let handoff = DevStateHandoff::new_with_path(None).unwrap();
        let addr = handoff.control_addr();

        // `Duration::MAX` must not overflow the monotonic clock computation.
        let ok_app = thread::spawn(move || {
            let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "SAVE\n");
            stream.write_all(b"OK\n").unwrap();
            stream.flush().unwrap();
        });
        let start = monotonic_now();
        while start.elapsed() < Duration::from_secs(2) {
            if !handoff.inner.clients.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(handoff.request_save_with_timeout(Duration::MAX));
        ok_app.join().unwrap();

        // An oversized unterminated reply is rejected and disconnected promptly.
        let oversized_app = thread::spawn(move || {
            let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "SAVE\n");
            let mut payload = Vec::with_capacity(MAX_CONTROL_LINE_BYTES + 66);
            payload.extend_from_slice(b"OK");
            payload.resize(MAX_CONTROL_LINE_BYTES + 66, b' ');
            stream.write_all(&payload).ok();
            stream.flush().ok();
            match reader.fill_buf() {
                Ok(&[]) => {}
                Err(err)
                    if !matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                other => panic!("expected disconnect after oversized reply, got {other:?}"),
            }
        });
        let start = monotonic_now();
        while start.elapsed() < Duration::from_secs(2) {
            if !handoff.inner.clients.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!handoff.request_save_with_timeout(Duration::from_secs(2)));
        oversized_app.join().unwrap();
    }
}
