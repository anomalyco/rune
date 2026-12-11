//! Desktop dev-restart state handoff for [`App::dev_state`](crate::App::dev_state).
//!
//! Active only in debug/dev desktop builds when `RUNE_DEV_STATE_FILE` is set in the environment
//! (passed automatically by `scripts/rune-dev --local`, `scripts/rune-hot`,
//! `scripts/rune-dev --desk`, and `rune dev`).
//!
//! Design invariants:
//! - Zero file I/O on the UI thread during frames, input, or animation: snapshot reads happen once
//!   before the first window opens, and snapshot writes run on a dedicated background I/O thread
//!   through a sibling temporary file renamed over `RUNE_DEV_STATE_FILE`.
//! - Zero idle wakeups or polling timers: when `RUNE_DEV_STATE_CONTROL` names a loopback
//!   `host:port`, a blocked reader thread waits for `SAVE\n` from the dev launcher, wakes the
//!   event loop to run `save(&state)` on the UI thread, flushes the bytes on the background I/O
//!   thread, and replies `OK\n` before the launcher stops the process.
//! - Consume-once restore: reading `RUNE_DEV_STATE_FILE` deletes it immediately (even if corrupt
//!   or oversized) so a broken snapshot never loops across restarts.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::app::dev_state::{
    DESKTOP_MAX_FILE_BYTES, STATE_CONTROL_ENV, STATE_FILE_ENV, decode_desktop_bundle,
    encode_desktop_bundle,
};
use crate::app::{App, DevState, RuntimeConfig, Shared};
use crate::tooling::AppSpec;

/// Maximum time the control thread or shutdown path waits for the UI thread + writer thread to
/// flush a snapshot before giving up.
pub(crate) const SAVE_TIMEOUT: Duration = Duration::from_secs(2);

/// Trigger posted from a background listener thread into the desktop event loop.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub(crate) enum SaveTrigger {
    /// Save snapshots off the UI thread and acknowledge on the optional channel once written.
    Save(Option<mpsc::Sender<bool>>),
    /// Save snapshots (if not already saved for restart) and exit the event loop cleanly.
    #[cfg_attr(not(unix), allow(dead_code))]
    SaveAndExit,
}

/// Reads `RUNE_DEV_STATE_FILE` from the process environment, returning `None` when unset or
/// empty.
pub(crate) fn snapshot_path_from_env() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| parse_snapshot_path(std::env::var_os(STATE_FILE_ENV).as_deref()))
        .clone()
}

/// Parses an environment variable value for `RUNE_DEV_STATE_FILE`.
pub(crate) fn parse_snapshot_path(value: Option<&OsStr>) -> Option<PathBuf> {
    value.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Reads `RUNE_DEV_STATE_CONTROL` from the process environment, accepting loopback `ip:port`
/// addresses only.
pub(crate) fn control_addr_from_env() -> Option<SocketAddr> {
    static ADDR: OnceLock<Option<SocketAddr>> = OnceLock::new();
    *ADDR.get_or_init(|| parse_control_addr(std::env::var_os(STATE_CONTROL_ENV).as_deref()))
}

/// Parses a `RUNE_DEV_STATE_CONTROL` value, rejecting non-loopback or malformed addresses.
pub(crate) fn parse_control_addr(value: Option<&OsStr>) -> Option<SocketAddr> {
    let text = value?.to_str()?.trim();
    let addr: SocketAddr = text.parse().ok()?;
    addr.ip().is_loopback().then_some(addr)
}

/// Reads and immediately removes the desktop dev-state handoff file at `path`.
///
/// Missing, unreadable, oversized, truncated, or corrupted files are ignored safely (and removed
/// when present so they cannot repeat on the next launch).
pub(crate) fn take_snapshot_file(path: &Path) -> HashMap<String, Vec<u8>> {
    let Ok(file) = std::fs::File::open(path) else {
        return HashMap::new();
    };
    let cap = file
        .metadata()
        .ok()
        .filter(|m| m.len() > 0)
        .map_or(0, |m| (m.len().min(DESKTOP_MAX_FILE_BYTES as u64) as usize).saturating_add(1));
    let mut buf = Vec::with_capacity(cap);
    // `take` consumes and drops `file` before `remove_file`, preventing Windows sharing violations.
    let read_res = file
        .take((DESKTOP_MAX_FILE_BYTES as u64) + 1)
        .read_to_end(&mut buf);
    std::fs::remove_file(path).ok();
    if read_res.is_err() || buf.len() > DESKTOP_MAX_FILE_BYTES {
        return HashMap::new();
    }
    decode_desktop_bundle(&buf)
        .map(|entries| entries.into_iter().collect())
        .unwrap_or_default()
}

/// Atomically writes `entries` to `path` through a sibling temporary file.
///
/// When `entries` is empty or exceeds the 3 MiB raw cap, removes any stale file at `path` and
/// returns `false`. I/O errors are swallowed and reported as `false`.
pub(crate) fn write_snapshot_file(path: &Path, entries: &[(&str, &[u8])]) -> bool {
    let Some(encoded) = encode_desktop_bundle(entries) else {
        std::fs::remove_file(path).ok();
        return false;
    };
    atomic_write(path, &encoded).is_ok()
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    // Borrowed: the name is only formatted into the temporary file's name below.
    let name = path.file_name().map_or(std::borrow::Cow::Borrowed("dev-state"), |n| n.to_string_lossy());
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        std::fs::remove_file(&temp).ok();
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&temp, path) {
        std::fs::remove_file(&temp).ok();
        return Err(err);
    }
    Ok(())
}

/// Runs `App::into_parts` (invoking `init` and any `--scene`), then applies a restored
/// `App::dev_state` payload before `AppSpec::setup` or the first `view`.
#[cfg(debug_assertions)]
pub(crate) type RestoredAppParts<S> = (AppSpec<S>, Box<S>, Arc<Shared<S>>, RuntimeConfig<S>, Option<DevState<S>>);

#[cfg(debug_assertions)]
pub(crate) fn init_state_with_dev_state<S: 'static>(
    mut app: App<S>,
    scene: Option<&str>,
    restored: Option<Vec<u8>>,
) -> RestoredAppParts<S> {
    let dev_state = app.dev_state.take();
    let (spec, mut state, shared, runtime) = app.into_parts(scene);
    if let (Some(ds), Some(bytes)) = (&dev_state, restored) {
        ds.restore(&mut state, bytes);
    }
    (spec, state, shared, runtime, dev_state)
}

struct WriteJob {
    entries: Vec<(String, Vec<u8>)>,
    ack: Option<mpsc::Sender<bool>>,
}

/// Background I/O writer and optional loopback save-trigger listener for a desktop dev session.
pub(crate) struct DevStateBridge {
    writer_tx: Option<mpsc::Sender<WriteJob>>,
    writer_thread: Option<JoinHandle<()>>,
    saved_for_restart: bool,
}

impl DevStateBridge {
    /// Starts the background writer thread for `path` and, if `control_addr` is set, connects to
    /// the dev launcher's loopback control listener to wait for `SAVE\n` triggers.
    pub(crate) fn start(
        path: PathBuf,
        control_addr: Option<SocketAddr>,
        wake: Arc<dyn Fn(SaveTrigger) -> bool + Send + Sync>,
    ) -> Self {
        let (writer_tx, writer_rx) = mpsc::channel::<WriteJob>();
        let writer_thread = std::thread::Builder::new()
            .name("rune-dev-state-io".into())
            .spawn(move || {
                const MAX_BATCH: usize = 64;
                let mut acks: Vec<mpsc::Sender<bool>> = Vec::new();
                while let Ok(mut latest) = writer_rx.recv() {
                    acks.clear();
                    if let Some(ack) = latest.ack.take() {
                        acks.push(ack);
                    }
                    for _ in 1..MAX_BATCH {
                        let Ok(mut newer) = writer_rx.try_recv() else {
                            break;
                        };
                        if let Some(ack) = newer.ack.take() {
                            acks.push(ack);
                        }
                        latest.entries = newer.entries;
                    }
                    let refs: Vec<(&str, &[u8])> = latest
                        .entries
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_slice()))
                        .collect();
                    let ok = write_snapshot_file(&path, &refs);
                    for ack in acks.drain(..) {
                        ack.send(ok).ok();
                    }
                }
            })
            .ok();

        if let Some(addr) = control_addr {
            spawn_control_client(addr, wake);
        }

        Self {
            writer_tx: Some(writer_tx),
            writer_thread,
            saved_for_restart: false,
        }
    }

    /// Installs a Unix `SIGTERM` self-pipe listener (only when `SIGTERM` currently uses
    /// `SIG_DFL`) so launchers that signal `SIGTERM` directly without `RUNE_DEV_STATE_CONTROL`
    /// still trigger a graceful state save before exiting.
    #[cfg(unix)]
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub(crate) fn install_unix_sigterm(&self, wake: Arc<dyn Fn(SaveTrigger) -> bool + Send + Sync>) {
        unix_sigterm::install(wake);
    }

    /// Whether a restart save has already been triggered during this run.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub(crate) fn saved_for_restart(&self) -> bool {
        self.saved_for_restart
    }

    /// Queues `entries` to be written atomically on the background I/O thread without blocking or
    /// touching the filesystem on the UI thread.
    pub(crate) fn enqueue_save(
        &mut self,
        entries: Vec<(String, Vec<u8>)>,
        ack: Option<mpsc::Sender<bool>>,
    ) {
        self.saved_for_restart = true;
        if let Some(tx) = &self.writer_tx {
            if tx.send(WriteJob { entries, ack }).is_err() {
                // Writer thread already exited; ack channel drops cleanly.
            }
        } else if let Some(ack) = ack {
            ack.send(false).ok();
        }
    }

    /// Flushes `entries` through the background I/O thread and waits up to `timeout` for the
    /// atomic write to complete. Intended only for shutdown paths (clean exit / `SIGTERM`).
    pub(crate) fn save_sync(&mut self, entries: Vec<(String, Vec<u8>)>, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.enqueue_save(entries, Some(ack_tx));
        ack_rx.recv_timeout(timeout).unwrap_or(false)
    }

    /// Closes the writer queue and joins the background writer thread after any in-flight write.
    pub(crate) fn shutdown(&mut self) {
        self.writer_tx = None;
        if let Some(handle) = self.writer_thread.take() {
            handle.join().ok();
        }
    }
}

impl Drop for DevStateBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_control_client(
    addr: SocketAddr,
    wake: Arc<dyn Fn(SaveTrigger) -> bool + Send + Sync>,
) {
    std::thread::Builder::new()
        .name("rune-dev-state-ctl".into())
        .spawn(move || {
            let Ok(stream) = TcpStream::connect_timeout(&addr, SAVE_TIMEOUT) else {
                return;
            };
            stream.set_nodelay(true).ok();
            let Ok(mut writer) = stream.try_clone() else {
                return;
            };
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if line.trim() != "SAVE" {
                            continue;
                        }
                        let (ack_tx, ack_rx) = mpsc::channel();
                        let ok = wake(SaveTrigger::Save(Some(ack_tx)))
                            && ack_rx.recv_timeout(SAVE_TIMEOUT).unwrap_or(false);
                        let reply = if ok { b"OK\n".as_slice() } else { b"ERR\n".as_slice() };
                        if writer.write_all(reply).is_err() || writer.flush().is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .ok();
}

#[cfg(unix)]
#[allow(unsafe_code)]
mod unix_sigterm {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI32, Ordering};

    use super::SaveTrigger;

    static SIGTERM_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_sigterm(_sig: libc::c_int) {
        let fd = SIGTERM_PIPE_WRITE.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte: u8 = 1;
            // SAFETY: `libc::write` of 1 byte to a non-blocking pipe fd is async-signal-safe.
            unsafe {
                let _ = libc::write(fd, (&byte as *const u8).cast(), 1);
            }
        }
    }

    pub(super) fn install(wake: Arc<dyn Fn(SaveTrigger) -> bool + Send + Sync>) {
        if SIGTERM_PIPE_WRITE.load(Ordering::Acquire) >= 0 {
            return;
        }
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element array for `libc::pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return;
        }
        let (read_fd, write_fd) = (fds[0], fds[1]);
        // SAFETY: `fcntl` on freshly created pipe fds sets non-blocking / cloexec flags.
        unsafe {
            let _ = libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC);
            let _ = libc::fcntl(write_fd, libc::F_SETFD, libc::FD_CLOEXEC);
            let flags = libc::fcntl(write_fd, libc::F_GETFL);
            if flags >= 0 {
                let _ = libc::fcntl(write_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }

        // Only install if the process hasn't installed a custom SIGTERM handler.
        // SAFETY: zeroed `sigaction` structs are valid inputs for `libc::sigaction`.
        let installed = unsafe {
            let mut prev: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut prev) != 0
                || prev.sa_sigaction != libc::SIG_DFL
            {
                false
            } else {
                SIGTERM_PIPE_WRITE.store(write_fd, Ordering::Release);
                let mut next: libc::sigaction = std::mem::zeroed();
                next.sa_sigaction = on_sigterm as *const () as usize;
                // SA_RESETHAND restores SIG_DFL on first delivery so a second SIGTERM kills at once.
                next.sa_flags = libc::SA_RESETHAND;
                libc::sigemptyset(&mut next.sa_mask);
                if libc::sigaction(libc::SIGTERM, &next, std::ptr::null_mut()) == 0 {
                    true
                } else {
                    SIGTERM_PIPE_WRITE.store(-1, Ordering::Release);
                    false
                }
            }
        };

        if !installed {
            // SAFETY: closing our own unused pipe descriptors.
            unsafe {
                let _ = libc::close(read_fd);
                let _ = libc::close(write_fd);
            }
            return;
        }

        std::thread::Builder::new()
            .name("rune-dev-state-sig".into())
            .spawn(move || {
                let mut byte = 0u8;
                loop {
                    // SAFETY: `read_fd` is owned exclusively by this thread until closed below.
                    let n = unsafe { libc::read(read_fd, (&mut byte as *mut u8).cast(), 1) };
                    if n > 0 {
                        let _ = wake(SaveTrigger::SaveAndExit);
                        break;
                    }
                    if n == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                        break;
                    }
                }
                let w = SIGTERM_PIPE_WRITE.swap(-1, Ordering::AcqRel);
                // SAFETY: `read_fd` is no longer needed and `w` (if non-negative) was uniquely
                // taken from `SIGTERM_PIPE_WRITE`.
                unsafe {
            let _ = libc::close(read_fd);
            if w >= 0 {
                let _ = libc::close(w);
            }
        }
            })
            .ok();
    }
}

#[cfg(test)]
#[path = "dev_state_tests.rs"]
mod tests;
