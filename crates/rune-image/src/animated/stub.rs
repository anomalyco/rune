//! Lightweight uninhabited/stateful stubs compiled when the default-on `animated` feature is
//! disabled (in non-test builds) or every animated image codec feature is disabled (`gif`,
//! `webp`, and `png` on native; `png` and `web-browser` on `wasm32-unknown-unknown`).

use std::sync::Arc;
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(any(
        test,
        all(
            feature = "animated",
            any(feature = "gif", feature = "webp", feature = "png")
        )
    ))
))]
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp")
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
use crate::{Mip, MipChain};

const MIN_RATE: f32 = 0.01;
const MAX_RATE: f32 = 64.0;

struct StubControlState {
    playing: AtomicBool,
    looping: AtomicBool,
    rate_bits: AtomicU32,
}

/// Lightweight stateful transport handle compiled when `animated` or all animated codecs are off.
///
/// Preserves the public `AnimationControl` contract: defaults to playing at `1.0×` speed,
/// looping, at time `0.0` (frame `0`), with shared handle state across clones.
#[derive(Clone)]
pub struct AnimationControl {
    inner: Arc<StubControlState>,
}

impl Default for AnimationControl {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AnimationControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnimationControl")
            .field("playing", &self.is_playing())
            .field("rate", &self.rate())
            .field("looping", &self.looping())
            .field("time", &0.0_f64)
            .field("frame", &0_usize)
            .finish()
    }
}

impl AnimationControl {
    /// Creates a new transport handle starting playing at `1.0×` speed, looping, at time `0.0`.
    #[inline]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(StubControlState {
                playing: AtomicBool::new(true),
                looping: AtomicBool::new(true),
                rate_bits: AtomicU32::new(1.0_f32.to_bits()),
            }),
        }
    }

    #[inline]
    pub fn play(&self) {
        self.inner.playing.store(true, Ordering::Release);
    }

    #[inline]
    pub fn pause(&self) {
        self.inner.playing.store(false, Ordering::Release);
    }

    #[inline]
    pub fn is_playing(&self) -> bool {
        self.inner.playing.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_rate(&self, rate: f32) {
        if !rate.is_finite() || rate <= 0.0 {
            return;
        }
        let clamped = rate.clamp(MIN_RATE, MAX_RATE);
        self.inner
            .rate_bits
            .store(clamped.to_bits(), Ordering::Release);
    }

    #[inline]
    pub fn rate(&self) -> f32 {
        f32::from_bits(self.inner.rate_bits.load(Ordering::Acquire))
    }

    #[inline]
    pub fn set_looping(&self, looping: bool) {
        self.inner.looping.store(looping, Ordering::Release);
    }

    #[inline]
    pub fn looping(&self) -> bool {
        self.inner.looping.load(Ordering::Acquire)
    }

    #[inline]
    pub fn seek(&self, _secs: f64) {}

    #[inline]
    pub fn seek_frame(&self, _index: usize) {}

    #[inline]
    pub fn step(&self, _delta: isize) {
        self.inner.playing.store(false, Ordering::Release);
    }

    #[inline]
    pub fn time(&self) -> f64 {
        0.0
    }

    #[inline]
    pub fn current_frame(&self) -> usize {
        0
    }
}

#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp")
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
impl AnimationControl {
    #[inline]
    pub(crate) fn attach(
        &self,
        _frame_inner: &Arc<crate::pixels::FrameInner>,
        _source: &Arc<rune_core::live::Source>,
    ) {
    }

    #[inline]
    pub(crate) fn select_for_atlas(
        &self,
        motion: &Motion,
        _now: Option<f64>,
        _existing_frame: Option<usize>,
        _wake_source: &Arc<rune_core::live::Source>,
        _paused: bool,
        _stamp: Option<clock::ClockStamp>,
    ) -> (usize, Option<f64>, Option<Arc<[Mip]>>) {
        match *motion {}
    }
}

#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp")
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
pub(crate) mod clock {
    #[derive(Clone, Copy)]
    pub(crate) struct ClockSample {
        pub(crate) eff: f64,
        pub(crate) paused: bool,
    }

    impl ClockSample {
        #[inline]
        pub(crate) fn to_raw(self, eff_deadline: f64) -> f64 {
            eff_deadline
        }
    }

    #[derive(Clone, Debug)]
    pub(crate) struct ClockStamp;

    #[derive(Debug, Default)]
    pub(crate) struct AnimClock {
        paused: bool,
    }

    impl AnimClock {
        #[inline]
        pub(crate) fn is_paused(&self) -> bool {
            self.paused
        }

        #[inline]
        pub(crate) fn is_frozen(&self) -> bool {
            self.paused
        }

        #[inline]
        pub(crate) fn stamp(&mut self) -> ClockStamp {
            ClockStamp
        }

        #[inline]
        pub(crate) fn set_paused(&mut self, paused: bool) -> bool {
            let changed = self.paused != paused;
            self.paused = paused;
            changed
        }

        #[inline]
        pub(crate) fn sample(&mut self, now: f64) -> ClockSample {
            ClockSample {
                eff: if now.is_finite() { now } else { 0.0 },
                paused: self.paused,
            }
        }
    }
}

#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp")
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
pub(crate) mod control {
    use std::sync::Arc;

    #[cfg(feature = "animated")]
    pub use super::AnimationControl;
    use super::Motion;

    #[derive(Default)]
    pub(crate) struct DerivedSources {
        _priv: (),
    }

    impl DerivedSources {
        #[inline]
        pub(crate) fn add(&self, _source: &Arc<rune_core::live::Source>) {}

        #[inline]
        pub(crate) fn notify(&self) {}

        #[inline]
        pub(crate) fn attach_to_motion(&self, motion: &Motion) {
            match *motion {}
        }
    }
}

#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp")
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
pub(crate) mod web {
    #[allow(dead_code)]
    #[inline]
    pub(crate) const fn allow_browser_animation(
        _max_raster_px: Option<u32>,
        _limits: crate::ImageLimits,
    ) -> bool {
        false
    }

    #[cfg(all(
        not(any(feature = "animated", test)),
        target_arch = "wasm32",
        target_os = "unknown",
        feature = "web-browser"
    ))]
    #[inline]
    pub(crate) fn animated_mime(_bytes: &[u8]) -> Option<&'static str> {
        None
    }

    #[cfg(all(
        not(any(feature = "animated", test)),
        target_arch = "wasm32",
        target_os = "unknown",
        feature = "web-browser"
    ))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[allow(dead_code)]
    pub(crate) enum BrowserFrameStep {
        Continue,
        Stop,
        FallBackToStill,
    }

    #[cfg(all(
        not(any(feature = "animated", test)),
        target_arch = "wasm32",
        target_os = "unknown",
        feature = "web-browser"
    ))]
    pub(crate) struct BrowserAnimationBuilder;

    #[cfg(all(
        not(any(feature = "animated", test)),
        target_arch = "wasm32",
        target_os = "unknown",
        feature = "web-browser"
    ))]
    impl BrowserAnimationBuilder {
        #[inline]
        pub(crate) fn new(
            _frame_count: usize,
            _repetition_count: f64,
            _limits: crate::ImageLimits,
            _max_raster_px: Option<u32>,
        ) -> Self {
            Self
        }

        #[inline]
        pub(crate) fn check_frame(
            &mut self,
            _src_w: u32,
            _src_h: u32,
        ) -> Result<BrowserFrameStep, crate::ImageError> {
            Ok(BrowserFrameStep::FallBackToStill)
        }

        #[inline]
        pub(crate) fn push_frame(
            &mut self,
            _duration_us: f64,
            _mips: crate::MipChain,
        ) -> BrowserFrameStep {
            BrowserFrameStep::FallBackToStill
        }

        #[inline]
        pub(crate) fn finish(self) -> Option<crate::Decoded> {
            None
        }
    }
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(any(
        test,
        all(
            feature = "animated",
            any(feature = "gif", feature = "webp", feature = "png")
        )
    ))
))]
pub(crate) enum StreamMotion {}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(any(
        test,
        all(
            feature = "animated",
            any(feature = "gif", feature = "webp", feature = "png")
        )
    ))
))]
impl StreamMotion {
    #[inline]
    pub(crate) fn trim(&self) {
        match *self {}
    }
}

/// Result of reconstructing a slot's pixels in `Backing::Gpu` mode when mounted directly as
/// `crate::animated` (`animated` disabled in non-test builds).
#[cfg(not(any(feature = "animated", test)))]
#[allow(dead_code)]
pub(crate) enum ReconstructedFrame<'a> {
    Borrowed(&'a MipChain),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    StreamExact(Arc<[Mip]>),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    StreamFallback {
        actual_frame: usize,
        mips: Option<Arc<[Mip]>>,
    },
}

/// Uninhabited stub when `animated` or every animated codec feature is disabled so LLVM
/// eliminates all multi-frame playback and reconstruction branches automatically.
#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp")
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
pub(crate) enum Motion {}

#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp")
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
impl Motion {
    #[inline]
    pub(crate) fn decoded_bytes(&self) -> usize {
        match *self {}
    }

    #[inline]
    pub(crate) fn select(&self, _t: f64) -> (usize, Option<f64>, Option<Arc<[Mip]>>) {
        match *self {}
    }

    #[inline]
    pub(crate) fn select_paused(
        &self,
        _t: f64,
        _existing_frame: Option<usize>,
        _wake_source: &Arc<rune_core::live::Source>,
    ) -> (usize, Option<Arc<[Mip]>>) {
        match *self {}
    }

    #[inline]
    pub(crate) fn eager_frame<'a>(&'a self, _first: &'a MipChain, _i: usize) -> &'a MipChain {
        match *self {}
    }

    #[inline]
    pub(crate) fn frame_checked<'a>(
        &'a self,
        _first: &'a MipChain,
        _i: usize,
    ) -> Option<&'a MipChain> {
        match *self {}
    }

    #[inline]
    pub(crate) fn reconstruct_frame<'a>(
        &'a self,
        _first: &'a MipChain,
        _i: usize,
    ) -> Option<crate::animated::ReconstructedFrame<'a>> {
        match *self {}
    }

    #[inline]
    pub(crate) fn effective_ends(&self) -> &[f64] {
        match *self {}
    }

    #[inline]
    pub(crate) fn is_stream_backed(&self) -> bool {
        match *self {}
    }

    #[inline]
    pub(crate) fn frame_rgba(
        &self,
        _first: &MipChain,
        _index: usize,
    ) -> Option<(u32, u32, Vec<u8>)> {
        match *self {}
    }

    #[inline]
    pub(crate) fn attach_source(&self, _source: &Arc<rune_core::live::Source>) {
        match *self {}
    }

    #[inline]
    pub(crate) fn attach_extra_source(&self, _source: &Arc<rune_core::live::Source>) {
        match *self {}
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    pub(crate) fn notify_stream(&self) {
        match *self {}
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    pub(crate) fn stream_id(&self) -> Option<u64> {
        match *self {}
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    pub(crate) fn stream_weak(&self) -> Option<Weak<StreamMotion>> {
        match *self {}
    }
}

#[cfg(not(any(feature = "animated", test)))]
#[allow(dead_code)]
pub(crate) enum AnimatedFirstFrame {
    NotAnimated,
    Done(Result<(u32, u32, Vec<u8>, crate::ColorGamut), crate::ImageError>),
}

#[cfg(not(any(feature = "animated", test)))]
#[allow(dead_code)]
#[inline]
pub(crate) fn decode_first_frame_rgba(
    _bytes: &[u8],
    _limits: crate::ImageLimits,
) -> AnimatedFirstFrame {
    AnimatedFirstFrame::NotAnimated
}

/// Outcome of attempting an animated decode when `animated` is disabled in non-test builds.
#[cfg(not(any(feature = "animated", test)))]
pub(crate) enum AnimatedDecode {
    NotAnimated,
    Cancelled,
    #[allow(dead_code)]
    Done(Result<crate::Decoded, crate::ImageError>),
}

/// With `animated` disabled, animated decoding defers to the still-image path (or the browser on
/// web) so callers receive frame 0 as a still image.
#[cfg(not(any(feature = "animated", test)))]
#[inline]
pub(crate) fn decode_with_limits(
    _bytes: &Arc<[u8]>,
    _max_px: Option<u32>,
    _limits: crate::ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    if !alive() {
        AnimatedDecode::Cancelled
    } else {
        AnimatedDecode::NotAnimated
    }
}

#[cfg(test)]
mod stub_tests {
    use super::AnimationControl;

    #[test]
    fn stub_animation_control_preserves_defaults_and_transport_setters() {
        let ctrl = AnimationControl::default();
        let clone = ctrl.clone();
        assert!(ctrl.is_playing(), "defaults to playing");
        assert_eq!(ctrl.rate(), 1.0);
        assert!(ctrl.looping());
        assert_eq!(ctrl.time(), 0.0);
        assert_eq!(ctrl.current_frame(), 0);

        ctrl.pause();
        assert!(!ctrl.is_playing());
        assert!(!clone.is_playing(), "clones share state");

        clone.play();
        assert!(ctrl.is_playing());

        ctrl.set_rate(2.5);
        assert_eq!(ctrl.rate(), 2.5);
        ctrl.set_rate(0.0);
        ctrl.set_rate(-1.0);
        ctrl.set_rate(f32::NAN);
        ctrl.set_rate(f32::INFINITY);
        assert_eq!(ctrl.rate(), 2.5, "invalid rates are ignored");
        ctrl.set_rate(0.001);
        assert_eq!(ctrl.rate(), 0.01);
        ctrl.set_rate(128.0);
        assert_eq!(ctrl.rate(), 64.0);

        ctrl.set_looping(false);
        assert!(!ctrl.looping());
        assert!(!clone.looping());

        ctrl.seek(1.5);
        ctrl.seek_frame(3);
        assert!(ctrl.is_playing(), "seek preserves playing mode");
        ctrl.step(1);
        assert!(!ctrl.is_playing(), "step pauses playback");
    }
}
