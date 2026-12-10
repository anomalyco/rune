//! Unix domain socket accept loop and wakeup pipe for `--inspect-socket`.

use std::io::{ErrorKind, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use super::native::{IncomingRequest, serve_client as serve_stream, write_json_line};
use crate::tooling::inspect_socket::MAX_CLIENTS;
use crate::tooling::inspect_socket::protocol::{ERR_OVERLOADED, error_response};
use crate::tooling::inspect_socket::unix::{
    bind_unix_listener, connect_unix_stream, validate_unix_socket_path,
};

const OWNER_ONLY_MODE: u32 = 0o600;
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
const CLIENT_READ_TIMEOUT: Duration = Duration::from_millis(500);
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct UnixGuard {
    path: PathBuf,
    dev: u64,
    ino: u64,
    stopped: Arc<AtomicBool>,
    wake_tx: Option<UnixStream>,
    done: Arc<(Mutex<bool>, Condvar)>,
    listener_thread: Option<JoinHandle<()>>,
}

impl UnixGuard {
    pub(super) fn shutdown(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(mut tx) = self.wake_tx.take() {
            tx.write_all(&[1]).ok();
            drop(tx);
        }
        if let Some(handle) = self.listener_thread.take() {
            let (lock, cvar) = &*self.done;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = cvar
                .wait_timeout_while(guard, SHUTDOWN_JOIN_TIMEOUT, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
            let finished = *guard;
            drop(guard);
            if finished {
                handle.join().ok();
            }
        }
        remove_owned_socket(&self.path, self.dev, self.ino);
    }
}

impl Drop for UnixGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct LoopDoneGuard {
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for LoopDoneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.done;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        cvar.notify_all();
    }
}

fn remove_owned_socket(path: &Path, dev: u64, ino: u64) {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_socket()
        && meta.dev() == dev
        && meta.ino() == ino
    {
        std::fs::remove_file(path).ok();
    }
}

#[allow(unsafe_code)]
fn poll_listener_or_wake(listener_fd: RawFd, wake_fd: RawFd) -> (bool, bool) {
    let mut pfds = [
        libc::pollfd {
            fd: listener_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake_fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        // SAFETY: `pfds` holds 2 initialized `pollfd` structs referencing live fds owned by
        // `accept_loop` for the entire duration of `poll`.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            return (false, true);
        }
        return (pfds[0].revents != 0, pfds[1].revents != 0);
    }
}

pub(super) fn start(
    path: &Path,
    req_tx: mpsc::SyncSender<IncomingRequest>,
    wake: crate::runtime::Waker,
    idle_disconnect: Arc<AtomicBool>,
    global_inflight: Arc<AtomicUsize>,
) -> Result<UnixGuard, String> {
    validate_unix_socket_path(path)?;
    let abs_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(format!(
                    "--inspect-socket refuses to overwrite existing non-socket path {}",
                    path.display()
                ));
            }
            match connect_unix_stream(path) {
                Ok(_) => {
                    return Err(format!(
                        "--inspect-socket path {} is already in use by a live listener",
                        path.display()
                    ));
                }
                Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path).map_err(|rm| {
                        format!(
                            "failed to remove stale inspect socket {}: {rm}",
                            path.display()
                        )
                    })?;
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(format!(
                        "failed to probe existing inspect socket {}: {err}",
                        path.display()
                    ));
                }
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "failed to inspect socket path {}: {err}",
                path.display()
            ));
        }
    }

    let listener = bind_unix_listener(path).map_err(|err| {
        format!("failed to bind inspect socket {}: {err}", path.display())
    })?;

    if let Err(err) =
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(OWNER_ONLY_MODE))
    {
        std::fs::remove_file(path).ok();
        return Err(format!(
            "failed to set 0600 permissions on inspect socket {}: {err}",
            path.display()
        ));
    }

    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => meta,
        Ok(_) => {
            return Err(format!(
                "inspect socket path {} was replaced by a non-socket during bind",
                path.display()
            ));
        }
        Err(err) => {
            return Err(format!(
                "failed to verify inspect socket {}: {err}",
                path.display()
            ));
        }
    };
    let dev = meta.dev();
    let ino = meta.ino();

    if let Err(err) = listener.set_nonblocking(true) {
        remove_owned_socket(&abs_path, dev, ino);
        return Err(format!("failed to set nonblocking inspect socket: {err}"));
    }
    let (wake_rx, wake_tx) = UnixStream::pair().map_err(|err| {
        remove_owned_socket(&abs_path, dev, ino);
        format!("failed to create inspect socket wake pipe: {err}")
    })?;

    let stopped = Arc::new(AtomicBool::new(false));
    let active_clients = Arc::new(AtomicUsize::new(0));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let stopped_bg = Arc::clone(&stopped);
    let done_bg = Arc::clone(&done);
    let cleanup_path = abs_path.clone();
    let listener_thread = std::thread::Builder::new()
        .name("rune-inspect-accept".into())
        .spawn(move || {
            accept_loop(
                listener,
                wake_rx,
                stopped_bg,
                done_bg,
                active_clients,
                idle_disconnect,
                req_tx,
                wake,
                global_inflight,
            );
        })
        .map_err(|err| {
            remove_owned_socket(&cleanup_path, dev, ino);
            format!("failed to spawn inspect accept thread: {err}")
        })?;

    Ok(UnixGuard {
        path: abs_path,
        dev,
        ino,
        stopped,
        wake_tx: Some(wake_tx),
        done,
        listener_thread: Some(listener_thread),
    })
}

struct ClientSlot {
    active: Arc<AtomicUsize>,
    idle_disconnect: Arc<AtomicBool>,
}

impl Drop for ClientSlot {
    fn drop(&mut self) {
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.idle_disconnect.store(true, Ordering::Release);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn accept_loop(
    listener: UnixListener,
    wake_rx: UnixStream,
    stopped: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    active_clients: Arc<AtomicUsize>,
    idle_disconnect: Arc<AtomicBool>,
    req_tx: mpsc::SyncSender<IncomingRequest>,
    wake: crate::runtime::Waker,
    global_inflight: Arc<AtomicUsize>,
) {
    let _done_guard = LoopDoneGuard { done };
    let listener_fd = listener.as_raw_fd();
    let wake_fd = wake_rx.as_raw_fd();

    while !stopped.load(Ordering::Acquire) {
        let (listener_ready, wake_ready) = poll_listener_or_wake(listener_fd, wake_fd);
        if stopped.load(Ordering::Acquire) || wake_ready {
            return;
        }
        if !listener_ready {
            continue;
        }
        loop {
            if stopped.load(Ordering::Acquire) {
                return;
            }
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(5));
                    break;
                }
            };
            stream.set_nonblocking(false).ok();
            let prev = active_clients.fetch_add(1, Ordering::AcqRel);
            if prev >= MAX_CLIENTS {
                active_clients.fetch_sub(1, Ordering::AcqRel);
                stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT)).ok();
                let err = error_response(
                    Value::Null,
                    ERR_OVERLOADED,
                    format!("too many concurrent inspect clients (limit {MAX_CLIENTS})"),
                    None,
                );
                write_json_line(&mut stream, &err).ok();
                continue;
            }
            let slot = ClientSlot {
                active: Arc::clone(&active_clients),
                idle_disconnect: Arc::clone(&idle_disconnect),
            };
            let tx = req_tx.clone();
            let wake = Arc::clone(&wake);
            let stopped = Arc::clone(&stopped);
            let inflight = Arc::clone(&global_inflight);
            std::thread::Builder::new()
                .name("rune-inspect-client".into())
                .spawn(move || {
                    let _slot = slot;
                    serve_client(stream, stopped, tx, wake, inflight);
                })
                .ok();
        }
    }
}

fn serve_client(
    stream: UnixStream,
    stopped: Arc<AtomicBool>,
    req_tx: mpsc::SyncSender<IncomingRequest>,
    wake: crate::runtime::Waker,
    global_inflight: Arc<AtomicUsize>,
) {
    let Ok(writer) = stream.try_clone() else { return };
    stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT)).ok();
    writer.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT)).ok();
    serve_stream(stream, writer, stopped, req_tx, wake, global_inflight);
}