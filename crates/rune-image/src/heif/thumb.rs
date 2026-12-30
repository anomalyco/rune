//! Pure-Rust eligibility, aspect-ratio, and colour-profile rules for HEIF/HEIC embedded
//! thumbnail (`thmb`) fast paths.
#![deny(unsafe_code)]

use crate::ColorGamut;
use crate::mips::ResizeTarget;

/// Maximum number of embedded thumbnail IDs inspected per primary image.
#[cfg_attr(not(all(feature = "heif", any(unix, windows))), allow(dead_code))]
pub(crate) const MAX_THUMBNAILS: usize = 16;

/// Relative aspect-ratio tolerance denominator (`1 / 50` = `2%`), allowing integer / YUV 4:2:0
/// even-dimension rounding on thumbnails while rejecting cropped or unrotated thumbnails.
const ASPECT_TOLERANCE_DENOM: u128 = 50;

/// Decode target that may safely use an embedded HEIF/HEIC `thmb` item instead of decoding the
/// full-resolution primary image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThumbnailTarget {
    /// Scaled, resized, or contain decode with a target physical box and fit mode.
    Resize(ResizeTarget),
    /// Center-cropped square cover decode (`px × px`).
    Cover(u32),
}

impl ThumbnailTarget {
    /// Whether decoding the primary `(primary_w, primary_h)` image requires downscaling for this
    /// target (if not, the primary image should be decoded directly).
    #[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
    pub(crate) fn needs_downscale(self, primary_w: u32, primary_h: u32) -> bool {
        if primary_w == 0 || primary_h == 0 {
            return false;
        }
        match self {
            Self::Resize(target) => {
                let (req_w, req_h) = target.dimensions(primary_w, primary_h);
                req_w < primary_w || req_h < primary_h
            }
            Self::Cover(px) => px > 0 && primary_w.min(primary_h) > px,
        }
    }

    /// Whether a thumbnail's post-transform `(thumb_w, thumb_h)` dimensions cover the requested
    /// output without upsampling.
    #[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
    pub(crate) fn covers_target(
        self,
        primary_w: u32,
        primary_h: u32,
        thumb_w: u32,
        thumb_h: u32,
    ) -> bool {
        match self {
            Self::Resize(target) => {
                let (req_w, req_h) = target.dimensions(primary_w, primary_h);
                thumb_w >= req_w && thumb_h >= req_h
            }
            Self::Cover(px) => px > 0 && thumb_w.min(thumb_h) >= px,
        }
    }
}

/// Post-transform primary image metadata used to validate embedded thumbnail candidates.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PrimaryMeta {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_alpha: bool,
}

/// Post-transform metadata for one embedded `thmb` candidate handle.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ThumbCandidate {
    pub(crate) id: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_alpha: bool,
}

/// Colour metadata read from a `libheif` image handle (`rICC`/`prof`, `nclx`, absent, or
/// unreadable/oversized).
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandleColor {
    /// No colour profile attached (`HEIF_COLOR_PROFILE_TYPE_NOT_PRESENT`), or `nclx` with
    /// unspecified primaries (`2`) and SDR/unspecified transfer (`1 | 2 | 13`).
    None,
    /// Embedded raw ICC profile bytes (`rICC` or `prof`, bounded by `MAX_PROFILE_BYTES`).
    RawIcc(Vec<u8>),
    /// Explicit `nclx` colour profile with primaries/transfer mapped via [`crate::icc::cicp_gamut`].
    Nclx(Option<ColorGamut>),
    /// Handle advertised a profile (`rICC`/`prof`/`nclx`/unknown) that could not be read or
    /// exceeded `MAX_PROFILE_BYTES`.
    Unreadable,
}

impl HandleColor {
    /// Converts this handle's colour metadata to arguments for [`crate::icc::apply_rgba`],
    /// degrading missing/unreadable profiles safely to `(None, None)`.
    #[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
    pub(crate) fn as_icc_and_cicp(&self) -> (Option<&[u8]>, Option<ColorGamut>) {
        match self {
            Self::RawIcc(bytes) => (Some(bytes.as_slice()), None),
            Self::Nclx(gamut) => (None, *gamut),
            Self::None | Self::Unreadable => (None, None),
        }
    }
}

/// Resolves the `(icc, cicp)` colour metadata to apply to a decoded thumbnail consistently with
/// the primary image.
///
/// - Rejects (`None`) when the thumbnail advertised an unreadable/oversized/unknown profile, or
///   when the thumbnail carries an unrecognized `nclx` profile while the primary has a known
///   ICC or `nclx` profile.
/// - Uses the thumbnail's own `rICC`/`prof` or recognized `nclx` gamut when explicitly tagged.
/// - Inherits the primary image's colour profile when the thumbnail omits `colr` (or has
///   unspecified primaries).
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn resolve_thumbnail_color<'a>(
    primary: &'a HandleColor,
    thumb: &'a HandleColor,
) -> Option<(Option<&'a [u8]>, Option<ColorGamut>)> {
    match thumb {
        HandleColor::Unreadable => None,
        HandleColor::RawIcc(bytes) => Some((Some(bytes.as_slice()), None)),
        HandleColor::Nclx(Some(gamut)) => Some((None, Some(*gamut))),
        HandleColor::None => Some(primary.as_icc_and_cicp()),
        HandleColor::Nclx(None) => match primary {
            HandleColor::RawIcc(_) | HandleColor::Nclx(Some(_)) => None,
            HandleColor::None | HandleColor::Nclx(None) | HandleColor::Unreadable => {
                Some((None, None))
            }
        },
    }
}

/// Returns `true` when `thumb`'s aspect ratio matches `primary`'s within `2%` (overflow-free,
/// symmetric cross-multiplication).
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn aspect_ratio_matches(primary: (u32, u32), thumb: (u32, u32)) -> bool {
    let (pw, ph) = primary;
    let (tw, th) = thumb;
    if pw == 0 || ph == 0 || tw == 0 || th == 0 {
        return false;
    }
    let lhs = u128::from(pw) * u128::from(th);
    let rhs = u128::from(tw) * u128::from(ph);
    let diff = lhs.abs_diff(rhs);
    let max_prod = lhs.max(rhs);
    diff.saturating_mul(ASPECT_TOLERANCE_DENOM) <= max_prod
}

/// Returns `true` when post-transform thumbnail dimensions `(tw, th)` are strictly smaller than
/// `primary`, cover `target` without upsampling, and match `primary`'s aspect ratio within
/// tolerance.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn is_eligible_dims(
    primary: (u32, u32),
    thumb: (u32, u32),
    target: ThumbnailTarget,
) -> bool {
    let (pw, ph) = primary;
    let (tw, th) = thumb;
    if pw == 0 || ph == 0 || tw == 0 || th == 0 || !target.needs_downscale(pw, ph) {
        return false;
    }
    let primary_area = u64::from(pw) * u64::from(ph);
    let thumb_area = u64::from(tw) * u64::from(th);
    thumb_area < primary_area
        && target.covers_target(pw, ph, tw, th)
        && aspect_ratio_matches((pw, ph), (tw, th))
}

/// Returns `true` when `candidate` matches `primary`'s alpha presence and satisfies all dimension,
/// target-coverage, and aspect-ratio requirements.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn is_eligible_candidate(
    primary: PrimaryMeta,
    candidate: ThumbCandidate,
    target: ThumbnailTarget,
) -> bool {
    candidate.has_alpha == primary.has_alpha
        && is_eligible_dims((primary.width, primary.height), (candidate.width, candidate.height), target)
}

/// Sorts eligible thumbnail candidates by pixel area ascending (smallest sufficient thumbnail
/// first), preserving container order on ties.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn sort_eligible_candidates<T>(candidates: &mut [(ThumbCandidate, T)]) {
    candidates.sort_by_key(|(c, _)| u64::from(c.width) * u64::from(c.height));
}
