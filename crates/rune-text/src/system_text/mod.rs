//! Lean OS-native text shaping and `R8Unorm` glyph mask rasterization
//! (`feature = "text-system-core"`, also enabled by `feature = "text-system"`).
//!
//! Intended strictly for opt-in minimal builds (`--no-default-features --features text-system-core`
//! or `text-system`) that omit `harfrust`, `skrifa`, `read-fonts`, `font-types`, and
//! `bytemuck_derive`. Default builds keep `text-full` enabled unchanged.
//!
//! Backends:
//! - Windows: DirectWrite (`dwrite.dll` via [`crate::dwrite_com`] and `rune_core::com`).
//! - Apple (macOS / iOS): CoreText (`CTFont`, `CFAttributedString`, `CTLine`, `CTTypesetter`,
//!   `CTRun`) and 8-bit grayscale CoreGraphics (`CGBitmapContextCreate`).
//! - Unix (Linux / BSD): runtime `dlopen` of `libfontconfig.so.1` and `libfreetype.so.6`.
//!
//! # Platform shaping scope
//!
//! Windows (DirectWrite) and Apple (CoreText) delegate shaping, bidi reordering, and fallback
//! font resolution to the OS text engine. The Unix backend is intentionally scoped to
//! **single-font, left-to-right (LTR), simple-script** glyph lookup (`FT_Get_Char_Index`) plus
//! pairwise kerning (`FT_Get_Kerning`) and whitespace/character wrapping; complex scripts,
//! OpenType contextual shaping (GSUB/GPOS), bidi reordering, and multi-font fallback require the
//! default-on `text-full` feature (missing glyphs on Unix map to `.notdef` glyph `0` of the
//! single resolved Fontconfig face).

use std::marker::PhantomData;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(all(unix, not(target_vendor = "apple")))]
mod linux;
#[cfg(all(unix, not(target_vendor = "apple")))]
mod linux_ffi;
#[cfg(target_os = "windows")]
mod win32;
#[cfg(target_os = "windows")]
mod win32_com;

#[cfg(test)]
mod tests;

/// Maximum glyph bitmap width or height (in device pixels) accepted by [`SystemTextEngine`].
pub const MAX_GLYPH_SIDE: usize = 1024;

/// Maximum number of platform font faces retained before `shape_*` stops interning new faces.
/// Call [`SystemTextEngine::clear_cache`] to release retained faces and reset `font_id` handles.
#[cfg(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple"))))]
pub(crate) const MAX_CACHED_FACES: usize = 256;

/// Generic font family preference for [`SystemTextEngine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SystemFontFamily<'a> {
    /// Platform UI sans-serif font (`Segoe UI` on Windows, system UI font on Apple,
    /// `sans-serif` via Fontconfig on Unix).
    #[default]
    Sans,
    /// Platform UI monospace font (`Consolas` on Windows, user fixed-pitch font on Apple,
    /// `monospace` via Fontconfig on Unix).
    Monospace,
    /// Explicit family name resolved by the OS font engine with platform fallback.
    Named(&'a str),
}

/// Style parameters passed to [`SystemTextEngine::shape_line`] and
/// [`SystemTextEngine::shape_lines`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemFontStyle<'a> {
    /// Requested font family.
    pub family: SystemFontFamily<'a>,
    /// Font size in device pixels. Must be finite and strictly positive.
    pub size_px: f32,
    /// CSS font weight (`100..=900`; `400` is regular, `700` is bold).
    pub weight: u16,
    /// Request an italic face when `true`.
    pub italic: bool,
}

impl Default for SystemFontStyle<'_> {
    #[inline]
    fn default() -> Self {
        Self { family: SystemFontFamily::Sans, size_px: 14.0, weight: 400, italic: false }
    }
}

impl<'a> SystemFontStyle<'a> {
    /// Creates a regular upright [`SystemFontFamily::Sans`] style at `size_px` device pixels.
    #[inline]
    pub const fn new(size_px: f32) -> Self {
        Self { family: SystemFontFamily::Sans, size_px, weight: 400, italic: false }
    }

    /// Sets the requested font family.
    #[inline]
    pub const fn with_family(mut self, family: SystemFontFamily<'a>) -> Self {
        self.family = family;
        self
    }

    /// Sets the CSS font weight (clamped to `100..=999` by backends).
    #[inline]
    pub const fn with_weight(mut self, weight: u16) -> Self {
        self.weight = weight;
        self
    }

    /// Enables or disables italic styling.
    #[inline]
    pub const fn with_italic(mut self, italic: bool) -> Self {
        self.italic = italic;
        self
    }
}

/// One positioned glyph returned by [`SystemTextEngine::shape_line`] or
/// [`SystemTextEngine::shape_lines`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphPlacement {
    /// Engine-local handle for the resolved platform font face (including OS fallback faces).
    /// Valid until the next [`SystemTextEngine::clear_cache`] call.
    pub font_id: u32,
    /// Font-specific glyph identifier (`0` is `.notdef`).
    pub glyph_id: u16,
    /// Glyph origin x in device pixels relative to the line's left edge.
    pub x: f32,
    /// Glyph origin y in device pixels relative to the layout top (y-down, on the baseline).
    pub y: f32,
    /// Horizontal advance in device pixels.
    pub advance: f32,
    /// Effective font em size in device pixels chosen by the backend for this glyph's run.
    /// May differ from the requested `SystemFontStyle::size_px` when DirectWrite or CoreText
    /// scales a fallback font.
    pub em_size: f32,
    /// Start UTF-8 byte offset of this glyph's source cluster in the input string.
    pub cluster: u32,
}

/// One shaped horizontal line of glyphs and vertical metrics in device pixels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapedLine {
    /// Positioned glyphs in visual emission order.
    pub glyphs: Vec<GlyphPlacement>,
    /// Line advance width in device pixels.
    pub width: f32,
    /// Positive distance from the top of the line to the baseline in device pixels.
    pub ascent: f32,
    /// Positive distance from the baseline to the bottom of the line in device pixels.
    pub descent: f32,
    /// Recommended line height in device pixels (`>= ascent + descent`).
    pub line_height: f32,
    /// Baseline y coordinate in device pixels from the layout top.
    pub baseline_y: f32,
}

/// Tightly packed `R8Unorm` glyph coverage mask (1 byte per pixel, row-major, top-to-bottom),
/// ready to upload directly into Rune's `Atlas` for `CompactGlyphInstance` rendering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlyphMask {
    /// Bitmap width in device pixels (`0` for empty/whitespace glyphs).
    pub width: u32,
    /// Bitmap height in device pixels (`0` for empty/whitespace glyphs).
    pub height: u32,
    /// Horizontal bearing from the glyph's pen origin to the bitmap's left edge (pixels right).
    pub left: i32,
    /// Vertical bearing from the glyph's baseline to the bitmap's top edge (pixels up).
    pub top: i32,
    /// `width * height` alpha coverage bytes (`0` = transparent, `255` = opaque).
    pub pixels: Vec<u8>,
}

/// Single-threaded OS-native text shaping and alpha-mask rasterization engine.
///
/// On Unix, this engine covers single-font LTR simple-script glyph lookup and pairwise kerning
/// only (for minimal binaries). Use the default-on `text-full` feature when you need complex
/// scripts, contextual shaping, bidi reordering, multi-font fallback, or Windfoil outlines.
pub struct SystemTextEngine {
    inner: Backend,
    _not_send_sync: PhantomData<*mut ()>,
}

#[cfg(target_os = "windows")]
type Backend = win32::Win32Engine;
#[cfg(target_vendor = "apple")]
type Backend = apple::AppleEngine;
#[cfg(all(unix, not(target_vendor = "apple")))]
type Backend = linux::LinuxEngine;
#[cfg(not(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple")))))]
type Backend = UnsupportedEngine;

#[cfg(not(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple")))))]
struct UnsupportedEngine;

#[cfg(not(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple")))))]
impl UnsupportedEngine {
    fn new() -> Option<Self> {
        None
    }
}

impl SystemTextEngine {
    /// Initializes the active OS-native text backend, returning `None` if unavailable on this
    /// target or host (for example when `libfreetype.so.6` is missing on a minimal Linux image).
    pub fn new() -> Option<Self> {
        #[cfg(target_os = "windows")]
        let inner = win32::Win32Engine::new()?;
        #[cfg(target_vendor = "apple")]
        let inner = apple::AppleEngine::new()?;
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let inner = linux::LinuxEngine::new()?;
        #[cfg(not(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple")))))]
        let inner = UnsupportedEngine::new()?;
        Some(Self { inner, _not_send_sync: PhantomData })
    }

    /// Shapes `text` as a single unwrapped line (returning the first line if `text` contains a
    /// newline). Returns `None` when `style.size_px` is invalid or the backend fails.
    pub fn shape_line(&mut self, text: &str, style: SystemFontStyle<'_>) -> Option<ShapedLine> {
        self.shape_lines(text, style, None)?.into_iter().next()
    }

    /// Shapes `text` into one or more lines, wrapping at `max_width` device pixels when `Some`.
    /// Non-finite `max_width` disables wrapping; negative values are clamped to `0.0`.
    pub fn shape_lines(
        &mut self,
        text: &str,
        style: SystemFontStyle<'_>,
        max_width: Option<f32>,
    ) -> Option<Vec<ShapedLine>> {
        if !is_valid_size(style.size_px) {
            return None;
        }
        let max_width = max_width.filter(|w| w.is_finite()).map(|w| w.max(0.0));
        #[cfg(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple"))))]
        {
            self.inner.shape_lines(text, style, max_width)
        }
        #[cfg(not(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple")))))]
        {
            let _ = (&self.inner, text, max_width);
            None
        }
    }

    /// Rasterizes `glyph_id` from `font_id` at `size_px` into an `R8Unorm` [`GlyphMask`].
    ///
    /// Pass either [`GlyphPlacement::em_size`] or the layout's requested `size_px`; on Windows
    /// DirectWrite, passing the layout's requested `size_px` preserves any fallback-scaled
    /// `fontEmSize` recorded for `font_id`.
    ///
    /// Returns `Some(GlyphMask::default())` for valid empty/whitespace glyphs, and `None` when
    /// `font_id` is unknown, `size_px` is invalid, the glyph exceeds [`MAX_GLYPH_SIDE`], or the
    /// platform rasterizer returns an error.
    pub fn rasterize_alpha_mask(
        &mut self,
        font_id: u32,
        glyph_id: u16,
        size_px: f32,
    ) -> Option<GlyphMask> {
        if !is_valid_size(size_px) {
            return None;
        }
        #[cfg(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple"))))]
        {
            self.inner.rasterize_alpha_mask(font_id, glyph_id, size_px)
        }
        #[cfg(not(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple")))))]
        {
            let _ = (&self.inner, font_id, glyph_id);
            None
        }
    }

    /// Convenience wrapper around [`Self::rasterize_alpha_mask`] for a [`GlyphPlacement`],
    /// preferring `glyph.em_size` when finite and positive so fallback-scaled runs rasterize at
    /// their exact shaped size.
    #[inline]
    pub fn rasterize_placement(
        &mut self,
        glyph: &GlyphPlacement,
        size_px: f32,
    ) -> Option<GlyphMask> {
        let em = if is_valid_size(glyph.em_size) { glyph.em_size } else { size_px };
        self.rasterize_alpha_mask(glyph.font_id, glyph.glyph_id, em)
    }

    /// Releases cached platform font faces, text formats, and scratch buffers.
    ///
    /// Invalidates all `font_id` handles emitted prior to this call.
    pub fn clear_cache(&mut self) {
        #[cfg(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple"))))]
        self.inner.clear_cache();
        #[cfg(not(any(target_os = "windows", target_vendor = "apple", all(unix, not(target_vendor = "apple")))))]
        let _ = &self.inner;
    }
}

/// Rasterizes `glyph_id` of `font_id` at `size_px` using `engine` into an `R8Unorm` [`GlyphMask`].
#[inline]
pub fn rasterize_alpha_mask(
    engine: &mut SystemTextEngine,
    font_id: u32,
    glyph_id: u16,
    size_px: f32,
) -> Option<GlyphMask> {
    engine.rasterize_alpha_mask(font_id, glyph_id, size_px)
}

#[inline]
pub(crate) fn is_valid_size(size_px: f32) -> bool {
    size_px.is_finite() && size_px > 0.0 && size_px <= MAX_GLYPH_SIDE as f32
}

/// Builds a table mapping each UTF-16 code-unit index of `text` (plus the trailing sentinel
/// `utf16_len`) to its enclosing character's starting UTF-8 byte offset.
#[cfg(any(target_os = "windows", target_vendor = "apple", test))]
pub(crate) fn utf16_to_utf8_offsets(text: &str) -> Vec<u32> {
    let mut map = Vec::with_capacity(text.len().saturating_add(1));
    for (byte_idx, ch) in text.char_indices() {
        let offset = u32::try_from(byte_idx).unwrap_or(u32::MAX);
        map.push(offset);
        if ch.len_utf16() == 2 {
            map.push(offset);
        }
    }
    map.push(u32::try_from(text.len()).unwrap_or(u32::MAX));
    map
}

/// Returns a safe positive UTF-16 code-unit step starting at `start` inside `utf16` that honors
/// `suggested` when positive, advances by at least one complete Unicode scalar value when
/// `suggested <= 0`, and never splits a UTF-16 surrogate pair (`0xD800..=0xDBFF` followed by
/// `0xDC00..=0xDFFF`). Returns `0` only when `start >= utf16.len()`.
#[cfg(any(target_vendor = "apple", test))]
pub(crate) fn utf16_safe_step(utf16: &[u16], start: usize, suggested: isize) -> usize {
    let Some(avail) = utf16.len().checked_sub(start).filter(|&n| n > 0) else {
        return 0;
    };
    let mut step = if suggested <= 0 {
        if (0xD800..=0xDBFF).contains(&utf16[start])
            && avail > 1
            && (0xDC00..=0xDFFF).contains(&utf16[start + 1])
        {
            2
        } else {
            1
        }
    } else {
        (suggested as usize).min(avail)
    };
    if step < avail
        && (0xD800..=0xDBFF).contains(&utf16[start + step - 1])
        && (0xDC00..=0xDFFF).contains(&utf16[start + step])
    {
        step += 1;
    }
    step
}
