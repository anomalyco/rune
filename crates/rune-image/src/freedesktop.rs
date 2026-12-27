//! Freedesktop Icon Theme Specification lookup, desktop theme detection, and bounded theme
//! index caching (`themed_icon_rgba`, `ImageCache::themed_icon`).
//!
//! Follows the Freedesktop Icon Theme Specification: parses `index.theme` (`[Icon Theme]`
//! `Inherits`, `Directories`, `ScaledDirectories` and per-directory `Size`, `Scale`, `Type`,
//! `MinSize`, `MaxSize`, `Threshold`, `Context`), walks `Inherits` breadth-first ending at
//! `hicolor` and then `pixmaps`, and selects icons with `DirectoryMatchesSize` followed by
//! `DirectorySizeDistance`.

use super::{Image, ImageCache, ImageError, Input, icon_pixels};

pub(crate) struct ThemedIconRequest {
    #[cfg_attr(not(any(target_os = "linux", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
    pub names: Vec<String>,
    #[cfg_attr(not(any(target_os = "linux", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
    pub theme: Option<String>,
    #[cfg_attr(not(any(target_os = "linux", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
    pub nominal_px: u32,
    #[cfg_attr(not(any(target_os = "linux", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
    pub scale: u32,
    #[cfg_attr(not(any(target_os = "linux", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
    pub raster_px: u32,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub data_dirs: Option<Vec<std::path::PathBuf>>,
}

/// Rasterize the best matching Linux freedesktop themed icon for the fallback `names` list at
/// nominal size `px` and integer scale factor `scale`, returning straight-alpha sRGB RGBA8.
///
/// Most code wants [`ImageCache::themed_icon`], which runs lookup and rasterization off the UI
/// thread on the cache's decoder workers and caches handles.
///
/// - `names` is tried in order (most specific first, like `GThemedIcon`), searching all
///   directories of the active theme chain (`apps/`, `mimetypes/`, `places/`, etc.) and then
///   `pixmaps/`.
/// - `theme` names the starting icon theme (for example `Some("Papirus")`); `None` detects the
///   current Linux desktop theme from GTK `settings.ini` / KDE `kdeglobals` with an
///   `Adwaita` → `hicolor` fallback.
/// - Returns `Ok(None)` when no matching icon exists (and on non-Linux platforms, where
///   freedesktop icon themes are not installed).
/// - Returns `Err(ImageError)` when `px` is outside `1..=1024`, `scale` is `0`, or a matched
///   icon file fails to read or decode.
/// - SVG `<text>` elements require the opt-in `svg-text` feature and fonts registered via
///   [`ImageCache::set_default_svg_fonts`] (or `AppSpec::fonts`). Host OS fonts are never
///   scanned, so without them `<text>` is omitted and text-only SVG icons (such as
///   `mini.xterm.svg`) return `Ok` with fully transparent pixels.
///
/// # Example
/// ```
/// use rune_image::themed_icon_rgba;
///
/// let missing = themed_icon_rgba(&["rune-nonexistent-icon-name"], Some("hicolor"), 24, 1);
/// assert_eq!(missing, Ok(None));
/// ```
pub fn themed_icon_rgba(
    names: &[&str],
    theme: Option<&str>,
    px: u32,
    scale: u32,
) -> Result<Option<(u32, u32, Vec<u8>)>, ImageError> {
    if px == 0 || px > 1024 { return Err(ImageError("themed icon size must be 1..=1024 pixels".into())); }
    if scale == 0 { return Err(ImageError("themed icon scale must be at least 1".into())); }
    #[cfg(target_os = "linux")]
    {
        let dirs = data_dirs();
        let home = home_dir();
        themed_icon_rgba_in(names, theme, px, scale, &dirs, home.as_deref())
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = (names, theme); Ok(None) }
}

impl ImageCache {
    /// Looks up a Linux freedesktop themed icon by fallback `names` (most specific first, as
    /// `GThemedIcon` provides) in `theme` (or the detected desktop theme when `None`) at
    /// `size_pt` points square and display `scale`.
    ///
    /// Lookup follows the Freedesktop Icon Theme Specification (`index.theme` metadata,
    /// `Inherits` breadth-first ending at `hicolor`, then `pixmaps`) across all theme contexts
    /// (`apps/`, `mimetypes/`, `places/`, etc.), rasterizing PNG and SVG icons off the UI thread
    /// on the cache's decoder workers. Handles are shared by `(names, theme, size_pt, scale)`.
    /// SVG `<text>` elements require the opt-in `svg-text` feature and fonts registered via
    /// [`ImageCache::set_default_svg_fonts`] (or `AppSpec::fonts`); host OS fonts are never
    /// scanned, so without them `<text>` is omitted and text-only SVG icons render transparent.
    ///
    /// When no matching icon exists (including on non-Linux platforms), the returned [`Image`]
    /// settles with [`Image::is_not_found`] returning `true` and [`Image::error`] returning
    /// `Some`; when a matched file is unreadable or corrupt, [`Image::error`] returns `Some`
    /// while [`Image::is_not_found`] returns `false`.
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let icon = cache.themed_icon(&["rune-nonexistent-icon-name"], Some("hicolor"), 24.0, 2.0);
    /// assert!(icon.wait().is_err());
    /// assert!(icon.is_not_found());
    /// ```
    pub fn themed_icon(&self, names: &[&str], theme: Option<&str>, size_pt: f32, scale: f32) -> Image {
        let (nominal_px, scale_int, raster_px) = themed_icon_dims(size_pt, scale);
        let svg_fonts = crate::cache::SvgFontSnapshot::capture();
        let id = themed_icon_id(names, theme, nominal_px, scale_int, raster_px, &svg_fonts);
        self.request(id, svg_fonts, Input::ThemedIcon(Box::new(ThemedIconRequest {
            names: names.iter().map(|s| (*s).to_owned()).collect(),
            theme: theme.map(str::to_owned),
            nominal_px, scale: scale_int, raster_px,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            data_dirs: None,
        })))
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(dead_code)]
    pub(crate) fn themed_icon_in(
        &self, names: &[&str], theme: Option<&str>, size_pt: f32, scale: f32, data_dirs: Vec<std::path::PathBuf>,
    ) -> Image {
        let (nominal_px, scale_int, raster_px) = themed_icon_dims(size_pt, scale);
        let svg_fonts = crate::cache::SvgFontSnapshot::capture();
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(&themed_icon_id(names, theme, nominal_px, scale_int, raster_px, &svg_fonts));
        hash.update(b"\0dirs\0");
        for dir in &data_dirs { hash.update(dir.as_os_str().as_encoded_bytes()); hash.update(&[0]); }
        self.request(*hash.finalize().as_bytes(), svg_fonts, Input::ThemedIcon(Box::new(ThemedIconRequest {
            names: names.iter().map(|s| (*s).to_owned()).collect(),
            theme: theme.map(str::to_owned),
            nominal_px, scale: scale_int, raster_px, data_dirs: Some(data_dirs),
        })))
    }
}

pub(crate) fn decode_themed_request(
    req: ThemedIconRequest,
    svg_fonts: &crate::cache::SvgFontSnapshot,
) -> Result<super::Decoded, super::DecodeFailure> {
    #[cfg(all(test, not(target_arch = "wasm32")))]
    if let Some(dirs) = req.data_dirs {
        return decode_themed_icon_in(&req.names, req.theme.as_deref(), req.nominal_px, req.scale, req.raster_px, &dirs, None, svg_fonts);
    }
    #[cfg(target_os = "linux")]
    {
        let dirs = data_dirs();
        let home = home_dir();
        decode_themed_icon_in(&req.names, req.theme.as_deref(), req.nominal_px, req.scale, req.raster_px, &dirs, home.as_deref(), svg_fonts)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (req, svg_fonts);
        Err(super::DecodeFailure::not_found("themed icons are only supported on Linux"))
    }
}

pub(crate) fn themed_icon_dims(size_pt: f32, scale: f32) -> (u32, u32, u32) {
    let nominal = size_pt.ceil();
    let nominal_px = if nominal.is_finite() { nominal.clamp(1.0, 1024.0) as u32 } else { 1 };
    let s = scale.ceil();
    let scale_int = if s.is_finite() { s.clamp(1.0, 8.0) as u32 } else { 1 };
    (nominal_px, scale_int, icon_pixels(size_pt, scale))
}

fn themed_icon_id(
    names: &[&str], theme: Option<&str>, nominal_px: u32, scale_int: u32, raster_px: u32,
    svg_fonts: &crate::cache::SvgFontSnapshot,
) -> super::ImageId {
    let mut hash = rune_core::blake3::Hasher::new();
    hash.update(b"rune-themed-icon\0");
    hash.update(&(names.len() as u64).to_le_bytes());
    for name in names { hash.update(name.as_bytes()); hash.update(&[0]); }
    match theme {
        Some(t) => { hash.update(&[1]); hash.update(t.as_bytes()); hash.update(&[0]); }
        None => { hash.update(&[0]); }
    }
    hash.update(&nominal_px.to_le_bytes());
    hash.update(&scale_int.to_le_bytes());
    hash.update(&raster_px.to_le_bytes());
    svg_fonts.mix_hash(&mut hash);
    *hash.finalize().as_bytes()
}

#[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) use spec::*;

#[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod spec;
