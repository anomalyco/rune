//! Lightweight uninhabited/stateful stubs compiled when the default-on `animated` feature is
//! disabled (in non-test builds) or every animated image codec feature is disabled (`gif`,
//! `webp`, and `png` on native; `png` and `web-browser` on `wasm32-unknown-unknown`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(not(any(feature = "animated", test)))]
#[path = "rgba.rs"]
mod rgba;
#[cfg(not(any(feature = "animated", test)))]
pub use rgba::AnimatedRgba;
#[cfg(not(any(feature = "animated", test)))]
pub(crate) use rgba::{decode_animated_rgba_alive, keyed_id as animated_rgba_keyed_id};
#[cfg(not(any(feature = "animated", test)))]
pub(crate) enum StreamRgbaCursor {}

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
                any(feature = "gif", feature = "webp", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
mod disabled {
    use std::sync::Arc;
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    use std::sync::Weak;

    use super::AnimationControl;
    use crate::{Mip, MipChain};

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

    pub(crate) mod control {
        use std::sync::Arc;

        #[cfg(feature = "animated")]
        pub use super::super::AnimationControl;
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
        mod browser {
            #[inline]
            pub(crate) fn animated_mime(_bytes: &[u8]) -> Option<&'static str> {
                None
            }

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            #[allow(dead_code)]
            pub(crate) enum BrowserFrameStep {
                Continue,
                Stop,
                FallBackToStill,
            }

            pub(crate) struct BrowserAnimationBuilder;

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
            not(any(feature = "animated", test)),
            target_arch = "wasm32",
            target_os = "unknown",
            feature = "web-browser"
        ))]
        pub(crate) use browser::{BrowserAnimationBuilder, BrowserFrameStep, animated_mime};
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) enum StreamMotion {}

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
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
    pub(crate) enum Motion {}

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
        pub(crate) fn next_frame_rgba(
            &self,
            _index: usize,
            _cursor: &mut Option<crate::animated::StreamRgbaCursor>,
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
}

#[cfg(not(any(
    test,
    all(
        feature = "animated",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "gif", feature = "webp", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))
            ),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
        )
    )
)))]
#[allow(unused_imports)]
pub(crate) use disabled::*;

#[cfg(not(any(feature = "animated", test)))]
#[allow(dead_code)]
pub(crate) enum AnimatedFirstFrame {
    NotAnimated,
    Done(Result<(u32, u32, Vec<u8>, crate::ColorGamut), crate::ImageError>),
}

#[cfg(all(feature = "png", not(any(feature = "animated", test))))]
mod apng {
    use rune_codecs::png::{ApngDecoder, BlendOp, read_header};
    use rune_codecs::{AlphaMode, CodecError, DecodeLimits};

    use crate::{ColorGamut, ImageError, ImageLimits};

    pub(super) enum Outcome {
        UseStill,
        Cancelled,
        Frame0(u32, u32, Vec<u8>, ColorGamut),
        Err(ImageError),
    }

    #[cold]
    #[inline(never)]
    fn too_large() -> ImageError {
        ImageError("animation is too large".into())
    }

    fn map_err(err: CodecError) -> ImageError {
        match err {
            CodecError::DimensionsExceeded { .. }
            | CodecError::PixelsExceeded { .. }
            | CodecError::MemoryLimitExceeded { .. }
            | CodecError::OutOfMemory => too_large(),
            other => ImageError(other.to_string()),
        }
    }

    fn has_actl(bytes: &[u8]) -> bool {
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return false;
        }
        let mut pos = 8;
        while pos + 12 <= bytes.len() {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &bytes[pos + 4..pos + 8];
            let Some(next) = (pos + 12).checked_add(len).filter(|&n| n <= bytes.len()) else {
                return false;
            };
            if kind == b"acTL" {
                return true;
            }
            if kind == b"IDAT" || kind == b"IEND" {
                return false;
            }
            pos = next;
        }
        false
    }

    /// Decodes APNG frame 0 onto a transparent canvas only when `IDAT` is a separate static poster
    /// (no `fcTL` preceded `IDAT`), skipping frame 1+.
    pub(super) fn separate_frame0(
        bytes: &[u8],
        max_px: Option<u32>,
        limits: ImageLimits,
        scaled: bool,
        orient: bool,
        alive: &dyn Fn() -> bool,
    ) -> Outcome {
        if !alive() {
            return Outcome::Cancelled;
        }
        if !has_actl(bytes) {
            return Outcome::UseStill;
        }
        let (max_side, max_pixels, max_alloc) = if scaled {
            (
                limits.max_source_side(),
                limits.max_source_pixels(),
                limits.max_source_alloc(),
            )
        } else {
            (limits.max_side(), limits.max_pixels(), limits.max_alloc())
        };
        let Ok(hdr) = read_header(bytes) else {
            return Outcome::UseStill;
        };
        let (w, h) = (hdr.width, hdr.height);
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Outcome::UseStill;
        }
        let overhead = crate::decode::png_filter_overhead(h, hdr.interlace);
        let cap = usize::try_from(max_alloc.saturating_add(overhead)).unwrap_or(usize::MAX);
        let dl = DecodeLimits::new(max_side, max_side, max_pixels, cap);
        let Ok(mut dec) = ApngDecoder::new(bytes, dl) else {
            return Outcome::UseStill;
        };
        if !dec.has_default_image_only() {
            return Outcome::UseStill;
        }
        let fits = if scaled {
            limits.source_fits_alloc(w, h, 4)
                && max_px.is_none_or(|m| {
                    let (ow, oh) = crate::scaled_dimensions(w, h, m);
                    limits.fits(ow, oh, 4)
                })
        } else {
            limits.fits(w, h, 4)
        };
        if !fits {
            return Outcome::Err(too_large());
        }
        if !alive() {
            return Outcome::Cancelled;
        }
        let mut frame = match dec.next_frame(AlphaMode::Straight) {
            Ok(Some(f)) => f,
            Ok(None) => return Outcome::UseStill,
            Err(e) => return Outcome::Err(map_err(e)),
        };
        if !alive() {
            return Outcome::Cancelled;
        }
        let fc = frame.control;
        let (wu, hu) = (w as usize, h as usize);
        let (fw, fh, px, py) = (
            fc.width as usize,
            fc.height as usize,
            fc.x_offset as usize,
            fc.y_offset as usize,
        );
        if px.checked_add(fw).is_none_or(|e| e > wu) || py.checked_add(fh).is_none_or(|e| e > hu) {
            return Outcome::Err(ImageError(
                "APNG frame rectangle exceeds canvas bounds".into(),
            ));
        }
        let rgba_len = |a: usize, b: usize| a.checked_mul(b).and_then(|n| n.checked_mul(4));
        if rgba_len(fw, fh) != Some(frame.pixels.len()) {
            return Outcome::Err(ImageError("APNG frame buffer length mismatch".into()));
        }
        let Some(clen) = rgba_len(wu, hu).filter(|&n| (n as u64) <= max_alloc) else {
            return Outcome::Err(too_large());
        };
        let mut canvas = if (px, py, fw, fh) == (0, 0, wu, hu) {
            if fc.blend_op == BlendOp::Over {
                frame
                    .pixels
                    .chunks_exact_mut(4)
                    .filter(|p| p[3] == 0)
                    .for_each(|p| p.fill(0));
            }
            frame.pixels
        } else {
            let mut buf = Vec::new();
            if buf.try_reserve_exact(clen).is_err() {
                return Outcome::Err(too_large());
            }
            buf.resize(clen, 0);
            let (src, dst) = (frame.pixels.as_chunks::<4>().0, buf.as_chunks_mut::<4>().0);
            for fy in 0..fh {
                let (s, d) = (fy * fw, (py + fy) * wu + px);
                if fc.blend_op == BlendOp::Source {
                    dst[d..d + fw].copy_from_slice(&src[s..s + fw]);
                } else {
                    for fx in 0..fw {
                        if src[s + fx][3] != 0 {
                            dst[d + fx] = src[s + fx];
                        }
                    }
                }
            }
            buf
        };
        let cicp = crate::icc::png_cicp_gamut(bytes);
        let gamut = crate::icc::apply_rgba(dec.info().icc_profile(), cicp, &mut canvas);
        if !orient {
            return Outcome::Frame0(w, h, canvas, gamut);
        }
        let mut o = dec
            .info()
            .exif
            .as_deref()
            .and_then(crate::decode::orient::Orientation::from_exif_chunk)
            .unwrap_or(crate::decode::orient::Orientation::NoTransforms);
        if o == crate::decode::orient::Orientation::NoTransforms {
            o = crate::scaled::png_exif_orientation(bytes);
        }
        match o.apply_rgba(w, h, canvas) {
            Ok((ow, oh, raw)) if limits.source_fits_alloc(ow, oh, 4) => {
                Outcome::Frame0(ow, oh, raw, gamut)
            }
            Ok(_) => Outcome::Err(too_large()),
            Err(e) => Outcome::Err(e),
        }
    }
}

#[cfg(not(any(feature = "animated", test)))]
#[allow(dead_code)]
#[inline]
pub(crate) fn decode_first_frame_rgba(
    bytes: &[u8],
    limits: crate::ImageLimits,
) -> AnimatedFirstFrame {
    #[cfg(feature = "png")]
    match apng::separate_frame0(bytes, None, limits, true, true, &|| true) {
        apng::Outcome::UseStill | apng::Outcome::Cancelled => AnimatedFirstFrame::NotAnimated,
        apng::Outcome::Frame0(w, h, raw, gamut) => AnimatedFirstFrame::Done(Ok((w, h, raw, gamut))),
        apng::Outcome::Err(e) => AnimatedFirstFrame::Done(Err(e)),
    }
    #[cfg(not(feature = "png"))]
    {
        let _ = (bytes, limits);
        AnimatedFirstFrame::NotAnimated
    }
}

/// Outcome of attempting an animated decode when `animated` is disabled in non-test builds.
#[cfg(not(any(feature = "animated", test)))]
pub(crate) enum AnimatedDecode {
    NotAnimated,
    Cancelled,
    #[cfg_attr(not(feature = "png"), allow(dead_code))]
    Done(Result<crate::Decoded, crate::ImageError>),
}

/// With `animated` disabled, APNGs whose `IDAT` is a separate static poster decode only animation
/// frame 0 (preserving `ImageLimits::with_first_frame_only`); all other inputs defer to the
/// still-image path (or the browser on web) so callers receive frame 0 as a still image.
#[cfg(not(any(feature = "animated", test)))]
#[inline]
pub(crate) fn decode_with_limits(
    bytes: &Arc<[u8]>,
    max_px: Option<u32>,
    limits: crate::ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    #[cfg(feature = "png")]
    {
        let scaled = max_px.is_some();
        match apng::separate_frame0(bytes, max_px, limits, scaled, false, alive) {
            apng::Outcome::UseStill => {}
            apng::Outcome::Cancelled => return AnimatedDecode::Cancelled,
            apng::Outcome::Err(e) => return AnimatedDecode::Done(Err(e)),
            apng::Outcome::Frame0(w, h, raw, gamut) => {
                let cap = if scaled {
                    limits.max_source_side()
                } else {
                    limits.max_side()
                };
                let (fw, fh, raw) = match crate::mips::maybe_downsample_rgba_with_max_source(
                    w, h, raw, max_px, cap,
                ) {
                    Ok(v) => v,
                    Err(e) => return AnimatedDecode::Done(Err(e)),
                };
                return match crate::mips::mip_chain_from_owned_alive(
                    fw,
                    fh,
                    raw,
                    None,
                    gamut,
                    limits.mips(),
                    alive,
                ) {
                    Some(res) => AnimatedDecode::Done(res),
                    None => AnimatedDecode::Cancelled,
                };
            }
        }
    }
    #[cfg(not(feature = "png"))]
    let _ = (bytes, max_px, limits);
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
