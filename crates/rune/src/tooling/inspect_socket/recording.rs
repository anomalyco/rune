//! Bounded live video recording (`record.start` / `record.stop`) for `--inspect-socket`.
//!
//! Enforces strict output path validation (zero `..` traversal, no NUL/control characters,
//! symlink refusal, allowlisted media extensions), hard frame/duration/byte/resolution caps,
//! bounded off-UI-thread frame queuing, and last-frame repeat on capture stalls so real-time
//! pacing stays accurate without blocking the UI thread.

use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

/// Default recording frame rate (frames per second).
pub(crate) const DEFAULT_RECORD_FPS: f64 = 30.0;
/// Minimum allowed recording frame rate.
pub(crate) const MIN_RECORD_FPS: f64 = 1.0;
/// Maximum allowed recording frame rate.
pub(crate) const MAX_RECORD_FPS: f64 = 60.0;
/// Default recording duration cap (seconds).
pub(crate) const DEFAULT_RECORD_MAX_DURATION_S: f64 = 60.0;
/// Minimum allowed recording duration cap (seconds).
pub(crate) const MIN_RECORD_MAX_DURATION_S: f64 = 0.1;
/// Hard ceiling on recording duration (seconds).
pub(crate) const MAX_RECORD_DURATION_S: f64 = 300.0;
/// Hard ceiling on recorded frames per session.
pub(crate) const MAX_RECORD_FRAMES: u64 = 18_000;
/// Minimum configurable encoded output byte cap (64 KiB).
pub(crate) const MIN_RECORD_BYTES: u64 = 64 * 1024;
/// Default encoded output byte cap (128 MiB).
pub(crate) const DEFAULT_RECORD_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// Hard ceiling on encoded output bytes (512 MiB).
pub(crate) const MAX_RECORD_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum pixel area per recorded frame (`4096 * 4096`) to bound RGBA buffers.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const MAX_RECORD_FRAME_PIXELS: u64 = 4096 * 4096;
/// Maximum concurrent active live recordings across one inspector server.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const MAX_ACTIVE_RECORDINGS: usize = 4;
/// Bounded frame queue depth between the UI thread and the encoder worker thread.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const RECORD_QUEUE_DEPTH: usize = 4;

/// Supported live recording output container formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordFormat {
    Mp4,
    Mov,
    Webm,
    Gif,
}

impl RecordFormat {
    pub(crate) fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "mp4" => Some(Self::Mp4),
            "mov" => Some(Self::Mov),
            "webm" => Some(Self::Webm),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Webm => "webm",
            Self::Gif => "gif",
        }
    }
}

/// Validated configuration for a bounded live recording session.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecordConfig {
    pub(crate) path: PathBuf,
    pub(crate) format: RecordFormat,
    pub(crate) fps: f64,
    pub(crate) max_duration_s: f64,
    pub(crate) max_frames: u64,
    pub(crate) max_bytes: u64,
    pub(crate) seekable: bool,
}

/// Validates a live recording output path against traversal, control characters, and unsupported
/// extensions.
pub(crate) fn validate_recording_path(raw: &str) -> Result<(PathBuf, RecordFormat), String> {
    if raw.is_empty() {
        return Err("record.start \"path\" must be non-empty".into());
    }
    if raw.contains('\0') {
        return Err("record.start \"path\" must not contain NUL bytes".into());
    }
    if raw.chars().any(char::is_control) {
        return Err("record.start \"path\" must not contain control characters".into());
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(format!(
            "record.start \"path\" must not contain parent-directory (..) traversal: {raw:?}"
        ));
    }
    let path = Path::new(raw);
    let mut has_prefix = false;
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(format!(
                    "record.start \"path\" must not contain parent-directory (..) traversal: {raw:?}"
                ));
            }
            Component::Prefix(_) => has_prefix = true,
            Component::RootDir => has_root = true,
            _ => {}
        }
    }
    if has_prefix && !has_root {
        return Err(format!(
            "record.start \"path\" must not be a drive-relative path: {raw:?}"
        ));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(format!(
            "record.start \"path\" must name a file, not a directory: {raw:?}"
        ));
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()) else {
        return Err(format!(
            "record.start \"path\" must have a non-empty file name: {raw:?}"
        ));
    };
    if stem == "." || stem == ".." {
        return Err(format!("record.start \"path\" has invalid file name: {raw:?}"));
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Err("record.start \"path\" must end with .mp4, .mov, .webm, or .gif".into());
    };
    let Some(format) = RecordFormat::from_extension(ext) else {
        return Err(format!(
            "record.start \"path\" extension .{ext} is unsupported; use .mp4, .mov, .webm, or .gif"
        ));
    };
    Ok((path.to_path_buf(), format))
}

/// Builds `ffmpeg` CLI arguments for raw RGBA frames piped on stdin.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ffmpeg_args_for_recording(
    path: &Path,
    format: RecordFormat,
    size: (u32, u32),
    fps: f64,
    seekable: bool,
) -> Result<Vec<String>, String> {
    match format {
        RecordFormat::Mp4 | RecordFormat::Mov | RecordFormat::Webm => {
            let mut args = crate::tooling::record::ffmpeg_args(path, size, fps, seekable)?;
            let mut replaced = false;
            for arg in &mut args {
                if arg == "-y" {
                    *arg = "-n".to_owned();
                    replaced = true;
                }
            }
            if !replaced {
                args.insert(0, "-n".to_owned());
            }
            Ok(args)
        }
        RecordFormat::Gif => {
            let mut args: Vec<String> = [
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-n",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-s",
                &format!("{}x{}", size.0, size.1),
                "-r",
                &fps.to_string(),
                "-i",
                "-",
                "-vf",
                "split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer",
                "-loop",
                "0",
            ]
            .map(String::from)
            .into();
            let output = path.display().to_string();
            args.push(if path.is_relative() && output.starts_with('-') {
                format!("./{output}")
            } else {
                output
            });
            Ok(args)
        }
    }
}

/// Which safety cap ended a live recording automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum RecordCapReason {
    MaxFrames,
    MaxDuration,
    MaxBytes,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl RecordCapReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::MaxFrames => "maxFrames",
            Self::MaxDuration => "maxDuration",
            Self::MaxBytes => "maxBytes",
        }
    }
}

/// Final summary returned by `record.stop`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct RecordStopSummary {
    pub(crate) window: String,
    pub(crate) path: PathBuf,
    pub(crate) format: RecordFormat,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: f64,
    pub(crate) frames: u64,
    pub(crate) repeated_frames: u64,
    pub(crate) dropped_frames: u64,
    pub(crate) bytes: u64,
    pub(crate) capped: bool,
    pub(crate) cap_reason: Option<RecordCapReason>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl RecordStopSummary {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "window": self.window,
            "path": self.path.to_string_lossy(),
            "format": self.format.as_str(),
            "width": self.width,
            "height": self.height,
            "fps": self.fps,
            "frames": self.frames,
            "repeatedFrames": self.repeated_frames,
            "droppedFrames": self.dropped_frames,
            "bytes": self.bytes,
            "capped": self.capped,
            "capReason": self.cap_reason.map(RecordCapReason::as_str),
        })
    }
}

/// Blits or clips an RGBA8 source frame into a tightly packed `(dst_w, dst_h)` buffer so a
/// window resize mid-recording never panics or corrupts the `ffmpeg` rawvideo stream.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn fit_rgba_frame(
    src: &[u8],
    src_size: (u32, u32),
    dst_size: (u32, u32),
) -> Vec<u8> {
    let expected = (dst_size.0 as usize)
        .saturating_mul(dst_size.1 as usize)
        .saturating_mul(4);
    if src_size == dst_size && src.len() == expected {
        return src.to_vec();
    }
    let mut out = vec![0u8; expected];
    let copy_w = src_size.0.min(dst_size.0) as usize;
    let copy_h = src_size.1.min(dst_size.1) as usize;
    let src_stride = (src_size.0 as usize).saturating_mul(4);
    let dst_stride = (dst_size.0 as usize).saturating_mul(4);
    let row_bytes = copy_w.saturating_mul(4);
    if row_bytes == 0 || src_stride == 0 || dst_stride == 0 {
        return out;
    }
    for y in 0..copy_h {
        let s_off = y.saturating_mul(src_stride);
        let d_off = y.saturating_mul(dst_stride);
        if s_off + row_bytes <= src.len() && d_off + row_bytes <= out.len() {
            out[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
mod native {
    use std::collections::VecDeque;
    use std::io::Write;
    use std::path::{Component, Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use serde_json::json;

    use super::{
        MAX_RECORD_FRAME_PIXELS, RECORD_QUEUE_DEPTH, RecordCapReason, RecordConfig,
        RecordStopSummary, ffmpeg_args_for_recording, fit_rgba_frame,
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

    fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
        if meta.file_type().is_symlink() {
            return true;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Validates that `path` has no symlink components anywhere along its existing ancestor chain,
    /// does not already exist (refusing to overwrite existing files, symlinks, or directories),
    /// and resolves strictly inside either `std::env::current_dir()` or `std::env::temp_dir()`.
    pub(crate) fn check_output_target(path: &Path) -> Result<(), String> {
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(format!(
                "record.start \"path\" must not contain parent-directory (..) traversal: {}",
                path.display()
            ));
        }
        let raw_cwd = std::env::current_dir().ok();
        let canon_cwd = raw_cwd.as_ref().and_then(|d| std::fs::canonicalize(d).ok());
        let raw_temp = std::env::temp_dir();
        let canon_temp = std::fs::canonicalize(&raw_temp).ok();
        if canon_cwd.is_none() && canon_temp.is_none() {
            return Err("record.start could not determine allowed output directories".into());
        }

        // Start component walks after OS-managed allowed root prefixes (e.g. macOS `/var` ->
        // `/private/var` inside `temp_dir()`) while checking every component inside those roots
        // and every component of paths outside them with `symlink_metadata`.
        let (base, tail): (PathBuf, PathBuf) = if path.is_relative() && !path.has_root() {
            let Some(base) = canon_cwd.clone() else {
                return Err("record.start could not resolve current working directory".into());
            };
            (base, path.to_path_buf())
        } else {
            let mut matched: Option<(usize, PathBuf, PathBuf)> = None;
            let candidates = [
                canon_cwd.as_deref().map(|c| (c, c)),
                canon_temp.as_deref().map(|c| (c, c)),
                raw_cwd.as_deref().zip(canon_cwd.as_deref()),
                canon_temp.as_deref().map(|c| (raw_temp.as_path(), c)),
            ];
            for (prefix, canon_base) in candidates.into_iter().flatten() {
                if let Ok(rest) = path.strip_prefix(prefix) {
                    let depth = prefix.components().count();
                    if matched.as_ref().is_none_or(|(best, _, _)| depth > *best) {
                        matched = Some((depth, canon_base.to_path_buf(), rest.to_path_buf()));
                    }
                }
            }
            match matched {
                Some((_, canon_base, rest)) => (canon_base, rest),
                None => (PathBuf::new(), path.to_path_buf()),
            }
        };

        let components: Vec<Component<'_>> = tail
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect();
        if components.is_empty() {
            return Err(format!(
                "record.start output path {} must name a file inside the allowed directory",
                path.display()
            ));
        }

        let mut cur = base.clone();
        let mut deepest_existing = (!base.as_os_str().is_empty()).then_some(base);
        let last_idx = components.len() - 1;
        for (idx, comp) in components.iter().enumerate() {
            cur.push(comp.as_os_str());
            if matches!(comp, Component::Prefix(_) | Component::RootDir) {
                deepest_existing = Some(cur.clone());
                continue;
            }
            let is_leaf = idx == last_idx;
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if is_symlink_or_reparse(&meta) {
                        return Err(format!(
                            "record.start refuses symlink path component {}",
                            cur.display()
                        ));
                    }
                    if is_leaf {
                        if meta.is_dir() {
                            return Err(format!(
                                "record.start output path {} is a directory",
                                path.display()
                            ));
                        }
                        return Err(format!(
                            "record.start refuses to overwrite existing file {}",
                            path.display()
                        ));
                    }
                    if !meta.is_dir() {
                        return Err(format!(
                            "record.start parent {} is not a directory",
                            cur.display()
                        ));
                    }
                    deepest_existing = Some(cur.clone());
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(format!("failed to inspect {}: {err}", cur.display())),
            }
        }

        let Some(existing_dir) = deepest_existing else {
            return Err(format!(
                "record.start output path {} has no existing parent directory",
                path.display()
            ));
        };
        let canon_parent = std::fs::canonicalize(&existing_dir).map_err(|err| {
            format!(
                "failed to canonicalize parent {}: {err}",
                existing_dir.display()
            )
        })?;
        let inside_cwd = canon_cwd
            .as_deref()
            .is_some_and(|root| canon_parent.starts_with(root));
        let inside_temp = canon_temp
            .as_deref()
            .is_some_and(|root| canon_parent.starts_with(root));
        if !inside_cwd && !inside_temp {
            return Err(format!(
                "record.start output path {} must be inside the current working directory or temp directory",
                path.display()
            ));
        }
        Ok(())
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
        if let Err(err) = check_output_target(&config.path) {
            start_reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
            return;
        }
        if let Some(dir) = config.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            if let Err(err) = std::fs::create_dir_all(dir) {
                start_reply.send_err(
                    ERR_RECORDING,
                    format!("failed to create directory {}: {err}", dir.display()),
                    Some(json!({ "window": window })),
                );
                return;
            }
            if let Err(err) = check_output_target(&config.path) {
                start_reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
                return;
            }
        }
        let args = match ffmpeg_args_for_recording(
            &config.path,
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

        let started_at = crate::time::now();
        let max_duration = Duration::from_secs_f64(config.max_duration_s);
        let mut last_frame: Option<Vec<u8>> = None;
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
                    let rgba = fit_rgba_frame(&px.rgba, (px.width, px.height), size);
                    if let Err(err) = stdin.write_all(&rgba) {
                        pipe_err = Some(format!("ffmpeg stopped reading frames: {err}"));
                        stopped.store(true, Ordering::Release);
                        continue;
                    }
                    last_frame = Some(rgba);
                    frames = frames.saturating_add(1);
                }
                RecordMsg::RepeatLast => {
                    if cap_reason.is_some() || pipe_err.is_some() {
                        continue;
                    }
                    let Some(buf) = last_frame.as_ref() else {
                        continue;
                    };
                    if let Err(err) = stdin.write_all(buf) {
                        pipe_err = Some(format!("ffmpeg stopped reading frames: {err}"));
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
                    && std::fs::metadata(&config.path)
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
        let final_bytes = std::fs::metadata(&config.path).map(|m| m.len()).unwrap_or(0);
        if final_bytes > config.max_bytes && cap_reason.is_none() {
            cap_reason = Some(RecordCapReason::MaxBytes);
        }

        let stop_reply = {
            let mut q = lock_queue(&shared.queue);
            q.worker_done = true;
            q.stop_reply.take()
        };
        done_guard.disarmed = true;

        if let Some(reply) = stop_reply {
            match (pipe_err, status_res) {
                (Some(err), _) => {
                    reply.send_err(ERR_RECORDING, err, Some(json!({ "window": window })));
                }
                (None, Err(err)) => {
                    reply.send_err(
                        ERR_RECORDING,
                        format!("failed waiting on ffmpeg: {err}"),
                        Some(json!({ "window": window })),
                    );
                }
                (None, Ok(status)) if !status.success() && frames > 0 => {
                    reply.send_err(
                        ERR_RECORDING,
                        format!("ffmpeg exited with {status}"),
                        Some(json!({ "window": window, "frames": frames })),
                    );
                }
                (None, Ok(_)) => {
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
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(unused_imports))]
#[cfg_attr(target_os = "android", allow(unused_imports))]
pub(crate) use native::{LiveRecorder, RecordFrameSink};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use native::check_output_target;