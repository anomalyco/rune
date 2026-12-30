//! Pre-decoded straight-alpha RGBA8 animation descriptor ([`AnimatedRgba`]) and validation/upload
//! helper for [`crate::ImageCache::rgba_animated_keyed`].

use std::sync::Arc;

use crate::ColorGamut;
#[cfg(feature = "runtime")]
use crate::{Decoded, ImageError, ImageId, ImageLimits};

/// Pre-decoded straight-alpha 8-bit RGBA animation supplied directly in memory to
/// [`ImageCache::rgba_animated_keyed`](crate::ImageCache::rgba_animated_keyed).
///
/// Use this when an app decodes an animation out-of-process (for example in a sandboxed preview
/// worker) and wants to upload frames directly without re-encoding to APNG or GIF.
///
/// Construct with [`AnimatedRgba::new`] and customize optional fields with
/// [`AnimatedRgba::with_gamut`] and [`AnimatedRgba::with_plays`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct AnimatedRgba {
    /// Frame width in pixels (must be non-zero and fit [`ImageLimits`](crate::ImageLimits)).
    pub width: u32,
    /// Frame height in pixels (must be non-zero and fit [`ImageLimits`](crate::ImageLimits)).
    pub height: u32,
    /// Straight-alpha RGBA8 frames in display order, each tightly packed `width * height * 4`
    /// bytes (rows top first).
    pub frames: Vec<Arc<[u8]>>,
    /// Per-frame display durations in milliseconds, matching `frames.len()`. Delays `<= 10` ms are
    /// normalized to `100` ms, matching Rune's encoded animation decoders and browsers.
    pub delays_ms: Vec<u32>,
    /// Colour primaries of the RGBA8 pixels (defaults to [`ColorGamut::Srgb`]).
    pub gamut: ColorGamut,
    /// Number of times the animation plays; `None` loops forever (default). `Some(0)` is treated
    /// as `None`.
    pub plays: Option<u32>,
}

impl AnimatedRgba {
    /// Creates an `AnimatedRgba` descriptor with [`ColorGamut::Srgb`] and infinite looping.
    pub fn new(
        width: u32,
        height: u32,
        frames: Vec<Arc<[u8]>>,
        delays_ms: Vec<u32>,
    ) -> Self {
        Self {
            width,
            height,
            frames,
            delays_ms,
            gamut: ColorGamut::Srgb,
            plays: None,
        }
    }

    /// Sets the colour gamut of the supplied RGBA8 frames.
    #[inline]
    pub fn with_gamut(mut self, gamut: ColorGamut) -> Self {
        self.gamut = gamut;
        self
    }

    /// Sets the play count (`None` or `Some(0)` loops forever).
    #[inline]
    pub fn with_plays(mut self, plays: Option<u32>) -> Self {
        self.plays = plays.filter(|&n| n > 0);
        self
    }
}

/// Domain-separated cache identity for [`crate::ImageCache::rgba_animated_keyed`].
#[cfg(feature = "runtime")]
pub(crate) fn keyed_id(key: ImageId, limits: ImageLimits) -> ImageId {
    let mut hash = rune_core::blake3::Hasher::new();
    hash.update(b"rune-rgba8-animated-keyed\0");
    crate::decode::hash_limits(&mut hash, limits);
    hash.update(&key);
    *hash.finalize().as_bytes()
}

/// Validates `anim` against `limits` and builds an eager animated (or single-frame still)
/// [`Decoded`] image, failing with [`ImageError`] when invalid or over the eager byte budget.
#[cfg(feature = "runtime")]
pub(crate) fn decode_animated_rgba_alive(
    anim: AnimatedRgba,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() {
        return None;
    }
    let (width, height) = (anim.width, anim.height);
    if width == 0 || height == 0 {
        return Some(Err(ImageError("animated RGBA image has zero dimension".into())));
    }
    if anim.frames.is_empty() {
        return Some(Err(ImageError("animation has no frames".into())));
    }
    if anim.frames.len() != anim.delays_ms.len() {
        return Some(Err(ImageError(
            "animated RGBA frame and delay counts do not match".into(),
        )));
    }
    if !limits.fits(width, height, 4) {
        return Some(Err(ImageError("image exceeds pixel budget".into())));
    }
    let Some(expected_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return Some(Err(ImageError("image exceeds pixel budget".into())));
    };
    if anim.frames.iter().any(|frame| frame.len() != expected_len) {
        return Some(Err(ImageError(
            "animated RGBA frame byte length does not match dimensions".into(),
        )));
    }

    let use_count = if limits.first_frame_only() { 1 } else { anim.frames.len() };
    if use_count == 1 {
        return crate::mips::mip_chain_with_options_alive(
            width,
            height,
            &anim.frames[0],
            None,
            anim.gamut,
            limits.mips(),
            alive,
        );
    }

    #[cfg(any(
        test,
        all(
            feature = "animated",
            any(
                feature = "png",
                all(
                    not(all(target_arch = "wasm32", target_os = "unknown")),
                    any(
                        feature = "gif",
                        feature = "webp",
                        all(feature = "avif", not(target_arch = "arm")),
                        all(feature = "heif", any(unix, windows)),
                        all(feature = "webm", any(unix, windows)),
                    ),
                ),
                all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
            ),
        ),
    ))]
    {
        let per_frame = if limits.mips() {
            super::eager_frame_bytes(width, height)
        } else {
            (u64::from(width) * u64::from(height) * 4).max(1)
        };
        let cap = super::BUDGET.min(limits.max_alloc());
        if !super::fits_eager_budget(use_count, per_frame, cap) {
            return Some(Err(ImageError("animation exceeds pixel budget".into())));
        }

        let mut ends = Vec::new();
        if ends.try_reserve_exact(use_count).is_err() {
            return Some(Err(ImageError("animation exceeds pixel budget".into())));
        }
        let mut elapsed = 0.0;
        for &ms in &anim.delays_ms[..use_count] {
            elapsed += super::scan::frame_duration_secs(f64::from(ms));
            ends.push(elapsed);
        }

        let mut first = None;
        let mut rest = Vec::new();
        if rest.try_reserve_exact(use_count - 1).is_err() {
            return Some(Err(ImageError("animation exceeds pixel budget".into())));
        }
        for frame in &anim.frames[..use_count] {
            if !alive() {
                return None;
            }
            let decoded = match crate::mips::mip_chain_with_options_alive(
                width,
                height,
                frame,
                None,
                anim.gamut,
                limits.mips(),
                alive,
            )? {
                Ok(d) => d,
                Err(e) => return Some(Err(e)),
            };
            if first.is_none() {
                first = Some(decoded.mips);
            } else {
                rest.push(decoded.mips);
            }
        }
        let Some(first_mips) = first else {
            return Some(Err(ImageError("animation has no frames".into())));
        };
        let plays = anim.plays.filter(|&n| n > 0);
        Some(Ok(Decoded {
            mips: first_mips,
            blocks: None,
            motion: Some(Box::new(super::Motion::eager(rest, ends, plays))),
            intrinsic: None,
            gamut: anim.gamut,
            opaque: false,
        }))
    }

    #[cfg(not(any(
        test,
        all(
            feature = "animated",
            any(
                feature = "png",
                all(
                    not(all(target_arch = "wasm32", target_os = "unknown")),
                    any(
                        feature = "gif",
                        feature = "webp",
                        all(feature = "avif", not(target_arch = "arm")),
                        all(feature = "heif", any(unix, windows)),
                        all(feature = "webm", any(unix, windows)),
                    ),
                ),
                all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
            ),
        ),
    )))]
    {
        #[cfg(not(feature = "animated"))]
        let msg = "animated RGBA images need rune's `animated` feature";
        #[cfg(feature = "animated")]
        let msg = "animated RGBA images need at least one animated image codec feature";
        Some(Err(ImageError(msg.into())))
    }
}
