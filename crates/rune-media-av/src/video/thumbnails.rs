//! Off-main-thread still-frame extraction for video thumbnails and timeline filmstrips.
//!
//! Build a batch with [`Thumbnails::request`], [`ThumbnailRequest::new`], or
//! [`MediaRequest::thumbnails`](super::MediaRequest::thumbnails). Frames decode on a shared
//! process-wide FIFO queue capped at four concurrent OS decoders (with zero idle threads and no
//! hidden global pixel cache). Each frame writes straight into its [`Thumbnail::pixels`] handle so
//! Rune wakes any window drawing it as soon as it lands.

mod batch;

use batch::{BatchState, PHASE_DONE};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) use batch::shrink_oversized_empty_queue_sample;

use super::MediaSource;
#[cfg(not(target_arch = "wasm32"))]
use crate::lock::lock;
use rune_image::{ColorGamut, Pixels};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

/// Default longest-side thumbnail cap in pixels.
const DEFAULT_MAX_SIZE: u32 = 320;
/// Hard ceiling on thumbnail dimensions, matching `rune_image::MAX_SIDE`.
const MAX_THUMBNAIL_SIDE: u32 = 8192;

/// How accurately a thumbnail timestamp is decoded.
///
/// ```
/// use rune_media_av::ThumbnailPrecision;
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
/// use rune_media_av::{ThumbnailPrecision, Thumbnails};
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
    /// use rune_media_av::ThumbnailRequest;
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
        #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux"))]
        {
            BatchState::start_queued(
                self,
                #[cfg(all(test, not(target_arch = "wasm32")))]
                None,
            )
        }
        #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux")))]
        {
            BatchState::start_unsupported(self)
        }
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn start_with_decoder(self, opener: TestOpener) -> Thumbnails {
        BatchState::start_queued(self, Some(opener))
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
        BatchState::start_unsupported(self)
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
/// use rune_media_av::{ThumbnailPrecision, Thumbnails};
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
/// use rune_media_av::Thumbnails;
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
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        test
    )),
    allow(dead_code)
)]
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

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod unwind_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn wait_within(strip: &Thumbnails, msg: &str) {
        let (tx, rx) = mpsc::channel();
        let waiter = strip.clone();
        std::thread::spawn(move || {
            waiter.wait();
            tx.send(()).ok();
        });
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_ok(), "{msg}");
    }

    #[test]
    fn panicking_decoder_and_waker_settle_batch_and_preserve_workers() {
        for i in 0..(batch::MAX_WORKERS + 1) {
            let strip = Thumbnails::request(format!("panic-{i}.mp4"))
                .at(0.0)
                .waker(Arc::new(|| panic!("thumbnail waker panic")))
                .start_with_decoder(Arc::new(|_, _, _, _| -> Result<Box<dyn TestDecoder>, String> {
                    panic!("thumbnail opener panic");
                }));
            wait_within(
                &strip,
                &format!("Thumbnails::wait() deadlocked after panicking opener/waker on batch {i}"),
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
        wait_within(&healthy, "healthy batch stalled because panicking workers leaked QUEUE.workers");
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
        wait_within(&mid, "mid-batch panic deadlocked wait()");
        assert!(mid.is_done());
        assert!(mid.frame(0).unwrap().is_ready());
        assert!(mid.frame(1).unwrap().error().is_some());
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    #[test]
    fn wait_does_not_return_before_completion_waker_finishes() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let entered_tx = Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let finished = Arc::new(AtomicBool::new(false));
        let finished_cb = Arc::clone(&finished);

        let strip = Thumbnails::request("missing.mp4")
            .at(0.0)
            .waker(Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    tx.send(()).ok();
                    release_rx.lock().unwrap().recv_timeout(Duration::from_secs(2)).ok();
                }
                wakes_cb.fetch_add(1, Ordering::SeqCst);
                finished_cb.store(true, Ordering::SeqCst);
            }))
            .start_with_decoder(Arc::new(|_, _, _, _| Err("open exploded".into())));

        let waiter = strip.clone();
        let (wait_tx, wait_rx) = mpsc::channel();
        let wait_thread = std::thread::spawn(move || {
            waiter.wait();
            wait_tx.send(finished.load(Ordering::SeqCst)).ok();
        });

        assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert!(
            wait_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "Thumbnails::wait() returned before completion waker finished"
        );
        release_tx.send(()).unwrap();
        let saw_finished = wait_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Thumbnails::wait() should return after completion waker finishes");
        wait_thread.join().unwrap();

        assert!(saw_finished);
        assert!(strip.is_done());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }
}
