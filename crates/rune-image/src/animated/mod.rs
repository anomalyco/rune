//! Animated GIF, WebP and PNG (APNG).
//!
//! By default (`ImageLimits::stream_animations_over() == None`), `ImageCache::load` eagerly
//! decodes every frame with its mip chain up to `min(256 MiB, max_alloc)` (zero per-frame
//! playback CPU), and `ImageCache::load_scaled` decodes frame 0 only.
//!
//! When an app opts into `ImageLimits::with_stream_animations_over(threshold)`, both
//! `load_with_limits` (full size) and `load_scaled_with_limits` (fitted to the display box)
//! animate: animations up to `threshold` stay eager in memory, while larger ones retain frame 0,
//! the encoded bytes, and at most two decoded frames driven by the shared `rune-anim` thread.
//!
//! When every animated codec feature is disabled (`gif`, `webp`, and `png` on native; `png` and
//! `web-browser` on `wasm32-unknown-unknown`), the internal multi-frame streaming, timing, and
//! transport submodules are compiled out and replaced with lightweight uninhabited/no-op stubs.

use std::sync::Arc;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::Weak;

use super::{Decoded, ImageError, ImageLimits, Mip, MipChain};

#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) mod clock;
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) mod control;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "gif"))]
mod control_tests;
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
))]
mod decode;
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
))]
mod frames;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
mod pause_tests;
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) mod scan;
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "webp", feature = "png", test)
))]
pub(crate) mod stream;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "gif"))]
mod tests;
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) mod web;
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "webp", feature = "png", test)
))]
mod worker;

pub use control::AnimationControl;
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
))]
pub(super) use decode::{AnimatedFirstFrame, decode_first_frame_rgba, decode_with_limits};
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "webp", feature = "png")
))]
pub(super) use decode::{decode_frame_mips, open_frames};
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "webp", feature = "png")
))]
pub(super) use frames::{CodecFrames, RawAnimFrame};
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "webp", feature = "png", test)
))]
pub(crate) use stream::StreamMotion;

/// Which animated format `bytes` sniff as for Rust decoding. A web build hands GIF and WebP to
/// the browser (WebCodecs `ImageDecoder` when available, falling back to `createImageBitmap`).
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Kind {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Gif,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    WebP,
    Png,
}

/// Decoded pixels the frames of one eager animation may take, mips included; above this an
/// eager load shows its first frame still.
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) const BUDGET: u64 = 256 << 20;

/// Approximate CPU bytes retained by one animation frame's mip chain (`w * h * 4 * 4/3`).
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) fn eager_frame_bytes(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height) * 16 / 3).max(1)
}

/// Maximum total bytes an eager animation may retain under `limits`.
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) fn eager_animation_budget(limits: ImageLimits) -> u64 {
    let cap = BUDGET.min(limits.max_alloc());
    limits.stream_animations_over().map_or(cap, |t| t.min(cap))
}

/// Whether `frame_count` frames of `per_frame` bytes fit within `eager_budget`.
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) fn fits_eager_budget(frame_count: usize, per_frame: u64, eager_budget: u64) -> bool {
    (frame_count as u64).saturating_mul(per_frame) <= eager_budget
}

/// Eagerly decoded frames after frame 0 (which lives in `Decoded::mips`) and frame timing.
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) struct EagerMotion {
    /// Frames 1.. as lazy mip chains (mip 0 eager, sub-mips built on first downscaled draw).
    pub frames: Vec<MipChain>,
    /// Seconds from the start of a play to the end of each frame, frame 0's first; the last is
    /// the length of a play.
    pub ends: Vec<f64>,
    /// How many times it plays; `None` loops forever.
    pub plays: Option<u32>,
}

/// Animation playback data attached to a [`Decoded`] image.
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) enum Motion {
    Eager(EagerMotion),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[cfg_attr(not(any(feature = "gif", feature = "webp", feature = "png")), allow(dead_code))]
    Stream(Arc<StreamMotion>),
}

/// Result of reconstructing a slot's pixels in `Backing::Gpu` mode.
#[cfg_attr(
    not(any(
        feature = "png",
        all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        test
    )),
    allow(dead_code)
)]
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

/// Frame index at `t` seconds after playback started, and when (on the same clock) the next
/// frame shows; `None` once the last play has ended.
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
pub(crate) fn at_ends(ends: &[f64], plays: Option<u32>, t: f64) -> (usize, Option<f64>) {
    let last = ends.len() - 1;
    let period = ends[last];
    let play = (t.max(0.0) / period).floor();
    if plays.is_some_and(|n| play >= f64::from(n)) {
        return (last, None);
    }
    let within = t.max(0.0) - play * period;
    let i = ends.partition_point(|&end| end <= within).min(last);
    (i, Some(play * period + ends[i]))
}

#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
))]
impl Motion {
    pub(crate) fn eager(frames: Vec<MipChain>, ends: Vec<f64>, plays: Option<u32>) -> Self {
        Self::Eager(EagerMotion { frames, ends, plays })
    }

    /// CPU bytes retained for the animation beyond frame 0 (`Decoded::mips`).
    pub(crate) fn decoded_bytes(&self) -> usize {
        match self {
            Motion::Eager(m) => m.frames.iter().map(MipChain::materialized_bytes).sum(),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(s) => s.decoded_bytes(),
        }
    }

    /// Selects the frame to display at animation time `t` seconds after start.
    ///
    /// For eager animations, returns `(frame_index, next_change, None)` and the caller borrows
    /// from [`Self::eager_frame`]. For streamed animations, returns `Some(arc)` when showing a
    /// non-zero streamed frame, or `None` when showing frame 0 from `Decoded::mips`.
    pub(crate) fn select(&self, t: f64) -> (usize, Option<f64>, Option<Arc<[Mip]>>) {
        match self {
            Motion::Eager(m) => {
                let (i, change) = at_ends(&m.ends, m.plays, t);
                (i, change, None)
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(s) => s.select(t),
        }
    }

    /// Selects the frame to display at animation time `t` while window-level animation playback
    /// is paused, returning no deadline and enqueuing no background prefetch.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
    pub(crate) fn select_paused(
        &self,
        t: f64,
        existing_frame: Option<usize>,
        wake_source: &Arc<rune_core::live::Source>,
    ) -> (usize, Option<Arc<[Mip]>>) {
        match self {
            Motion::Eager(m) => (at_ends(&m.ends, m.plays, t).0, None),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(s) => {
                if let Some(prev) = existing_frame {
                    return (prev, None);
                }
                let target = s.target_frame(t);
                if target == 0 {
                    return (0, None);
                }
                let (got, streamed, _) = s.select_target(target, None, wake_source);
                (got, streamed)
            }
        }
    }

    /// Borrows frame `i`'s mips for an eager animation (or frame 0 for any animation).
    pub(crate) fn eager_frame<'a>(&'a self, first: &'a MipChain, i: usize) -> &'a MipChain {
        if i == 0 {
            return first;
        }
        match self {
            Motion::Eager(m) => &m.frames[i - 1],
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(_) => first,
        }
    }

    /// Checked variant of [`Self::eager_frame`] for static/eager lookup.
    pub(crate) fn frame_checked<'a>(&'a self, first: &'a MipChain, i: usize) -> Option<&'a MipChain> {
        if i == 0 {
            return Some(first);
        }
        match self {
            Motion::Eager(m) => m.frames.get(i - 1),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(_) => None,
        }
    }

    /// Looks up frame `i` for `Backing::Gpu` live-slot reconstruction, falling back to the
    /// currently held streamed frame (or frame 0) if a streamed frame was trimmed or superseded.
    pub(crate) fn reconstruct_frame<'a>(&'a self, first: &'a MipChain, i: usize) -> Option<ReconstructedFrame<'a>> {
        if i == 0 {
            return Some(ReconstructedFrame::Borrowed(first));
        }
        match self {
            Motion::Eager(m) => m.frames.get(i - 1).map(ReconstructedFrame::Borrowed),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(s) => Some(match s.snapshot_or_fallback(i) {
                stream::Snapshot::Exact(mips) => ReconstructedFrame::StreamExact(mips),
                stream::Snapshot::Fallback { actual_frame, mips } => {
                    ReconstructedFrame::StreamFallback { actual_frame, mips }
                }
            }),
        }
    }

    /// Cumulative end timestamps in seconds for currently valid frames.
    pub(crate) fn effective_ends(&self) -> &[f64] {
        match self {
            Motion::Eager(m) => &m.ends,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(s) => s.effective_ends(),
        }
    }

    /// Selects an explicit frame index for a controlled view. Returns `(index, mips, exact)`.
    pub(crate) fn select_controlled(
        &self,
        target: usize,
        _prefetch: Option<usize>,
        _wake_source: &Arc<rune_core::live::Source>,
    ) -> (usize, Option<Arc<[Mip]>>, bool) {
        match self {
            Motion::Eager(m) => (target.min(m.ends.len().saturating_sub(1)), None, true),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(s) => s.select_target(target, _prefetch, _wake_source),
        }
    }

    /// Requests silent background prefetch on a streamed animation without altering `shown`.
    pub(crate) fn prefetch_stream(&self, _next_frame: usize) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Motion::Stream(s) = self {
            s.prefetch(_next_frame);
        }
    }

    /// Whether this animation is backed by a bounded `StreamMotion`.
    pub(crate) fn is_stream_backed(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        { matches!(self, Motion::Stream(_)) }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        { false }
    }

    /// Extracts frame `index` as straight-alpha RGBA8 in the animation's native colour gamut.
    pub(crate) fn frame_rgba(&self, first: &MipChain, index: usize) -> Option<(u32, u32, Vec<u8>)> {
        if index == 0 {
            let mip = first.first()?;
            return Some((mip.width, mip.height, crate::mips::straight_rgba_native(&mip.pixels)));
        }
        match self {
            Motion::Eager(m) => {
                let mip = m.frames.get(index - 1)?.first()?;
                Some((mip.width, mip.height, crate::mips::straight_rgba_native(&mip.pixels)))
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(s) => s.decode_frame_rgba(index),
        }
    }

    pub(crate) fn attach_source(&self, _source: &Arc<rune_core::live::Source>) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Motion::Stream(s) = self {
            s.attach_source(_source);
        }
    }

    pub(crate) fn attach_extra_source(&self, _source: &Arc<rune_core::live::Source>) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Motion::Stream(s) = self {
            s.attach_extra_source(_source);
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn notify_stream(&self) {
        if let Motion::Stream(s) = self {
            s.notify_all();
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn stream_id(&self) -> Option<u64> {
        match self {
            Motion::Eager(_) => None,
            Motion::Stream(s) => Some(s.id()),
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn stream_weak(&self) -> Option<Weak<StreamMotion>> {
        match self {
            Motion::Eager(_) => None,
            Motion::Stream(s) => Some(Arc::downgrade(s)),
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn is_stream(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        { matches!(self, Motion::Stream(_)) }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        { false }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn eager_frames(&self) -> Option<&[MipChain]> {
        match self {
            Motion::Eager(m) => Some(&m.frames),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(_) => None,
        }
    }
}

#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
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
            ClockSample { eff: if now.is_finite() { now } else { 0.0 }, paused: self.paused }
        }
    }
}

#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
)))]
pub(crate) mod control {
    use std::sync::Arc;

    use super::Motion;
    use super::clock::ClockStamp;
    use crate::Mip;
    use crate::pixels::FrameInner;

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

    /// Lightweight no-op transport handle compiled when all animated image codecs are disabled.
    #[derive(Clone, Debug, Default)]
    pub struct AnimationControl {
        _priv: (),
    }

    impl AnimationControl {
        /// Creates a new transport handle (no-op when animated image codecs are disabled).
        #[inline]
        pub fn new() -> Self {
            Self { _priv: () }
        }

        #[inline]
        pub(crate) fn attach(
            &self,
            _frame_inner: &Arc<FrameInner>,
            _source: &Arc<rune_core::live::Source>,
        ) {
        }

        #[inline]
        pub fn play(&self) {}

        #[inline]
        pub fn pause(&self) {}

        #[inline]
        pub fn is_playing(&self) -> bool {
            false
        }

        #[inline]
        pub fn set_rate(&self, _rate: f32) {}

        #[inline]
        pub fn rate(&self) -> f32 {
            1.0
        }

        #[inline]
        pub fn set_looping(&self, _looping: bool) {}

        #[inline]
        pub fn looping(&self) -> bool {
            true
        }

        #[inline]
        pub fn seek(&self, _secs: f64) {}

        #[inline]
        pub fn seek_frame(&self, _index: usize) {}

        #[inline]
        pub fn step(&self, _delta: isize) {}

        #[inline]
        pub fn time(&self) -> f64 {
            0.0
        }

        #[inline]
        pub fn current_frame(&self) -> usize {
            0
        }

        #[inline]
        pub(crate) fn select_for_atlas(
            &self,
            motion: &Motion,
            _now: Option<f64>,
            _existing_frame: Option<usize>,
            _wake_source: &Arc<rune_core::live::Source>,
            _paused: bool,
            _stamp: Option<ClockStamp>,
        ) -> (usize, Option<f64>, Option<Arc<[Mip]>>) {
            match *motion {}
        }
    }
}

#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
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
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(any(feature = "gif", feature = "webp", feature = "png", test))
))]
pub(crate) enum StreamMotion {}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(any(feature = "gif", feature = "webp", feature = "png", test))
))]
impl StreamMotion {
    #[inline]
    pub(crate) fn trim(&self) {
        match *self {}
    }
}

/// Uninhabited stub when every animated codec feature is disabled so LLVM eliminates all
/// multi-frame playback and reconstruction branches automatically.
#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
)))]
pub(crate) enum Motion {}

#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp")),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
    test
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
    ) -> Option<ReconstructedFrame<'a>> {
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

#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
)))]
#[allow(dead_code)]
pub(crate) enum AnimatedFirstFrame {
    NotAnimated,
    Done(Result<(u32, u32, Vec<u8>, crate::ColorGamut), ImageError>),
}

#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
)))]
#[allow(dead_code)]
#[inline]
pub(super) fn decode_first_frame_rgba(_bytes: &[u8], _limits: ImageLimits) -> AnimatedFirstFrame {
    AnimatedFirstFrame::NotAnimated
}

/// Outcome of attempting an animated decode.
pub(crate) enum AnimatedDecode {
    /// Bytes are not an animated format (or have only one frame in the header); decode as still.
    NotAnimated,
    /// Nobody holds the image handle anymore; stop without falling back or waking.
    Cancelled,
    /// Animation decoding finished (either animated or fell back to frame 0 still, or failed).
    #[cfg_attr(
        not(any(
            feature = "png",
            all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
        )),
        allow(dead_code)
    )]
    Done(Result<Decoded, ImageError>),
}

/// Without any Rust animated codec enabled (`gif`, `webp`, or `png` on native; `png` on
/// `wasm32`), animated decoding defers to the still/disabled-codec path (or the browser on web).
#[cfg(not(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
)))]
pub(super) fn decode_with_limits(
    _bytes: &Arc<[u8]>,
    _max_px: Option<u32>,
    _limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    if !alive() { AnimatedDecode::Cancelled } else { AnimatedDecode::NotAnimated }
}