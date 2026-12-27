//! Bounded newline-delimited JSON-RPC 2.0 socket transport and per-client work budgeting.
//!
//! On Unix, creates an owner-only (`0o600`) [`std::os::unix::net::UnixListener`], refuses to
//! overwrite non-socket files or symlinks, replaces stale sockets only when `connect` returns
//! `ConnectionRefused`, wakes the accept loop via an internal pipe independent of the socket path,
//! and removes only the socket inode it created on drop/shutdown.
//! On Windows, creates a same-user named pipe (`\\.\pipe\<name>`) with an explicit protected
//! single-ACE owner-only DACL and `PIPE_REJECT_REMOTE_CLIENTS`.
//! On other targets, [`InspectServer::bind`] returns a clear unsupported error.

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use std::io::{self, BufRead};

/// Outcome of reading a single newline-delimited frame bounded by `max_bytes`.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(any(unix, windows, test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum LineRead {
    /// Clean EOF with no trailing bytes.
    Eof,
    /// Complete line (excluding trailing `\n` / `\r\n`), `<= max_bytes`.
    Line(String),
    /// Line exceeded `max_bytes` bytes (caller should send `-32600` and close the connection).
    TooLarge,
    /// Line contained invalid UTF-8 bytes.
    InvalidUtf8,
}

/// Reads up to `max_bytes` from `reader` until `\n` or EOF without allocating unbounded memory.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<LineRead> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(LineRead::Eof);
            }
            break;
        }
        if let Some(nl) = available.iter().position(|&b| b == b'\n') {
            let line_part = &available[..nl];
            let trimmed_len = if line_part.ends_with(b"\r") {
                line_part.len() - 1
            } else {
                line_part.len()
            };
            if buf.len().saturating_add(trimmed_len) > max_bytes {
                reader.consume(nl + 1);
                return Ok(LineRead::TooLarge);
            }
            buf.extend_from_slice(&line_part[..trimmed_len]);
            reader.consume(nl + 1);
            if buf.ends_with(b"\r") {
                buf.pop();
            }
            break;
        }
        // Account for a trailing `\r` split right before `\n` across buffers.
        if buf.len().saturating_add(available.len()) > max_bytes.saturating_add(1) {
            let n = available.len();
            reader.consume(n);
            return Ok(LineRead::TooLarge);
        }
        buf.extend_from_slice(available);
        let n = available.len();
        reader.consume(n);
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    if buf.len() > max_bytes {
        return Ok(LineRead::TooLarge);
    }
    match String::from_utf8(buf) {
        Ok(s) => Ok(LineRead::Line(s)),
        Err(_) => Ok(LineRead::InvalidUtf8),
    }
}

#[doc(hidden)] pub mod loopback;
#[cfg(unix)]
#[doc(hidden)] pub mod unix;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod native {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use rune_json::Value;

    use super::super::check_launch_support;
    use super::super::protocol::{ERR_SHUTDOWN, ParsedRequest, error_response, ok_response};
    use super::super::writer::{SnapWriter, SnapWriterHandle};
    #[cfg(any(unix, windows))]
    use super::super::writer::spawn_snap_writer;

    /// Atomically increments `counter` when strictly below `limit`, returning `true` on success.
    #[cfg_attr(any(target_os = "android", not(any(unix, windows, feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn try_increment_bounded(counter: &AtomicUsize, limit: usize) -> bool {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= limit {
                return false;
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(next) => cur = next,
            }
        }
    }

    /// RAII permit bounding both per-client and global in-flight work (including notifications
    /// and deferred waits/snaps/recordings) until the associated [`ReplyHandle`] resolves or drops.
    #[cfg(any(unix, windows))]
    #[doc(hidden)] pub struct WorkPermit {
        client: std::sync::Arc<AtomicUsize>,
        global: std::sync::Arc<AtomicUsize>,
    }

    #[cfg(any(unix, windows))]
    impl Drop for WorkPermit {
        fn drop(&mut self) {
            self.client.fetch_sub(1, Ordering::AcqRel);
            self.global.fetch_sub(1, Ordering::AcqRel);
        }
    }

    #[cfg(any(unix, windows))]
    struct ClientBudget {
        client: std::sync::Arc<AtomicUsize>,
        global: std::sync::Arc<AtomicUsize>,
    }

    #[cfg(any(unix, windows))]
    impl ClientBudget {
        fn new(global: std::sync::Arc<AtomicUsize>) -> Self {
            Self {
                client: std::sync::Arc::new(AtomicUsize::new(0)),
                global,
            }
        }

        fn try_acquire(&self) -> Option<WorkPermit> {
            use super::super::{MAX_INFLIGHT_GLOBAL, MAX_INFLIGHT_PER_CLIENT};
            if !try_increment_bounded(&self.client, MAX_INFLIGHT_PER_CLIENT) {
                return None;
            }
            if !try_increment_bounded(&self.global, MAX_INFLIGHT_GLOBAL) {
                self.client.fetch_sub(1, Ordering::AcqRel);
                return None;
            }
            Some(WorkPermit {
                client: std::sync::Arc::clone(&self.client),
                global: std::sync::Arc::clone(&self.global),
            })
        }
    }

    /// One-shot reply channel for a single JSON-RPC call (`None` for notifications).
    #[doc(hidden)] pub struct ReplyHandle {
        id: Option<Value>,
        tx: Option<mpsc::SyncSender<Value>>,
        #[cfg(any(unix, windows))]
        permit: Option<WorkPermit>,
    }

    impl ReplyHandle {
        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn new(id: Option<Value>, tx: mpsc::SyncSender<Value>) -> Self {
            let tx = id.is_some().then_some(tx);
            Self {
                id,
                tx,
                #[cfg(any(unix, windows))]
                permit: None,
            }
        }

        #[cfg(any(unix, windows))]
        fn new_with_permit(
            id: Option<Value>,
            tx: mpsc::SyncSender<Value>,
            permit: WorkPermit,
        ) -> Self {
            let tx = id.is_some().then_some(tx);
            Self {
                id,
                tx,
                permit: Some(permit),
            }
        }

        /// Whether this handle belongs to a call with an `"id"` (false for notifications).
        #[cfg_attr(any(target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
        #[doc(hidden)] pub fn expects_reply(&self) -> bool {
            self.id.is_some()
        }

        /// Suppresses the automatic cancellation error on drop when the caller already answered
        /// the socket directly.
        #[cfg(any(unix, windows))]
        #[doc(hidden)] pub fn disarm(&mut self) {
            self.id = None;
            self.tx = None;
            drop(self.permit.take());
        }

        /// Sends a JSON-RPC success result carrying `result`.
        #[doc(hidden)] pub fn send_ok(mut self, result: Value) {
            #[cfg(any(unix, windows))]
            drop(self.permit.take());
            if let (Some(id), Some(tx)) = (self.id.take(), self.tx.take()) {
                tx.send(ok_response(id, result)).ok();
            }
        }

        /// Sends a JSON-RPC error response.
        #[doc(hidden)] pub fn send_err(mut self, code: i64, message: impl Into<String>, data: Option<Value>) {
            #[cfg(any(unix, windows))]
            drop(self.permit.take());
            if let (Some(id), Some(tx)) = (self.id.take(), self.tx.take()) {
                tx.send(error_response(id, code, message, data)).ok();
            }
        }
    }

    impl Drop for ReplyHandle {
        fn drop(&mut self) {
            #[cfg(any(unix, windows))]
            drop(self.permit.take());
            if let (Some(id), Some(tx)) = (self.id.take(), self.tx.take()) {
                tx.send(error_response(
                    id,
                    ERR_SHUTDOWN,
                    "inspector request cancelled before completion",
                    None,
                ))
                .ok();
            }
        }
    }

    /// A validated request delivered from a socket client thread to the UI thread.
    #[doc(hidden)] pub struct IncomingRequest {
        #[doc(hidden)] pub request: ParsedRequest,
        #[doc(hidden)] pub reply: ReplyHandle,
    }

    /// Bounded join timeout shared by the Unix and Windows accept threads on shutdown.
    #[cfg(any(unix, windows))]
    #[doc(hidden)] pub const SHUTDOWN_JOIN_TIMEOUT: std::time::Duration =
        std::time::Duration::from_secs(2);

    /// Completion latch + RAII signal shared by Unix and Windows accept loops for bounded joins.
    #[cfg(any(unix, windows))]
    #[doc(hidden)] pub struct LoopDoneSignal {
        state: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    #[cfg(any(unix, windows))]
    #[doc(hidden)] pub struct LoopDoneGuard {
        state: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    #[cfg(any(unix, windows))]
    impl LoopDoneSignal {
        #[doc(hidden)] pub fn new() -> (Self, LoopDoneGuard) {
            let state = std::sync::Arc::new((
                std::sync::Mutex::new(false),
                std::sync::Condvar::new(),
            ));
            (
                Self { state: std::sync::Arc::clone(&state) },
                LoopDoneGuard { state },
            )
        }

        #[doc(hidden)] pub fn join_bounded(
            &self,
            handle: std::thread::JoinHandle<()>,
            timeout: std::time::Duration,
        ) {
            let (lock, cvar) = &*self.state;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = cvar
                .wait_timeout_while(guard, timeout, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
            let finished = *guard;
            drop(guard);
            if finished {
                handle.join().ok();
            }
        }
    }

    #[cfg(any(unix, windows))]
    impl Drop for LoopDoneGuard {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            *guard = true;
            cvar.notify_all();
        }
    }

    #[cfg(any(unix, windows))]
    #[doc(hidden)] pub fn write_json_line<W: std::io::Write>(
        writer: &mut W,
        value: &Value,
    ) -> std::io::Result<()> {
        let mut buf = Vec::new();
        write_json_line_into(writer, value, &mut buf)
    }

    #[cfg(any(unix, windows))]
    fn write_json_line_into(
        writer: &mut dyn std::io::Write,
        value: &Value,
        buf: &mut Vec<u8>,
    ) -> std::io::Result<()> {
        use std::io::Write as _;

        buf.clear();
        write!(buf, "{value}")?;
        buf.push(b'\n');
        writer.write_all(buf)?;
        let res = writer.flush();
        if buf.capacity() > 64 * 1024 && buf.len() < 8 * 1024 {
            buf.shrink_to(16 * 1024);
        }
        res
    }

    /// Idle disconnect timeout for connected clients with no active request in flight.
    #[cfg(any(unix, windows))]
    const IDLE_CLIENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    /// Maximum time a client may stall mid-line before its connection is closed.
    #[cfg(any(unix, windows))]
    const PARTIAL_LINE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    #[cfg(any(unix, windows))]
    fn read_client_line(
        reader: &mut dyn std::io::BufRead,
        max_bytes: usize,
        stopped: &std::sync::atomic::AtomicBool,
    ) -> std::io::Result<super::LineRead> {
        use std::io::ErrorKind;
        use super::LineRead;

        let mut buf = Vec::new();
        let idle_start = crate::time::now();
        let mut partial_start: Option<crate::time::Instant> = None;
        loop {
            if stopped.load(Ordering::Acquire) {
                return Ok(LineRead::Eof);
            }
            let available = match reader.fill_buf() {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err)
                    if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
                {
                    if stopped.load(Ordering::Acquire) {
                        return Ok(LineRead::Eof);
                    }
                    if let Some(started) = partial_start {
                        if started.elapsed() >= PARTIAL_LINE_TIMEOUT {
                            return Ok(LineRead::Eof);
                        }
                    } else if idle_start.elapsed() >= IDLE_CLIENT_TIMEOUT {
                        return Ok(LineRead::Eof);
                    }
                    continue;
                }
                Err(err) => return Err(err),
            };
            if available.is_empty() {
                if buf.is_empty() {
                    return Ok(LineRead::Eof);
                }
                break;
            }
            if partial_start.is_none() {
                partial_start = Some(crate::time::now());
            }
            if let Some(nl) = available.iter().position(|&b| b == b'\n') {
                let line_part = &available[..nl];
                let trimmed_len = if line_part.ends_with(b"\r") {
                    line_part.len() - 1
                } else {
                    line_part.len()
                };
                if buf.len().saturating_add(trimmed_len) > max_bytes {
                    reader.consume(nl + 1);
                    return Ok(LineRead::TooLarge);
                }
                buf.extend_from_slice(&line_part[..trimmed_len]);
                reader.consume(nl + 1);
                if buf.ends_with(b"\r") {
                    buf.pop();
                }
                break;
            }
            if buf.len().saturating_add(available.len()) > max_bytes.saturating_add(1) {
                let n = available.len();
                reader.consume(n);
                return Ok(LineRead::TooLarge);
            }
            buf.extend_from_slice(available);
            let n = available.len();
            reader.consume(n);
        }
        if buf.ends_with(b"\r") {
            buf.pop();
        }
        if buf.len() > max_bytes {
            return Ok(LineRead::TooLarge);
        }
        match String::from_utf8(buf) {
            Ok(s) => Ok(LineRead::Line(s)),
            Err(_) => Ok(LineRead::InvalidUtf8),
        }
    }

    #[cfg(any(unix, windows))]
    #[doc(hidden)] pub fn serve_client<R: std::io::Read, W: std::io::Write>(
        mut reader: R,
        mut writer: W,
        stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        global_inflight: std::sync::Arc<AtomicUsize>,
    ) {
        serve_client_dyn(&mut reader, &mut writer, stopped, req_tx, wake, global_inflight);
    }

    #[cfg(any(unix, windows))]
    fn serve_client_dyn(
        reader: &mut dyn std::io::Read,
        writer: &mut dyn std::io::Write,
        stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
        global_inflight: std::sync::Arc<AtomicUsize>,
    ) {
        use std::io::BufReader;

        use super::super::MAX_REQUEST_BYTES;
        use super::super::protocol::{
            ERR_INVALID_REQUEST, ERR_OVERLOADED, ERR_PARSE, ParseOutcome, parse_line,
        };
        use super::LineRead;

        let budget = ClientBudget::new(global_inflight);
        let mut reader = BufReader::new(reader);
        let mut write_buf = Vec::with_capacity(512);
        while !stopped.load(Ordering::Acquire) {
            let line = match read_client_line(&mut reader, MAX_REQUEST_BYTES, &stopped) {
                Ok(LineRead::Eof) => return,
                Ok(LineRead::TooLarge) => {
                    let resp = error_response(
                        Value::Null,
                        ERR_INVALID_REQUEST,
                        format!("request exceeds {MAX_REQUEST_BYTES}-byte limit"),
                        None,
                    );
                    write_json_line_into(writer, &resp, &mut write_buf).ok();
                    return;
                }
                Ok(LineRead::InvalidUtf8) => {
                    let resp = error_response(
                        Value::Null,
                        ERR_PARSE,
                        "request line is not valid UTF-8",
                        None,
                    );
                    write_json_line_into(writer, &resp, &mut write_buf).ok();
                    return;
                }
                Ok(LineRead::Line(line)) => line,
                Err(_) => return,
            };

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Close immediately on non-JSON-object framing (e.g. cross-origin browser HTTP
            // `POST`/`GET`/`OPTIONS` requests, HTTP/2 prefaces, headers, or non-object JSON).
            // RFC 9110 HTTP methods are tokens that cannot begin with `{`, so disconnecting on
            // the first non-`{` line prevents HTTP headers and bodies from being parsed later.
            let non_object_framing = !trimmed.starts_with('{');

            match parse_line(trimmed) {
                ParseOutcome::Empty => continue,
                ParseOutcome::Error(Some(resp)) => {
                    if write_json_line_into(writer, &resp, &mut write_buf).is_err()
                        || non_object_framing
                    {
                        return;
                    }
                }
                ParseOutcome::Error(None) => {
                    if non_object_framing {
                        return;
                    }
                    continue;
                }
                ParseOutcome::Request(request) => {
                    // Pure wait notifications have no caller to observe completion; drop before
                    // consuming any work permit or waking the UI thread.
                    if request.id.is_none() && request.method.is_wait_only() {
                        continue;
                    }
                    let Some(permit) = budget.try_acquire() else {
                        if let Some(id) = request.id {
                            let resp = error_response(
                                id,
                                ERR_OVERLOADED,
                                "too many in-flight inspector requests",
                                None,
                            );
                            if write_json_line_into(writer, &resp, &mut write_buf).is_err() {
                                return;
                            }
                        }
                        continue;
                    };
                    let expects_reply = request.id.is_some();
                    let fallback_id = request.id.clone().unwrap_or(Value::Null);
                    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                    let reply = ReplyHandle::new_with_permit(request.id.clone(), reply_tx, permit);
                    let msg = IncomingRequest { request, reply };
                    match req_tx.try_send(msg) {
                        Ok(()) => {
                            (wake)();
                            if expects_reply {
                                let resp = reply_rx.recv().unwrap_or_else(|_| {
                                    error_response(
                                        fallback_id,
                                        ERR_SHUTDOWN,
                                        "inspector server disconnected",
                                        None,
                                    )
                                });
                                if write_json_line_into(writer, &resp, &mut write_buf).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(mpsc::TrySendError::Full(mut msg)) => {
                            msg.reply.disarm();
                            if let Some(id) = msg.request.id {
                                let resp = error_response(
                                    id,
                                    ERR_OVERLOADED,
                                    "inspector request queue is full",
                                    None,
                                );
                                if write_json_line_into(writer, &resp, &mut write_buf).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(mpsc::TrySendError::Disconnected(mut msg)) => {
                            msg.reply.disarm();
                            if let Some(id) = msg.request.id {
                                let resp = error_response(
                                    id,
                                    ERR_SHUTDOWN,
                                    "inspector socket shutting down",
                                    None,
                                );
                                write_json_line_into(writer, &resp, &mut write_buf).ok();
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Running inspector socket server (Unix domain socket, Windows owner-only named pipe, or
    /// local `stdin`/`stdout` pipe).
    #[doc(hidden)] pub struct InspectServer {
        rx: mpsc::Receiver<IncomingRequest>,
        idle_disconnect: std::sync::Arc<std::sync::atomic::AtomicBool>,
        snap_writer: Option<SnapWriterHandle>,
        is_stdin: bool,
        transport_override: Option<&'static str>,
        #[cfg(any(unix, windows))]
        stdin: Option<super::super::stdin::StdinGuard>,
        #[cfg(unix)]
        unix: Option<super::unix::UnixGuard>,
        #[cfg(windows)]
        windows: Option<super::super::windows::WindowsGuard>,
        #[cfg(any(unix, windows))]
        loopback: Option<super::loopback::LoopbackGuard>,
    }

    impl InspectServer {
        /// Starts listening on `path` (or local `stdin`/`stdout` when `path == "stdin"`), waking
        /// the host event loop via `wake` whenever a request is enqueued.
        #[cfg_attr(target_os = "android", allow(dead_code))]
        #[doc(hidden)] pub fn bind(
            path: &Path,
            dev_tooling: bool,
            wake: crate::runtime::Waker,
        ) -> Result<Self, String> {
            check_launch_support(dev_tooling)?;
            #[cfg(any(unix, windows))]
            if super::super::is_stdin_transport_path(path) {
                let (req_tx, req_rx) = mpsc::sync_channel(super::super::MAX_PENDING_REQUESTS);
                let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let global_inflight = std::sync::Arc::new(AtomicUsize::new(0));
                let snap_writer = spawn_snap_writer()?;
                let stdin = super::super::stdin::start(
                    req_tx,
                    wake,
                    std::sync::Arc::clone(&idle),
                    global_inflight,
                )?;
                return Ok(Self {
                    rx: req_rx,
                    idle_disconnect: idle,
                    snap_writer: Some(snap_writer),
                    is_stdin: true,
                    transport_override: None,
                    stdin: Some(stdin),
                    #[cfg(unix)]
                    unix: None,
                    #[cfg(windows)]
                    windows: None,
                    loopback: None,
                });
            }
            #[cfg(unix)]
            {
                let (req_tx, req_rx) = mpsc::sync_channel(super::super::MAX_PENDING_REQUESTS);
                let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let global_inflight = std::sync::Arc::new(AtomicUsize::new(0));
                let snap_writer = spawn_snap_writer()?;
                let unix = super::unix::start(
                    path,
                    req_tx,
                    wake,
                    std::sync::Arc::clone(&idle),
                    global_inflight,
                )?;
                Ok(Self {
                    rx: req_rx,
                    idle_disconnect: idle,
                    snap_writer: Some(snap_writer),
                    is_stdin: false,
                    transport_override: None,
                    stdin: None,
                    unix: Some(unix),
                    loopback: None,
                })
            }
            #[cfg(windows)]
            {
                let (req_tx, req_rx) = mpsc::sync_channel(super::super::MAX_PENDING_REQUESTS);
                let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let global_inflight = std::sync::Arc::new(AtomicUsize::new(0));
                let snap_writer = spawn_snap_writer()?;
                let windows = super::super::windows::start(
                    path,
                    req_tx,
                    wake,
                    std::sync::Arc::clone(&idle),
                    global_inflight,
                )?;
                Ok(Self {
                    rx: req_rx,
                    idle_disconnect: idle,
                    snap_writer: Some(snap_writer),
                    is_stdin: false,
                    transport_override: None,
                    stdin: None,
                    windows: Some(windows),
                    loopback: None,
                })
            }
            #[cfg(not(any(unix, windows)))]
            {
                drop((path, wake));
                Err(super::super::UNSUPPORTED_PLATFORM_ERROR.to_owned())
            }
        }

        /// Starts a strict loopback-only listener (`127.0.0.1:<port>`, `[::1]:<port>`, or Android /
        /// Linux `localabstract:<name>`) for opt-in mobile automation.
        #[cfg_attr(not(any(target_os = "android", target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
        #[doc(hidden)] pub fn bind_loopback(endpoint: &super::loopback::LoopbackEndpoint, dev_tooling: bool, wake: crate::runtime::Waker) -> Result<Self, String> {
            check_launch_support(dev_tooling)?;
            #[cfg(any(unix, windows))]
            {
                let (req_tx, req_rx) = mpsc::sync_channel(super::super::MAX_PENDING_REQUESTS);
                let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let global_inflight = std::sync::Arc::new(AtomicUsize::new(0));
                let snap_writer = spawn_snap_writer()?;
                let loopback = super::loopback::start_loopback(endpoint, req_tx, wake, std::sync::Arc::clone(&idle), global_inflight)?;
                let label = loopback.transport_label();
                Ok(Self {
                    rx: req_rx, idle_disconnect: idle, snap_writer: Some(snap_writer),
                    is_stdin: false, transport_override: Some(label), stdin: None,
                    #[cfg(unix)] unix: None, #[cfg(windows)] windows: None, loopback: Some(loopback),
                })
            }
            #[cfg(not(any(unix, windows)))]
            { drop((endpoint, wake)); Err(super::super::UNSUPPORTED_PLATFORM_ERROR.to_owned()) }
        }

        #[inline]
        #[cfg_attr(any(target_os = "android", target_os = "ios", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
        #[doc(hidden)] pub const fn is_stdin(&self) -> bool { self.is_stdin }

        #[inline]
        #[cfg_attr(not(any(target_os = "android", target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
        #[doc(hidden)] pub const fn transport_label(&self) -> &'static str {
            match self.transport_override { Some(l) => l, None => super::super::transport_name_for(self.is_stdin) }
        }

        #[inline]
        #[cfg_attr(not(any(target_os = "android", target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
        #[doc(hidden)] pub fn bound_tcp_addr(&self) -> Option<std::net::SocketAddr> {
            #[cfg(any(unix, windows))] { self.loopback.as_ref().and_then(super::loopback::LoopbackGuard::bound_tcp_addr) }
            #[cfg(not(any(unix, windows)))] { None }
        }

        /// Returns `true` once after the last connected client disconnects so the UI bridge can
        /// trim idle semantic diff history.
        #[doc(hidden)] pub fn take_idle_disconnect(&self) -> bool {
            self.idle_disconnect.swap(false, Ordering::AcqRel)
        }

        /// Drains one queued request without blocking.
        #[doc(hidden)] pub fn try_recv(&self) -> Option<IncomingRequest> {
            self.rx.try_recv().ok()
        }

        /// Returns a clone of the off-UI-thread PNG writer handle.
        #[doc(hidden)] pub fn snap_writer(&self) -> Option<SnapWriter> {
            self.snap_writer.as_ref().map(SnapWriterHandle::writer)
        }

        /// Stops accepting new connections, unlinks the owned socket file, and stops the
        /// background snapshot writer without blocking indefinitely.
        #[doc(hidden)] pub fn shutdown(&mut self) {
            #[cfg(any(unix, windows))]
            if let Some(mut stdin) = self.stdin.take() {
                stdin.shutdown();
            }
            #[cfg(unix)]
            if let Some(mut unix) = self.unix.take() {
                unix.shutdown();
            }
            #[cfg(windows)]
            if let Some(mut windows) = self.windows.take() {
                windows.shutdown();
            }
            #[cfg(any(unix, windows))]
            if let Some(mut loopback) = self.loopback.take() {
                loopback.shutdown();
            }
            while let Ok(req) = self.rx.try_recv() {
                req.reply.send_err(ERR_SHUTDOWN, "inspector socket shutting down", None);
            }
            if let Some(mut writer) = self.snap_writer.take() {
                writer.shutdown();
            }
        }
    }

    impl Drop for InspectServer {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use native::{IncomingRequest, InspectServer, ReplyHandle, try_increment_bounded};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use super::writer::{CaptureWriteJob, SnapWriteJob, SnapWriter};
#[cfg(any(unix, windows))]
#[doc(hidden)] pub use native::serve_client;
#[cfg(windows)]
#[doc(hidden)] pub use native::{LoopDoneGuard, LoopDoneSignal, SHUTDOWN_JOIN_TIMEOUT, write_json_line};
