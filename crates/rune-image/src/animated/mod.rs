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

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use std::io::Cursor;
use std::sync::Arc;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::Weak;

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use image::{AnimationDecoder, ImageDecoder};

pub(crate) mod clock;
pub(crate) mod control;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod control_tests;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod pause_tests;
pub(crate) mod scan;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod stream;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests;
pub(crate) mod web;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod worker;

pub use control::AnimationControl;

use super::{Decoded, ImageError, ImageLimits, Mip, MipChain};
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use super::{icc, scaled_dimensions};
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use crate::mips::{maybe_downsample_rgba_with_max_source, mip_chain};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::mips::mip_chain_eager;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use stream::StreamMotion;

/// Decoded pixels the frames of one eager animation may take, mips included; above this an
/// eager load shows its first frame still.
pub(crate) const BUDGET: u64 = 256 << 20;

/// Approximate CPU bytes retained by one animation frame's mip chain (`w * h * 4 * 4/3`).
pub(crate) fn eager_frame_bytes(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height) * 16 / 3).max(1)
}

/// Maximum total bytes an eager animation may retain under `limits`.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(crate) fn eager_animation_budget(limits: ImageLimits) -> u64 {
    let cap = BUDGET.min(limits.max_alloc());
    limits.stream_animations_over().map_or(cap, |t| t.min(cap))
}

/// Whether `frame_count` frames of `per_frame` bytes fit within `eager_budget`.
pub(crate) fn fits_eager_budget(frame_count: usize, per_frame: u64, eager_budget: u64) -> bool {
    (frame_count as u64).saturating_mul(per_frame) <= eager_budget
}

/// Eagerly decoded frames after frame 0 (which lives in `Decoded::mips`) and frame timing.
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
pub(crate) enum Motion {
    Eager(EagerMotion),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Stream(Arc<StreamMotion>),
}

/// Result of reconstructing a slot's pixels in `Backing::Gpu` mode.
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
    pub(crate) fn is_stream(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        { matches!(self, Motion::Stream(_)) }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        { false }
    }

    #[cfg(test)]
    pub(crate) fn eager_frames(&self) -> Option<&[MipChain]> {
        match self {
            Motion::Eager(m) => Some(&m.frames),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Motion::Stream(_) => None,
        }
    }
}

/// Outcome of attempting an animated decode.
pub(crate) enum AnimatedDecode {
    /// Bytes are not an animated format (or have only one frame in the header); decode as still.
    NotAnimated,
    /// Nobody holds the image handle anymore; stop without falling back or waking.
    Cancelled,
    /// Animation decoding finished (either animated or fell back to frame 0 still, or failed).
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")), allow(dead_code))]
    Done(Result<Decoded, ImageError>),
}

/// Without the `png` feature on `wasm32`, animated formats decode in the browser (WebCodecs
/// `ImageDecoder` where available, falling back to `createImageBitmap`'s first frame).
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")))]
pub(super) fn decode_with_limits(
    _bytes: &Arc<[u8]>,
    _max_px: Option<u32>,
    _limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    if !alive() { AnimatedDecode::Cancelled } else { AnimatedDecode::NotAnimated }
}

/// Which animated format `bytes` sniff as for Rust decoding. A web build hands GIF and WebP to
/// the browser (WebCodecs `ImageDecoder` when available, falling back to `createImageBitmap`).
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Gif,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    WebP,
    Png,
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn sniff(bytes: &[u8]) -> Option<Kind> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if bytes.starts_with(b"GIF8") {
        return Some(Kind::Gif);
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(Kind::WebP);
    }
    bytes.starts_with(b"\x89PNG\r\n\x1a\n").then_some(Kind::Png)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) type CodecFrames = image::Frames<'static>;

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn decoder_limits(budget: ImageLimits, scaled: bool) -> image::Limits {
    let mut limits = image::Limits::default();
    let side = if scaled { budget.max_source_side() } else { budget.max_side() };
    let alloc = if scaled { budget.max_source_alloc() } else { budget.max_alloc() };
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(alloc);
    limits
}

/// Opens a fresh `image::Frames<'static>` decoder over shared encoded bytes, with the
/// animation's canvas size.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn open_frames(
    kind: Kind,
    bytes: Arc<[u8]>,
    limits: ImageLimits,
    scaled: bool,
) -> Result<(CodecFrames, (u32, u32)), ImageError> {
    let error = |e: image::ImageError| ImageError(e.to_string());
    let img_limits = decoder_limits(limits, scaled);
    let cursor = Cursor::new(bytes);
    match kind {
        Kind::Gif => {
            let mut decoder = image::codecs::gif::GifDecoder::new(cursor).map_err(error)?;
            decoder.set_limits(img_limits).map_err(error)?;
            let size = decoder.dimensions();
            Ok((decoder.into_frames(), size))
        }
        Kind::WebP => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(cursor).map_err(error)?;
            decoder.set_limits(img_limits).map_err(error)?;
            decoder.set_background_color(image::Rgba([0, 0, 0, 0])).map_err(error)?;
            let size = decoder.dimensions();
            Ok((decoder.into_frames(), size))
        }
        Kind::Png => {
            let decoder = image::codecs::png::PngDecoder::with_limits(cursor, img_limits).map_err(error)?;
            let size = decoder.dimensions();
            let decoder = decoder.apng().map_err(error)?;
            Ok((decoder.into_frames(), size))
        }
    }
}

/// Converts ICC, optionally downsamples to `max_px`, and builds a linear-premultiplied mip chain.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn decode_frame_chain(
    mut buffer: image::RgbaImage,
    transform: Option<&icc::Transform>,
    max_px: Option<u32>,
    limits: ImageLimits,
) -> Result<MipChain, ImageError> {
    if let Some(transform) = transform {
        transform.apply_rgba(&mut buffer);
    }
    let (w, h) = (buffer.width(), buffer.height());
    let max_source_side = if max_px.is_some() { limits.max_source_side() } else { limits.max_side() };
    let (w, h, raw) = maybe_downsample_rgba_with_max_source(w, h, buffer.into_raw(), max_px, max_source_side)?;
    Ok(mip_chain(w, h, &raw)?.mips)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn decode_frame_mips(
    mut buffer: image::RgbaImage,
    transform: Option<&icc::Transform>,
    max_px: Option<u32>,
    limits: ImageLimits,
) -> Result<Vec<Mip>, ImageError> {
    if let Some(transform) = transform {
        transform.apply_rgba(&mut buffer);
    }
    let (w, h) = (buffer.width(), buffer.height());
    let max_source_side = if max_px.is_some() { limits.max_source_side() } else { limits.max_side() };
    let (w, h, raw) = maybe_downsample_rgba_with_max_source(w, h, buffer.into_raw(), max_px, max_source_side)?;
    mip_chain_eager(w, h, &raw)
}

/// The size refusal [`decode_with_limits`] returns, outlined off it.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[cold]
#[inline(never)]
fn too_large() -> ImageError {
    ImageError("animation is too large".into())
}

/// Decodes an animation of more than one frame, returns [`AnimatedDecode::NotAnimated`] for a
/// still or non-animated format, or returns [`AnimatedDecode::Cancelled`] if `alive` turns false
/// before or between frames.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
pub(super) fn decode_with_limits(
    bytes: &Arc<[u8]>,
    max_px: Option<u32>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    if !alive() { return AnimatedDecode::Cancelled; }
    let Some(kind) = sniff(bytes) else { return AnimatedDecode::NotAnimated; };
    let error = |e: image::ImageError| ImageError(e.to_string());
    let img_limits = decoder_limits(limits, max_px.is_some());
    let cursor = Cursor::new(Arc::clone(bytes));
    // Each format's own loop count: a GIF's says how often it repeats after its first play, a
    // WebP's and an APNG's how often it plays (as browsers count them).
    let (size, icc_profile, mut frames, plays) = match kind {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        Kind::Gif => {
            let Ok(mut decoder) = image::codecs::gif::GifDecoder::new(cursor) else {
                return AnimatedDecode::NotAnimated;
            };
            decoder.set_limits(img_limits).ok();
            let icc_profile = decoder.icc_profile().ok().flatten();
            let plays = finite(decoder.loop_count()).map(|n| n.saturating_add(1));
            (decoder.dimensions(), icc_profile, decoder.into_frames(), plays)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        Kind::WebP => {
            let Ok(mut decoder) = image::codecs::webp::WebPDecoder::new(cursor) else {
                return AnimatedDecode::NotAnimated;
            };
            if !decoder.has_animation() { return AnimatedDecode::NotAnimated; }
            decoder.set_limits(img_limits).ok();
            let icc_profile = decoder.icc_profile().ok().flatten();
            // Browsers composite on transparency, whatever background the file names.
            if decoder.set_background_color(image::Rgba([0, 0, 0, 0])).is_err() {
                return AnimatedDecode::NotAnimated;
            }
            let plays = finite(decoder.loop_count());
            (decoder.dimensions(), icc_profile, decoder.into_frames(), plays)
        }
        Kind::Png => {
            let Ok(mut decoder) = image::codecs::png::PngDecoder::with_limits(cursor, img_limits) else {
                return AnimatedDecode::NotAnimated;
            };
            if !decoder.is_apng().ok().unwrap_or(false) { return AnimatedDecode::NotAnimated; }
            let size = decoder.dimensions();
            let icc_profile = decoder.icc_profile().ok().flatten();
            let Ok(decoder) = decoder.apng() else { return AnimatedDecode::NotAnimated; };
            let plays = finite(decoder.loop_count());
            (size, icc_profile, decoder.into_frames(), plays)
        }
    };
    let (w, h) = size;
    let (out_w, out_h) = match max_px {
        Some(m) => {
            if !limits.source_fits_alloc(w, h, 4) {
                return AnimatedDecode::Done(Err(too_large()));
            }
            let (ow, oh) = scaled_dimensions(w, h, m);
            if !limits.fits(ow, oh, 4) {
                return AnimatedDecode::Done(Err(too_large()));
            }
            (ow, oh)
        }
        None => {
            if !limits.fits(w, h, 4) {
                return AnimatedDecode::Done(Err(too_large()));
            }
            (w, h)
        }
    };
    let cicp = if kind == Kind::Png { icc::png_cicp_gamut(bytes) } else { None };
    let (gamut, transform) = match icc::classify_rgba(icc_profile.as_deref(), cicp) {
        icc::RgbaColorAction::Keep(gamut) => (gamut, None),
        icc::RgbaColorAction::Convert(t) => (crate::ColorGamut::Srgb, Some(t)),
    };
    if limits.first_frame_only() {
        if !alive() { return AnimatedDecode::Cancelled; }
        let first = match frames.next() {
            Some(Ok(frame)) => {
                if !alive() { return AnimatedDecode::Cancelled; }
                match decode_frame_chain(frame.into_buffer(), transform.as_ref(), max_px, limits) {
                    Ok(mips) => mips,
                    Err(e) => return AnimatedDecode::Done(Err(e)),
                }
            }
            Some(Err(e)) => return AnimatedDecode::Done(Err(error(e))),
            None => return AnimatedDecode::NotAnimated,
        };
        return AnimatedDecode::Done(Ok(Decoded {
            mips: first,
            motion: None,
            intrinsic: None,
            gamut,
        }));
    }
    let per_frame = eager_frame_bytes(out_w, out_h);
    let cap = BUDGET.min(limits.max_alloc());
    let stream_threshold = limits.stream_animations_over().map(|t| t.min(cap));

    // When streaming is opted in on native, scan the container's block/chunk structure first so
    // animations over the threshold decode only frame 0 up front.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if let Some(threshold) = stream_threshold {
        if !alive() { return AnimatedDecode::Cancelled; }
        let scanned_ends = match kind {
            Kind::Gif => scan::scan_gif_ends(bytes),
            Kind::WebP => scan::scan_webp_ends(bytes),
            Kind::Png => scan::scan_apng_ends(bytes),
        };
        if let Some(ends) = scanned_ends
            && ends.len() >= 2
            && (ends.len() as u64).saturating_mul(per_frame) > threshold
        {
            if !alive() { return AnimatedDecode::Cancelled; }
            let first = match frames.next() {
                Some(Ok(frame)) => {
                    if !alive() { return AnimatedDecode::Cancelled; }
                    match decode_frame_chain(frame.into_buffer(), transform.as_ref(), max_px, limits) {
                        Ok(mips) => mips,
                        Err(e) => return AnimatedDecode::Done(Err(e)),
                    }
                }
                Some(Err(e)) => return AnimatedDecode::Done(Err(error(e))),
                None => return AnimatedDecode::Done(Err(ImageError("animation has no frames".into()))),
            };
            let stream = StreamMotion::new(kind, Arc::clone(bytes), max_px, limits, transform, ends, plays);
            return AnimatedDecode::Done(Ok(Decoded {
                mips: first,
                motion: Some(Box::new(Motion::Stream(stream))),
                intrinsic: None,
                gamut,
            }));
        }
    }

    let eager_budget = stream_threshold.unwrap_or(cap);
    let mut chains = Vec::new();
    let mut ends = Vec::new();
    let mut elapsed = 0.0;
    loop {
        if !alive() { return AnimatedDecode::Cancelled; }
        let Some(frame) = frames.next() else { break; };
        if !alive() { return AnimatedDecode::Cancelled; }
        let frame = match frame {
            Ok(frame) => frame,
            // A truncated file plays the frames it has, as browsers do.
            Err(_) if !chains.is_empty() => break,
            Err(e) => return AnimatedDecode::Done(Err(error(e))),
        };
        if !chains.is_empty() && !fits_eager_budget(chains.len() + 1, per_frame, eager_budget) {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            if stream_threshold.is_some() {
                let (numer, denom) = frame.delay().numer_denom_ms();
                let ms = f64::from(numer) / f64::from(denom.max(1));
                elapsed += scan::frame_duration_secs(ms);
                ends.push(elapsed);
                for rem in frames {
                    if !alive() { return AnimatedDecode::Cancelled; }
                    let Ok(rem) = rem else { break };
                    let (numer, denom) = rem.delay().numer_denom_ms();
                    let ms = f64::from(numer) / f64::from(denom.max(1));
                    elapsed += scan::frame_duration_secs(ms);
                    ends.push(elapsed);
                }
                let first = chains.into_iter().next().expect("non-empty chains");
                let stream = StreamMotion::new(kind, Arc::clone(bytes), max_px, limits, transform, ends, plays);
                return AnimatedDecode::Done(Ok(Decoded {
                    mips: first,
                    motion: Some(Box::new(Motion::Stream(stream))),
                    intrinsic: None,
                    gamut,
                }));
            }
            return AnimatedDecode::Done(still(chains, gamut));
        }
        let (numer, denom) = frame.delay().numer_denom_ms();
        let ms = f64::from(numer) / f64::from(denom.max(1));
        elapsed += scan::frame_duration_secs(ms);
        match decode_frame_chain(frame.into_buffer(), transform.as_ref(), max_px, limits) {
            Ok(mips) => chains.push(mips),
            Err(e) => return AnimatedDecode::Done(Err(e)),
        }
        ends.push(elapsed);
    }
    if chains.len() < 2 {
        return if chains.is_empty() {
            AnimatedDecode::NotAnimated
        } else {
            AnimatedDecode::Done(still(chains, gamut))
        };
    }
    let mut chains = chains.into_iter();
    let first = chains.next().expect("two frames or more");
    AnimatedDecode::Done(Ok(Decoded {
        mips: first,
        motion: Some(Box::new(Motion::eager(chains.collect(), ends, plays))),
        intrinsic: None,
        gamut,
    }))
}

/// The first frame alone, for an animation too large to hold.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn still(chains: Vec<MipChain>, gamut: crate::ColorGamut) -> Result<Decoded, ImageError> {
    let first = chains.into_iter().next().ok_or_else(|| ImageError("animation has no frames".into()))?;
    Ok(Decoded { mips: first, motion: None, intrinsic: None, gamut })
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn finite(count: image::metadata::LoopCount) -> Option<u32> {
    match count {
        image::metadata::LoopCount::Infinite => None,
        image::metadata::LoopCount::Finite(n) => Some(n.get()),
    }
}
