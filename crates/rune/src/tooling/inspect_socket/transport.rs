//! Bounded newline-delimited JSON-RPC 2.0 socket transport and off-UI-thread PNG writer.
//!
//! On Unix, creates an owner-only (`0o600`) [`std::os::unix::net::UnixListener`], refuses to
//! overwrite non-socket files or symlinks, replaces stale sockets only when `connect` returns
//! `ConnectionRefused`, and removes only the socket inode it created on drop/shutdown.
//! On Windows, creates a same-user named pipe (`\\.\pipe\<name>`) with an explicit protected
//! single-ACE owner-only DACL and `PIPE_REJECT_REMOTE_CLIENTS`.
//! On other targets, [`InspectServer::bind`] returns a clear unsupported error.

use std::io::{self, BufRead};

/// Outcome of reading a single newline-delimited frame bounded by `max_bytes`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LineRead {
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
pub(crate) fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<LineRead> {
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

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::thread::JoinHandle;

    use serde_json::{Value, json};

    use super::super::check_launch_support;
    use super::super::protocol::{
        ERR_CAPTURE, ERR_SHUTDOWN, ParsedRequest, error_response, ok_response,
    };
    use crate::frame::capture::FramePixels;

    /// One-shot reply channel for a single JSON-RPC call (`None` for notifications).
    pub(crate) struct ReplyHandle {
        id: Option<Value>,
        tx: Option<mpsc::SyncSender<Value>>,
    }

    impl ReplyHandle {
        #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
        pub(crate) fn new(id: Option<Value>, tx: mpsc::SyncSender<Value>) -> Self {
            let tx = id.is_some().then_some(tx);
            Self { id, tx }
        }

        /// Suppresses the automatic cancellation error on drop when the caller already answered
        /// the socket directly.
        #[cfg(any(unix, windows))]
        pub(crate) fn disarm(&mut self) {
            self.id = None;
            self.tx = None;
        }

        /// Sends a JSON-RPC success result carrying `result`.
        pub(crate) fn send_ok(mut self, result: Value) {
            if let (Some(id), Some(tx)) = (self.id.take(), self.tx.take()) {
                tx.send(ok_response(id, result)).ok();
            }
        }

        /// Sends a JSON-RPC error response.
        pub(crate) fn send_err(mut self, code: i64, message: impl Into<String>, data: Option<Value>) {
            if let (Some(id), Some(tx)) = (self.id.take(), self.tx.take()) {
                tx.send(error_response(id, code, message, data)).ok();
            }
        }
    }

    impl Drop for ReplyHandle {
        fn drop(&mut self) {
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
    pub(crate) struct IncomingRequest {
        pub(crate) request: ParsedRequest,
        pub(crate) reply: ReplyHandle,
    }

    /// Off-UI-thread PNG encoding and file-write job queued by `snap`.
    pub(crate) struct SnapWriteJob {
        pub(crate) window: String,
        pub(crate) frame: u64,
        pub(crate) path: PathBuf,
        pub(crate) pixels: FramePixels,
        pub(crate) reply: ReplyHandle,
    }

    /// Off-UI-thread `.runecap` encode (JSON + BLAKE3 + byte-budget trim) and file-write job
    /// queued by `capture.save`.
    pub(crate) struct CaptureWriteJob {
        pub(crate) window: String,
        pub(crate) frame: u64,
        pub(crate) revision: u64,
        pub(crate) path: PathBuf,
        pub(crate) max_bytes: usize,
        pub(crate) capture: Box<crate::rewind::capture::Runecap>,
        pub(crate) reply: ReplyHandle,
    }

    enum WriterJob {
        Snap(SnapWriteJob),
        Capture(CaptureWriteJob),
    }

    /// Background handle that encodes captured RGBA8 frames as PNG and writes `.runecap` bundles
    /// to disk off the UI thread.
    #[derive(Clone)]
    pub(crate) struct SnapWriter {
        tx: mpsc::SyncSender<WriterJob>,
    }

    impl SnapWriter {
        pub(crate) fn submit(&self, job: SnapWriteJob) {
            if let Err(
                mpsc::TrySendError::Full(WriterJob::Snap(job))
                | mpsc::TrySendError::Disconnected(WriterJob::Snap(job)),
            ) = self.tx.try_send(WriterJob::Snap(job))
            {
                let frame = job.frame;
                let window = job.window;
                job.reply.send_err(
                    ERR_CAPTURE,
                    "snapshot writer queue is full or stopped",
                    Some(json!({ "frame": frame, "window": window })),
                );
            }
        }

        pub(crate) fn submit_capture(&self, job: CaptureWriteJob) {
            if let Err(
                mpsc::TrySendError::Full(WriterJob::Capture(job))
                | mpsc::TrySendError::Disconnected(WriterJob::Capture(job)),
            ) = self.tx.try_send(WriterJob::Capture(job))
            {
                let frame = job.frame;
                let window = job.window;
                job.reply.send_err(
                    ERR_CAPTURE,
                    "capture writer queue is full or stopped",
                    Some(json!({ "frame": frame, "window": window })),
                );
            }
        }
    }

    #[cfg(any(unix, windows))]
    fn spawn_snap_writer() -> Result<(SnapWriter, JoinHandle<()>), String> {
        let (tx, rx) = mpsc::sync_channel::<WriterJob>(32);
        let handle = std::thread::Builder::new()
            .name("rune-inspect-snap".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        WriterJob::Snap(job) => {
                            let meta = json!({ "frame": job.frame, "window": job.window });
                            match job.pixels.to_png() {
                                Some(png) => match std::fs::write(&job.path, &png) {
                                    Ok(()) => job.reply.send_ok(json!({
                                        "frame": job.frame,
                                        "window": job.window,
                                        "path": job.path.to_string_lossy(),
                                        "width": job.pixels.width,
                                        "height": job.pixels.height,
                                        "scale": job.pixels.scale,
                                        "bytes": png.len(),
                                    })),
                                    Err(err) => job.reply.send_err(
                                        ERR_CAPTURE,
                                        format!("failed to write {}: {err}", job.path.display()),
                                        Some(meta),
                                    ),
                                },
                                None => job.reply.send_err(
                                    ERR_CAPTURE,
                                    "failed to encode captured frame as PNG",
                                    Some(meta),
                                ),
                            }
                        }
                        WriterJob::Capture(mut job) => {
                            let meta = json!({
                                "frame": job.frame,
                                "revision": job.revision,
                                "window": job.window,
                            });
                            match crate::rewind::capture::encode_runecap(
                                &mut job.capture,
                                job.max_bytes,
                            ) {
                                Ok(bytes) => match std::fs::write(&job.path, &bytes) {
                                    Ok(()) => {
                                        let reasons: Vec<&str> = job
                                            .capture
                                            .truncation
                                            .reasons
                                            .iter()
                                            .map(|r| r.as_str())
                                            .collect();
                                        job.reply.send_ok(json!({
                                            "frame": job.frame,
                                            "revision": job.revision,
                                            "window": job.window,
                                            "path": job.path.to_string_lossy(),
                                            "bytes": bytes.len(),
                                            "truncated": job.capture.truncation.truncated,
                                            "truncationReasons": reasons,
                                            "retainedFrames": job.capture.coverage.retained_frames,
                                            "droppedFrames": job.capture.coverage.dropped_oldest_frames,
                                            "privacyMode": job.capture.privacy.mode,
                                            "exactReplaySupported": false,
                                        }));
                                    }
                                    Err(err) => job.reply.send_err(
                                        ERR_CAPTURE,
                                        format!("failed to write {}: {err}", job.path.display()),
                                        Some(meta),
                                    ),
                                },
                                Err(err) => job.reply.send_err(
                                    ERR_CAPTURE,
                                    err.to_string(),
                                    Some(meta),
                                ),
                            }
                        }
                    }
                }
            })
            .map_err(|err| format!("failed to start inspect snapshot thread: {err}"))?;
        Ok((SnapWriter { tx }, handle))
    }

    #[cfg(any(unix, windows))]
    pub(in super::super) fn write_json_line<W: std::io::Write>(
        writer: &mut W,
        value: &Value,
    ) -> std::io::Result<()> {
        let mut bytes = serde_json::to_vec(value)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        bytes.push(b'\n');
        writer.write_all(&bytes)?;
        writer.flush()
    }

    #[cfg(any(unix, windows))]
    pub(in super::super) fn serve_client<R: std::io::Read, W: std::io::Write>(
        reader: R,
        mut writer: W,
        stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
        req_tx: mpsc::SyncSender<IncomingRequest>,
        wake: crate::runtime::Waker,
    ) {
        use std::io::{BufReader, ErrorKind};
        use std::sync::atomic::Ordering;

        use super::super::MAX_REQUEST_BYTES;
        use super::super::protocol::{
            ERR_INVALID_REQUEST, ERR_OVERLOADED, ERR_PARSE, ParseOutcome, parse_line,
        };
        use super::{LineRead, read_bounded_line};

        let mut reader = BufReader::new(reader);
        while !stopped.load(Ordering::Acquire) {
            let line = match read_bounded_line(&mut reader, MAX_REQUEST_BYTES) {
                Ok(LineRead::Eof) => return,
                Ok(LineRead::TooLarge) => {
                    let resp = error_response(
                        Value::Null,
                        ERR_INVALID_REQUEST,
                        format!("request exceeds {MAX_REQUEST_BYTES}-byte limit"),
                        None,
                    );
                    write_json_line(&mut writer, &resp).ok();
                    return;
                }
                Ok(LineRead::InvalidUtf8) => {
                    let resp = error_response(
                        Value::Null,
                        ERR_PARSE,
                        "request line is not valid UTF-8",
                        None,
                    );
                    if write_json_line(&mut writer, &resp).is_err() {
                        return;
                    }
                    continue;
                }
                Ok(LineRead::Line(line)) => line,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return,
            };

            match parse_line(&line) {
                ParseOutcome::Empty => continue,
                ParseOutcome::Error(Some(resp)) => {
                    if write_json_line(&mut writer, &resp).is_err() {
                        return;
                    }
                }
                ParseOutcome::Error(None) => continue,
                ParseOutcome::Request(request) => {
                    let expects_reply = request.id.is_some();
                    let fallback_id = request.id.clone().unwrap_or(Value::Null);
                    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                    let reply = ReplyHandle::new(request.id.clone(), reply_tx);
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
                                if write_json_line(&mut writer, &resp).is_err() {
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
                                if write_json_line(&mut writer, &resp).is_err() {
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
                                write_json_line(&mut writer, &resp).ok();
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
    pub(crate) struct InspectServer {
        rx: mpsc::Receiver<IncomingRequest>,
        idle_disconnect: std::sync::Arc<std::sync::atomic::AtomicBool>,
        snap_writer: Option<SnapWriter>,
        snap_thread: Option<JoinHandle<()>>,
        is_stdin: bool,
        #[cfg(any(unix, windows))]
        stdin: Option<super::super::stdin::StdinGuard>,
        #[cfg(unix)]
        unix: Option<unix_impl::UnixGuard>,
        #[cfg(windows)]
        windows: Option<super::super::windows::WindowsGuard>,
    }

    impl InspectServer {
        /// Starts listening on `path` (or local `stdin`/`stdout` when `path == "stdin"`), waking
        /// the host event loop via `wake` whenever a request is enqueued.
        #[cfg_attr(target_os = "android", allow(dead_code))]
        pub(crate) fn bind(
            path: &Path,
            dev_tooling: bool,
            wake: crate::runtime::Waker,
        ) -> Result<Self, String> {
            check_launch_support(dev_tooling)?;
            #[cfg(any(unix, windows))]
            if super::super::is_stdin_transport_path(path) {
                let (req_tx, req_rx) = mpsc::sync_channel(super::super::MAX_PENDING_REQUESTS);
                let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let (snap_writer, snap_thread) = spawn_snap_writer()?;
                let stdin = match super::super::stdin::start(req_tx, wake, std::sync::Arc::clone(&idle)) {
                    Ok(g) => g,
                    Err(err) => { drop(snap_writer); drop(snap_thread.join()); return Err(err); }
                };
                return Ok(Self {
                    rx: req_rx, idle_disconnect: idle, snap_writer: Some(snap_writer),
                    snap_thread: Some(snap_thread), is_stdin: true, stdin: Some(stdin),
                    #[cfg(unix)] unix: None, #[cfg(windows)] windows: None,
                });
            }
            #[cfg(unix)]
            {
                let (req_tx, req_rx) = mpsc::sync_channel(super::super::MAX_PENDING_REQUESTS);
                let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let (snap_writer, snap_thread) = spawn_snap_writer()?;
                let unix = match unix_impl::start(path, req_tx, wake, std::sync::Arc::clone(&idle)) {
                    Ok(g) => g,
                    Err(err) => { drop(snap_writer); drop(snap_thread.join()); return Err(err); }
                };
                Ok(Self { rx: req_rx, idle_disconnect: idle, snap_writer: Some(snap_writer), snap_thread: Some(snap_thread), is_stdin: false, stdin: None, unix: Some(unix) })
            }
            #[cfg(windows)]
            {
                let (req_tx, req_rx) = mpsc::sync_channel(super::super::MAX_PENDING_REQUESTS);
                let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let (snap_writer, snap_thread) = spawn_snap_writer()?;
                let windows = match super::super::windows::start(path, req_tx, wake, std::sync::Arc::clone(&idle)) {
                    Ok(g) => g,
                    Err(err) => { drop(snap_writer); drop(snap_thread.join()); return Err(err); }
                };
                Ok(Self { rx: req_rx, idle_disconnect: idle, snap_writer: Some(snap_writer), snap_thread: Some(snap_thread), is_stdin: false, stdin: None, windows: Some(windows) })
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = (path, wake);
                Err(super::super::UNSUPPORTED_PLATFORM_ERROR.to_owned())
            }
        }

        /// Whether this server uses the local `stdin`/`stdout` pipe transport.
        #[inline]
        #[cfg_attr(any(target_os = "android", not(any(feature = "tooling", feature = "hot", debug_assertions, test))), allow(dead_code))]
        pub(crate) const fn is_stdin(&self) -> bool {
            self.is_stdin
        }

        /// Returns `true` once after the last connected client disconnects so the UI bridge can
        /// trim idle semantic diff history.
        pub(crate) fn take_idle_disconnect(&self) -> bool {
            self.idle_disconnect
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        }

        /// Drains one queued request without blocking.
        pub(crate) fn try_recv(&self) -> Option<IncomingRequest> {
            self.rx.try_recv().ok()
        }

        /// Returns a clone of the off-UI-thread PNG writer handle.
        pub(crate) fn snap_writer(&self) -> Option<SnapWriter> {
            self.snap_writer.clone()
        }

        /// Stops accepting new connections, unlinks the owned socket file, and drains pending
        /// snapshot writes.
        pub(crate) fn shutdown(&mut self) {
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
            while let Ok(req) = self.rx.try_recv() {
                req.reply.send_err(ERR_SHUTDOWN, "inspector socket shutting down", None);
            }
            drop(self.snap_writer.take());
            if let Some(handle) = self.snap_thread.take() {
                handle.join().ok();
            }
        }
    }

    impl Drop for InspectServer {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    #[cfg(unix)]
    mod unix_impl {
        use std::io::ErrorKind;
        use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, mpsc};
        use std::thread::JoinHandle;
        use std::time::Duration;

        use serde_json::Value;

        use super::{IncomingRequest, serve_client as serve_stream, write_json_line};
        use crate::tooling::inspect_socket::MAX_CLIENTS;
        use crate::tooling::inspect_socket::protocol::{ERR_OVERLOADED, error_response};
        use crate::tooling::inspect_socket::unix::{
            bind_unix_listener, connect_unix_stream, validate_unix_socket_path,
        };

        const OWNER_ONLY_MODE: u32 = 0o600;

        pub(super) struct UnixGuard {
            path: PathBuf,
            dev: u64,
            ino: u64,
            stopped: Arc<AtomicBool>,
            listener_thread: Option<JoinHandle<()>>,
        }

        impl UnixGuard {
            pub(super) fn shutdown(&mut self) {
                if !self.stopped.swap(true, Ordering::AcqRel) {
                    // Unblock the accept thread cleanly without polling timers.
                    connect_unix_stream(&self.path).ok();
                }
                if let Some(handle) = self.listener_thread.take() {
                    handle.join().ok();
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

        pub(super) fn start(
            path: &Path,
            req_tx: mpsc::SyncSender<IncomingRequest>,
            wake: crate::runtime::Waker,
            idle_disconnect: Arc<AtomicBool>,
        ) -> Result<UnixGuard, String> {
            validate_unix_socket_path(path)?;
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

            let stopped = Arc::new(AtomicBool::new(false));
            let active_clients = Arc::new(AtomicUsize::new(0));
            let stopped_bg = Arc::clone(&stopped);
            let thread_path = path.to_path_buf();
            let listener_thread = std::thread::Builder::new()
                .name("rune-inspect-accept".into())
                .spawn(move || {
                    accept_loop(listener, stopped_bg, active_clients, idle_disconnect, req_tx, wake);
                })
                .map_err(|err| {
                    remove_owned_socket(&thread_path, dev, ino);
                    format!("failed to spawn inspect accept thread: {err}")
                })?;

            Ok(UnixGuard {
                path: path.to_path_buf(),
                dev,
                ino,
                stopped,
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

        fn accept_loop(
            listener: UnixListener,
            stopped: Arc<AtomicBool>,
            active_clients: Arc<AtomicUsize>,
            idle_disconnect: Arc<AtomicBool>,
            req_tx: mpsc::SyncSender<IncomingRequest>,
            wake: crate::runtime::Waker,
        ) {
            for incoming in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    return;
                }
                let Ok(mut stream) = incoming else { continue };
                let prev = active_clients.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_CLIENTS {
                    active_clients.fetch_sub(1, Ordering::AcqRel);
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
                std::thread::Builder::new()
                    .name("rune-inspect-client".into())
                    .spawn(move || {
                        let _slot = slot;
                        serve_client(stream, stopped, tx, wake);
                    })
                    .ok();
            }
        }

        fn serve_client(
            stream: UnixStream,
            stopped: Arc<AtomicBool>,
            req_tx: mpsc::SyncSender<IncomingRequest>,
            wake: crate::runtime::Waker,
        ) {
            let Ok(writer) = stream.try_clone() else { return };
            writer.set_write_timeout(Some(Duration::from_secs(5))).ok();
            serve_stream(stream, writer, stopped, req_tx, wake);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{
    CaptureWriteJob, IncomingRequest, InspectServer, ReplyHandle, SnapWriteJob, SnapWriter,
};
#[cfg(any(unix, windows))]
pub(super) use native::serve_client;
#[cfg(windows)]
pub(super) use native::write_json_line;
