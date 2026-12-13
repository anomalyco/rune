//! Pure Windows taskbar overlay badge mapping and premultiplied-BGRA disc rasterizer for
//! [`crate::platform::win32::taskbar`].
//!
//! Kept free of Win32 FFI (`#![forbid(unsafe_code)]`) so icon-kind normalization, glyph label
//! formatting, accessibility description mapping, and disc/glyph pixel compositing are covered by
//! deterministic unit tests on every platform.

#![forbid(unsafe_code)]

use crate::taskbar::{AppBadge, Taskbar};

/// The badge's disc: Windows 11's critical red (`#C42B1C`, RGB).
pub(crate) const DISC: [u8; 3] = [0xC4, 0x2B, 0x1C];

/// Normalized Windows taskbar overlay icon kind, used as part of the `HICON` cache key alongside
/// the icon pixel size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum OverlayBadgeKind {
    /// Unnumbered red indicator disc ([`Taskbar::dot`]).
    Dot,
    /// Numbered red disc for `1..=9`, or `10` representing `"9+"`.
    Count(u8),
}

impl OverlayBadgeKind {
    /// Maps an [`AppBadge`] to its cached overlay icon kind, returning `None` for `Count(0)`.
    pub(crate) const fn from_badge(badge: AppBadge) -> Option<Self> {
        match badge {
            AppBadge::Count(0) => None,
            AppBadge::Count(count) => Some(Self::Count(if count >= 10 { 10 } else { count as u8 })),
            AppBadge::Dot => Some(Self::Dot),
        }
    }

    /// Returns the UTF-16 label buffer and active length (`1` for `"1"`..`"9"`, `2` for `"9+"`),
    /// or `None` for [`Self::Dot`] (unnumbered red disc).
    pub(crate) const fn label_utf16(self) -> Option<([u16; 2], usize)> {
        match self {
            Self::Dot => None,
            Self::Count(count) if count >= 10 => Some(([b'9' as u16, b'+' as u16], 2)),
            Self::Count(count) => Some(([b'0' as u16 + count as u16, 0], 1)),
        }
    }
}

/// Resolves the Windows overlay icon kind and screen-reader alt text for `state`.
///
/// Returns `(None, "")` when no badge is active (`Taskbar::default()` or `Count(0)`), or
/// `(Some(kind), description)` for a positive count or unnumbered dot.
pub(crate) fn overlay_payload(state: &Taskbar) -> (Option<OverlayBadgeKind>, &str) {
    match &state.badge {
        Some((badge, description)) => {
            let kind = OverlayBadgeKind::from_badge(*badge);
            let desc = if kind.is_some() { description.as_str() } else { "" };
            (kind, desc)
        }
        None => (None, ""),
    }
}

/// Rasterizes a `size x size` premultiplied-BGRA badge disc (Windows 11 critical red [`DISC`])
/// into `out` (`size * size * 4` bytes).
///
/// When `coverage` is `Some(cov)` (`size * size` grayscale glyph alpha bytes), white glyph pixels
/// are blended over the red disc before premultiplying by the anti-aliased disc edge alpha. When
/// `coverage` is `None`, an unnumbered red dot disc matching the numbered badge styling is drawn.
pub(crate) fn rasterize_badge_bgra(size: usize, coverage: Option<&[u8]>, out: &mut [u8]) {
    if size == 0 {
        return;
    }
    let pixel_count = size.saturating_mul(size);
    let byte_count = pixel_count.saturating_mul(4);
    assert_eq!(out.len(), byte_count);
    if let Some(cov) = coverage {
        assert_eq!(cov.len(), pixel_count);
    }
    let r = size as f64 / 2.0;
    for (i, p) in out.chunks_exact_mut(4).enumerate() {
        let x = (i % size) as f64 + 0.5 - r;
        let y = (i / size) as f64 + 0.5 - r;
        let a = (r - (x * x + y * y).sqrt()).clamp(0.0, 1.0);
        let t = coverage.map_or(0.0, |cov| f64::from(cov[i]) / 255.0);
        let mix = |disc: u8| (f64::from(disc) * (1.0 - t) + 255.0 * t) * a;
        // Premultiplied BGRA.
        p.copy_from_slice(&[
            mix(DISC[2]).round() as u8,
            mix(DISC[1]).round() as u8,
            mix(DISC[0]).round() as u8,
            (a * 255.0).round() as u8,
        ]);
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
