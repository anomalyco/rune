//! Pure taskbar state PODs and Windows overlay badge payload / rasterizer helpers.
//!
//! Kept under `crate::window` (with `pub` / `pub(crate)` re-exports in `crate::taskbar`) so
//! `window::handle` and `platform::win32::taskbar` do not depend back on the `taskbar` module.

#![forbid(unsafe_code)]

/// The bar under a window's taskbar button.
#[derive(Clone, Copy, Debug, Default)]
pub enum TaskbarProgress {
    /// No bar.
    #[default]
    None,
    /// Work runs with no known end: Windows' indeterminate bar.
    Busy,
    /// Work with known progress in `0.0..=1.0` (clamped; `NaN` and `-0.0` become `0.0`).
    Value(f32),
    /// Work waits on the person: a full amber bar.
    Paused,
    /// Work failed: a full red bar.
    Error,
}

#[inline]
fn normalize_progress_value(value: f32) -> f32 {
    if value.is_nan() || value <= 0.0 {
        0.0
    } else if value >= 1.0 {
        1.0
    } else {
        value
    }
}

impl TaskbarProgress {
    /// Returns `self` with any [`Self::Value`] clamped to `0.0..=1.0` (`NaN` and `-0.0` become
    /// `0.0`).
    #[inline]
    pub fn normalized(self) -> Self {
        match self {
            Self::Value(v) => Self::Value(normalize_progress_value(v)),
            other => other,
        }
    }
}

impl PartialEq for TaskbarProgress {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::None, Self::None)
            | (Self::Busy, Self::Busy)
            | (Self::Paused, Self::Paused)
            | (Self::Error, Self::Error) => true,
            (Self::Value(a), Self::Value(b)) => {
                normalize_progress_value(a).to_bits() == normalize_progress_value(b).to_bits()
            }
            _ => false,
        }
    }
}

impl Eq for TaskbarProgress {}

/// What a badge on a window's taskbar button or the app's Dock/launcher icon displays.
#[cfg_attr(not(feature = "desktop-shell"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppBadge {
    /// A numeric unread or attention count (`0` clears the badge).
    Count(u32),
    /// An unnumbered indicator dot ("something is unread" without a numeric count).
    Dot,
}

impl From<u32> for AppBadge {
    #[inline(always)]
    fn from(count: u32) -> Self {
        Self::Count(count)
    }
}

/// A window's taskbar state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taskbar {
    #[cfg_attr(
        not(any(feature = "desktop-shell", target_os = "windows")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub progress: TaskbarProgress,
    /// Active badge (`Count(n > 0)` or `Dot`) and what a screen reader says for it.
    #[cfg_attr(
        not(any(feature = "desktop-shell", target_os = "windows")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub badge: Option<(AppBadge, String)>,
}

impl Taskbar {
    #[inline(always)]
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(feature = "desktop-shell")]
    pub fn progress(mut self, progress: TaskbarProgress) -> Self {
        self.progress = progress.normalized();
        self
    }

    /// A count over the button's corner (above 9 it reads "9+"); 0 shows none. `description` is
    /// what the taskbar tells a screen reader, such as "2 sessions need you".
    #[cfg(feature = "desktop-shell")]
    pub fn badge(mut self, count: u32, description: impl Into<String>) -> Self {
        self.badge = (count > 0).then(|| (AppBadge::Count(count), description.into()));
        self
    }

    /// An unnumbered dot badge ("something is unread" without a numeric count).
    ///
    /// - **macOS:** displays `"•"` on the Dock icon when no window reports a positive count and no
    ///   app-wide override is active (`Count(n > 0)` takes precedence over `Dot`).
    /// - **Windows:** draws an unnumbered red overlay disc via `ITaskbarList3::SetOverlayIcon`
    ///   with `description` as its accessible alt text.
    /// - **Linux:** Unity `LauncherEntry` has no unnumbered dot, so this emits `count = 0` and
    ///   `count-visible = false` rather than synthesizing `1`.
    #[cfg(feature = "desktop-shell")]
    pub fn dot(mut self, description: impl Into<String>) -> Self {
        self.badge = Some((AppBadge::Dot, description.into()));
        self
    }

    #[cfg(feature = "desktop-shell")]
    pub fn count(&self) -> u32 {
        match self.badge {
            Some((AppBadge::Count(count), _)) => count,
            Some((AppBadge::Dot, _)) | None => 0,
        }
    }

    /// Returns the active badge (`Some(AppBadge::Count(n))` with `n > 0`, `Some(AppBadge::Dot)`,
    /// or `None`).
    #[cfg(feature = "desktop-shell")]
    pub fn shown_badge(&self) -> Option<AppBadge> {
        self.badge.as_ref().map(|(badge, _)| *badge)
    }

    /// Returns the screen-reader description attached to the active badge, or `""` when none is
    /// set.
    #[cfg(feature = "desktop-shell")]
    pub fn badge_description(&self) -> &str {
        self.badge.as_ref().map_or("", |(_, desc)| desc.as_str())
    }

    #[cfg(feature = "desktop-shell")]
    pub fn shown_progress(&self) -> TaskbarProgress {
        self.progress
    }
}

/// The badge's disc: Windows 11's critical red (`#C42B1C`, RGB).
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const DISC: [u8; 3] = [0xC4, 0x2B, 0x1C];

/// Normalized Windows taskbar overlay icon kind, used as part of the `HICON` cache key alongside
/// the icon pixel size.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum OverlayBadgeKind {
    /// Unnumbered red indicator disc (`Taskbar::dot`).
    Dot,
    /// Numbered red disc for `1..=9`, or `10` representing `"9+"`.
    Count(u8),
}

#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
impl OverlayBadgeKind {
    /// Maps an [`AppBadge`] to its cached overlay icon kind, returning `None` for `Count(0)`.
    #[doc(hidden)] pub const fn from_badge(badge: AppBadge) -> Option<Self> {
        match badge {
            AppBadge::Count(0) => None,
            AppBadge::Count(count) => Some(Self::Count(if count >= 10 { 10 } else { count as u8 })),
            AppBadge::Dot => Some(Self::Dot),
        }
    }

    /// Returns the UTF-16 label buffer and active length (`1` for `"1"`..`"9"`, `2` for `"9+"`),
    /// or `None` for [`Self::Dot`] (unnumbered red disc).
    #[inline(always)]
    #[doc(hidden)] pub const fn label_utf16(self) -> Option<([u16; 2], usize)> {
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
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn overlay_payload(state: &Taskbar) -> (Option<OverlayBadgeKind>, &str) {
    match &state.badge {
        Some((badge, description)) => {
            let kind = OverlayBadgeKind::from_badge(*badge);
            let desc = if kind.is_some() {
                description.as_str()
            } else {
                ""
            };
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
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn rasterize_badge_bgra(size: usize, coverage: Option<&[u8]>, out: &mut [u8]) {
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
