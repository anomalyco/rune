//! Pure taskbar state PODs and Windows overlay badge payload / rasterizer helpers.
//!
//! Kept under `crate::window` (with `pub` / `pub(crate)` re-exports in `crate::taskbar`) so
//! `window::handle` and `platform::win32::taskbar` do not depend back on the `taskbar` module.

#![forbid(unsafe_code)]

use std::sync::Arc;

#[cfg(feature = "desktop-shell")]
use rune_core::color::{Color, srgb_encode};

/// Windows 11's critical red (`#C42B1C`, sRGB).
const DEFAULT_DISC_RGB: [u8; 3] = [0xC4, 0x2B, 0x1C];

/// Largest side accepted by [`TaskbarIcon::from_png`] and [`TaskbarIcon::from_png_resized`],
/// matching `rune-image`'s raster limit and `TrayIcon`.
#[cfg(all(feature = "desktop-shell", feature = "png"))]
const MAX_OVERLAY_PNG_SIDE: u32 = 8192;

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
fn normalize_unit_f32(value: f32) -> f32 {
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
            Self::Value(v) => Self::Value(normalize_unit_f32(v)),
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
                normalize_unit_f32(a).to_bits() == normalize_unit_f32(b).to_bits()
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

#[cfg(feature = "desktop-shell")]
fn color_to_srgba8(color: Color) -> [u8; 4] {
    let enc = |c: f32| (srgb_encode(normalize_unit_f32(c)).clamp(0.0, 1.0) * 255.0).round() as u8;
    [
        enc(color.r),
        enc(color.g),
        enc(color.b),
        (normalize_unit_f32(color.a) * 255.0).round() as u8,
    ]
}

/// Visual styling for the built-in Windows taskbar badge and dot overlay disc.
///
/// Defaults to Windows 11's critical red (`#C42B1C`) fill, opaque white (`#FFFFFF`) digits, and a
/// full-slot scale of `1.0` (the window DPI's `SM_CXSMICON` diameter). Ignored on macOS and Linux,
/// where the OS renders the Dock or launcher badge itself, and on Windows while
/// [`Taskbar::overlay_icon`] is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskbarBadgeStyle {
    fill: [u8; 4],
    text: [u8; 4],
    scale_bits: u32,
}

impl Default for TaskbarBadgeStyle {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl TaskbarBadgeStyle {
    /// Returns the default style: `#C42B1C` fill, `#FFFFFF` text, and `1.0` scale.
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            fill: [DEFAULT_DISC_RGB[0], DEFAULT_DISC_RGB[1], DEFAULT_DISC_RGB[2], 255],
            text: [255, 255, 255, 255],
            scale_bits: 1.0f32.to_bits(),
        }
    }

    /// Sets the disc fill colour (encoded to 8-bit straight sRGB RGBA).
    #[cfg(feature = "desktop-shell")]
    pub fn fill(mut self, color: Color) -> Self {
        self.fill = color_to_srgba8(color);
        self
    }

    /// Sets the badge digit colour for [`Taskbar::badge`] (encoded to 8-bit straight sRGB RGBA).
    #[cfg(feature = "desktop-shell")]
    pub fn text(mut self, color: Color) -> Self {
        self.text = color_to_srgba8(color);
        self
    }

    /// Sets the disc diameter as a fraction of the `SM_CXSMICON` overlay slot in `0.0..=1.0`
    /// (clamped; `NaN` and `-0.0` become `0.0`). Badge digits scale proportionally with the disc.
    #[cfg(feature = "desktop-shell")]
    pub fn scale(mut self, scale: f32) -> Self {
        self.scale_bits = normalize_unit_f32(scale).to_bits();
        self
    }

    /// Returns the disc fill colour as straight 8-bit sRGB `[r, g, b, a]`.
    #[inline(always)]
    pub const fn fill_srgba(self) -> [u8; 4] {
        self.fill
    }

    /// Returns the digit colour as straight 8-bit sRGB `[r, g, b, a]`.
    #[inline(always)]
    pub const fn text_srgba(self) -> [u8; 4] {
        self.text
    }

    /// Returns the normalized disc scale factor in `0.0..=1.0`.
    #[inline(always)]
    pub const fn scale_factor(self) -> f32 {
        f32::from_bits(self.scale_bits)
    }
}

/// Errors returned when decoding a [`TaskbarIcon`] from PNG bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TaskbarIconError {
    /// PNG decoding is unavailable because the `png` feature is disabled.
    Unsupported,
    /// The PNG payload or its dimensions are invalid.
    Invalid(String),
}

impl std::fmt::Display for TaskbarIconError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("taskbar icon PNG decoding requires the png feature"),
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for TaskbarIconError {}

#[cfg_attr(
    not(any(feature = "desktop-shell", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct TaskbarBitmap {
    width: u32,
    height: u32,
    rgba: Arc<Vec<u8>>,
}

#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
impl TaskbarBitmap {
    fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let expected = usize::try_from(self.width)
            .ok()
            .and_then(|w| usize::try_from(self.height).ok()?.checked_mul(w))
            .and_then(|pixels| pixels.checked_mul(4));
        expected == Some(self.rgba.len())
    }
}

/// Computes the target `(width, height)` that fits `(width, height)` inside a `size_px × size_px`
/// box while preserving aspect ratio, scaling the longest side to `size_px` and clamping the
/// shorter side to at least 1 pixel.
#[cfg(any(
    all(feature = "desktop-shell", feature = "png"),
    all(any(test, feature = "test-hooks"), feature = "desktop-shell"),
    target_os = "windows",
))]
fn scaled_icon_size(width: u32, height: u32, size_px: u32) -> (u32, u32) {
    if width == 0 || height == 0 || size_px == 0 {
        return (0, 0);
    }
    if width == height {
        (size_px, size_px)
    } else if width > height {
        let nh = ((u64::from(height) * u64::from(size_px) + u64::from(width) / 2)
            / u64::from(width))
        .clamp(1, u64::from(size_px)) as u32;
        (size_px, nh)
    } else {
        let nw = ((u64::from(width) * u64::from(size_px) + u64::from(height) / 2)
            / u64::from(height))
        .clamp(1, u64::from(size_px)) as u32;
        (nw, size_px)
    }
}

/// A custom Windows taskbar overlay icon carrying one or more straight (not premultiplied) sRGB
/// RGBA8 bitmaps, each `width × height × 4` bytes.
///
/// Mirrors `TrayIcon`: start with [`TaskbarIcon::rgba`], [`TaskbarIcon::from_png`], or
/// [`TaskbarIcon::from_png_resized`], and attach extra resolution bitmaps with
/// [`TaskbarIcon::with_rgba`] or [`TaskbarIcon::with_representation`] so standard and HiDPI
/// displays pick the best representation for the window's `SM_CXSMICON` slot. Pixel buffers are
/// reference-counted so cloning a [`TaskbarIcon`] or [`Taskbar`] does not copy pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskbarIcon {
    bitmaps: Vec<TaskbarBitmap>,
}

#[cfg(feature = "desktop-shell")]
impl TaskbarIcon {
    /// Creates an overlay icon from straight (not premultiplied) RGBA8 rows (`width × height × 4`
    /// bytes).
    pub fn rgba(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        Self {
            bitmaps: vec![TaskbarBitmap { width, height, rgba: Arc::new(pixels) }],
        }
    }

    /// Decodes a PNG image synchronously into a straight-alpha sRGB RGBA8 [`TaskbarIcon`] at its
    /// encoded dimensions.
    ///
    /// Fails with [`TaskbarIconError::Invalid`] when `bytes` is not a valid PNG or its dimensions
    /// are zero or exceed 8192 pixels on a side. Returns [`TaskbarIconError::Unsupported`] when
    /// the `png` feature is disabled.
    pub fn from_png(bytes: &[u8]) -> Result<Self, TaskbarIconError> {
        #[cfg(feature = "png")]
        {
            let rgba = crate::image::png_rgba8(bytes)
                .map_err(|e| TaskbarIconError::Invalid(format!("invalid taskbar icon PNG: {e}")))?;
            let (w, h) = rgba.dimensions();
            if w == 0 || h == 0 {
                return Err(TaskbarIconError::Invalid(
                    "taskbar icon dimensions must be non-zero".into(),
                ));
            }
            if w > MAX_OVERLAY_PNG_SIDE || h > MAX_OVERLAY_PNG_SIDE {
                return Err(TaskbarIconError::Invalid(format!(
                    "taskbar icon dimensions {w}x{h} exceed maximum side {MAX_OVERLAY_PNG_SIDE}"
                )));
            }
            Ok(Self::rgba(w, h, rgba.into_raw()))
        }
        #[cfg(not(feature = "png"))]
        {
            let _ = bytes;
            Err(TaskbarIconError::Unsupported)
        }
    }

    /// Decodes a PNG image synchronously and resizes it in premultiplied RGBA space to fit within
    /// a `size_px × size_px` square while preserving its aspect ratio.
    ///
    /// Fails with [`TaskbarIconError::Invalid`] when `size_px` is zero or exceeds 8192, or when
    /// `bytes` is not a valid PNG. Returns [`TaskbarIconError::Unsupported`] when the `png`
    /// feature is disabled.
    pub fn from_png_resized(bytes: &[u8], size_px: u32) -> Result<Self, TaskbarIconError> {
        #[cfg(feature = "png")]
        {
            if size_px == 0 {
                return Err(TaskbarIconError::Invalid(
                    "taskbar icon dimensions must be non-zero".into(),
                ));
            }
            if size_px > MAX_OVERLAY_PNG_SIDE {
                return Err(TaskbarIconError::Invalid(format!(
                    "taskbar icon target size {size_px} exceeds maximum side {MAX_OVERLAY_PNG_SIDE}"
                )));
            }
            let icon = Self::from_png(bytes)?;
            let primary = &icon.bitmaps[0];
            let (dst_w, dst_h) = scaled_icon_size(primary.width, primary.height, size_px);
            if (dst_w, dst_h) == (primary.width, primary.height) {
                return Ok(icon);
            }
            let resized = crate::platform::app_icon::resize::resize_icon_rgba(
                primary.width,
                primary.height,
                &primary.rgba,
                dst_w,
                dst_h,
            );
            Ok(Self::rgba(dst_w, dst_h, resized))
        }
        #[cfg(not(feature = "png"))]
        {
            let _ = (bytes, size_px);
            Err(TaskbarIconError::Unsupported)
        }
    }

    /// Attaches an additional straight-RGBA8 bitmap representation (`width × height × 4` bytes)
    /// for another display scale (for example `16 × 16` alongside `32 × 32`).
    pub fn with_rgba(mut self, width: u32, height: u32, pixels: Vec<u8>) -> Self {
        self.bitmaps.push(TaskbarBitmap { width, height, rgba: Arc::new(pixels) });
        self
    }

    /// Appends all bitmap representations from `other` onto `self`.
    pub fn with_representation(mut self, other: TaskbarIcon) -> Self {
        self.bitmaps.extend(other.bitmaps);
        self
    }

    /// Returns the number of bitmap representations stored in this icon.
    #[inline(always)]
    pub fn representation_count(&self) -> usize {
        self.bitmaps.len()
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
    /// Visual styling for the built-in Windows badge/dot overlay disc.
    #[cfg_attr(
        not(any(feature = "desktop-shell", target_os = "windows")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub badge_style: TaskbarBadgeStyle,
    /// Optional custom Windows overlay icon and its screen-reader description.
    #[cfg_attr(
        not(any(feature = "desktop-shell", target_os = "windows")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub overlay_icon: Option<Arc<(TaskbarIcon, String)>>,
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
    /// - **Windows:** draws an unnumbered overlay disc via `ITaskbarList3::SetOverlayIcon` with
    ///   `description` as its accessible alt text (styled by [`Self::badge_style`], defaulting to
    ///   Windows 11 critical red `#C42B1C`).
    /// - **Linux:** Unity `LauncherEntry` has no unnumbered dot, so this emits `count = 0` and
    ///   `count-visible = false` rather than synthesizing `1`.
    #[cfg(feature = "desktop-shell")]
    pub fn dot(mut self, description: impl Into<String>) -> Self {
        self.badge = Some((AppBadge::Dot, description.into()));
        self
    }

    /// Customizes the fill colour, digit colour, and disc scale of the built-in [`Self::badge`]
    /// and [`Self::dot`] overlay on Windows.
    ///
    /// Ignored on macOS and Linux, and on Windows while [`Self::overlay_icon`] is set.
    #[cfg(feature = "desktop-shell")]
    pub fn badge_style(mut self, style: TaskbarBadgeStyle) -> Self {
        self.badge_style = style;
        self
    }

    /// Sets a custom overlay icon image for the Windows taskbar button
    /// (`ITaskbarList3::SetOverlayIcon`), with `description` as its screen-reader alt text.
    ///
    /// On Windows this overrides the built-in [`Self::badge`] / [`Self::dot`] visual (and can also
    /// be used on its own without either). It leaves [`Self::badge`] and [`Self::dot`] intact so
    /// one `Taskbar` value can keep a native count or dot for the macOS Dock and Linux
    /// `LauncherEntry`, where custom overlay icons are ignored.
    #[cfg(feature = "desktop-shell")]
    pub fn overlay_icon(mut self, icon: TaskbarIcon, description: impl Into<String>) -> Self {
        self.overlay_icon = Some(Arc::new((icon, description.into())));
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

    /// Returns the configured [`TaskbarBadgeStyle`] for the built-in Windows badge and dot.
    #[cfg(feature = "desktop-shell")]
    pub fn shown_badge_style(&self) -> TaskbarBadgeStyle {
        self.badge_style
    }

    /// Returns the custom Windows overlay icon, if set.
    #[cfg(feature = "desktop-shell")]
    pub fn shown_overlay_icon(&self) -> Option<&TaskbarIcon> {
        self.overlay_icon.as_deref().map(|(icon, _)| icon)
    }

    /// Returns the screen-reader description attached to [`Self::overlay_icon`], or `""` when none
    /// is set.
    #[cfg(feature = "desktop-shell")]
    pub fn overlay_icon_description(&self) -> &str {
        self.overlay_icon.as_deref().map_or("", |(_, desc)| desc.as_str())
    }

    #[cfg(feature = "desktop-shell")]
    pub fn shown_progress(&self) -> TaskbarProgress {
        self.progress
    }
}

/// The badge's default disc: Windows 11's critical red (`#C42B1C`, RGB).
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const DISC: [u8; 3] = DEFAULT_DISC_RGB;

/// Supersampling factor used when rasterizing Windows taskbar badge digits before centering their
/// ink bounding box and box-downsampling into the `SM_CXSMICON` slot.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const BADGE_GLYPH_SUPERSAMPLE: usize = 2;

/// Normalized Windows taskbar overlay icon kind, used as part of the `HICON` cache key alongside
/// the badge style and icon pixel size.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum OverlayBadgeKind {
    /// Unnumbered indicator disc (`Taskbar::dot`).
    Dot,
    /// Numbered disc for `1..=9`, or `10` representing `"9+"`.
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
    /// or `None` for [`Self::Dot`] (unnumbered disc).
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

#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
fn ink_bounds(src: &[u8], size: usize, threshold: u8) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = size;
    let mut min_y = size;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for (i, &v) in src.iter().enumerate() {
        if v >= threshold {
            let x = i % size;
            let y = i / size;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    (min_x <= max_x).then_some((min_x, min_y, max_x, max_y))
}

/// Centers the rendered glyph ink bounding box from a `src_size × src_size` grayscale coverage
/// buffer (rendered at `supersample×` scale) into a `dst_size × dst_size` coverage buffer using
/// integer `supersample × supersample` box downsampling.
///
/// GDI's `DrawTextW` (`DT_CENTER | DT_VCENTER`) centers the full font cell and advance width,
/// which shifts lining digits down (because of Segoe UI's tall internal leading / ascender) and
/// left (because of asymmetric side bearings and integer truncation). Measuring the actual ink
/// bounding box at `supersample×` resolution centers both axes within `0.5 / supersample` device
/// pixels while keeping the full anti-aliased fringe intact.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn center_glyph_coverage(
    src: &[u8],
    src_size: usize,
    dst_size: usize,
    supersample: usize,
) -> Vec<u8> {
    let dst_len = dst_size.saturating_mul(dst_size);
    let mut out = vec![0u8; dst_len];
    if src_size == 0 || dst_size == 0 || supersample == 0 {
        return out;
    }
    assert_eq!(src.len(), src_size.saturating_mul(src_size));

    // Ignore near-invisible AA fringe pixels when finding the visual ink bounds so a single faint
    // pixel cannot skew centering; fall back to any non-zero pixel for very faint glyphs.
    const INK_THRESHOLD: u8 = 16;
    let Some((min_x, min_y, max_x, max_y)) =
        ink_bounds(src, src_size, INK_THRESHOLD).or_else(|| ink_bounds(src, src_size, 1))
    else {
        return out;
    };

    let Some(grid) = dst_size.checked_mul(supersample) else {
        return out;
    };
    let Some(area) = supersample.checked_mul(supersample).and_then(|a| u32::try_from(a).ok()) else {
        return out;
    };
    let ink_w = max_x - min_x + 1;
    let ink_h = max_y - min_y + 1;
    let dst_x0 = (grid as isize - ink_w as isize) / 2;
    let dst_y0 = (grid as isize - ink_h as isize) / 2;
    let shift_x = dst_x0 - min_x as isize;
    let shift_y = dst_y0 - min_y as isize;
    let half = area / 2;
    let src_limit = src_size as isize;
    let ss = supersample as isize;

    for dy in 0..dst_size {
        let gy0 = (dy * supersample) as isize - shift_y;
        let row_out = dy * dst_size;
        for dx in 0..dst_size {
            let gx0 = (dx * supersample) as isize - shift_x;
            let mut sum = 0u32;
            for oy in 0..ss {
                let sy = gy0 + oy;
                if sy < 0 || sy >= src_limit {
                    continue;
                }
                let row_src = sy as usize * src_size;
                for ox in 0..ss {
                    let sx = gx0 + ox;
                    if sx >= 0 && sx < src_limit {
                        sum += u32::from(src[row_src + sx as usize]);
                    }
                }
            }
            out[row_out + dx] = ((sum + half) / area) as u8;
        }
    }
    out
}

/// Rasterizes a `size x size` premultiplied-BGRA badge disc (Windows 11 critical red [`DISC`])
/// into `out` (`size * size * 4` bytes).
///
/// When `coverage` is `Some(cov)` (`size * size` grayscale glyph alpha bytes), white glyph pixels
/// are blended over the red disc before premultiplying by the anti-aliased disc edge alpha. When
/// `coverage` is `None`, an unnumbered red dot disc matching the numbered badge styling is drawn.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn rasterize_badge_bgra(size: usize, coverage: Option<&[u8]>, out: &mut [u8]) {
    rasterize_badge_bgra_styled(size, coverage, TaskbarBadgeStyle::default(), out);
}

/// Rasterizes a `size x size` premultiplied-BGRA badge disc using `style` into `out`
/// (`size * size * 4` bytes).
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn rasterize_badge_bgra_styled(
    size: usize,
    coverage: Option<&[u8]>,
    style: TaskbarBadgeStyle,
    out: &mut [u8],
) {
    if size == 0 {
        return;
    }
    let pixel_count = size.saturating_mul(size);
    let byte_count = pixel_count.saturating_mul(4);
    assert_eq!(out.len(), byte_count);
    if let Some(cov) = coverage {
        assert_eq!(cov.len(), pixel_count);
    }
    let center = size as f64 / 2.0;
    let r = center * f64::from(normalize_unit_f32(style.scale_factor()));
    if r <= 0.0 {
        out.fill(0);
        return;
    }
    let fill = style.fill_srgba();
    let text = style.text_srgba();
    let fa = f64::from(fill[3]) / 255.0;
    let ta = f64::from(text[3]) / 255.0;
    for (i, p) in out.chunks_exact_mut(4).enumerate() {
        let x = (i % size) as f64 + 0.5 - center;
        let y = (i / size) as f64 + 0.5 - center;
        let disc_cov = (r - (x * x + y * y).sqrt()).clamp(0.0, 1.0);
        if disc_cov <= 0.0 {
            p.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let t = coverage.map_or(0.0, |cov| f64::from(cov[i]) / 255.0) * ta;
        let bg = fa * (1.0 - t);
        let a_u8 = ((t + bg) * disc_cov * 255.0).round() as u8;
        let mix = |fc: u8, tc: u8| {
            (((f64::from(fc) * bg + f64::from(tc) * t) * disc_cov).round() as u8).min(a_u8)
        };
        // Premultiplied BGRA.
        p.copy_from_slice(&[
            mix(fill[2], text[2]),
            mix(fill[1], text[1]),
            mix(fill[0], text[0]),
            a_u8,
        ]);
    }
}

/// Selects the best valid bitmap from `icon` for a `size × size` slot, aspect-fits it in
/// premultiplied RGBA space, centers it, and writes premultiplied BGRA8 pixels into `out`
/// (`size * size * 4` bytes). Returns `false` if `size == 0` or `icon` has no valid bitmap.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn rasterize_overlay_icon_bgra(
    icon: &TaskbarIcon,
    size: usize,
    out: &mut [u8],
) -> bool {
    let Ok(target) = u32::try_from(size) else {
        return false;
    };
    if target == 0 {
        return false;
    }
    let byte_count = size.saturating_mul(size).saturating_mul(4);
    assert_eq!(out.len(), byte_count);

    let mut best_covering: Option<(&TaskbarBitmap, u64)> = None;
    let mut best_largest: Option<(&TaskbarBitmap, u64)> = None;
    for bitmap in &icon.bitmaps {
        if !bitmap.is_valid() {
            continue;
        }
        let area = u64::from(bitmap.width) * u64::from(bitmap.height);
        if bitmap.width >= target
            && bitmap.height >= target
            && best_covering.is_none_or(|(_, best_area)| area < best_area)
        {
            best_covering = Some((bitmap, area));
        }
        if best_largest.is_none_or(|(_, best_area)| area > best_area) {
            best_largest = Some((bitmap, area));
        }
    }
    let Some((chosen, _)) = best_covering.or(best_largest) else {
        return false;
    };

    let (dst_w, dst_h) = scaled_icon_size(chosen.width, chosen.height, target);
    let resized;
    let src_rgba: &[u8] = if (dst_w, dst_h) == (chosen.width, chosen.height) {
        chosen.rgba.as_slice()
    } else {
        resized = crate::platform::app_icon::resize::resize_icon_rgba(
            chosen.width,
            chosen.height,
            &chosen.rgba,
            dst_w,
            dst_h,
        );
        resized.as_slice()
    };

    out.fill(0);
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let off_x = (size - dw) / 2;
    let off_y = (size - dh) / 2;
    let premul = |c: u8, a: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
    for y in 0..dh {
        let src_row = &src_rgba[y * dw * 4..(y + 1) * dw * 4];
        let dst_start = ((y + off_y) * size + off_x) * 4;
        let dst_row = &mut out[dst_start..dst_start + dw * 4];
        for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
            let a = s[3];
            d.copy_from_slice(&[premul(s[2], a), premul(s[1], a), premul(s[0], a), a]);
        }
    }
    true
}
