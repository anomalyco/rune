//! Pure-Rust dmabuf lifecycle state (downgrade signal, sample quarantine) and preroll downgrade
//! retry state machine for the Linux GStreamer backend.
//!
//! Kept free of `unsafe` and Linux-only FFI so every unit test runs on every host OS.

use super::super::MediaStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum consecutive preroll pull/downgrade retries before waiting for the next bus
/// `AsyncDone` renegotiation event.
pub(super) const PREROLL_DOWNGRADE_RETRIES: usize = 4;

/// Classification of a `Dmabuf::on_read` completion result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadCompletionKind {
    /// Vulkan provably finished reading/copying the dmabuf (`Ok(())`): safe to return the
    /// `GstSample` to the decoder's `GstBufferPool` immediately.
    Completed,
    /// Deferred Vulkan import failed before any GPU submission: safe to drop the `GstSample`
    /// immediately and downgrade the pipeline to system-memory caps.
    ImportFailed,
    /// GPU wait timed out, device was lost, or the read thread stopped while a GPU copy was in
    /// flight: quarantine the `GstSample` until the pipeline tears down to `GST_STATE_NULL` and
    /// immediately request downgrade to system-memory caps.
    IncompleteGpuRead,
}

/// Classifies a `Dmabuf::on_read` callback result into [`ReadCompletionKind`].
pub(super) fn classify_read_result(result: &Result<(), String>) -> ReadCompletionKind {
    match result {
        Ok(()) => ReadCompletionKind::Completed,
        Err(msg) if msg.starts_with("wait for the dmabuf copy:") => {
            ReadCompletionKind::IncompleteGpuRead
        }
        Err(_) => ReadCompletionKind::ImportFailed,
    }
}

struct QuarantineInner<T> {
    stopped: bool,
    samples: Vec<T>,
}

/// Per-pipeline dmabuf downgrade signal and live-pipeline sample quarantine.
///
/// Prevents a hardware decoder's `GstBufferPool` from overwriting any dmabuf whose GPU read timed
/// out or was abandoned during read-thread shutdown:
/// - Requests system-memory downgrade immediately upon the first timed-out/incomplete GPU read or
///   deferred Vulkan import failure so the pipeline stops producing new dmabuf frames.
/// - Retains every incomplete GPU-read sample in `quarantine` until [`Self::mark_pipeline_stopped`]
///   runs strictly after `GST_STATE_NULL`, never prematurely dropping/evicting an in-flight dmabuf
///   while the hardware decoder may still be active.
pub(super) struct DmabufLifecycle<T> {
    downgrade_requested: AtomicBool,
    quarantine: Mutex<QuarantineInner<T>>,
}

impl<T> Default for DmabufLifecycle<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> DmabufLifecycle<T> {
    pub(super) fn new() -> Self {
        Self {
            downgrade_requested: AtomicBool::new(false),
            quarantine: Mutex::new(QuarantineInner { stopped: false, samples: Vec::new() }),
        }
    }

    pub(super) fn request_downgrade(&self) {
        self.downgrade_requested.store(true, Ordering::Release);
    }

    pub(super) fn is_downgrade_requested(&self) -> bool {
        self.downgrade_requested.load(Ordering::Acquire)
    }

    /// Processes a completed, failed, or timed-out `Dmabuf::on_read` callback for `sample`.
    pub(super) fn handle_read_result(&self, sample: T, result: &Result<(), String>) {
        match classify_read_result(result) {
            ReadCompletionKind::Completed => drop(sample),
            ReadCompletionKind::ImportFailed => {
                self.request_downgrade();
                drop(sample);
            }
            ReadCompletionKind::IncompleteGpuRead => {
                self.request_downgrade();
                let released = {
                    let mut q = crate::lock::lock(&self.quarantine);
                    if q.stopped {
                        Some(sample)
                    } else {
                        q.samples.push(sample);
                        None
                    }
                };
                drop(released);
            }
        }
    }

    /// Called strictly AFTER the GStreamer pipeline has transitioned to `GST_STATE_NULL` so
    /// quarantined samples release only once the hardware decoder is stopped.
    pub(super) fn mark_pipeline_stopped(&self) {
        let drained = {
            let mut q = crate::lock::lock(&self.quarantine);
            q.stopped = true;
            std::mem::take(&mut q.samples)
        };
        drop(drained);
    }

    /// Permanently retains quarantined samples (and any late incomplete-read callbacks) when
    /// teardown could not confirm `GST_STATE_NULL`, so DMA-BUFs are never returned to a
    /// potentially still-running hardware decoder.
    pub(super) fn retain_unstopped(self: Arc<Self>) {
        std::mem::forget(self);
    }

    #[cfg(test)]
    pub(super) fn quarantined_len(&self) -> usize {
        crate::lock::lock(&self.quarantine).samples.len()
    }
}

/// Outcome of pulling a preroll video frame across a dmabuf-to-system-memory downgrade.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PrerollPullOutcome<T> {
    /// A usable video frame arrived (either directly or after downgrading to system memory).
    Ready(T),
    /// A dmabuf downgrade occurred and the replacement system-memory frame has not arrived yet:
    /// the caller must keep `ready == false` / `seeking == true` until renegotiation finishes.
    AwaitingRenegotiation,
    /// No preroll sample was produced (without a downgrade) or EOS ended the stream.
    Empty,
    /// Fatal decode or bus error aborted preroll.
    Error(String),
}

/// Pulls a preroll sample, automatically downgrading from dmabuf to system-memory caps and
/// retrying up to [`PREROLL_DOWNGRADE_RETRIES`] times until a replacement frame arrives, EOS or a
/// fatal error occurs, or renegotiation remains in flight.
///
/// Persists `*awaiting_cpu_replacement` across worker iterations:
/// - Stays `true` if a replacement pull times out (preventing premature ready/seek-clear on
///   subsequent `AsyncDone` messages while ensuring later iterations keep polling for the frame).
/// - Fails cleanly with [`PrerollPullOutcome::Error`] if `on_downgrade` (e.g. flushing reseek)
///   returns `Err`.
/// - Clears `*awaiting_cpu_replacement` only when a usable replacement frame arrives, EOS ends the
///   stream, or a fatal error occurs.
pub(super) fn pull_preroll_with_downgrade<C, S, T>(
    ctx: &mut C,
    awaiting_cpu_replacement: &mut bool,
    mut pull_next: impl FnMut(&mut C, bool) -> Option<S>,
    mut unpack: impl FnMut(&mut C, S) -> Result<Option<T>, String>,
    mut on_downgrade: impl FnMut(&mut C) -> Result<(), String>,
    mut check_bus_abort: impl FnMut(&mut C, bool) -> Option<Result<(), String>>,
) -> PrerollPullOutcome<T> {
    let mut downgrade_triggered = *awaiting_cpu_replacement;
    for attempt in 0..=PREROLL_DOWNGRADE_RETRIES {
        if let Some(abort) = check_bus_abort(ctx, *awaiting_cpu_replacement) {
            *awaiting_cpu_replacement = false;
            return match abort {
                Ok(()) => PrerollPullOutcome::Empty,
                Err(err) => PrerollPullOutcome::Error(err),
            };
        }
        let Some(sample) = pull_next(ctx, *awaiting_cpu_replacement) else {
            return if *awaiting_cpu_replacement {
                PrerollPullOutcome::AwaitingRenegotiation
            } else {
                PrerollPullOutcome::Empty
            };
        };
        match unpack(ctx, sample) {
            Ok(Some(frame)) => {
                *awaiting_cpu_replacement = false;
                return PrerollPullOutcome::Ready(frame);
            }
            Ok(None) => {
                *awaiting_cpu_replacement = true;
                if !downgrade_triggered {
                    downgrade_triggered = true;
                    if let Err(err) = on_downgrade(ctx) {
                        *awaiting_cpu_replacement = false;
                        return PrerollPullOutcome::Error(err);
                    }
                }
                if attempt == PREROLL_DOWNGRADE_RETRIES {
                    return PrerollPullOutcome::AwaitingRenegotiation;
                }
            }
            Err(err) => {
                *awaiting_cpu_replacement = false;
                return PrerollPullOutcome::Error(err);
            }
        }
    }
    PrerollPullOutcome::AwaitingRenegotiation
}

/// Which `appsink` pull entry point supplies the replacement system-memory frame after a dmabuf
/// downgrade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReplacementPullQueue {
    /// Paused / initial preroll: pull from `appsink_try_pull_preroll`.
    Preroll,
    /// Active playback (`GST_STATE_PLAYING`): pull from `appsink_try_pull_sample` so a replacement
    /// CPU frame arriving on the regular sample queue never stalls behind preroll.
    Sample,
}

/// Selects the `appsink` pull queue for the current playback state.
#[inline]
pub(super) const fn replacement_pull_queue(applied_playing: bool) -> ReplacementPullQueue {
    if applied_playing { ReplacementPullQueue::Sample } else { ReplacementPullQueue::Preroll }
}

/// Whether a live-pull dmabuf downgrade must persist `awaiting_cpu_replacement = true` so
/// `AsyncDone` cannot prematurely clear `seeking` (for both paused and playing seeks) before the
/// replacement system-memory frame lands.
#[inline]
pub(super) const fn should_await_replacement_on_live_downgrade(seeking: bool) -> bool {
    seeking
}

/// Shared handle to a [`MediaStream`] captured by GStreamer signal closures (`source-setup`,
/// `need-data`, `seek-data`) and owned by `GstPipeline`.
///
/// Clearing the slot during teardown drops the backing stream deterministically even if `playbin`
/// stays alive while an audio sink blocks inside `set_state(Null)`.
#[derive(Clone)]
pub(super) struct MediaStreamSlot(Arc<Mutex<Option<MediaStream>>>);

impl MediaStreamSlot {
    pub(super) fn new(stream: MediaStream) -> Self {
        Self(Arc::new(Mutex::new(Some(stream))))
    }

    pub(super) fn get(&self) -> Option<MediaStream> {
        crate::lock::lock(&self.0).clone()
    }

    /// Clears the slot and drops any previously held [`MediaStream`] outside the mutex lock.
    pub(super) fn clear(&self) {
        let prev = crate::lock::lock(&self.0).take();
        drop(prev);
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::{DmabufLifecycle, MediaStreamSlot};
    use crate::video::MediaStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn clear_drops_backing_stream_while_signal_closure_clones_stay_alive() {
        let bytes: Arc<[u8]> = Arc::from(&b"ftypmp42"[..]);
        let stream = MediaStream::from_bytes(Arc::clone(&bytes), "video/mp4", "mp4");
        assert_eq!(Arc::strong_count(&bytes), 2);

        let pipeline_slot = MediaStreamSlot::new(stream);
        let source_setup_slot = pipeline_slot.clone();
        let appsrc_feed_slot = source_setup_slot.clone();
        assert_eq!(Arc::strong_count(&bytes), 2);
        assert!(source_setup_slot.get().is_some());

        pipeline_slot.clear();
        assert_eq!(Arc::strong_count(&bytes), 1, "clear must drop MediaStream immediately");
        assert!(source_setup_slot.get().is_none());
        assert!(appsrc_feed_slot.get().is_none());
    }

    #[test]
    fn retain_unstopped_keeps_quarantined_and_late_samples_alive() {
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let lc = Arc::new(DmabufLifecycle::new());
        let late_ref = Arc::clone(&lc);
        lc.handle_read_result(
            DropCounter(Arc::clone(&dropped)),
            &Err("wait for the dmabuf copy: timed out".into()),
        );
        assert_eq!(lc.quarantined_len(), 1);

        lc.retain_unstopped();
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        late_ref.handle_read_result(
            DropCounter(Arc::clone(&dropped)),
            &Err("wait for the dmabuf copy: device lost".into()),
        );
        assert_eq!(late_ref.quarantined_len(), 2);
        drop(late_ref);
        assert_eq!(
            dropped.load(Ordering::SeqCst),
            0,
            "retain_unstopped must keep quarantined and late samples alive",
        );
    }
}
