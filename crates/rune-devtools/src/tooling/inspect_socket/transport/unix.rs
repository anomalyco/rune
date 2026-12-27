//! Unix domain socket accept loop, peer-UID verification, and wakeup pipe for `--inspect-socket`.

use std::io::{ErrorKind, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use rune_json::Value;

use super::native::{
    IncomingRequest, LoopDoneGuard, LoopDoneSignal, SHUTDOWN_JOIN_TIMEOUT,
    serve_client as serve_stream, write_json_line,
};
use crate::tooling::inspect_socket::MAX_CLIENTS;
use crate::tooling::inspect_socket::protocol::{ERR_OVERLOADED, error_response};
use crate::tooling::inspect_socket::unix::{
    bind_unix_listener, connect_unix_stream, validate_unix_socket_path,
};

const OWNER_ONLY_MODE: u32 = 0o600;
const CLIENT_READ_TIMEOUT: Duration = Duration::from_millis(500);
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Android `AID_ROOT` (0), used by `adbd` under `adb root`.
#[doc(hidden)] pub const ANDROID_AID_ROOT: u32 = 0;
/// Android `AID_SHELL` (2000), used by `adbd` for `adb forward tcp:<port> localabstract:<name>`.
#[doc(hidden)] pub const ANDROID_AID_SHELL: u32 = 2000;

/// Peer-UID authorization policy applied to accepted Unix domain socket connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PeerUidPolicy {
    /// Accept only peers whose effective UID equals the server process's effective UID.
    SameUidOnly,
    /// Accept the server process's effective UID plus Android's `AID_ROOT` (0) and `AID_SHELL`
    /// (2000) so `adb forward tcp:<port> localabstract:<name>` works on debuggable Android builds
    /// while rejecting all other local app and service UIDs (matching Chromium's Android DevTools
    /// `localabstract:` authorization).
    #[cfg_attr(
        not(any(target_os = "android", test, feature = "test-hooks")),
        allow(dead_code)
    )]
    AndroidAdbForward,
}

impl PeerUidPolicy {
    /// Returns `true` when `peer_uid` is authorized against the server's `self_uid`.
    #[inline]
    #[doc(hidden)] pub const fn allows(self, peer_uid: u32, self_uid: u32) -> bool {
        match self {
            Self::SameUidOnly => peer_uid == self_uid,
            Self::AndroidAdbForward => {
                peer_uid == self_uid
                    || peer_uid == ANDROID_AID_ROOT
                    || peer_uid == ANDROID_AID_SHELL
            }
        }
    }

    /// Default policy for `localabstract:<name>` sockets (strict same-UID on Linux; same-UID plus
    /// `AID_ROOT` / `AID_SHELL` on Android for `adb forward`).
    #[inline]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test, feature = "test-hooks")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub const fn for_abstract_unix() -> Self {
        #[cfg(target_os = "android")]
        {
            Self::AndroidAdbForward
        }
        #[cfg(not(target_os = "android"))]
        {
            Self::SameUidOnly
        }
    }
}

/// Configured peer-UID verifier passed into [`accept_loop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PeerUidAuth {
    policy: PeerUidPolicy,
    expected_uid: u32,
}

impl PeerUidAuth {
    /// Enforces `peer_uid == geteuid()` on accepted Unix domain sockets.
    #[inline]
    #[doc(hidden)] pub fn same_uid() -> Self {
        Self {
            policy: PeerUidPolicy::SameUidOnly,
            expected_uid: current_euid(),
        }
    }

    /// Enforces the platform `localabstract:` peer-UID policy against `geteuid()`.
    #[inline]
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test, feature = "test-hooks")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn for_abstract_unix() -> Self {
        Self {
            policy: PeerUidPolicy::for_abstract_unix(),
            expected_uid: current_euid(),
        }
    }

    /// Constructs a verifier against an explicit `expected_uid` (for deterministic tests).
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn with_expected_uid(policy: PeerUidPolicy, expected_uid: u32) -> Self {
        Self { policy, expected_uid }
    }

    /// Returns `true` when `stream`'s kernel-reported peer UID satisfies this policy.
    /// Fails closed if peer credentials cannot be queried.
    #[inline]
    fn allows_stream(self, stream: &UnixStream) -> bool {
        peer_uid(stream).is_some_and(|uid| self.policy.allows(uid, self.expected_uid))
    }
}

/// Returns the current process's effective UID (`geteuid(2)`).
#[allow(unsafe_code)]
#[doc(hidden)] pub fn current_euid() -> u32 {
    // SAFETY: `geteuid(2)` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Linux/Android `struct ucred` layout (`<linux/socket.h>`) used with `SO_PEERCRED`.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[repr(C)]
struct PeerCred {
    pid: libc::pid_t,
    uid: libc::uid_t,
    gid: libc::gid_t,
}

#[cfg(target_os = "linux")]
const _: () = assert!(std::mem::size_of::<PeerCred>() == std::mem::size_of::<libc::ucred>());

/// Queries the kernel-verified peer UID of a connected Unix domain stream socket.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred = PeerCred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<PeerCred>() as libc::socklen_t;
    // SAFETY: `stream` is an open Unix domain socket and `cred` holds `len` writable bytes.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut cred).cast(),
            &mut len,
        )
    };
    if rc == 0 && (len as usize) >= std::mem::size_of::<PeerCred>() {
        Some(cred.uid)
    } else {
        None
    }
}

/// Queries the kernel-verified peer effective UID of a connected Unix domain stream socket.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
))]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `stream` is an open Unix domain socket and `euid`/`egid` are writable out-params.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
    if rc == 0 {
        Some(euid)
    } else {
        None
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
)))]
#[doc(hidden)] pub fn peer_uid(_stream: &UnixStream) -> Option<u32> {
    None
}

/// `failed to {what} {path}: {err}`, outlined off the socket setup path.
#[cold]
#[inline(never)]
fn socket_io_err(what: &str, path: &Path, err: &dyn std::fmt::Display) -> String {
    format!("failed to {what} {}: {err}", path.display())
}

#[doc(hidden)] pub struct UnixGuard {
    path: PathBuf,
    dev: u64,
    ino: u64,
    stopped: Arc<AtomicBool>,
    wake_tx: Option<UnixStream>,
    done: LoopDoneSignal,
    listener_thread: Option<JoinHandle<()>>,
}

impl UnixGuard {
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(mut tx) = self.wake_tx.take() {
            tx.write_all(&[1]).ok();
            drop(tx);
        }
        if let Some(handle) = self.listener_thread.take() {
            self.done.join_bounded(handle, SHUTDOWN_JOIN_TIMEOUT);
        }
        remove_owned_socket(&self.path, self.dev, self.ino);
    }
}

impl Drop for UnixGuard {
    fn drop(&mut self) {
        self.shutdown();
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
#[doc(hidden)] pub fn poll_listener_or_wake(listener_fd: RawFd, wake_fd: RawFd) -> (bool, bool) {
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

#[doc(hidden)] pub fn start(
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
                    std::fs::remove_file(path)
                        .map_err(|rm| socket_io_err("remove stale inspect socket", path, &rm))?;
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(socket_io_err("probe existing inspect socket", path, &err));
                }
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(socket_io_err("inspect socket path", path, &err));
        }
    }

    let listener = bind_unix_listener(path)
        .map_err(|err| socket_io_err("bind inspect socket", path, &err))?;

    if let Err(err) =
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(OWNER_ONLY_MODE))
    {
        std::fs::remove_file(path).ok();
        return Err(socket_io_err("set 0600 permissions on inspect socket", path, &err));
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
            return Err(socket_io_err("verify inspect socket", path, &err));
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
    let (done, done_guard) = LoopDoneSignal::new();
    let stopped_bg = Arc::clone(&stopped);
    let cleanup_path = abs_path.clone();
    let listener_thread = std::thread::Builder::new()
        .name("rune-inspect-accept".into())
        .spawn(move || {
            accept_loop(
                listener,
                wake_rx,
                stopped_bg,
                done_guard,
                active_clients,
                idle_disconnect,
                req_tx,
                wake,
                global_inflight,
                PeerUidAuth::same_uid(),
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

#[doc(hidden)] pub struct ClientSlot {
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
#[doc(hidden)] pub fn accept_loop(
    listener: UnixListener,
    wake_rx: UnixStream,
    stopped: Arc<AtomicBool>,
    _done_guard: LoopDoneGuard,
    active_clients: Arc<AtomicUsize>,
    idle_disconnect: Arc<AtomicBool>,
    req_tx: mpsc::SyncSender<IncomingRequest>,
    wake: crate::runtime::Waker,
    global_inflight: Arc<AtomicUsize>,
    peer_auth: PeerUidAuth,
) {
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
            if !peer_auth.allows_stream(&stream) {
                drop(stream);
                continue;
            }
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
