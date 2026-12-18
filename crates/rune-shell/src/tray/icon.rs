//! `TrayIcon` pixel representations, PNG decoding/resizing, validation, and scale selection.

use super::TrayError;

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TrayBitmap {
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
    #[doc(hidden)] pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TrayBitmapRef<'a> {
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
    #[doc(hidden)] pub rgba: &'a [u8],
}

/// Logical size in points stored as canonical `f32` bit patterns so `TrayIcon` keeps `Eq`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct PointSize {
    width_bits: u32,
    height_bits: u32,
}

impl PointSize {
    #[doc(hidden)] pub fn new(width: f32, height: f32) -> Self {
        let canonical = |v: f32| {
            if v == 0.0 {
                0.0f32.to_bits()
            } else if v.is_nan() {
                f32::NAN.to_bits()
            } else {
                v.to_bits()
            }
        };
        Self { width_bits: canonical(width), height_bits: canonical(height) }
    }

    #[doc(hidden)] pub fn as_f64(self) -> (f64, f64) {
        (f64::from(f32::from_bits(self.width_bits)), f64::from(f32::from_bits(self.height_bits)))
    }
}

impl std::fmt::Debug for PointSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (w, h) = self.as_f64();
        f.debug_tuple("PointSize").field(&w).field(&h).finish()
    }
}

/// Largest side accepted by [`TrayIcon::from_png`] and [`TrayIcon::from_png_resized`], matching
/// `rune-image`'s raster limit so decoded and resized RGBA buffers stay bounded and fit every
/// platform backend's integer dimensions.
#[cfg(feature = "png")]
#[doc(hidden)] pub const MAX_PNG_SIDE: u32 = 8192;

#[cfg(feature = "png")]
#[cold]
#[inline(never)]
fn invalid_png(e: &dyn std::fmt::Display) -> TrayError {
    TrayError::Backend(format!("invalid tray icon PNG: {e}"))
}

#[cfg(feature = "png")]
#[cold]
#[inline(never)]
fn dimensions_too_large(w: u32, h: u32) -> TrayError {
    TrayError::Backend(format!("tray icon dimensions {w}x{h} exceed maximum side {MAX_PNG_SIDE}"))
}

#[cfg(feature = "png")]
#[cold]
#[inline(never)]
fn target_too_large(size_px: u32) -> TrayError {
    TrayError::Backend(format!("tray icon target size {size_px} exceeds maximum side {MAX_PNG_SIDE}"))
}

/// Computes the target `(width, height)` that fits `(width, height)` inside a `size_px × size_px`
/// box while preserving aspect ratio, scaling the longest side to `size_px` and clamping the
/// shorter side to at least 1 pixel.
#[cfg(any(feature = "png", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn scaled_icon_size(width: u32, height: u32, size_px: u32) -> (u32, u32) {
    if width == 0 || height == 0 || size_px == 0 {
        return (0, 0);
    }
    if width == height {
        (size_px, size_px)
    } else if width > height {
        let nh = ((u64::from(height) * u64::from(size_px) + u64::from(width) / 2) / u64::from(width))
            .clamp(1, u64::from(size_px)) as u32;
        (size_px, nh)
    } else {
        let nw = ((u64::from(width) * u64::from(size_px) + u64::from(height) / 2) / u64::from(height))
            .clamp(1, u64::from(size_px)) as u32;
        (nw, size_px)
    }
}

/// A system tray icon carrying one or more straight (not premultiplied) RGBA bitmaps, each
/// `width × height × 4` bytes.
///
/// Start with [`TrayIcon::rgba`], [`TrayIcon::from_png`], or [`TrayIcon::from_png_resized`], and
/// attach extra resolution bitmaps with [`TrayIcon::with_rgba`] or
/// [`TrayIcon::with_representation`] so standard and HiDPI displays each receive a pixel-exact
/// bitmap:
///
/// - **macOS**: each bitmap becomes an `NSBitmapImageRep` on one `NSImage` whose logical size in
///   points is [`TrayIcon::point_size`] if set, or `NSStatusBar.thickness` (typically `22 pt`)
///   preserving the primary bitmap's aspect ratio. Supplying both `1×` (`22 × 22` px) and `2×`
///   (`44 × 44` px) — or `18 × 18` + `36 × 36` with `.point_size(18.0, 18.0)` — lets AppKit pick
///   the exact representation for each display's backing scale.
/// - **Linux**: all non-empty bitmaps are published in StatusNotifierItem's `IconPixmap` list so
///   the tray host can select the closest size for its panel.
/// - **Windows**: picks the bitmap best matching the system small-icon size
///   (`SM_CXSMICON` × `SM_CYSMICON`) for the current DPI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayIcon {
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
    #[doc(hidden)] pub rgba: Vec<u8>,
    #[doc(hidden)] pub variants: Vec<TrayBitmap>,
    #[doc(hidden)] pub point_size: Option<PointSize>,
    #[doc(hidden)] pub template: bool,
}

impl TrayIcon {
    /// Creates a tray icon from straight (not premultiplied) RGBA rows (`width × height × 4`
    /// bytes).
    ///
    /// On macOS the icon is drawn `NSStatusBar.thickness` tall (typically `22 pt`, so `22 × 22`
    /// px is exact at `1×` and `44 × 44` px is exact at `2×`) unless [`TrayIcon::point_size`] is
    /// set. Attach another scale with [`TrayIcon::with_rgba`] or [`TrayIcon::with_representation`]
    /// to stay pixel-exact across `1×` and `2×` displays.
    pub fn rgba(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba: pixels,
            variants: Vec::new(),
            point_size: None,
            template: false,
        }
    }

    /// Decodes a PNG image synchronously into a straight-alpha sRGB RGBA8 [`TrayIcon`] at its
    /// encoded dimensions.
    ///
    /// Any embedded RGB ICC profile is converted to sRGB (when the `icc` feature is enabled).
    /// Fails with [`TrayError::Backend`] when `bytes` is not a valid PNG or its dimensions are
    /// zero or exceed 8192 pixels on a side. Returns [`TrayError::Unsupported`] when the `png`
    /// feature is disabled.
    ///
    /// ```
    /// use rune::{TrayError, TrayIcon};
    ///
    /// fn load_tray_icon(png_bytes: &[u8]) -> Result<TrayIcon, TrayError> {
    ///     TrayIcon::from_png(png_bytes)
    /// }
    /// assert!(load_tray_icon(b"not a png").is_err());
    /// ```
    pub fn from_png(bytes: &[u8]) -> Result<Self, TrayError> {
        #[cfg(feature = "png")]
        {
            let rgba = crate::image::png_rgba8(bytes).map_err(|e| invalid_png(&e))?;
            let (w, h) = rgba.dimensions();
            if w == 0 || h == 0 {
                return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
            }
            if w > MAX_PNG_SIDE || h > MAX_PNG_SIDE {
                return Err(dimensions_too_large(w, h));
            }
            Ok(Self::rgba(w, h, rgba.into_raw()))
        }
        #[cfg(not(feature = "png"))]
        {
            let _ = bytes;
            Err(TrayError::Unsupported)
        }
    }

    /// Decodes a PNG image synchronously and resizes it to fit within a `size_px × size_px`
    /// square while preserving its aspect ratio.
    ///
    /// A square PNG becomes `size_px × size_px`; a rectangular PNG scales its longest side to
    /// `size_px` (clamping the shorter side to at least 1 pixel). Resampling runs in premultiplied
    /// RGBA space using integer 2×2 box halving and separable area/bilinear passes so transparent
    /// edges stay free of dark halos.
    ///
    /// Fails with [`TrayError::Backend`] when `size_px` is zero or exceeds 8192, or when `bytes`
    /// is not a valid PNG. Returns [`TrayError::Unsupported`] when the `png` feature is disabled.
    ///
    /// ```
    /// use rune::{TrayError, TrayIcon};
    ///
    /// fn load_tray_icon(png_bytes: &[u8]) -> Result<TrayIcon, TrayError> {
    ///     TrayIcon::from_png_resized(png_bytes, 32)
    /// }
    /// assert!(load_tray_icon(b"not a png").is_err());
    /// ```
    pub fn from_png_resized(bytes: &[u8], size_px: u32) -> Result<Self, TrayError> {
        #[cfg(feature = "png")]
        {
            if size_px == 0 {
                return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
            }
            if size_px > MAX_PNG_SIDE {
                return Err(target_too_large(size_px));
            }
            let icon = Self::from_png(bytes)?;
            let (dst_w, dst_h) = scaled_icon_size(icon.width, icon.height, size_px);
            if (dst_w, dst_h) == (icon.width, icon.height) {
                return Ok(icon);
            }
            let resized = crate::platform::app_icon::resize::resize_icon_rgba(
                icon.width,
                icon.height,
                &icon.rgba,
                dst_w,
                dst_h,
            );
            Ok(Self::rgba(dst_w, dst_h, resized))
        }
        #[cfg(not(feature = "png"))]
        {
            let _ = (bytes, size_px);
            Err(TrayError::Unsupported)
        }
    }

    /// Attaches an additional straight-RGBA bitmap representation (`width × height × 4` bytes)
    /// for another display scale (for example a `2×` Retina bitmap alongside a `1×` base bitmap).
    ///
    /// ```
    /// use rune::TrayIcon;
    ///
    /// let icon = TrayIcon::rgba(22, 22, vec![0; 22 * 22 * 4])
    ///     .with_rgba(44, 44, vec![0; 44 * 44 * 4])
    ///     .template(true);
    /// # let _ = icon;
    /// ```
    pub fn with_rgba(mut self, width: u32, height: u32, pixels: Vec<u8>) -> Self {
        self.variants.push(TrayBitmap { width, height, rgba: pixels });
        self
    }

    /// Appends all bitmap representations from `other` onto `self`, keeping `self`'s `template`
    /// flag and `point_size`.
    ///
    /// Useful when combining icons produced by constructors such as [`TrayIcon::from_png_resized`]
    /// into one multi-scale `TrayIcon`.
    ///
    /// ```
    /// use rune::TrayIcon;
    ///
    /// let icon_1x = TrayIcon::rgba(22, 22, vec![0; 22 * 22 * 4]);
    /// let icon_2x = TrayIcon::rgba(44, 44, vec![0; 44 * 44 * 4]);
    /// let icon = icon_1x.with_representation(icon_2x).template(true);
    /// # let _ = icon;
    /// ```
    pub fn with_representation(mut self, other: TrayIcon) -> Self {
        self.variants.reserve(1 + other.variants.len());
        self.variants.push(TrayBitmap {
            width: other.width,
            height: other.height,
            rgba: other.rgba,
        });
        self.variants.extend(other.variants);
        self
    }

    /// Declares the icon's logical size in points on macOS (`NSImage.size` and each
    /// `NSBitmapImageRep.size`), instead of sizing its height to `NSStatusBar.thickness`.
    ///
    /// Use this when drawing a glyph on a smaller point grid (such as `18 × 18 pt` with
    /// `18 × 18` px `1×` and `36 × 36` px `2×` bitmaps) without padding it to `22 pt`. Both
    /// dimensions must be finite and positive; invalid values are rejected by [`crate::Tray::new`] and
    /// [`crate::Tray::set_icon`]. Ignored on Linux and Windows.
    ///
    /// ```
    /// use rune::TrayIcon;
    ///
    /// let icon = TrayIcon::rgba(18, 18, vec![0; 18 * 18 * 4])
    ///     .with_rgba(36, 36, vec![0; 36 * 36 * 4])
    ///     .point_size(18.0, 18.0)
    ///     .template(true);
    /// # let _ = icon;
    /// ```
    pub fn point_size(mut self, width: f32, height: f32) -> Self {
        self.point_size = Some(PointSize::new(width, height));
        self
    }

    /// Marks the icon as a monochrome template image.
    ///
    /// Template images use their alpha channel as a mask: macOS sets `NSImage.isTemplate`, and
    /// Windows auto-tints non-transparent pixels white on dark taskbars or black on light taskbars
    /// (following `SystemUsesLightTheme` on creation, `WM_SETTINGCHANGE`, and `TaskbarCreated`).
    /// Ignored on other platforms. Defaults to `false`.
    ///
    /// ```
    /// use rune::TrayIcon;
    ///
    /// let icon = TrayIcon::rgba(32, 32, vec![0; 32 * 32 * 4]).template(true);
    /// # let _ = icon;
    /// ```
    pub fn template(mut self, template: bool) -> Self {
        self.template = template;
        self
    }

    #[doc(hidden)] pub fn bitmaps(&self) -> impl Iterator<Item = TrayBitmapRef<'_>> {
        let primary = TrayBitmapRef { width: self.width, height: self.height, rgba: &self.rgba };
        std::iter::once(primary).chain(self.variants.iter().map(|v| TrayBitmapRef {
            width: v.width,
            height: v.height,
            rgba: &v.rgba,
        }))
    }

    #[cfg_attr(
        not(any(target_os = "macos", all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn bitmap_count(&self) -> usize {
        1 + self.variants.len()
    }
}

#[doc(hidden)] pub fn validate_icon(icon: &TrayIcon) -> Result<(), TrayError> {
    if let Some(size) = icon.point_size {
        let (w, h) = size.as_f64();
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err(TrayError::Backend(
                "tray icon point size must be finite and positive".into(),
            ));
        }
    }
    for bitmap in icon.bitmaps() {
        let expected = usize::try_from(bitmap.width)
            .ok()
            .and_then(|w| usize::try_from(bitmap.height).ok()?.checked_mul(w))
            .and_then(|pixels| pixels.checked_mul(4));
        if expected != Some(bitmap.rgba.len()) {
            return Err(TrayError::Backend("tray icon size doesn't match its pixels".into()));
        }
    }
    Ok(())
}

/// Picks the bitmap representation that best matches a `target_w × target_h` pixel slot (such as
/// Win32's `SM_CXSMICON × SM_CYSMICON`): prefers the smallest representation at least as large as
/// the target on both axes so it downscales rather than upscales, falling back to the largest
/// representation when every bitmap is smaller than the target.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn select_bitmap_for_size(
    icon: &TrayIcon,
    target_w: u32,
    target_h: u32,
) -> TrayBitmapRef<'_> {
    let mut best_covering: Option<(TrayBitmapRef<'_>, u64)> = None;
    let mut best_largest: Option<(TrayBitmapRef<'_>, u64)> = None;
    for bitmap in icon.bitmaps() {
        let area = u64::from(bitmap.width) * u64::from(bitmap.height);
        if bitmap.width >= target_w
            && bitmap.height >= target_h
            && best_covering.is_none_or(|(_, best_area)| area < best_area)
        {
            best_covering = Some((bitmap, area));
        }
        if best_largest.is_none_or(|(_, best_area)| area > best_area) {
            best_largest = Some((bitmap, area));
        }
    }
    best_covering
        .or(best_largest)
        .map(|(b, _)| b)
        .unwrap_or(TrayBitmapRef { width: icon.width, height: icon.height, rgba: &icon.rgba })
}
