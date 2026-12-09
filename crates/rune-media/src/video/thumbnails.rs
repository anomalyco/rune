//! Off-main-thread still-frame extraction for video thumbnails and timeline filmstrips.
//!
//! Build a batch with [`Thumbnails::request`], [`ThumbnailRequest::new`], or
//! [`MediaRequest::thumbnails`](super::MediaRequest::thumbnails). Frames decode on a shared
//! process-wide FIFO queue capped at four concurrent OS decoders (with zero idle threads and no
//! hidden global pixel cache). Each frame writes straight into its [`Thumbnail::pixels`] handle so
//! Rune wakes any window drawing it as soon as it lands.

use super::{MediaSource, WakerSlot};
#[cfg(not(target_arch = "wasm32"))]
use crate::lock::lock;
use rune_image::{ColorGamut, Pixels};
#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex};
use std::sync::{Arc, OnceLock};

/// Default longest-side thumbnail cap in pixels.
const DEFAULT_MAX_SIZE: u32 = 320;
/// Hard ceiling on thumbnail dimensions, matching `rune_image::MAX_SIDE`.
const MAX_THUMBNAIL_SIDE: u32 = 8192;

#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
const MAX_WORKERS: usize = 4;

const PHASE_QUEUED: u8 = 0;
#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
const PHASE_RUNNING: u8 = 1;
const PHASE_DONE: u8 = 2;

#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
const INVALID_TIMESTAMP: &str = "invalid timestamp";
const CANCELLED: &str = "cancelled";
#[cfg(any(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows")), test))]
const UNSUPPORTED: &str = "video thumbnails aren't supported on this platform yet";

/// How accurately a thumbnail timestamp is decoded.
///
/// ```
/// use rune_media::ThumbnailPrecision;
///
/// assert_eq!(ThumbnailPrecision::default(), ThumbnailPrecision::Exact);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThumbnailPrecision {
    /// Decode the frame showing at the requested timestamp (slower on long-GOP clips).
    #[default]
    Exact,
    /// Decode the nearest keyframe (faster for timeline filmstrips and clip grids).
    NearestKeyframe,
}

/// Builder for an off-main-thread batch of video thumbnails.
///
/// Build with [`Thumbnails::request`], [`ThumbnailRequest::new`], or
/// [`MediaRequest::thumbnails`](super::MediaRequest::thumbnails), add timestamps with
/// [`at`](Self::at) or [`times`](Self::times), and kick off decoding with [`start`](Self::start).
/// Header values never appear in `Debug` output.
///
/// ```no_run
/// use rune_media::{ThumbnailPrecision, Thumbnails};
///
/// let strip = Thumbnails::request("clip.mp4")
///     .times([0.0, 2.0, 4.0, 6.0])
///     .max_size(320)
///     .precision(ThumbnailPrecision::NearestKeyframe)
///     .start();
/// assert_eq!(strip.len(), 4);
/// ```
#[derive(Clone)]
pub struct ThumbnailRequest {
    source: MediaSource,
    headers: Vec<(String, String)>,
    times: Vec<f64>,
    max_size: u32,
    precision: ThumbnailPrecision,
    waker: Option<rune_core::Waker>,
}

impl std::fmt::Debug for ThumbnailRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("ThumbnailRequest")
            .field("source", &self.source)
            .field("headers", &header_names)
            .field("times", &self.times)
            .field("max_size", &self.max_size)
            .field("precision", &self.precision)
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl ThumbnailRequest {
    /// Starts a thumbnail request for `source` with default longest side (`320` px) and
    /// [`ThumbnailPrecision::Exact`].
    ///
    /// ```
    /// use rune_media::ThumbnailRequest;
    ///
    /// let strip = ThumbnailRequest::new("clip.mp4").start();
    /// assert!(strip.is_empty());
    /// assert!(strip.is_done());
    /// ```
    pub fn new(source: impl Into<MediaSource>) -> Self {
        Self {
            source: source.into(),
            headers: Vec::new(),
            times: Vec::new(),
            max_size: DEFAULT_MAX_SIZE,
            precision: ThumbnailPrecision::Exact,
            waker: None,
        }
    }

    pub(super) fn with_headers(source: MediaSource, headers: Vec<(String, String)>) -> Self {
        Self { headers, ..Self::new(source) }
    }

    /// Appends timestamps (in seconds) to decode. Duplicate timestamps are decoded once; valid
    /// timestamps decode in ascending order while results map back to the original slot order.
    pub fn times(mut self, times: impl IntoIterator<Item = f64>) -> Self {
        self.times.extend(times);
        self
    }

    /// Appends one timestamp (in seconds) to decode.
    pub fn at(mut self, seconds: f64) -> Self {
        self.times.push(seconds);
        self
    }

    /// Sets the maximum longest side in pixels (clamped to `1..=8192`, default `320`). Frames
    /// smaller than `px` are never upscaled.
    pub fn max_size(mut self, px: u32) -> Self {
        self.max_size = px.clamp(1, MAX_THUMBNAIL_SIDE);
        self
    }

    /// Chooses exact or nearest-keyframe decoding.
    pub fn precision(mut self, precision: ThumbnailPrecision) -> Self {
        self.precision = precision;
        self
    }

    /// Adds an HTTP request header sent when opening a URL source. A repeated name replaces the
    /// earlier value. Values are redacted from `Debug` output.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        super::source::set_header(&mut self.headers, name, value);
        self
    }

    /// Installs a waker called (from any thread) as frames land or fail, and when the batch
    /// finishes.
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    /// Starts decoding the requested thumbnails off the UI thread and returns the batch handle.
    ///
    /// Empty requests settle immediately without spawning work. On platforms without a video
    /// thumbnail backend yet, every slot settles immediately with an error and any waker fires
    /// once without spawning threads.
    pub fn start(self) -> Thumbnails {
        #[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows"))]
        {
            self.start_inner(None)
        }
        #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows")))]
        {
            self.start_unsupported()
        }
    }

    #[cfg(any(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows")), test))]
    fn start_unsupported(self) -> Thumbnails {
        let frames = make_frames(&self.times);
        let state = BatchState::new_settled(
            self.source,
            self.headers,
            self.max_size,
            self.precision,
            frames.clone(),
            self.waker,
        );
        if !frames.is_empty() {
            state.fail_remaining(UNSUPPORTED);
        } else {
            state.finish_done();
        }
        Thumbnails(Arc::new(Handle { frames, state }))
    }

    #[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
    fn start_inner(
        self,
        #[cfg(test)] test_opener: Option<TestOpener>,
        #[cfg(not(test))] _unused: Option<()>,
    ) -> Thumbnails {
        let frames = make_frames(&self.times);
        let (plan, invalid) = build_plan(&self.times);
        let state = Arc::new(BatchState {
            source: self.source,
            headers: self.headers,
            max_size: self.max_size,
            precision: self.precision,
            frames: frames.clone(),
            plan,
            cancelled: AtomicBool::new(false),
            phase: AtomicU8::new(PHASE_QUEUED),
            completed: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
            waker: WakerSlot::default(),
            done_lock: Mutex::new(false),
            done_cv: Condvar::new(),
            #[cfg(test)]
            test_opener,
        });
        if let Some(waker) = self.waker {
            state.waker.set(waker);
        }
        for idx in invalid {
            let _ = state.settle_error(idx, INVALID_TIMESTAMP.to_string());
        }
        if state.plan.is_empty() {
            state.finish_done();
        } else {
            let generation = state.generation.load(Ordering::Acquire);
            state.tell_caught(generation);
            if !enqueue(state.clone()) {
                state.fail_remaining("couldn't start a thumbnail decoder worker");
            }
        }
        Thumbnails(Arc::new(Handle { frames, state }))
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn start_with_decoder(self, opener: TestOpener) -> Thumbnails {
        self.start_inner(Some(opener))
    }

    #[cfg(test)]
    pub(super) fn max_size_value(&self) -> u32 {
        self.max_size
    }

    #[cfg(test)]
    pub(super) fn source_value(&self) -> &MediaSource {
        &self.source
    }

    #[cfg(test)]
    pub(super) fn headers_value(&self) -> &[(String, String)] {
        &self.headers
    }

    #[cfg(test)]
    pub(super) fn start_as_unsupported(self) -> Thumbnails {
        self.start_unsupported()
    }
}

/// A running or completed batch of video thumbnails.
///
/// Cheap to clone; all clones share one batch. Dropping the last `Thumbnails` clone (or calling
/// [`cancel`](Self::cancel)) cancels any frames not yet decoded and releases the underlying
/// decoder as soon as the current frame finishes. Cloned [`Thumbnail`] handles hold only their own
/// [`Pixels`] and outcome, so they stay readable after the parent batch is dropped.
///
/// ```no_run
/// use rune_media::{ThumbnailPrecision, Thumbnails};
///
/// let strip = Thumbnails::request("clip.mp4")
///     .times([0.0, 1.0, 2.0])
///     .max_size(160)
///     .precision(ThumbnailPrecision::NearestKeyframe)
///     .start();
/// strip.wait();
/// assert!(strip.is_done());
/// ```
#[derive(Clone)]
pub struct Thumbnails(Arc<Handle>);

impl std::fmt::Debug for Thumbnails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbnails")
            .field("len", &self.len())
            .field("completed", &self.completed())
            .field("is_done", &self.is_done())
            .finish()
    }
}

impl Thumbnails {
    /// Starts building a thumbnail request for `source`.
    pub fn request(source: impl Into<MediaSource>) -> ThumbnailRequest {
        ThumbnailRequest::new(source)
    }

    /// Every requested thumbnail slot, in the order timestamps were added.
    pub fn frames(&self) -> &[Thumbnail] {
        &self.0.frames
    }

    /// The thumbnail slot at `index`, if in range.
    pub fn frame(&self, index: usize) -> Option<&Thumbnail> {
        self.0.frames.get(index)
    }

    /// Number of requested thumbnail slots.
    pub fn len(&self) -> usize {
        self.0.frames.len()
    }

    /// Whether the batch has zero requested timestamps.
    pub fn is_empty(&self) -> bool {
        self.0.frames.is_empty()
    }

    /// Number of slots that have settled (either ready with pixels or failed with an error).
    pub fn completed(&self) -> usize {
        self.0.state.completed.load(Ordering::Acquire)
    }

    /// Whether the batch has finished (every slot settled, or cancelled and cleaned up).
    pub fn is_done(&self) -> bool {
        self.0.state.phase.load(Ordering::Acquire) == PHASE_DONE
    }

    /// Installs or replaces the waker notified as slots settle. If progress has already happened,
    /// the new waker is called once right away to catch up.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.0.state.waker.set(waker);
        let generation = self.0.state.generation.load(Ordering::Acquire);
        self.0.state.waker.tell(generation);
    }

    /// Cancels any frames not yet decoded. Remaining unsettled slots fail with `"cancelled"` and
    /// already-landed frames stay readable.
    pub fn cancel(&self) {
        self.0.state.cancel();
    }

    /// Blocks the calling thread until every slot has settled (or the batch is cancelled).
    /// Non-blocking on `wasm32` (where batches settle immediately in `start()`).
    pub fn wait(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut done = lock(&self.0.state.done_lock);
            while !*done {
                done = self.0.state.done_cv.wait(done).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

/// One still frame from a [`Thumbnails`] batch.
///
/// Pass [`pixels`](Self::pixels) straight to `El::pixels` or `El::pixels_fit`; Rune wakes any
/// window showing it as soon as the frame lands. Cloning a `Thumbnail` shares its [`Pixels`] and
/// outcome without keeping the parent batch alive.
///
/// ```
/// use rune_media::Thumbnails;
///
/// let strip = Thumbnails::request("clip.mp4").at(f64::NAN).start();
/// let frame = strip.frame(0).unwrap();
/// assert!(!frame.is_ready());
/// assert!(frame.error().is_some());
/// ```
#[derive(Clone, Debug)]
pub struct Thumbnail {
    requested_time: f64,
    pixels: Pixels,
    outcome: Arc<OnceLock<Result<f64, String>>>,
}

impl Thumbnail {
    /// The shared pixel handle populated as soon as this frame lands.
    pub fn pixels(&self) -> &Pixels {
        &self.pixels
    }

    /// The timestamp (in seconds) originally requested for this slot.
    pub fn requested_time(&self) -> f64 {
        self.requested_time
    }

    /// The actual presentation timestamp (in seconds) of the decoded frame, once ready.
    pub fn actual_time(&self) -> Option<f64> {
        self.outcome.get().and_then(|res| res.as_ref().ok().copied())
    }

    /// Decoded pixel dimensions `(width, height)`, once ready.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.is_ready().then(|| self.pixels.size())
    }

    /// Colour gamut of the decoded frame (`ColorGamut::DisplayP3` for wide-gamut frames preserved
    /// on macOS; `ColorGamut::Srgb` before decoding finishes, on failure, or for sRGB/Rec.709
    /// frames).
    pub fn gamut(&self) -> ColorGamut {
        self.pixels.gamut()
    }

    /// Whether this frame has decoded into [`pixels`](Self::pixels).
    pub fn is_ready(&self) -> bool {
        matches!(self.outcome.get(), Some(Ok(_)))
    }

    /// Why this frame failed (invalid timestamp, unsupported platform, open/decode failure, or
    /// cancelled), if it failed.
    pub fn error(&self) -> Option<&str> {
        self.outcome.get().and_then(|res| res.as_ref().err().map(String::as_str))
    }
}

struct Handle {
    frames: Vec<Thumbnail>,
    state: Arc<BatchState>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.state.cancel();
    }
}

/// Decoded RGBA8 still frame returned by a platform backend or test decoder.
#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", test)), allow(dead_code))]
pub(crate) struct DecodedFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) gamut: ColorGamut,
    pub(crate) actual_time: f64,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) trait TestDecoder {
    fn decode(&mut self, at: f64, max_size: u32, precision: ThumbnailPrecision) -> Result<DecodedFrame, String>;
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) type TestOpener = Arc<
    dyn Fn(&MediaSource, &[(String, String)], u32, ThumbnailPrecision) -> Result<Box<dyn TestDecoder>, String>
        + Send
        + Sync,
>;

#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", test)), allow(dead_code))]
struct DecodeStep {
    at: f64,
    slots: Vec<usize>,
}

#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", test)), allow(dead_code))]
struct BatchState {
    source: MediaSource,
    headers: Vec<(String, String)>,
    max_size: u32,
    precision: ThumbnailPrecision,
    frames: Vec<Thumbnail>,
    plan: Vec<DecodeStep>,
    cancelled: AtomicBool,
    phase: AtomicU8,
    completed: AtomicUsize,
    generation: AtomicU64,
    waker: WakerSlot,
    #[cfg(not(target_arch = "wasm32"))]
    done_lock: Mutex<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    done_cv: Condvar,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    test_opener: Option<TestOpener>,
}

impl BatchState {
    #[cfg(any(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows")), test))]
    fn new_settled(
        source: MediaSource,
        headers: Vec<(String, String)>,
        max_size: u32,
        precision: ThumbnailPrecision,
        frames: Vec<Thumbnail>,
        waker: Option<rune_core::Waker>,
    ) -> Arc<Self> {
        let state = Arc::new(Self {
            source,
            headers,
            max_size,
            precision,
            frames,
            plan: Vec::new(),
            cancelled: AtomicBool::new(false),
            phase: AtomicU8::new(PHASE_DONE),
            completed: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
            waker: WakerSlot::default(),
            #[cfg(not(target_arch = "wasm32"))]
            done_lock: Mutex::new(false),
            #[cfg(not(target_arch = "wasm32"))]
            done_cv: Condvar::new(),
            #[cfg(all(test, not(target_arch = "wasm32")))]
            test_opener: None,
        });
        if let Some(waker) = waker {
            state.waker.set(waker);
        }
        state
    }

    #[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if self.phase.compare_exchange(PHASE_QUEUED, PHASE_DONE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            self.fail_remaining(CANCELLED);
        }
    }

    #[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
    fn settle_ok(&self, slots: &[usize], frame: DecodedFrame) {
        let DecodedFrame { width, height, rgba, gamut, actual_time } = frame;
        let last = slots.len().saturating_sub(1);
        let mut rgba = Some(rgba);
        let mut any = false;
        for (pos, &idx) in slots.iter().enumerate() {
            let slot = &self.frames[idx];
            if slot.outcome.get().is_some() {
                continue;
            }
            let buf = if pos == last {
                rgba.take().unwrap_or_default()
            } else {
                rgba.as_ref().cloned().unwrap_or_default()
            };
            // Store pixels before publishing the outcome so any observer seeing `is_ready()`
            // already observes the populated pixel buffer, dimensions, and gamut.
            slot.pixels.set_gamut(width, height, buf, gamut);
            if slot.outcome.set(Ok(actual_time)).is_ok() {
                self.completed.fetch_add(1, Ordering::AcqRel);
                any = true;
            }
        }
        if any {
            let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
            self.tell_caught(generation);
        }
    }

    fn tell_caught(&self, generation: u64) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.waker.tell(generation);
        }))
        .ok();
    }

    fn settle_error(&self, idx: usize, message: String) -> bool {
        if self.frames[idx].outcome.set(Err(message)).is_ok() {
            self.completed.fetch_add(1, Ordering::AcqRel);
            self.generation.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }

    fn fail_remaining(&self, message: &str) {
        for idx in 0..self.frames.len() {
            if self.frames[idx].outcome.get().is_none() {
                let _ = self.settle_error(idx, message.to_string());
            }
        }
        self.finish_done();
    }

    fn finish_done(&self) {
        self.phase.store(PHASE_DONE, Ordering::Release);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut done = lock(&self.done_lock);
            *done = true;
            self.done_cv.notify_all();
        }
        self.tell_caught(generation);
    }

    #[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
    fn drive_decoder<D>(&self, mut decoder: D, mut decode: impl FnMut(&mut D, f64, u32, ThumbnailPrecision) -> Result<DecodedFrame, String>) {
        for step in &self.plan {
            if self.is_cancelled() {
                drop(decoder);
                self.fail_remaining(CANCELLED);
                return;
            }
            let decoded = decode(&mut decoder, step.at, self.max_size, self.precision);
            if self.is_cancelled() {
                drop(decoder);
                self.fail_remaining(CANCELLED);
                return;
            }
            match decoded {
                Ok(frame) => self.settle_ok(&step.slots, frame),
                Err(err) => {
                    let mut any = false;
                    for &idx in &step.slots {
                        any |= self.settle_error(idx, err.clone());
                    }
                    if any {
                        let generation = self.generation.load(Ordering::Acquire);
                        self.tell_caught(generation);
                    }
                }
            }
        }
        drop(decoder);
        self.finish_done();
    }

    #[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
    fn run(&self) {
        if self.phase.compare_exchange(PHASE_QUEUED, PHASE_RUNNING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        struct RunGuard<'a>(&'a BatchState);
        impl Drop for RunGuard<'_> {
            fn drop(&mut self) {
                if self.0.phase.load(Ordering::Acquire) != PHASE_DONE {
                    let msg = if self.0.is_cancelled() { CANCELLED } else { "thumbnail decoder panicked" };
                    self.0.fail_remaining(msg);
                }
            }
        }
        let _guard = RunGuard(self);
        if self.is_cancelled() {
            self.fail_remaining(CANCELLED);
            return;
        }
        #[cfg(test)]
        if let Some(opener) = &self.test_opener {
            match opener(&self.source, &self.headers, self.max_size, self.precision) {
                Ok(decoder) => self.drive_decoder(decoder, |d, at, max, prec| d.decode(at, max, prec)),
                Err(err) => self.fail_remaining(&err),
            }
            return;
        }
        #[cfg(all(target_os = "macos", feature = "macos-media"))]
        {
            match super::macos::open_thumbnails(&self.source, &self.headers, self.max_size, self.precision) {
                Ok(decoder) => self.drive_decoder(decoder, |d, at, max, prec| d.decode(at, max, prec)),
                Err(err) => self.fail_remaining(&err),
            }
        }
        #[cfg(target_os = "windows")]
        {
            match super::windows::still::open_thumbnails(&self.source, &self.headers) {
                Ok(decoder) => self.drive_decoder(decoder, |d, at, max, prec| d.decode(at, max, prec)),
                Err(err) => self.fail_remaining(&err),
            }
        }
        #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows")))]
        {
            self.fail_remaining(UNSUPPORTED);
        }
    }
}

fn make_frames(times: &[f64]) -> Vec<Thumbnail> {
    times
        .iter()
        .map(|&requested_time| Thumbnail {
            requested_time,
            pixels: Pixels::new(),
            outcome: Arc::new(OnceLock::new()),
        })
        .collect()
}

/// Groups finite timestamps (negative clamped to `0.0`) in ascending order, deduplicating equal
/// clamped timestamps while recording every original slot index, and collects non-finite indices.
#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
fn build_plan(times: &[f64]) -> (Vec<DecodeStep>, Vec<usize>) {
    let mut invalid = Vec::new();
    // All finite values >= 0.0 share the same total order under `to_bits()` once `-0.0` is
    // normalized to `+0.0`.
    let mut by_time: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (idx, &t) in times.iter().enumerate() {
        if !t.is_finite() {
            invalid.push(idx);
            continue;
        }
        let clamped = if t <= 0.0 { 0.0 } else { t };
        by_time.entry(clamped.to_bits()).or_default().push(idx);
    }
    let plan = by_time
        .into_iter()
        .map(|(bits, slots)| DecodeStep { at: f64::from_bits(bits), slots })
        .collect();
    (plan, invalid)
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
struct Queue {
    jobs: VecDeque<Arc<BatchState>>,
    workers: usize,
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
impl Queue {
    const fn new() -> Self {
        Self { jobs: VecDeque::new(), workers: 0 }
    }

    fn push(&mut self, state: Arc<BatchState>, pruned: &mut Vec<Arc<BatchState>>) {
        self.jobs.retain(|j| {
            if j.is_cancelled() {
                pruned.push(j.clone());
                false
            } else {
                true
            }
        });
        self.jobs.push_back(state);
    }

    fn pop_front(&mut self) -> Option<Arc<BatchState>> {
        let job = self.jobs.pop_front();
        if job.is_none() && self.jobs.capacity() > 64 {
            self.jobs.shrink_to(16);
        }
        job
    }
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn shrink_oversized_empty_queue_sample(burst: usize) -> (usize, usize) {
    let mut q = Queue::new();
    let mut pruned = Vec::new();
    for i in 0..burst {
        let state = BatchState::new_settled(
            MediaSource::from(format!("burst-{i}.mp4")),
            Vec::new(),
            DEFAULT_MAX_SIZE,
            ThumbnailPrecision::Exact,
            Vec::new(),
            None,
        );
        q.push(state, &mut pruned);
    }
    let peak_cap = q.jobs.capacity();
    while q.pop_front().is_some() {}
    (peak_cap, q.jobs.capacity())
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
fn enqueue(state: Arc<BatchState>) -> bool {
    let mut pruned = Vec::new();
    let mut q = lock(&QUEUE);
    q.push(state, &mut pruned);
    let most = MAX_WORKERS.min(std::thread::available_parallelism().map_or(1, |n| n.get()));
    if q.workers >= most {
        drop(q);
        drop(pruned);
        return true;
    }
    q.workers += 1;
    drop(q);
    drop(pruned);
    if rune_core::task::spawn("rune-thumbnails", worker_loop).is_ok() {
        return true;
    }
    let mut q = lock(&QUEUE);
    q.workers -= 1;
    if q.workers > 0 {
        return true;
    }
    let popped = q.jobs.pop_back();
    drop(q);
    drop(popped);
    false
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), target_os = "windows", all(test, not(target_arch = "wasm32"))))]
fn worker_loop() {
    struct WorkerGuard {
        active: bool,
    }
    impl Drop for WorkerGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let respawn = {
                let mut q = lock(&QUEUE);
                if q.jobs.is_empty() {
                    if q.jobs.capacity() > 64 {
                        q.jobs.shrink_to(16);
                    }
                    q.workers -= 1;
                    false
                } else {
                    true
                }
            };
            if respawn && rune_core::task::spawn("rune-thumbnails", worker_loop).is_err() {
                let mut q = lock(&QUEUE);
                q.workers -= 1;
                if q.workers == 0 {
                    let drained: Vec<_> = q.jobs.drain(..).collect();
                    drop(q);
                    for job in drained {
                        job.fail_remaining("couldn't start a thumbnail decoder worker");
                    }
                }
            }
        }
    }
    let mut guard = WorkerGuard { active: true };
    loop {
        let job = {
            let mut q = lock(&QUEUE);
            let Some(job) = q.pop_front() else {
                q.workers -= 1;
                guard.active = false;
                return;
            };
            job
        };
        job.run();
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod unwind_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn panicking_decoder_and_waker_settle_batch_and_preserve_workers() {
        for i in 0..(MAX_WORKERS + 1) {
            let strip = Thumbnails::request(format!("panic-{i}.mp4"))
                .at(0.0)
                .waker(Arc::new(|| panic!("thumbnail waker panic")))
                .start_with_decoder(Arc::new(|_, _, _, _| -> Result<Box<dyn TestDecoder>, String> {
                    panic!("thumbnail opener panic");
                }));
            let (tx, rx) = mpsc::channel();
            let waiter = strip.clone();
            std::thread::spawn(move || {
                waiter.wait();
                tx.send(()).ok();
            });
            assert!(
                rx.recv_timeout(Duration::from_millis(500)).is_ok(),
                "Thumbnails::wait() deadlocked after panicking opener/waker on batch {i}"
            );
            assert!(strip.is_done());
            assert_eq!(strip.completed(), 1);
            assert!(strip.frame(0).unwrap().error().is_some());
        }

        // A subsequent healthy batch still decodes promptly without exhausted workers.
        struct OkDec;
        impl TestDecoder for OkDec {
            fn decode(&mut self, at: f64, _: u32, _: ThumbnailPrecision) -> Result<DecodedFrame, String> {
                Ok(DecodedFrame { width: 1, height: 1, rgba: vec![1, 2, 3, 255], gamut: ColorGamut::Srgb, actual_time: at })
            }
        }
        let healthy = Thumbnails::request("healthy.mp4")
            .at(0.0)
            .start_with_decoder(Arc::new(|_, _, _, _| Ok(Box::new(OkDec))));
        let (tx, rx) = mpsc::channel();
        let waiter = healthy.clone();
        std::thread::spawn(move || {
            waiter.wait();
            tx.send(()).ok();
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(500)).is_ok(),
            "healthy batch stalled because panicking workers leaked QUEUE.workers"
        );
        assert!(healthy.frame(0).unwrap().is_ready());

        // Mid-batch decode panic settles remaining slots while preserving frame 0.
        struct PanicSecond;
        impl TestDecoder for PanicSecond {
            fn decode(&mut self, at: f64, _: u32, _: ThumbnailPrecision) -> Result<DecodedFrame, String> {
                if at > 0.0 {
                    panic!("mid-batch decode panic");
                }
                Ok(DecodedFrame { width: 1, height: 1, rgba: vec![9, 8, 7, 255], gamut: ColorGamut::Srgb, actual_time: at })
            }
        }
        let mid = Thumbnails::request("mid-panic.mp4")
            .times([0.0, 1.0])
            .waker(Arc::new(|| panic!("mid-batch waker panic")))
            .start_with_decoder(Arc::new(|_, _, _, _| Ok(Box::new(PanicSecond))));
        let (tx, rx) = mpsc::channel();
        let waiter = mid.clone();
        std::thread::spawn(move || {
            waiter.wait();
            tx.send(()).ok();
        });
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_ok());
        assert!(mid.is_done());
        assert!(mid.frame(0).unwrap().is_ready());
        assert!(mid.frame(1).unwrap().error().is_some());
    }
}
