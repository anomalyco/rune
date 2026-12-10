//! Bounded off-UI-thread frame queue and `ffmpeg` encoder worker for live recordings.

use std::collections::VecDeque;
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::json;

use super::path_guard::{PrivateStagingDir, open_new_guarded_file};
use super::{
    MAX_RECORD_FRAME_PIXELS, RECORD_QUEUE_DEPTH, RecordCapReason, RecordConfig,
    RecordStopSummary, ffmpeg_args_for_recording, fit_rgba_frame_into,
};
use crate::frame::capture::FramePixels;
use crate::tooling::inspect_socket::protocol::ERR_RECORDING;
use crate::tooling::inspect_socket::transport::ReplyHandle;

/// Ensures the `ffmpeg` child is terminated and reaped on drop or worker panic.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }
}

enum RecordMsg {
    Frame(FramePixels),
    RepeatLast,
}

struct RecordQueue {
    frames: VecDeque<RecordMsg>,
    stop_requested: bool,
    stop_reply: Option<ReplyHandle>,
    worker_done: bool,
}

struct RecordShared {
    queue: Mutex<RecordQueue>,
    cvar: Condvar,
}

fn lock_queue(m: &Mutex<RecordQueue>) -> MutexGuard<'_, RecordQueue> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Marks the worker finished and answers any racing `record.stop` reply on early exit/panic.
struct WorkerDoneGuard {
    window: String,
    shared: Arc<RecordShared>,
    stopped: Arc<AtomicBool>,
    disarmed: bool,
}

impl Drop for WorkerDoneGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        self.stopped.store(true, Ordering::Release);
        let pending_reply = {
            let mut q = lock_queue(&self.shared.queue);
            q.worker_done = true;
            q.stop_reply.take()
        };
        if let Some(reply) = pending_reply {
            reply.send_err(
                ERR_RECORDING,
                "recording worker stopped before record.stop completed",
                Some(json!({ "window": self.window })),
            );
        }
    }
}

/// Off-UI-thread live recording handle owned per active recording session.
pub(crate) struct LiveRecorder {
    shared: Arc<RecordShared>,
    thread: Option<JoinHandle<()>>,
    stopped: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU64>,
    pub(crate) window: String,
    pub(crate) frame_interval: Duration,
}

impl LiveRecorder {
    /// Starts a live recording worker off the UI thread. `start_reply` is answered once
    /// target validation and `ffmpeg` launch complete.
    pub(crate) fn start(
        window: String,
        size: (u32, u32),
        config: RecordConfig,
        start_reply: ReplyHandle,
    ) -> Option<Self> {
        let (width, height) = size;
        if width == 0 || height == 0 {
            start_reply.send_err(
                ERR_RECORDING,
                "record.start requires non-zero window dimensions",
                Some(json!({ "window": window })),
            );
            return None;
        }
        let area = u64::from(width).saturating_mul(u64::from(height));
        if area > MAX_RECORD_FRAME_PIXELS {
            start_reply.send_err(
                ERR_RECORDING,
                format!(
                    "window pixel area {width}x{height} ({area} px) exceeds recording limit of {MAX_RECORD_FRAME_PIXELS} px"
                ),
                Some(json!({ "window": window })),
            );
            return None;
        }
        let frame_interval = Duration::from_secs_f64(1.0 / config.fps);
        let shared = Arc::new(RecordShared {
            queue: Mutex::new(RecordQueue {
                frames: VecDeque::with_capacity(RECORD_QUEUE_DEPTH),
                stop_requested: false,
                stop_reply: None,
                worker_done: false,
            }),
            cvar: Condvar::new(),
        });
        let stopped = Arc::new(AtomicBool::new(false));
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let start_slot = Arc::new(Mutex::new(Some(start_reply)));
        let worker_shared = Arc::clone(&shared);
        let worker_stopped = Arc::clone(&stopped);
        let worker_dropped = Arc::clone(&dropped_frames);
        let worker_start = Arc::clone(&start_slot);
        let worker_window = window.clone();

        let thread = match std::thread::Builder::new()
            .name("rune-inspect-rec".into())
            .spawn(move || {
                let Some(start_reply) = worker_start
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                else {
                    return;
                };
                run_worker(
                    worker_window,
                    (width, height),
                    config,
                    worker_shared,
                    start_reply,
                    worker_stopped,
                    worker_dropped,
                );
            }) {
            Ok(t) => t,
            Err(err) => {
                if let Some(reply) = start_slot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    reply.send_err(
                        ERR_RECORDING,
                        format!("failed to start recording worker thread: {err}"),
                        Some(json!({ "window": window })),
                    );
                }
                return None;
            }
        };

        Some(Self {
            shared,
            thread: Some(thread),
            stopped,
            dropped_frames,
            window,
            frame_interval,
        })
    }

    /// Whether the worker has already stopped (due to error, cap, or `stop()`).
    #[inline]
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Clones a non-blocking frame sink suitable for `frame_captures` callbacks.
    pub(crate) fn frame_sender(&self) -> Option<RecordFrameSink> {
        if self.is_stopped() {
            return None;
        }
        Some(RecordFrameSink {
            shared: Arc::clone(&self.shared),
            stopped: Arc::clone(&self.stopped),
            dropped_frames: Arc::clone(&self.dropped_frames),
        })
    }

    /// Requests the worker to repeat the last captured frame when a capture tick stalls.
    pub(crate) fn repeat_last_frame(&self) {
        if self.is_stopped() {
            return;
        }
        let mut q = lock_queue(&self.shared.queue);
        if q.stop_requested || q.worker_done {
            return;
        }
        if q.frames.len() >= RECORD_QUEUE_DEPTH {
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            return;
        }
        q.frames.push_back(RecordMsg::RepeatLast);
        self.shared.cvar.notify_one();
    }

    /// Signals the worker to stop cleanly and deliver the final [`RecordStopSummary`] via
    /// `reply`. Never blocks the UI thread; the detached worker finishes and replies.
    pub(crate) fn stop_async(mut self, reply: ReplyHandle) {
        self.stopped.store(true, Ordering::Release);
        // Detach immediately so `Drop` never joins the worker on the UI thread.
        drop(self.thread.take());
        let early_err = {
            let mut q = lock_queue(&self.shared.queue);
            if q.worker_done {
                Some((reply, "recording worker stopped before record.stop completed"))
            } else if q.stop_requested {
                Some((reply, "recording is already stopping"))
            } else {
                q.stop_requested = true;
                q.stop_reply = Some(reply);
                self.shared.cvar.notify_one();
                None
            }
        };
        if let Some((reply, msg)) = early_err {
            reply.send_err(ERR_RECORDING, msg, Some(json!({ "window": self.window })));
        }
    }

    /// Signals the worker to stop and detaches its handle without blocking the UI thread
    /// (used when a recorded window closes).
    pub(crate) fn stop_detached(&mut self) {
        self.stopped.store(true, Ordering::Release);
        {
            let mut q = lock_queue(&self.shared.queue);
            q.stop_requested = true;
            self.shared.cvar.notify_one();
        }
        drop(self.thread.take());
    }

    /// Stops and joins the worker synchronously (used on server shutdown / app exit).
    pub(crate) fn shutdown(&mut self) {
        self.stopped.store(true, Ordering::Release);
        {
            let mut q = lock_queue(&self.shared.queue);
            q.stop_requested = true;
            self.shared.cvar.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

impl Drop for LiveRecorder {
    fn drop(&mut self) {
        self.stop_detached();
    }
}

/// Lightweight handle cloned into `frame_captures` callbacks to push RGBA frames off-thread.
#[derive(Clone)]
pub(crate) struct RecordFrameSink {
    shared: Arc<RecordShared>,
    stopped: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU64>,
}

impl RecordFrameSink {
    pub(crate) fn push(&self, pixels: FramePixels) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let mut q = lock_queue(&self.shared.queue);
        if q.stop_requested || q.worker_done {
            return;
        }
        if q.frames.len() >= RECORD_QUEUE_DEPTH {
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            return;
        }
        q.frames.push_back(RecordMsg::Frame(pixels));
        self.shared.cvar.notify_one();
    }
}

fn run_worker(
    window: String,
    size: (u32, u32),
    config: RecordConfig,
    shared: Arc<RecordShared>,
    start_reply: ReplyHandle,
    stopped: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU64>,
) {
    let mut done_guard = WorkerDoneGuard {
        window: window.clone(),
        shared: Arc::clone(&shared),
        stopped: Arc::clone(&stopped),
        disarmed: false,
    };
    struct ReservedOutput {
        path: std::path::PathBuf,
        file: Option<std::fs::File>,
        committed: bool,
    }
    impl Drop for ReservedOutput {
        fn drop(&mut self) {
            drop(self.file.take());
            if !self.committed {
                std::fs::remove_file(&self.path).ok();
            }
        }
    }

    let (dest_path, dest_file) = match open_new_guarded_file(&config.path, "record.start") {
        Ok(pair) => pair,
        Err(err) => {
            start_reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
            return;
        }
    };
    let mut reserved = ReservedOutput {
        path: dest_path,
        file: Some(dest_file),
        committed: false,
    };
    let staging_dir = match PrivateStagingDir::create("rune-record-stage") {
        Ok(dir) => dir,
        Err(err) => {
            start_reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
            return;
        }
    };
    let staging_path = staging_dir
        .path()
        .join(["out.", config.format.as_str()].concat());
    let args = match ffmpeg_args_for_recording(
        &staging_path,
        config.format,
        size,
        config.fps,
        config.seekable,
    ) {
        Ok(a) => a,
        Err(err) => {
            start_reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
            return;
        }
    };
    let mut child = match Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            let msg = match err.kind() {
                std::io::ErrorKind::NotFound => {
                    "record.start requires ffmpeg on PATH".to_owned()
                }
                _ => format!("failed to launch ffmpeg: {err}"),
            };
            start_reply.send_err(ERR_RECORDING, msg, Some(json!({ "window": window })));
            return;
        }
    };
    let Some(mut stdin) = child.stdin.take() else {
        drop(ChildGuard(child));
        start_reply.send_err(
            ERR_RECORDING,
            "ffmpeg stdin pipe unavailable",
            Some(json!({ "window": window })),
        );
        return;
    };
    let mut guard = ChildGuard(child);
    start_reply.send_ok(json!({
        "window": window,
        "path": config.path.to_string_lossy(),
        "format": config.format.as_str(),
        "width": size.0,
        "height": size.1,
        "fps": config.fps,
        "maxDuration": config.max_duration_s,
        "maxFrames": config.max_frames,
        "maxBytes": config.max_bytes,
        "recording": true,
    }));

    enum LastFrame {
        Empty,
        Raw(Arc<[u8]>),
        Fitted,
    }

    let started_at = crate::time::now();
    let max_duration = Duration::from_secs_f64(config.max_duration_s);
    let expected_frame_bytes = (size.0 as usize)
        .saturating_mul(size.1 as usize)
        .saturating_mul(4);
    let mut last_frame = LastFrame::Empty;
    let mut fitted_buf: Vec<u8> = Vec::new();
    let mut frames: u64 = 0;
    let mut repeated_frames: u64 = 0;
    let mut cap_reason: Option<RecordCapReason> = None;
    let mut pipe_err: Option<String> = None;

    loop {
        let next_msg = {
            let mut q = lock_queue(&shared.queue);
            loop {
                if q.stop_requested && q.stop_reply.is_none() {
                    break None;
                }
                if let Some(msg) = q.frames.pop_front() {
                    break Some(msg);
                }
                if q.stop_requested {
                    break None;
                }
                q = shared.cvar.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(msg) = next_msg else {
            break;
        };
        match msg {
            RecordMsg::Frame(px) => {
                if cap_reason.is_some() || pipe_err.is_some() {
                    continue;
                }
                let exact_match =
                    (px.width, px.height) == size && px.rgba.len() == expected_frame_bytes;
                let write_res = if exact_match {
                    stdin.write_all(&px.rgba)
                } else {
                    fit_rgba_frame_into(&px.rgba, (px.width, px.height), size, &mut fitted_buf);
                    stdin.write_all(&fitted_buf)
                };
                if let Err(err) = write_res {
                    pipe_err = Some(pipe_stopped(&err));
                    stopped.store(true, Ordering::Release);
                    continue;
                }
                last_frame = if exact_match {
                    LastFrame::Raw(px.rgba)
                } else {
                    LastFrame::Fitted
                };
                frames = frames.saturating_add(1);
            }
            RecordMsg::RepeatLast => {
                if cap_reason.is_some() || pipe_err.is_some() {
                    continue;
                }
                let buf: &[u8] = match &last_frame {
                    LastFrame::Empty => continue,
                    LastFrame::Raw(raw) => raw,
                    LastFrame::Fitted => &fitted_buf,
                };
                if let Err(err) = stdin.write_all(buf) {
                    pipe_err = Some(pipe_stopped(&err));
                    stopped.store(true, Ordering::Release);
                    continue;
                }
                frames = frames.saturating_add(1);
                repeated_frames = repeated_frames.saturating_add(1);
            }
        }

        if cap_reason.is_none() && pipe_err.is_none() {
            if frames >= config.max_frames {
                cap_reason = Some(RecordCapReason::MaxFrames);
                stopped.store(true, Ordering::Release);
            } else if started_at.elapsed() >= max_duration {
                cap_reason = Some(RecordCapReason::MaxDuration);
                stopped.store(true, Ordering::Release);
            } else if frames > 0
                && frames.is_multiple_of(15)
                && std::fs::metadata(&staging_path)
                    .map(|m| m.len())
                    .unwrap_or(0)
                    >= config.max_bytes
            {
                cap_reason = Some(RecordCapReason::MaxBytes);
                stopped.store(true, Ordering::Release);
            }
        }
    }

    stopped.store(true, Ordering::Release);
    drop(stdin);
    let status_res = guard.0.wait();
    let mut final_bytes = 0u64;
    let mut finalize_err: Option<String> = None;
    if frames > 0
        && pipe_err.is_none()
        && let Ok(status) = &status_res
        && status.success()
    {
        match open_staged_for_read(&staging_path) {
            Ok(Some(mut staged)) => {
                if let Some(mut dest) = reserved.file.take() {
                    let copy_res = {
                        let mut limited = std::io::Read::take(&mut staged, config.max_bytes);
                        std::io::copy(&mut limited, &mut dest)
                    };
                    match copy_res {
                        Ok(copied) => {
                            if copied == config.max_bytes && cap_reason.is_none() {
                                let mut probe = [0u8; 1];
                                if matches!(std::io::Read::read(&mut staged, &mut probe), Ok(1..)) {
                                    cap_reason = Some(RecordCapReason::MaxBytes);
                                }
                            }
                            dest.sync_data().ok();
                            drop(dest);
                            reserved.committed = true;
                            final_bytes = copied;
                        }
                        Err(err) => {
                            drop(dest);
                            finalize_err = Some(format!(
                                "failed to write recording to {}: {err}",
                                config.path.display()
                            ));
                        }
                    }
                }
            }
            Ok(None) => {
                // Encoder produced no staged output; let `reserved` clean up the empty
                // placeholder file.
            }
            Err(err) => {
                finalize_err = Some(format!(
                    "failed to read staged recording {}: {err}",
                    staging_path.display()
                ));
            }
        }
    }
    drop(reserved);
    drop(staging_dir);

    let stop_reply = {
        let mut q = lock_queue(&shared.queue);
        q.worker_done = true;
        q.stop_reply.take()
    };
    done_guard.disarmed = true;

    if let Some(reply) = stop_reply {
        match (pipe_err, status_res, finalize_err) {
            (Some(err), _, _) => {
                reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
            }
            (None, Err(err), _) => {
                reply.send_err(
                    ERR_RECORDING,
                    format!("failed waiting on ffmpeg: {err}"),
                    Some(json!({ "window": window })),
                );
            }
            (None, Ok(status), _) if !status.success() && frames > 0 => {
                reply.send_err(
                    ERR_RECORDING,
                    format!("ffmpeg exited with {status}"),
                    Some(json!({ "window": window, "frames": frames })),
                );
            }
            (None, Ok(_), Some(err)) => {
                reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
            }
            (None, Ok(_), None) => {
                let summary = RecordStopSummary {
                    window,
                    path: config.path,
                    format: config.format,
                    width: size.0,
                    height: size.1,
                    fps: config.fps,
                    frames,
                    repeated_frames,
                    dropped_frames: dropped_frames.load(Ordering::Acquire),
                    bytes: final_bytes,
                    capped: cap_reason.is_some(),
                    cap_reason,
                };
                reply.send_ok(summary.to_json());
            }
        }
    }
}

/// The error for ffmpeg closing its stdin mid-recording, outlined off the per-frame write loop.
#[cold]
#[inline(never)]
fn pipe_stopped(err: &std::io::Error) -> String {
    format!("ffmpeg stopped reading frames: {err}")
}

fn open_staged_for_read(path: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    match opts.open(path) {
        Ok(f) => Ok(Some(f)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}
