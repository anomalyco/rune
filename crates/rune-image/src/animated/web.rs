//! WebCodecs `ImageDecoder` helpers shared between `wasm32` runtime decoding and native unit tests.
//!
//! Keeps format sniffing, loop-count conversion, frame timing, dimension checks, and eager
//! memory-budget enforcement platform-independent so every rule matches native eager animations
//! and is unit-tested on native hosts.

use super::{Motion, eager_animation_budget, eager_frame_bytes, fits_eager_budget, scan};
use crate::{Decoded, ImageError, ImageLimits, MipChain, scaled_dimensions};

/// Whether a browser-decoded load should attempt multi-frame animation decoding.
///
/// [`ImageLimits::first_frame_only`] disables animation on both unscaled and scaled loads and
/// takes precedence over [`ImageLimits::stream_animations_over`].
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) const fn allow_browser_animation(max_raster_px: Option<u32>, limits: ImageLimits) -> bool {
    if limits.first_frame_only() {
        false
    } else if max_raster_px.is_some() {
        limits.stream_animations_over().is_some()
    } else {
        true
    }
}

/// Returns the canonical MIME type for a browser-decoded format that can animate (GIF, animated
/// WebP, APNG, or animated AVIF `avis`), or `None` for still formats so they go straight to
/// `createImageBitmap`.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) fn animated_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if is_animated_webp(bytes) {
        return Some("image/webp");
    }
    if is_apng(bytes) {
        return Some("image/png");
    }
    if crate::header::bmff::is_avif_sequence(bytes) {
        return Some("image/avif");
    }
    None
}

/// RFC 9649 §2.7: an animated WebP starts with `RIFF....WEBP` followed by a `VP8X` chunk whose
/// flags byte (offset 20) sets the Animation bit (`0x02`).
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
fn is_animated_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 21
        && &bytes[..4] == b"RIFF"
        && &bytes[8..12] == b"WEBP"
        && &bytes[12..16] == b"VP8X"
        && (bytes[20] & 0x02) != 0
}

/// APNG specification: an `acTL` chunk appears before the first `IDAT` with `num_frames > 1`.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
fn is_apng(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let Some(data_end) = (pos + 8).checked_add(len) else { break };
        let Some(next) = data_end.checked_add(4) else { break };
        if next > bytes.len() {
            break;
        }
        if kind == b"acTL" && len == 8 {
            let num_frames = u32::from_be_bytes([
                bytes[pos + 8],
                bytes[pos + 9],
                bytes[pos + 10],
                bytes[pos + 11],
            ]);
            return num_frames > 1;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        pos = next;
    }
    false
}

/// Converts WebCodecs `ImageTrack.repetitionCount` into Rune's play count (`None` loops forever).
///
/// Per W3C WebCodecs, `Infinity` repeats forever, `0` plays once (0 repeats), and finite `n`
/// repeats `n` times (`n + 1` plays total). Non-finite or negative values loop forever.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) fn plays_from_repetition_count(repetition_count: f64) -> Option<u32> {
    if !repetition_count.is_finite() || repetition_count < 0.0 {
        return None;
    }
    let repeats = repetition_count.trunc();
    if repeats >= f64::from(u32::MAX) {
        Some(u32::MAX)
    } else {
        Some((repeats as u32).saturating_add(1))
    }
}

/// Decision for a single frame decoded by WebCodecs `ImageDecoder`.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrowserFrameStep {
    /// Frame fits limits and budget; build its mips and continue.
    Continue,
    /// Stop decoding further frames and keep frames accepted so far (e.g. dimension mismatch).
    Stop,
    /// Animation exceeds the eager memory budget; keep frame 0 still and stop.
    FallBackToStill,
}

/// The pixel-budget refusal [`BrowserAnimationBuilder::check_frame`] returns, outlined off it.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("exceeds pixel budget".into())
}

/// Accumulates WebCodecs `ImageDecoder` frames using the same dimension, memory-budget, timing,
/// and loop-count rules as native eager animation decoding.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) struct BrowserAnimationBuilder {
    frame_count: usize,
    plays: Option<u32>,
    limits: ImageLimits,
    max_raster_px: Option<u32>,
    first_src_size: Option<(u32, u32)>,
    per_frame: u64,
    eager_budget: u64,
    first_mips: Option<MipChain>,
    rest: Vec<MipChain>,
    ends: Vec<f64>,
    elapsed: f64,
    fell_back_to_still: bool,
}

#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
impl BrowserAnimationBuilder {
    pub(crate) fn new(
        frame_count: usize,
        repetition_count: f64,
        limits: ImageLimits,
        max_raster_px: Option<u32>,
    ) -> Self {
        Self {
            frame_count,
            plays: plays_from_repetition_count(repetition_count),
            limits,
            max_raster_px,
            first_src_size: None,
            per_frame: 1,
            eager_budget: eager_animation_budget(limits),
            first_mips: None,
            rest: Vec::with_capacity(frame_count.saturating_sub(1).min(256)),
            ends: Vec::with_capacity(frame_count.min(256)),
            elapsed: 0.0,
            fell_back_to_still: false,
        }
    }

    /// Validates a decoded frame's source dimensions before downsampling or mip generation.
    pub(crate) fn check_frame(&mut self, src_w: u32, src_h: u32) -> Result<BrowserFrameStep, ImageError> {
        match self.first_src_size {
            None => {
                let (out_w, out_h) = match self.max_raster_px {
                    Some(m) => {
                        if !self.limits.source_fits_alloc(src_w, src_h, 4) {
                            return Err(over_budget());
                        }
                        let (ow, oh) = scaled_dimensions(src_w, src_h, m);
                        if !self.limits.fits(ow, oh, 4) {
                            return Err(over_budget());
                        }
                        (ow, oh)
                    }
                    None => {
                        if !self.limits.fits(src_w, src_h, 4) {
                            return Err(over_budget());
                        }
                        (src_w, src_h)
                    }
                };
                self.first_src_size = Some((src_w, src_h));
                self.per_frame = eager_frame_bytes(out_w, out_h);
                Ok(BrowserFrameStep::Continue)
            }
            Some((fw, fh)) => {
                if src_w != fw || src_h != fh {
                    return Ok(BrowserFrameStep::Stop);
                }
                let next_count = 1usize.saturating_add(self.rest.len()).saturating_add(1);
                if !fits_eager_budget(next_count, self.per_frame, self.eager_budget) {
                    self.fell_back_to_still = true;
                    return Ok(BrowserFrameStep::FallBackToStill);
                }
                Ok(BrowserFrameStep::Continue)
            }
        }
    }

    /// Records a frame's mip chain and WebCodecs microsecond duration. After frame 0, returns
    /// [`BrowserFrameStep::FallBackToStill`] immediately if the declared frame count exceeds the
    /// eager memory budget so remaining frames are not decoded unnecessarily.
    pub(crate) fn push_frame(&mut self, duration_us: f64, mips: MipChain) -> BrowserFrameStep {
        let ms = if duration_us.is_finite() && duration_us > 0.0 {
            duration_us / 1000.0
        } else {
            0.0
        };
        self.elapsed += scan::frame_duration_secs(ms);
        self.ends.push(self.elapsed);
        if self.first_mips.is_none() {
            self.first_mips = Some(mips);
            if self.limits.first_frame_only()
                || !fits_eager_budget(self.frame_count, self.per_frame, self.eager_budget)
            {
                self.fell_back_to_still = true;
                return BrowserFrameStep::FallBackToStill;
            }
        } else {
            self.rest.push(mips);
        }
        BrowserFrameStep::Continue
    }

    /// Consumes the builder into a [`Decoded`] image (animated when at least two frames were
    /// accepted within budget, or frame 0 still otherwise).
    pub(crate) fn finish(self) -> Option<Decoded> {
        let first = self.first_mips?;
        let motion = if self.fell_back_to_still || self.rest.is_empty() {
            None
        } else {
            Some(Box::new(Motion::eager(self.rest, self.ends, self.plays)))
        };
        Some(Decoded { mips: first, blocks: None, motion, intrinsic: None, gamut: crate::ColorGamut::Srgb, opaque: false })
    }
}
