//! Bounded off-UI-thread writer for `--inspect-socket` `snap` PNGs and `capture.save` `.runecap`
//! bundles, using race-free guarded file writes and explicit non-hanging shutdown.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use rune_json::json;

#[cfg(any(unix, windows))]
use super::protocol::ERR_CAPTURE;
use super::protocol::{ERR_OVERLOADED, ERR_SHUTDOWN};
#[cfg(any(unix, windows))]
use super::recording::{check_output_target_for, write_guarded_file};
use super::transport::ReplyHandle;
use crate::frame::capture::FramePixels;

/// Maximum queued snapshot / capture jobs awaiting background encoding and disk write.
const MAX_WRITER_QUEUE: usize = 32;
/// Maximum time [`SnapWriterHandle::shutdown`] waits for the writer thread to finish its current
/// write before detaching so app exit never hangs on slow or stalled storage.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
const WRITER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Off-UI-thread PNG encoding and file-write job queued by `snap`.
#[doc(hidden)] pub struct SnapWriteJob {
    #[doc(hidden)] pub window: String,
    #[doc(hidden)] pub frame: u64,
    #[doc(hidden)] pub path: PathBuf,
    #[doc(hidden)] pub pixels: FramePixels,
    #[doc(hidden)] pub reply: ReplyHandle,
}

/// Off-UI-thread `.runecap` encode (JSON + BLAKE3 + byte-budget trim) and file-write job
/// queued by `capture.save`.
#[doc(hidden)] pub struct CaptureWriteJob {
    #[doc(hidden)] pub window: String,
    #[doc(hidden)] pub frame: u64,
    #[doc(hidden)] pub revision: u64,
    #[doc(hidden)] pub path: PathBuf,
    #[doc(hidden)] pub max_bytes: usize,
    #[doc(hidden)] pub capture: Box<crate::rewind::capture::Runecap>,
    #[doc(hidden)] pub reply: ReplyHandle,
}

#[doc(hidden)] pub enum WriterJob {
    Snap(SnapWriteJob),
    Capture(CaptureWriteJob),
}

#[doc(hidden)] pub struct WriterQueue {
    jobs: VecDeque<WriterJob>,
    stopped: bool,
    finished: bool,
}

#[doc(hidden)] pub struct WriterShared {
    queue: Mutex<WriterQueue>,
    cvar: Condvar,
    done_cvar: Condvar,
}

fn lock_queue(m: &Mutex<WriterQueue>) -> MutexGuard<'_, WriterQueue> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Background handle that encodes captured RGBA8 frames as PNG and writes `.runecap` bundles
/// to disk off the UI thread.
#[derive(Clone)]
#[doc(hidden)] pub struct SnapWriter {
    shared: Arc<WriterShared>,
}

impl SnapWriter {
    #[doc(hidden)] pub fn submit(&self, job: SnapWriteJob) {
        let reject = {
            let mut q = lock_queue(&self.shared.queue);
            if q.stopped {
                Some((job, ERR_SHUTDOWN, "snapshot writer is shutting down"))
            } else if q.jobs.len() >= MAX_WRITER_QUEUE {
                Some((job, ERR_OVERLOADED, "snapshot writer queue is full"))
            } else {
                q.jobs.push_back(WriterJob::Snap(job));
                self.shared.cvar.notify_one();
                None
            }
        };
        if let Some((job, code, msg)) = reject {
            let frame = job.frame;
            let window = job.window;
            job.reply
                .send_err(code, msg, Some(json!({ "frame": frame, "window": window })));
        }
    }

    #[doc(hidden)] pub fn submit_capture(&self, job: CaptureWriteJob) {
        let reject = {
            let mut q = lock_queue(&self.shared.queue);
            if q.stopped {
                Some((job, ERR_SHUTDOWN, "capture writer is shutting down"))
            } else if q.jobs.len() >= MAX_WRITER_QUEUE {
                Some((job, ERR_OVERLOADED, "capture writer queue is full"))
            } else {
                q.jobs.push_back(WriterJob::Capture(job));
                self.shared.cvar.notify_one();
                None
            }
        };
        if let Some((job, code, msg)) = reject {
            let frame = job.frame;
            let window = job.window;
            job.reply
                .send_err(code, msg, Some(json!({ "frame": frame, "window": window })));
        }
    }
}

/// Server-owned lifecycle handle for the background writer thread.
///
/// Signals shutdown explicitly via `WriterQueue::stopped` + `Condvar` rather than waiting for all
/// cloned [`SnapWriter`] handles to drop, preventing deadlocks when a parked capture callback or
/// test handle still owns a clone.
#[doc(hidden)] pub struct SnapWriterHandle {
    shared: Arc<WriterShared>,
    thread: Option<JoinHandle<()>>,
}

impl SnapWriterHandle {
    #[doc(hidden)] pub fn writer(&self) -> SnapWriter {
        SnapWriter {
            shared: Arc::clone(&self.shared),
        }
    }

    #[doc(hidden)] pub fn shutdown(&mut self) {
        let finished = {
            let mut q = lock_queue(&self.shared.queue);
            q.stopped = true;
            self.shared.cvar.notify_all();
            let (guard, _) = self
                .shared
                .done_cvar
                .wait_timeout_while(q, WRITER_SHUTDOWN_TIMEOUT, |q| !q.finished)
                .unwrap_or_else(|e| e.into_inner());
            guard.finished
        };
        if let Some(handle) = self.thread.take()
            && finished
        {
            handle.join().ok();
        }
    }
}

impl Drop for SnapWriterHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(any(unix, windows))]
#[doc(hidden)] pub struct WriterDoneGuard {
    shared: Arc<WriterShared>,
}

#[cfg(any(unix, windows))]
impl Drop for WriterDoneGuard {
    fn drop(&mut self) {
        let mut q = lock_queue(&self.shared.queue);
        q.finished = true;
        self.shared.done_cvar.notify_all();
    }
}

#[cfg(any(unix, windows))]
#[doc(hidden)] pub fn spawn_snap_writer() -> Result<SnapWriterHandle, String> {
    let shared = Arc::new(WriterShared {
        queue: Mutex::new(WriterQueue {
            jobs: VecDeque::with_capacity(MAX_WRITER_QUEUE),
            stopped: false,
            finished: false,
        }),
        cvar: Condvar::new(),
        done_cvar: Condvar::new(),
    });
    let worker_shared = Arc::clone(&shared);
    let handle = std::thread::Builder::new()
        .name("rune-inspect-snap".into())
        .spawn(move || run_writer_loop(worker_shared))
        .map_err(|err| format!("failed to start inspect snapshot thread: {err}"))?;
    Ok(SnapWriterHandle {
        shared,
        thread: Some(handle),
    })
}

#[cfg(any(unix, windows))]
fn run_writer_loop(shared: Arc<WriterShared>) {
    let _done = WriterDoneGuard {
        shared: Arc::clone(&shared),
    };
    loop {
        let next = {
            let mut q = lock_queue(&shared.queue);
            loop {
                if q.stopped {
                    let cancelled: Vec<WriterJob> = q.jobs.drain(..).collect();
                    break Err(cancelled);
                }
                if let Some(job) = q.jobs.pop_front() {
                    break Ok(job);
                }
                q = shared.cvar.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let job = match next {
            Ok(job) => job,
            Err(cancelled) => {
                for pending in cancelled {
                    match pending {
                        WriterJob::Snap(job) => job.reply.send_err(
                            ERR_SHUTDOWN,
                            "inspector socket shutting down",
                            Some(json!({ "frame": job.frame, "window": job.window })),
                        ),
                        WriterJob::Capture(job) => job.reply.send_err(
                            ERR_SHUTDOWN,
                            "inspector socket shutting down",
                            Some(json!({
                                "frame": job.frame,
                                "revision": job.revision,
                                "window": job.window,
                            })),
                        ),
                    }
                }
                return;
            }
        };

        match job {
            WriterJob::Snap(job) => handle_snap_job(job),
            WriterJob::Capture(job) => handle_capture_job(job),
        }
    }
}

#[cfg(any(unix, windows))]
fn handle_snap_job(job: SnapWriteJob) {
    let meta = json!({ "frame": job.frame, "window": &job.window });
    if let Err(err) = check_output_target_for(&job.path, "snap") {
        job.reply.send_err(ERR_CAPTURE, err, Some(meta));
        return;
    }
    match job.pixels.to_png() {
        Some(png) => match write_guarded_file(&job.path, &png, "snap") {
            Ok(()) => job.reply.send_ok(json!({
                "frame": job.frame,
                "window": job.window,
                "path": job.path.to_string_lossy(),
                "width": job.pixels.width,
                "height": job.pixels.height,
                "scale": job.pixels.scale,
                "bytes": png.len(),
            })),
            Err(err) => job.reply.send_err(ERR_CAPTURE, err, Some(meta)),
        },
        None => job.reply.send_err(
            ERR_CAPTURE,
            "failed to encode captured frame as PNG",
            Some(meta),
        ),
    }
}

#[cfg(any(unix, windows))]
fn handle_capture_job(mut job: CaptureWriteJob) {
    let meta = json!({
        "frame": job.frame,
        "revision": job.revision,
        "window": &job.window,
    });
    if let Err(err) = check_output_target_for(&job.path, "capture.save") {
        job.reply.send_err(ERR_CAPTURE, err, Some(meta));
        return;
    }
    match crate::rewind::capture::encode_runecap(&mut job.capture, job.max_bytes) {
        Ok(bytes) => match write_guarded_file(&job.path, &bytes, "capture.save") {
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
                    "privacyMode": &job.capture.privacy.mode,
                    "exactReplaySupported": false,
                }));
            }
            Err(err) => job.reply.send_err(ERR_CAPTURE, err, Some(meta)),
        },
        Err(err) => job.reply.send_err(ERR_CAPTURE, err.to_string(), Some(meta)),
    }
}
