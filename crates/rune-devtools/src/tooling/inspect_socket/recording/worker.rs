//! Bounded off-UI-thread frame queue and `ffmpeg` encoder worker for live recordings.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use rune_json::json;

use super::{MAX_RECORD_FRAME_PIXELS, RECORD_QUEUE_DEPTH, RecordConfig};
use crate::frame::capture::FramePixels;
use crate::tooling::inspect_socket::protocol::ERR_RECORDING;
use crate::tooling::inspect_socket::transport::ReplyHandle;

#[doc(hidden)] pub mod run;

use run::run_worker;

#[doc(hidden)] pub enum RecordMsg {
    Frame(FramePixels),
    RepeatLast,
}

#[doc(hidden)] pub struct RecordQueue {
    frames: VecDeque<RecordMsg>,
    stop_requested: bool,
    stop_reply: Option<ReplyHandle>,
    worker_done: bool,
}

#[doc(hidden)] pub struct RecordShared {
    queue: Mutex<RecordQueue>,
    cvar: Condvar,
}

fn lock_queue(m: &Mutex<RecordQueue>) -> MutexGuard<'_, RecordQueue> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Off-UI-thread live recording handle owned per active recording session.
#[doc(hidden)] pub struct LiveRecorder {
    shared: Arc<RecordShared>,
    thread: Option<JoinHandle<()>>,
    stopped: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU64>,
    #[doc(hidden)] pub window: String,
    #[doc(hidden)] pub frame_interval: Duration,
}

impl LiveRecorder {
    /// Starts a live recording worker off the UI thread. `start_reply` is answered once
    /// target validation and `ffmpeg` launch complete.
    #[doc(hidden)] pub fn start(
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
    #[doc(hidden)] pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Clones a non-blocking frame sink suitable for `frame_captures` callbacks.
    #[doc(hidden)] pub fn frame_sender(&self) -> Option<RecordFrameSink> {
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
    #[doc(hidden)] pub fn repeat_last_frame(&self) {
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
    #[doc(hidden)] pub fn stop_async(mut self, reply: ReplyHandle) {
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
            reply.send_err(ERR_RECORDING, msg, Some(json!({ "window": &self.window })));
        }
    }

    /// Signals the worker to stop and detaches its handle without blocking the UI thread
    /// (used when a recorded window closes).
    #[doc(hidden)] pub fn stop_detached(&mut self) {
        self.stopped.store(true, Ordering::Release);
        {
            let mut q = lock_queue(&self.shared.queue);
            q.stop_requested = true;
            self.shared.cvar.notify_one();
        }
        drop(self.thread.take());
    }

    /// Stops and joins the worker synchronously (used on server shutdown / app exit).
    #[doc(hidden)] pub fn shutdown(&mut self) {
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
#[doc(hidden)] pub struct RecordFrameSink {
    shared: Arc<RecordShared>,
    stopped: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU64>,
}

impl RecordFrameSink {
    #[doc(hidden)] pub fn push(&self, pixels: FramePixels) {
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
