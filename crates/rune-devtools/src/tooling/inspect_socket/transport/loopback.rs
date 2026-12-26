#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(
        all(
            any(target_os = "android", target_os = "ios"),
            any(feature = "tooling", feature = "hot", debug_assertions)
        ),
        test, feature = "test-hooks"
    )),
    allow(dead_code)
)]

//! Strict loopback-only TCP (`127.0.0.1:<port>`, `[::1]:<port>`) and Android/Linux abstract Unix
//! domain socket (`localabstract:<name>`) transport for opt-in mobile `--inspect-socket` hosts.
//!
//! Security invariants:
//! - Activation is strictly opt-in and refused unless `dev_tooling_enabled()` is true (never
//!   listens by default, and never binds in release builds without `rune/tooling` or `rune/hot`).
//! - TCP endpoints accept only strict literal loopback IP addresses (`127.0.0.1` or `[::1]`):
//!   zero DNS resolution, rejecting `0.0.0.0`, `::`, LAN/WAN IPs, and hostnames.
//! - Abstract Unix sockets validate length (`<= 106` bytes) and character set (ASCII
//!   alphanumeric plus `._:-`), matching `adb forward tcp:<host> localabstract:<name>`, and
//!   authenticate peer UIDs via `SO_PEERCRED` (`cred.uid == geteuid()` on Linux; same-UID plus
//!   `AID_ROOT` / `AID_SHELL` on Android for `adb forward`, rejecting all other app UIDs).
//! - Reuses `transport::native::serve_client` for identical newline-delimited JSON-RPC 2.0
//!   framing, `MAX_REQUEST_BYTES` (1 MiB) cap, `MAX_CLIENTS`, per-client/global in-flight
//!   budgets, and immediate disconnect on lines not starting with `{` (such as HTTP requests) or
//!   invalid UTF-8.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use super::super::TOOLING_DISABLED_ERROR;

/// Maximum ASCII byte length of an abstract Unix socket name (`sun_path` is 108 bytes on Linux /
/// Android; 1 byte is reserved for the leading NUL byte and 1 byte margin).
#[doc(hidden)] pub const MAX_ABSTRACT_SOCKET_NAME_BYTES: usize = 106;

/// Validated loopback-only endpoint for a mobile inspect socket listener.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum LoopbackEndpoint {
    /// Strict loopback TCP socket (`127.0.0.1:<port>` or `[::1]:<port>`).
    Tcp(SocketAddr),
    /// Android/Linux abstract-namespace Unix domain socket (`localabstract:<name>`).
    AbstractUnix(String),
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl LoopbackEndpoint {
    /// Wire transport label reported in `hello`.
    #[doc(hidden)] pub const fn transport_label(&self) -> &'static str {
        match self {
            Self::Tcp(_) => "tcp-loopback",
            Self::AbstractUnix(_) => "unix-abstract",
        }
    }

    /// Human-readable endpoint description for debug logs.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
    #[doc(hidden)] pub fn display_label(&self) -> String {
        match self {
            Self::Tcp(addr) => format!("tcp://{addr}"),
            Self::AbstractUnix(name) => format!("localabstract:{name}"),
        }
    }
}

/// Returns `true` strictly for IPv4 `127.0.0.1` or IPv6 `::1`.
///
/// Rejects wildcard addresses (`0.0.0.0`, `::`), LAN/WAN addresses, and non-canonical `127.x.y.z`
/// addresses so mobile listeners never expose an unintended interface.
#[inline]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const fn is_strict_loopback(ip: IpAddr) -> bool {
    matches!(
        ip,
        IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST)
    )
}

/// Parses and validates a mobile inspect endpoint specification.
///
/// Accepted forms:
/// - `127.0.0.1:<port>` or `tcp://127.0.0.1:<port>`
/// - `[::1]:<port>` or `tcp://[::1]:<port>`
/// - `localabstract:<name>` (Android/Linux abstract Unix socket)
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn parse_loopback_endpoint(raw: &str) -> Result<LoopbackEndpoint, String> {
    if raw.is_empty() {
        return Err("inspect socket endpoint must not be empty".to_owned());
    }
    if raw.contains('\0') {
        return Err("inspect socket endpoint must not contain NUL bytes".to_owned());
    }
    if raw.chars().any(char::is_control) {
        return Err("inspect socket endpoint must not contain control characters".to_owned());
    }
    if raw.trim() != raw {
        return Err("inspect socket endpoint must not have leading or trailing whitespace".to_owned());
    }

    if let Some(name) = raw.strip_prefix("localabstract:") {
        if name.is_empty() {
            return Err("localabstract: inspect socket name must not be empty".to_owned());
        }
        if name.len() > MAX_ABSTRACT_SOCKET_NAME_BYTES {
            return Err(format!(
                "localabstract: inspect socket name is {} bytes, exceeding limit of {MAX_ABSTRACT_SOCKET_NAME_BYTES}",
                name.len()
            ));
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        {
            return Err(format!(
                "localabstract: inspect socket name {name:?} may contain only ASCII letters, digits, '.', '_', ':', and '-'"
            ));
        }
        return Ok(LoopbackEndpoint::AbstractUnix(name.to_owned()));
    }

    let addr_str = raw.strip_prefix("tcp://").unwrap_or(raw);
    let addr: SocketAddr = addr_str.parse().map_err(|_| {
        format!(
            "mobile inspect socket requires a literal loopback address (127.0.0.1:<port>, [::1]:<port>, or localabstract:<name>), got {raw:?}"
        )
    })?;
    if !is_strict_loopback(addr.ip()) {
        return Err(format!(
            "mobile inspect socket must bind strictly to loopback (127.0.0.1 or [::1]), refusing {addr}"
        ));
    }
    Ok(LoopbackEndpoint::Tcp(addr))
}

/// Resolves opt-in mobile inspect activation across explicit `App::inspect_socket(...)`, Android
/// `Intent` extra (`dev.rune.INSPECT_SOCKET`), and `RUNE_INSPECT_SOCKET`.
///
/// - When `dev_tooling` is `false`, never returns `Ok(Some(_))` (returns `Err` if any opt-in
///   source was supplied, `Ok(None)` otherwise).
/// - When `dev_tooling` is `true` and no opt-in source is set, returns `Ok(None)` (never listens
///   by default).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn resolve_mobile_inspect_endpoint(
    dev_tooling: bool,
    explicit: Option<&str>,
    intent_extra: Option<&str>,
    env_var: Option<&str>,
) -> Result<Option<LoopbackEndpoint>, String> {
    let intent_extra = intent_extra.filter(|s| !s.is_empty());
    let env_var = env_var.filter(|s| !s.is_empty());
    let candidate = explicit.or(intent_extra).or(env_var);

    let Some(raw) = candidate else {
        return Ok(None);
    };
    if !dev_tooling {
        return Err(TOOLING_DISABLED_ERROR.to_owned());
    }
    parse_loopback_endpoint(raw).map(Some)
}

#[cfg(any(unix, windows))]
#[doc(hidden)] pub mod native {
    use std::io::ErrorKind;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use rune_json::Value;

    use super::{LoopbackEndpoint, is_strict_loopback};
    use crate::tooling::inspect_socket::MAX_CLIENTS;
    use crate::tooling::inspect_socket::protocol::{ERR_OVERLOADED, error_response};
    use crate::tooling::inspect_socket::transport::native::{
        IncomingRequest, LoopDoneGuard, LoopDoneSignal, SHUTDOWN_JOIN_TIMEOUT,
        serve_client as serve_stream, write_json_line,
    };

    const CLIENT_READ_TIMEOUT: Duration = Duration::from_millis(500);
    const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

    #[doc(hidden)] pub struct LoopbackGuard {
        bound_tcp: Option<SocketAddr>,
        transport_label: &'static str,
        stopped: Arc<AtomicBool>,
        #[cfg(unix)]
        wake_tx: Option<std::os::unix::net::UnixStream>,
        done: LoopDoneSignal,
        listener_thread: Option<JoinHandle<()>>,
    }

    impl LoopbackGuard {
        #[inline]
        #[doc(hidden)] pub const fn bound_tcp_addr(&self) -> Option<SocketAddr> {
            self.bound_tcp
        }

        #[inline]
        #[doc(hidden)] pub const fn transport_label(&self) -> &'static str {
            self.transport_label
        }

        #[doc(hidden)] pub fn shutdown(&mut self) {
            self.stopped.store(true, Ordering::Release);
            #[cfg(unix)]
            if let Some(mut tx) = self.wake_tx.take() {
                use std::io::Write;
                tx.write_all(&[1]).ok();
                drop(tx);
            }
            #[cfg(windows)]
            if let Some(addr) = self.bound_tcp {
                TcpStream::connect_timeout(&addr, Duration::from_millis(200)).ok();
            }
            if let Some(handle) = self.listener_thread.take() {
                self.done.join_bounded(handle, SHUTDOWN_JOIN_TIMEOUT);
            }
        }
    }

    impl Drop for LoopbackGuard {
        fn drop(&mut self) {
            self.shutdown();
        }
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

    #[doc(hidden)] pub fn start_loopback(
        endpoint: &LoopbackEndpoint,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        idle_disconnect: Arc<AtomicBool>,
        global_inflight: Arc<AtomicUsize>,
    ) -> Result<LoopbackGuard, String> {
        let transport_label = endpoint.transport_label();
        match endpoint {
            LoopbackEndpoint::Tcp(addr) => start_tcp(
                *addr,
                transport_label,
                req_tx,
                wake,
                idle_disconnect,
                global_inflight,
            ),
            LoopbackEndpoint::AbstractUnix(name) => start_abstract_unix(
                name,
                transport_label,
                req_tx,
                wake,
                idle_disconnect,
                global_inflight,
            ),
        }
    }

    fn start_tcp(
        addr: SocketAddr,
        transport_label: &'static str,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        idle_disconnect: Arc<AtomicBool>,
        global_inflight: Arc<AtomicUsize>,
    ) -> Result<LoopbackGuard, String> {
        if !is_strict_loopback(addr.ip()) {
            return Err(format!(
                "mobile inspect socket must bind strictly to loopback (127.0.0.1 or [::1]), refusing {addr}"
            ));
        }
        let listener = TcpListener::bind(addr)
            .map_err(|err| format!("failed to bind loopback inspect socket {addr}: {err}"))?;
        let bound = listener
            .local_addr()
            .map_err(|err| format!("failed to query bound loopback inspect address: {err}"))?;
        if !is_strict_loopback(bound.ip()) {
            return Err(format!(
                "bound inspect socket address {bound} is not strict loopback; aborting"
            ));
        }

        let stopped = Arc::new(AtomicBool::new(false));
        let active_clients = Arc::new(AtomicUsize::new(0));
        let (done, done_guard) = LoopDoneSignal::new();
        let stopped_bg = Arc::clone(&stopped);

        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;

            listener
                .set_nonblocking(true)
                .map_err(|err| format!("failed to set nonblocking loopback inspect socket: {err}"))?;
            let (wake_rx, wake_tx) = UnixStream::pair()
                .map_err(|err| format!("failed to create loopback inspect wake pipe: {err}"))?;
            let listener_thread = std::thread::Builder::new()
                .name("rune-inspect-tcp-accept".into())
                .spawn(move || {
                    accept_tcp_loop_unix(
                        listener,
                        wake_rx,
                        stopped_bg,
                        done_guard,
                        active_clients,
                        idle_disconnect,
                        req_tx,
                        wake,
                        global_inflight,
                    );
                })
                .map_err(|err| format!("failed to spawn loopback inspect accept thread: {err}"))?;

            Ok(LoopbackGuard {
                bound_tcp: Some(bound),
                transport_label,
                stopped,
                wake_tx: Some(wake_tx),
                done,
                listener_thread: Some(listener_thread),
            })
        }

        #[cfg(windows)]
        {
            let listener_thread = std::thread::Builder::new()
                .name("rune-inspect-tcp-accept".into())
                .spawn(move || {
                    accept_tcp_loop_windows(
                        listener,
                        stopped_bg,
                        done_guard,
                        active_clients,
                        idle_disconnect,
                        req_tx,
                        wake,
                        global_inflight,
                    );
                })
                .map_err(|err| format!("failed to spawn loopback inspect accept thread: {err}"))?;

            Ok(LoopbackGuard {
                bound_tcp: Some(bound),
                transport_label,
                stopped,
                done,
                listener_thread: Some(listener_thread),
            })
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn start_abstract_unix(
        name: &str,
        transport_label: &'static str,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        idle_disconnect: Arc<AtomicBool>,
        global_inflight: Arc<AtomicUsize>,
    ) -> Result<LoopbackGuard, String> {
        #[cfg(target_os = "android")]
        use std::os::android::net::SocketAddrExt;
        #[cfg(target_os = "linux")]
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixListener, UnixStream};

        let sock_addr = UnixSocketAddr::from_abstract_name(name.as_bytes()).map_err(|err| {
            format!("invalid abstract Unix inspect socket name {name:?}: {err}")
        })?;
        let listener = UnixListener::bind_addr(&sock_addr).map_err(|err| {
            format!("failed to bind abstract Unix inspect socket localabstract:{name}: {err}")
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|err| format!("failed to set nonblocking abstract inspect socket: {err}"))?;
        let (wake_rx, wake_tx) = UnixStream::pair()
            .map_err(|err| format!("failed to create abstract inspect wake pipe: {err}"))?;

        let stopped = Arc::new(AtomicBool::new(false));
        let active_clients = Arc::new(AtomicUsize::new(0));
        let (done, done_guard) = LoopDoneSignal::new();
        let stopped_bg = Arc::clone(&stopped);

        let listener_thread = std::thread::Builder::new()
            .name("rune-inspect-abs-accept".into())
            .spawn(move || {
                crate::tooling::inspect_socket::transport::unix::accept_loop(
                    listener,
                    wake_rx,
                    stopped_bg,
                    done_guard,
                    active_clients,
                    idle_disconnect,
                    req_tx,
                    wake,
                    global_inflight,
                    crate::tooling::inspect_socket::transport::unix::PeerUidAuth::for_abstract_unix(),
                );
            })
            .map_err(|err| format!("failed to spawn abstract inspect accept thread: {err}"))?;

        Ok(LoopbackGuard {
            bound_tcp: None,
            transport_label,
            stopped,
            wake_tx: Some(wake_tx),
            done,
            listener_thread: Some(listener_thread),
        })
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn start_abstract_unix(
        _name: &str,
        _transport_label: &'static str,
        _req_tx: mpsc::SyncSender<IncomingRequest>,
        _wake: crate::runtime::Waker,
        _idle_disconnect: Arc<AtomicBool>,
        _global_inflight: Arc<AtomicUsize>,
    ) -> Result<LoopbackGuard, String> {
        Err(
            "localabstract:<name> inspect sockets are only supported on Android and Linux (use 127.0.0.1:<port> on iOS/macOS/Windows)"
                .to_owned(),
        )
    }

    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn accept_tcp_loop_unix(
        listener: TcpListener,
        wake_rx: std::os::unix::net::UnixStream,
        stopped: Arc<AtomicBool>,
        _done_guard: LoopDoneGuard,
        active_clients: Arc<AtomicUsize>,
        idle_disconnect: Arc<AtomicBool>,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        global_inflight: Arc<AtomicUsize>,
    ) {
        use std::os::unix::io::AsRawFd;

        let listener_fd = listener.as_raw_fd();
        let wake_fd = wake_rx.as_raw_fd();

        while !stopped.load(Ordering::Acquire) {
            let (listener_ready, wake_ready) =
                crate::tooling::inspect_socket::transport::unix::poll_listener_or_wake(
                    listener_fd,
                    wake_fd,
                );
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
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(5));
                        break;
                    }
                };
                dispatch_tcp_client(
                    stream,
                    &stopped,
                    &active_clients,
                    &idle_disconnect,
                    &req_tx,
                    &wake,
                    &global_inflight,
                );
            }
        }
    }

    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    fn accept_tcp_loop_windows(
        listener: TcpListener,
        stopped: Arc<AtomicBool>,
        _done_guard: LoopDoneGuard,
        active_clients: Arc<AtomicUsize>,
        idle_disconnect: Arc<AtomicBool>,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        global_inflight: Arc<AtomicUsize>,
    ) {
        while !stopped.load(Ordering::Acquire) {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    if stopped.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
            };
            if stopped.load(Ordering::Acquire) {
                return;
            }
            dispatch_tcp_client(
                stream,
                &stopped,
                &active_clients,
                &idle_disconnect,
                &req_tx,
                &wake,
                &global_inflight,
            );
        }
    }

    fn dispatch_tcp_client(
        mut stream: TcpStream,
        stopped: &Arc<AtomicBool>,
        active_clients: &Arc<AtomicUsize>,
        idle_disconnect: &Arc<AtomicBool>,
        req_tx: &mpsc::SyncSender<IncomingRequest>,
        wake: &crate::runtime::Waker,
        global_inflight: &Arc<AtomicUsize>,
    ) {
        stream.set_nonblocking(false).ok();
        stream.set_nodelay(true).ok();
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
            return;
        }
        let slot = ClientSlot {
            active: Arc::clone(active_clients),
            idle_disconnect: Arc::clone(idle_disconnect),
        };
        let tx = req_tx.clone();
        let wake = Arc::clone(wake);
        let stopped = Arc::clone(stopped);
        let inflight = Arc::clone(global_inflight);
        std::thread::Builder::new()
            .name("rune-inspect-client".into())
            .spawn(move || {
                let _slot = slot;
                serve_tcp_client(stream, stopped, tx, wake, inflight);
            })
            .ok();
    }

    fn serve_tcp_client(
        mut stream: TcpStream,
        stopped: Arc<AtomicBool>,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        global_inflight: Arc<AtomicUsize>,
    ) {
        use std::io::Read as _;

        let Ok(mut writer) = stream.try_clone() else { return };
        stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT)).ok();
        writer.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT)).ok();
        serve_stream(&mut stream, &mut writer, stopped, req_tx, wake, global_inflight);

        // Half-close writes so the peer observes a clean FIN after any terminal reply (e.g.
        // -32600 on an oversized line), then drain a strictly bounded tail of unread bytes so
        // closing the socket does not emit TCP RST on macOS/BSD and discard the reply in flight.
        if writer.shutdown(std::net::Shutdown::Write).is_ok() {
            const MAX_DRAIN_BYTES: usize = 256 * 1024;
            const MAX_DRAIN_TIME: Duration = Duration::from_millis(50);
            let deadline = crate::time::now() + MAX_DRAIN_TIME;
            let mut sink = [0u8; 4096];
            let mut remaining_bytes = MAX_DRAIN_BYTES;
            while remaining_bytes > 0 {
                let remaining_dur = deadline.saturating_duration_since(crate::time::now());
                if remaining_dur.is_zero() {
                    break;
                }
                if stream.set_read_timeout(Some(remaining_dur)).is_err() {
                    break;
                }
                let to_read = remaining_bytes.min(sink.len());
                match stream.read(&mut sink[..to_read]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => remaining_bytes = remaining_bytes.saturating_sub(n),
                }
            }
        }
    }
}

#[cfg(any(unix, windows))]
#[doc(hidden)] pub use native::{LoopbackGuard, start_loopback};
