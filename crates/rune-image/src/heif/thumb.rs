//! Pure-Rust eligibility, selection, and color-profile rules for embedded HEIF/HEIC `thmb` items.
//!
//! Kept free of `unsafe` and `libheif` calls so every guard is unit-tested even when the opt-in
//! `heif` feature or a system `libheif` library is absent.

use super::checked_handle_dims;
use crate::mips::ResizeTarget;
use crate::{ColorGamut, ImageLimits};

/// Maximum number of embedded `thmb` references inspected on a single primary image so hostile
/// containers cannot trigger unbounded handle enumeration.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(super) const MAX_THUMBNAILS: usize = 16;

/// Maximum relative aspect-ratio difference (2%) allowed between a thumbnail and the primary
/// image, accommodating 1–2 px integer rounding while rejecting cropped, letterboxed, or
/// unrotated (90°/270°) thumbnails.
const ASPECT_TOLERANCE_NUM: u128 = 2;
const ASPECT_TOLERANCE_DEN: u128 = 100;

/// Metadata read from a candidate `thmb` item handle before pixel decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(super) struct ThumbCandidate {
    /// Optional coded `ispe` `(width, height)` when exported and positive.
    pub(super) ispe: Option<(i32, i32)>,
    /// Post-transform (`clap`/`irot`/`imir`) width reported by `libheif`.
    pub(super) raw_width: i32,
    /// Post-transform (`clap`/`irot`/`imir`) height reported by `libheif`.
    pub(super) raw_height: i32,
    /// Whether the thumbnail item carries an alpha channel.
    pub(super) has_alpha: bool,
}

/// Computes the minimum post-transform `(width, height)` a thumbnail must cover to serve `target`
/// for a primary image of post-transform size `(primary_w, primary_h)` without upscaling.
///
/// Returns `None` when no resize is requested or when the target already requires full primary
/// resolution.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(super) fn required_thumbnail_size(
    primary_w: u32,
    primary_h: u32,
    target: Option<ResizeTarget>,
) -> Option<(u32, u32)> {
    let target = target?;
    if primary_w == 0 || primary_h == 0 || target.width == 0 || target.height == 0 {
        return None;
    }
    let (need_w, need_h) = target.dimensions(primary_w, primary_h);
    if need_w == 0 || need_h == 0 || (need_w >= primary_w && need_h >= primary_h) {
        return None;
    }
    Some((need_w, need_h))
}

/// Returns `true` when `thumb_w / thumb_h` matches `primary_w / primary_h` within 2% using
/// overflow-free `u128` cross-multiplication.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(super) fn aspect_matches(thumb_w: u32, thumb_h: u32, primary_w: u32, primary_h: u32) -> bool {
    if thumb_w == 0 || thumb_h == 0 || primary_w == 0 || primary_h == 0 {
        return false;
    }
    let lhs = u128::from(thumb_w) * u128::from(primary_h);
    let rhs = u128::from(primary_w) * u128::from(thumb_h);
    let diff = lhs.abs_diff(rhs);
    let max_prod = lhs.max(rhs);
    diff * ASPECT_TOLERANCE_DEN <= max_prod * ASPECT_TOLERANCE_NUM
}

/// Validates a candidate thumbnail against `limits`, alpha parity, aspect ratio, minimum target
/// dimensions, and strict pixel-count savings relative to the primary image.
///
/// Returns `Some(pixel_area)` when eligible so callers can pick the smallest qualifying item.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(super) fn eligible_area(
    candidate: ThumbCandidate,
    primary_w: u32,
    primary_h: u32,
    primary_has_alpha: bool,
    need_w: u32,
    need_h: u32,
    limits: ImageLimits,
) -> Option<u64> {
    if candidate.has_alpha != primary_has_alpha {
        return None;
    }
    if let Some((ispe_w, ispe_h)) = candidate.ispe {
        checked_handle_dims(ispe_w, ispe_h, limits).ok()?;
    }
    let (tw, th, _) = checked_handle_dims(candidate.raw_width, candidate.raw_height, limits).ok()?;
    if tw < need_w || th < need_h {
        return None;
    }
    let thumb_area = u64::from(tw).checked_mul(u64::from(th))?;
    let primary_area = u64::from(primary_w).checked_mul(u64::from(primary_h))?;
    if thumb_area >= primary_area {
        return None;
    }
    if !aspect_matches(tw, th, primary_w, primary_h) {
        return None;
    }
    Some(thumb_area)
}

/// Selects the index of the smallest eligible thumbnail in `candidates`.
#[cfg(test)]
pub(super) fn select_thumbnail(
    candidates: &[ThumbCandidate],
    primary_w: u32,
    primary_h: u32,
    primary_has_alpha: bool,
    need_w: u32,
    need_h: u32,
    limits: ImageLimits,
) -> Option<usize> {
    let mut best: Option<(usize, u64)> = None;
    for (idx, &candidate) in candidates.iter().take(MAX_THUMBNAILS).enumerate() {
        let Some(area) = eligible_area(
            candidate,
            primary_w,
            primary_h,
            primary_has_alpha,
            need_w,
            need_h,
            limits,
        ) else {
            continue;
        };
        if best.is_none_or(|(_, best_area)| area < best_area) {
            best = Some((idx, area));
        }
    }
    best.map(|(idx, _)| idx)
}

/// Resolves the ICC/`nclx` colour metadata to apply to a decoded thumbnail consistently with the
/// primary image.
///
/// - Uses the thumbnail's own readable ICC or `nclx` profile when present.
/// - Inherits the primary image's profile when the thumbnail omits a `colr` box.
/// - Returns `None` (triggering fallback to the primary image) when the thumbnail declares an
///   unreadable or unsupported `colr` box while the primary carries a known profile.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(super) fn resolve_thumbnail_color<'a>(
    thumb_icc: Option<&'a [u8]>,
    thumb_cicp: Option<ColorGamut>,
    thumb_profile_present: bool,
    primary_icc: Option<&'a [u8]>,
    primary_cicp: Option<ColorGamut>,
) -> Option<(Option<&'a [u8]>, Option<ColorGamut>)> {
    if thumb_icc.is_some() || thumb_cicp.is_some() {
        Some((thumb_icc, thumb_cicp))
    } else if !thumb_profile_present {
        Some((primary_icc, primary_cicp))
    } else if primary_icc.is_none() && primary_cicp.is_none() {
        Some((None, None))
    } else {
        None
    }
}
