//! Pure-Rust dmabuf lifecycle state (downgrade signal, sample quarantine) and preroll downgrade
//! retry state machine for the Linux GStreamer backend.
//!
//! Kept free of `unsafe` and Linux-only FFI so every unit test runs on every host OS.

use super::super::{MediaSource, MediaStream};
use super::gpu::{RenderGpuInfo, prefers_playbin};
use super::state::ResolvedSource;
use rune_core::time::Instant;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
pub(crate) struct DmabufLifecycle<T> {
    downgrade_requested: AtomicBool,
    quarantine: Mutex<QuarantineInner<T>>,
}

impl<T> Default for DmabufLifecycle<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> DmabufLifecycle<T> {
    pub(crate) fn new() -> Self {
        Self {
            downgrade_requested: AtomicBool::new(false),
            quarantine: Mutex::new(QuarantineInner { stopped: false, samples: Vec::new() }),
        }
    }

    pub(crate) fn request_downgrade(&self) {
        self.downgrade_requested.store(true, Ordering::Release);
    }

    pub(crate) fn is_downgrade_requested(&self) -> bool {
        self.downgrade_requested.load(Ordering::Acquire)
    }

    /// Processes a completed, failed, or timed-out `Dmabuf::on_read` callback for `sample`.
    pub(crate) fn handle_read_result(&self, sample: T, result: &Result<(), String>) {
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
    pub(crate) fn mark_pipeline_stopped(&self) {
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
    pub(crate) fn retain_unstopped(self: Arc<Self>) {
        std::mem::forget(self);
    }

    #[cfg(test)]
    pub(crate) fn quarantined_len(&self) -> usize {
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
pub(super) struct MediaStreamSlot(Arc<Mutex<Option<MediaStream>>>, crate::video::ReadCancel);

impl MediaStreamSlot {
    pub(super) fn new(stream: MediaStream) -> Self {
        Self(Arc::new(Mutex::new(Some(stream))), crate::video::ReadCancel::new())
    }

    pub(super) fn get(&self) -> Option<MediaStream> {
        crate::lock::lock(&self.0).clone()
    }

    pub(super) fn cancel(&self) -> &crate::video::ReadCancel {
        &self.1
    }

    /// Cancels in-flight reads, clears the slot, and drops any held [`MediaStream`] unlocked.
    pub(super) fn clear(&self) {
        self.1.cancel();
        let prev = crate::lock::lock(&self.0).take();
        drop(prev);
    }
}

/// Default read size in bytes when GStreamer's `appsrc` `need-data` passes `length == 0`.
pub(super) const APPSRC_DEFAULT_CHUNK: usize = 64 * 1024;
/// Upper bound in bytes for a single `appsrc` `need-data` read.
pub(super) const APPSRC_MAX_CHUNK: usize = 256 * 1024;

/// Computes the byte count to read for an `appsrc` `need-data` request.
///
/// Uses [`APPSRC_DEFAULT_CHUNK`] when `length == 0`, and otherwise preserves small requests
/// (such as 8–16 byte MP4 box headers pulled by `qtdemux` in random-access mode) capped at
/// [`APPSRC_MAX_CHUNK`].
#[inline]
pub(super) fn appsrc_read_len(length: std::ffi::c_uint) -> usize {
    if length == 0 {
        APPSRC_DEFAULT_CHUNK
    } else {
        (length as usize).min(APPSRC_MAX_CHUNK)
    }
}

/// Playbin factory selection policy when constructing a Linux GStreamer pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlaybinChoice {
    /// Default selection ([`prefers_playbin`]).
    Default,
    /// Prefer `playbin` (`uridecodebin`/`decodebin`) over `playbin3` (`uridecodebin3`/
    /// `decodebin3`), falling back to `playbin3` only if `playbin` is unavailable. Used when
    /// rebuilding a stalled local preroll to sidestep the `uridecodebin3`/`decodebin3` activation
    /// race (GStreamer #5450).
    PreferPlaybin,
}

/// Resolves whether pipeline construction should try `playbin` before `playbin3`.
#[inline]
pub(super) fn should_use_playbin(
    choice: PlaybinChoice,
    gpu: Option<&RenderGpuInfo>,
    skip_audio: bool,
) -> bool {
    match choice {
        PlaybinChoice::Default => prefers_playbin(gpu, skip_audio),
        PlaybinChoice::PreferPlaybin => true,
    }
}

/// Maximum time headless `probe` / `decode` waits for GStreamer preroll or seek completion.
pub(super) const STILL_TIMEOUT: Duration = Duration::from_secs(15);

/// Quiet bus-silence duration on a local, seekable source (`file://` or `appsrc://`) before
/// tearing down and rebuilding the pipeline once with [`PlaybinChoice::PreferPlaybin`].
///
/// Measured from the start of preroll and reset whenever a bus message arrives on the current
/// pipeline (`PrerollWatch::note_bus_activity`), so a slow but actively progressing open under
/// load is not torn down early, while a wedged `playbin3` pipeline that falls silent after
/// `decodebin3` reaches `PAUSED` (GStreamer #5450) recovers after 4 s inside both headless
/// `STILL_TIMEOUT` (15 s) and live `LOAD_PATIENCE` (30 s). Uses the same 4 s grace duration as
/// `macos::playback::MAX_PREROLL_GRACE`.
pub(super) const LOCAL_PREROLL_RETRY_AFTER: Duration = Duration::from_secs(4);

/// Error reported when a GStreamer pipeline does not finish prerolling within its deadline.
pub(super) const PREROLL_TIMEOUT_ERROR: &str = "timed out waiting for GStreamer preroll";

/// Returns `true` for local, seekable sources (`appsrc://` in-memory streams and local `file://`
/// URIs) that can safely rebuild a fresh GStreamer pipeline on a preroll stall.
pub(super) fn is_local_seekable_source(source: &ResolvedSource) -> bool {
    match source {
        ResolvedSource::AppSrc(stream) => !stream.is_live(),
        ResolvedSource::Uri(uri) => {
            uri.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
        }
    }
}

/// Returns `true` when a stalled preroll should schedule a single `playbin` retry: only for
/// local, seekable sources whose initial pipeline actually instantiated `playbin3` (rebuilding a
/// pipeline that already used `playbin` cannot sidestep GStreamer #5450).
#[inline]
pub(super) const fn can_retry_stalled_preroll(local_seekable: bool, used_playbin3: bool) -> bool {
    local_seekable && used_playbin3
}

/// Action returned by [`PrerollWatch::poll`] while awaiting GStreamer preroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrerollAction {
    /// Continue polling the pipeline bus.
    Wait,
    /// Tear down the stalled pipeline and rebuild it once with [`PlaybinChoice::PreferPlaybin`].
    RetryWithPlaybin,
    /// Overall preroll deadline elapsed; fail cleanly.
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrerollPhase {
    /// Initial attempt on a local, seekable source: eligible to rebuild once at `retry_at`.
    FirstRetryable { retry_at: Instant, deadline: Instant },
    /// Initial (and only) attempt on a remote/non-local source, post-`AsyncDone` dmabuf
    /// renegotiation, or a timeout shorter than [`LOCAL_PREROLL_RETRY_AFTER`].
    SingleAttempt { deadline: Instant },
    /// Rebuilt retry pipeline; fails at `deadline` with no further rebuilds.
    Retried { deadline: Instant },
    /// Overall deadline elapsed.
    TimedOut,
}

/// Pure-Rust preroll deadline and single-retry state machine shared by headless `StillDecoder`
/// and the live GStreamer playback worker (initial preroll and unpark/reopen preroll).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PrerollWatch {
    phase: PrerollPhase,
}

impl PrerollWatch {
    /// Starts watching preroll from `now` with overall budget `timeout`.
    ///
    /// Pass `retry_playbin3 = true` only when [`can_retry_stalled_preroll`] holds (a local,
    /// seekable source whose first pipeline used `playbin3`).
    pub(super) fn start(now: Instant, timeout: Duration, retry_playbin3: bool) -> Self {
        let deadline = now + timeout;
        let phase = if retry_playbin3 && LOCAL_PREROLL_RETRY_AFTER < timeout {
            PrerollPhase::FirstRetryable { retry_at: now + LOCAL_PREROLL_RETRY_AFTER, deadline }
        } else {
            PrerollPhase::SingleAttempt { deadline }
        };
        Self { phase }
    }

    /// Returns the [`PlaybinChoice`] for the current preroll attempt.
    pub(super) const fn playbin_choice(&self) -> PlaybinChoice {
        match self.phase {
            PrerollPhase::FirstRetryable { .. } | PrerollPhase::SingleAttempt { .. } => {
                PlaybinChoice::Default
            }
            PrerollPhase::Retried { .. } | PrerollPhase::TimedOut => PlaybinChoice::PreferPlaybin,
        }
    }

    /// Advances the quiet-stall retry threshold after a bus message arrives on the current
    /// pipeline, without extending the overall `deadline`.
    pub(super) fn note_bus_activity(&mut self, now: Instant) {
        if let PrerollPhase::FirstRetryable { retry_at, .. } = &mut self.phase {
            *retry_at = (*retry_at).max(now + LOCAL_PREROLL_RETRY_AFTER);
        }
    }

    /// Prevents rebuilding the pipeline once `AsyncDone` has already arrived (for example while
    /// awaiting a post-downgrade CPU video frame), while preserving the overall `deadline`.
    pub(super) fn disarm_retry(&mut self) {
        if let PrerollPhase::FirstRetryable { deadline, .. } = self.phase {
            self.phase = PrerollPhase::SingleAttempt { deadline };
        }
    }

    /// Returns `true` once `now` has strictly passed the overall preroll deadline, without
    /// advancing the retry phase.
    pub(super) fn is_past_deadline(&self, now: Instant) -> bool {
        match self.phase {
            PrerollPhase::FirstRetryable { deadline, .. }
            | PrerollPhase::SingleAttempt { deadline }
            | PrerollPhase::Retried { deadline } => now > deadline,
            PrerollPhase::TimedOut => true,
        }
    }

    /// Evaluates the watchdog at `now`, advancing into `Retried` or `TimedOut` when due.
    pub(super) fn poll(&mut self, now: Instant) -> PrerollAction {
        match self.phase {
            PrerollPhase::FirstRetryable { retry_at, deadline } => {
                if now > deadline {
                    self.phase = PrerollPhase::TimedOut;
                    PrerollAction::TimedOut
                } else if now >= retry_at {
                    self.phase = PrerollPhase::Retried { deadline };
                    PrerollAction::RetryWithPlaybin
                } else {
                    PrerollAction::Wait
                }
            }
            PrerollPhase::SingleAttempt { deadline } | PrerollPhase::Retried { deadline } => {
                if now > deadline {
                    self.phase = PrerollPhase::TimedOut;
                    PrerollAction::TimedOut
                } else {
                    PrerollAction::Wait
                }
            }
            PrerollPhase::TimedOut => PrerollAction::TimedOut,
        }
    }
}

/// Maximum number of queued GStreamer bus messages drained in one live-worker batch before
/// returning to check `stop`, commands, and the preroll watchdog.
pub(super) const BUS_DRAIN_BATCH_LIMIT: usize = 64;

/// Chooses `(playbin_choice, fresh_preroll_at)` when reopening a live worker pipeline for an
/// output-device switch.
///
/// While an open or reopen is still prerolling with an active [`PrerollWatch`], the existing
/// deadline, retry allowance, and `playbin` choice are preserved (`fresh_preroll_at = None`) so
/// repeated device changes cannot extend the overall preroll budget or re-arm a spent retry.
/// Once ready (not prerolling), a fresh watch begins at `now`.
pub(super) fn device_switch_preroll(
    is_prerolling: bool,
    current: Option<&PrerollWatch>,
    now: Instant,
) -> (PlaybinChoice, Option<Instant>) {
    if is_prerolling && let Some(watch) = current {
        (watch.playbin_choice(), None)
    } else {
        (PlaybinChoice::Default, Some(now))
    }
}

/// Pops and handles at most `limit` queued bus events, yielding early when `should_stop` reports
/// a shutdown or elapsed preroll deadline, or returning immediately when `on_event` yields `Some`.
pub(super) fn drain_bus_bounded<C, E, R>(
    ctx: &mut C,
    limit: usize,
    mut pop: impl FnMut(&mut C) -> Option<E>,
    mut should_stop: impl FnMut(&mut C) -> bool,
    mut on_event: impl FnMut(&mut C, E) -> Option<R>,
) -> Option<R> {
    for _ in 0..limit {
        if should_stop(ctx) {
            break;
        }
        let ev = pop(ctx)?;
        if let Some(outcome) = on_event(ctx, ev) {
            return Some(outcome);
        }
    }
    None
}

/// Bus events relevant to headless `StillDecoder::open` preroll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StillPrerollEvent {
    AsyncDone,
    Error(String),
    StreamCollection { has_audio: bool },
    Other,
}

/// Drives synchronous headless preroll (`StillDecoder::open`) with [`PrerollWatch`]:
/// rebuilds once with [`PlaybinChoice::PreferPlaybin`] on a stalled local, seekable `playbin3`
/// pipeline (dropping the stalled pipeline before constructing its replacement and resetting
/// `stream_has_audio`), skips retrying if the initial pipeline already used `playbin`, fails
/// immediately on pipeline/bus errors, and bounds total wait to `timeout`.
pub(super) fn drive_still_preroll<P>(
    timeout: Duration,
    local_seekable: bool,
    mut now: impl FnMut() -> Instant,
    mut build_and_pause: impl FnMut(PlaybinChoice) -> Result<(P, bool), String>,
    mut poll_bus: impl FnMut(&P) -> Option<StillPrerollEvent>,
) -> Result<(P, Option<bool>), String> {
    let start = now();
    let (mut pipe, used_playbin3) = build_and_pause(PlaybinChoice::Default)?;
    let mut watch =
        PrerollWatch::start(start, timeout, can_retry_stalled_preroll(local_seekable, used_playbin3));
    loop {
        let mut stream_has_audio = None;
        loop {
            if let Some(ev) = poll_bus(&pipe) {
                match ev {
                    StillPrerollEvent::AsyncDone => return Ok((pipe, stream_has_audio)),
                    StillPrerollEvent::Error(message) => return Err(message),
                    StillPrerollEvent::StreamCollection { has_audio } => {
                        stream_has_audio = Some(has_audio);
                        watch.note_bus_activity(now());
                    }
                    StillPrerollEvent::Other => {
                        watch.note_bus_activity(now());
                    }
                }
            }
            match watch.poll(now()) {
                PrerollAction::Wait => {}
                PrerollAction::RetryWithPlaybin => {
                    drop(pipe);
                    let (rebuilt, _) = build_and_pause(watch.playbin_choice())?;
                    pipe = rebuilt;
                    break;
                }
                PrerollAction::TimedOut => return Err(PREROLL_TIMEOUT_ERROR.into()),
            }
        }
    }
}

/// Minimum stall window before a playing non-file Linux stream with no new samples or position
/// progress is reported as buffering.
pub(super) const MIN_STALL_WAIT: Duration = Duration::from_millis(350);

/// Returns `true` when `source` refers to a local filesystem path or `file://` URL.
///
/// Remote URLs and caller-supplied [`MediaSource::Stream`] byte streams return `false` because
/// their reads can block waiting for more bytes.
pub(super) fn is_local_file_media_source(source: &MediaSource) -> bool {
    match source {
        MediaSource::File(_) => true,
        MediaSource::Url(url) => url
            .trim()
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://")),
        MediaSource::Stream(_) => false,
    }
}

/// Returns `true` when a GStreamer `GST_MESSAGE_BUFFERING` percentage indicates active buffering.
#[inline]
pub(super) const fn is_buffering_percent(percent: i32) -> bool {
    percent < 100
}

/// Snapshot of Linux GStreamer worker state used to classify `Player::is_buffering`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BufferingInput {
    pub(super) has_error: bool,
    pub(super) eos: bool,
    pub(super) ready: bool,
    pub(super) reopening: bool,
    pub(super) undrawn_paused: bool,
    pub(super) local_file: bool,
    pub(super) seeking: bool,
    pub(super) gst_buffering: bool,
    pub(super) stalled: bool,
}

/// Classifies whether an actively playing Linux GStreamer worker is waiting for media data.
///
/// Returns `false` on error, EOS, or while a muted video is intentionally auto-paused because it
/// is undrawn. Otherwise returns `true` while prerolling or reopening, while GStreamer reports
/// `GST_MESSAGE_BUFFERING` below 100%, while a non-file seek is in flight, or while a non-file
/// stream has stalled with no new samples or position progress.
pub(super) const fn classify_buffering(input: BufferingInput) -> bool {
    if input.has_error || input.eos || input.undrawn_paused {
        return false;
    }
    !input.ready
        || input.reopening
        || input.gst_buffering
        || (!input.local_file && (input.seeking || input.stalled))
}

/// Computes how long an active non-file Linux stream may go without new output before reporting a
/// buffering stall. Scales with nominal video frame duration and playback rate so low-fps clips do
/// not falsely report buffering between frames.
pub(super) fn stall_threshold(frame_duration: Option<f64>, rate: f32) -> Duration {
    let step = frame_duration
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(crate::video::DEFAULT_FRAME);
    let speed = if rate.is_finite() && rate > 0.01 { f64::from(rate) } else { 1.0 };
    let secs = (step * 2.0 / speed + 0.25).clamp(MIN_STALL_WAIT.as_secs_f64(), 10.0);
    Duration::from_secs_f64(secs)
}

/// Tracks steady-state output progress on a playing non-file Linux GStreamer pipeline so a stream
/// that runs dry without emitting `GST_MESSAGE_BUFFERING` still reports buffering.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct StallWatch {
    last_progress_at: Option<Instant>,
    last_position: Option<f64>,
    stalled: bool,
}

impl StallWatch {
    pub(super) fn reset(&mut self) {
        self.last_progress_at = None;
        self.last_position = None;
        self.stalled = false;
    }

    /// Records a newly produced sample; returns `true` if this cleared a prior stall.
    pub(super) fn note_sample(&mut self, now: Instant) -> bool {
        self.last_progress_at = Some(now);
        let was = self.stalled;
        self.stalled = false;
        was
    }

    /// Records a queried playback position (for audio); returns `true` if stall state flipped.
    pub(super) fn note_position(&mut self, pos: f64, now: Instant, threshold: Duration) -> bool {
        let advanced =
            self.last_position.is_none_or(|prev| pos > prev + 1e-3 || pos + 0.05 < prev);
        if advanced {
            self.last_position = Some(pos);
            return self.note_sample(now);
        }
        self.poll_idle(now, threshold)
    }

    /// Polls after an idle interval with no new sample; returns `true` on entering a stall.
    pub(super) fn poll_idle(&mut self, now: Instant, threshold: Duration) -> bool {
        let since = *self.last_progress_at.get_or_insert(now);
        if !self.stalled && now.saturating_duration_since(since) >= threshold {
            self.stalled = true;
            true
        } else {
            false
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) const fn is_stalled(&self) -> bool {
        self.stalled
    }
}

/// Outcome of a UI `note_pulled` call against parked and undrawn worker flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PullWake {
    /// Worker stays asleep or is already running normally.
    None,
    /// Wake the worker to resume an undrawn-paused, suppressed, or playing parked pipeline.
    Wake,
    /// Enqueue an exact seek to the current position and wake the worker to restore a paused
    /// frame that `ParkToNull` dropped before it was drawn.
    RestoreParkedFrame,
}

/// Decides whether `note_pulled` should wake the worker or enqueue a restore seek for a paused
/// frame dropped during `ParkToNull`. Always consumes `parked_undrawn`.
#[inline]
pub(super) fn decide_pull_wake(
    parked_undrawn: &mut bool,
    undrawn_suppressed: &mut bool,
    undrawn_paused: bool,
    parked: bool,
    want_playing: bool,
    has_pending_seek: bool,
    has_error: bool,
) -> PullWake {
    let restore =
        std::mem::take(parked_undrawn) && !want_playing && !has_pending_seek && !has_error;
    let wake = *undrawn_suppressed || undrawn_paused || (parked && want_playing);
    if wake {
        *undrawn_suppressed = false;
    }
    if restore {
        PullWake::RestoreParkedFrame
    } else if wake {
        PullWake::Wake
    } else {
        PullWake::None
    }
}

/// Tracks a single in-flight video seek that has not yet yielded a frame so it can be retried once
/// if a decoder (such as OpenH264 after EOS) finishes the first flushing seek with EOS or an empty
/// paused preroll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SeekRetry<T> {
    #[default]
    Idle,
    Armed(T),
}

impl<T> SeekRetry<T> {
    pub(super) fn arm(&mut self, seek: T, allow: bool) {
        *self = if allow { Self::Armed(seek) } else { Self::Idle };
    }

    pub(super) fn clear(&mut self) {
        *self = Self::Idle;
    }

    pub(super) fn take_on_eos(&mut self) -> Option<T> {
        match std::mem::replace(self, Self::Idle) {
            Self::Armed(seek) => Some(seek),
            Self::Idle => None,
        }
    }

    pub(super) fn take_on_empty_preroll(&mut self, applied_playing: bool) -> Option<T> {
        if applied_playing { None } else { self.take_on_eos() }
    }
}

/// Runs a flushing seek and pulls its preroll sample, repeating the seek once if the first preroll
/// is empty (for decoders such as OpenH264 that reset on the first seek after EOS).
pub(super) fn seek_preroll_with_retry<T>(
    mut seek: impl FnMut() -> Result<(), String>,
    mut pull_preroll: impl FnMut() -> Option<T>,
) -> Result<Option<T>, String> {
    seek()?;
    if let Some(sample) = pull_preroll() {
        return Ok(Some(sample));
    }
    seek()?;
    Ok(pull_preroll())
}

/// Bus events relevant to headless `StillDecoder::scan_until`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StillScanEvent {
    Eos,
    Error(String),
    Other,
}

/// Scans decoded samples forward up to `max_time`, draining any samples already queued in
/// `appsink` after `StillScanEvent::Eos` (with a zero-timeout pull) before returning.
pub(super) fn drive_still_scan<F>(
    max_scan: usize,
    max_time: f64,
    pull_timeout_ns: u64,
    current: &mut Option<(f64, F)>,
    next: &mut Option<(f64, F)>,
    mut pop_bus: impl FnMut() -> Option<StillScanEvent>,
    mut pull_frame: impl FnMut(u64) -> Result<Option<(f64, F)>, String>,
) -> Result<(), String> {
    let shows = |t: f64| t <= max_time + 1e-6;
    let mut eos = false;
    for _ in 0..max_scan {
        while let Some(ev) = pop_bus() {
            match ev {
                StillScanEvent::Error(message) => return Err(message),
                StillScanEvent::Eos => eos = true,
                StillScanEvent::Other => {}
            }
        }
        let timeout_ns = if eos { 0 } else { pull_timeout_ns };
        let Some((t, frame)) = pull_frame(timeout_ns)? else {
            break;
        };
        if !shows(t) && current.is_some() {
            *next = Some((t, frame));
            break;
        }
        *current = Some((t, frame));
    }
    Ok(())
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

    #[test]
    fn appsrc_read_len_preserves_small_reads_and_bounds_extremes() {
        use super::{APPSRC_DEFAULT_CHUNK, APPSRC_MAX_CHUNK, appsrc_read_len};
        use std::ffi::c_uint;

        assert_eq!(appsrc_read_len(0), APPSRC_DEFAULT_CHUNK);
        for small in [1, 8, 16, 512, 4095] {
            assert_eq!(appsrc_read_len(small), small as usize);
        }
        assert_eq!(appsrc_read_len(4096), 4096);
        assert_eq!(appsrc_read_len(64 * 1024), 64 * 1024);
        let max = c_uint::try_from(APPSRC_MAX_CHUNK).expect("max chunk fits in c_uint");
        assert_eq!(appsrc_read_len(max), APPSRC_MAX_CHUNK);
        assert_eq!(appsrc_read_len(max + 1), APPSRC_MAX_CHUNK);
        assert_eq!(appsrc_read_len(c_uint::MAX), APPSRC_MAX_CHUNK);
    }
}
