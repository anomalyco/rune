//! Windows DirectWrite backend for [`crate::system_text::SystemTextEngine`].
//!
//! Uses `dwrite.dll` loaded strictly from System32 via [`crate::dwrite_com`] and `rune_core::com`
//! (`IDWriteFactory2`, `IDWriteTextFormat`, `IDWriteTextLayout`, `IDWriteTextRenderer`, and
//! `IDWriteGlyphRunAnalysis`). `ComPtr` handles stay `!Send + !Sync` and every COM callback is
//! wrapped in [`ffi_guard_or`] with explicit null checks.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use core::ffi::c_void;
use core::ptr;
use std::collections::VecDeque;

use rune_core::com::ComPtr;
use rune_win32::Win32::Foundation::RECT;

use super::win32_com::{
    CachedFace, CollectState, DWRITE_FONT_STYLE_ITALIC, DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    DWRITE_TEXTURE_ALIASED_1x1, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
    IDWriteTextFormat, IDWriteTextLayout, IDWriteTextRenderer, RendererCom, read_line_metrics,
    read_text_metrics,
};
use super::{
    GlyphMask, MAX_GLYPH_SIDE, ShapedLine, SystemFontFamily, SystemFontStyle, is_valid_size,
    utf16_to_utf8_offsets,
};
use crate::dwrite_com::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_GLYPH_OFFSET, DWRITE_GLYPH_RUN, DWRITE_GRID_FIT_MODE_ENABLED, DWRITE_MATRIX,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
    DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE, DWRITE_TEXTURE_CLEARTYPE_3x1, IDWriteFactory2,
    IDWriteGlyphRunAnalysis, create_factory, to_wide,
};

const MAX_LAYOUT_EXTENT: f32 = 1.0e7;
pub(super) const MAX_CACHED_FORMATS: usize = 32;
const EMPTY_LOCALE: [u16; 1] = [0];

#[derive(Clone, PartialEq, Eq)]
struct FormatKey {
    family: String,
    size_bits: u32,
    weight: u16,
    italic: bool,
    wrap: bool,
}

pub(super) struct Win32Engine {
    factory: ComPtr<IDWriteFactory2>,
    renderer: ComPtr<IDWriteTextRenderer>,
    formats: VecDeque<(FormatKey, ComPtr<IDWriteTextFormat>)>,
    faces: Vec<CachedFace>,
    utf16_scratch: Vec<u16>,
    alpha_scratch: Vec<u8>,
}

impl Win32Engine {
    pub(super) fn new() -> Option<Self> {
        let factory = create_factory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_SHARED)?;
        let renderer = RendererCom::create();
        Some(Self {
            factory,
            renderer,
            formats: VecDeque::new(),
            faces: Vec::new(),
            utf16_scratch: Vec::new(),
            alpha_scratch: Vec::new(),
        })
    }

    pub(super) fn shape_lines(
        &mut self,
        text: &str,
        style: SystemFontStyle<'_>,
        max_width: Option<f32>,
    ) -> Option<Vec<ShapedLine>> {
        let wrap = max_width.is_some();
        let format = self.get_or_create_format(style, wrap)?;

        self.utf16_scratch.clear();
        self.utf16_scratch.extend(text.encode_utf16());
        let utf16_len = u32::try_from(self.utf16_scratch.len()).ok()?;
        let utf16_ptr = if self.utf16_scratch.is_empty() {
            EMPTY_LOCALE.as_ptr()
        } else {
            self.utf16_scratch.as_ptr()
        };
        let layout_w = max_width.unwrap_or(MAX_LAYOUT_EXTENT).clamp(0.0, MAX_LAYOUT_EXTENT);

        let mut raw_layout = ptr::null_mut();
        // SAFETY: `self.factory` and `format` are live COM objects; `utf16_ptr` has `utf16_len`
        // readable UTF-16 code units; `raw_layout` receives one owned `IDWriteTextLayout`.
        let hr = unsafe {
            (self.factory.vtbl().base.base.CreateTextLayout)(
                self.factory.as_raw(),
                utf16_ptr,
                utf16_len,
                format.as_raw(),
                layout_w,
                MAX_LAYOUT_EXTENT,
                &mut raw_layout,
            )
        };
        if hr.is_err() {
            return None;
        }
        // SAFETY: `CreateTextLayout` succeeded and transferred one owned reference.
        let layout = unsafe { ComPtr::<IDWriteTextLayout>::from_raw(raw_layout) }?;

        let line_metrics = read_line_metrics(&layout)?;
        let mut lines = Vec::with_capacity(line_metrics.len().max(1));
        let mut line_starts = Vec::with_capacity(line_metrics.len());
        let mut utf16_cursor = 0u32;
        let mut y_cursor = 0.0f32;
        for lm in &line_metrics {
            let ascent = lm.baseline.max(0.0);
            let line_height = lm.height.max(ascent);
            let descent = (line_height - ascent).max(0.0);
            lines.push(ShapedLine {
                glyphs: Vec::new(),
                width: 0.0,
                ascent,
                descent,
                line_height,
                baseline_y: y_cursor + ascent,
            });
            line_starts.push(utf16_cursor);
            utf16_cursor = utf16_cursor.saturating_add(lm.length);
            y_cursor += line_height;
        }

        let utf16_to_utf8 = utf16_to_utf8_offsets(text);
        let mut state = CollectState {
            faces: &mut self.faces,
            lines: &mut lines,
            line_starts: &line_starts,
            utf16_to_utf8: &utf16_to_utf8,
            requested_size: style.size_px,
            cluster_scratch: Vec::new(),
        };
        // SAFETY: `Draw` invokes `RendererCom` callbacks synchronously before returning;
        // `state` stays pinned on this stack frame for the entire call.
        let draw_hr = unsafe {
            (layout.vtbl().Draw)(
                layout.as_raw(),
                ptr::from_mut(&mut state).cast::<c_void>(),
                self.renderer.as_raw(),
                0.0,
                0.0,
            )
        };
        if draw_hr.is_err() {
            return None;
        }

        if lines.is_empty() {
            let metrics = read_text_metrics(&layout).unwrap_or_default();
            let height = metrics.height.max(style.size_px);
            let ascent = (height * 0.8).max(0.0);
            lines.push(ShapedLine {
                glyphs: Vec::new(),
                width: metrics.width.max(0.0),
                ascent,
                descent: (height - ascent).max(0.0),
                line_height: height,
                baseline_y: ascent,
            });
        }
        Some(lines)
    }

    pub(super) fn rasterize_alpha_mask(
        &mut self,
        font_id: u32,
        glyph_id: u16,
        size_px: f32,
    ) -> Option<GlyphMask> {
        let cached = self.faces.get(font_id as usize)?.clone();
        let effective_em = cached.effective_em_size(size_px);
        if !is_valid_size(effective_em) {
            return None;
        }
        let advance = 0.0f32;
        let offset = DWRITE_GLYPH_OFFSET::default();
        let run = DWRITE_GLYPH_RUN {
            fontFace: cached.face.as_raw(),
            fontEmSize: effective_em,
            glyphCount: 1,
            glyphIndices: &glyph_id,
            glyphAdvances: &advance,
            glyphOffsets: &offset,
            isSideways: 0,
            bidiLevel: 0,
        };
        let identity = DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, dx: 0.0, dy: 0.0 };
        let (analysis, texture_type) = self
            .create_analysis(&run, &identity, DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE)
            .map(|a| (a, DWRITE_TEXTURE_CLEARTYPE_3x1))
            .or_else(|| {
                self.create_analysis(&run, &identity, DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE)
                    .map(|a| (a, DWRITE_TEXTURE_ALIASED_1x1))
            })?;

        let mut bounds = RECT::default();
        // SAFETY: `analysis` is a live `IDWriteGlyphRunAnalysis` and `bounds` is writable.
        let bounds_hr = unsafe {
            (analysis.vtbl().GetAlphaTextureBounds)(analysis.as_raw(), texture_type, &mut bounds)
        };
        if bounds_hr.is_err() {
            return None;
        }
        let w = bounds.right.checked_sub(bounds.left)?;
        let h = bounds.bottom.checked_sub(bounds.top)?;
        if w <= 0 || h <= 0 {
            return Some(GlyphMask::default());
        }
        let (w, h) = (w as usize, h as usize);
        if w > MAX_GLYPH_SIDE || h > MAX_GLYPH_SIDE {
            return None;
        }
        let channels = if texture_type == DWRITE_TEXTURE_CLEARTYPE_3x1 { 3 } else { 1 };
        let byte_len = w.checked_mul(h)?.checked_mul(channels)?;
        let byte_len_u32 = u32::try_from(byte_len).ok()?;

        self.alpha_scratch.clear();
        self.alpha_scratch.resize(byte_len, 0);
        // SAFETY: `self.alpha_scratch` holds `byte_len` writable bytes matching `texture_type`.
        let tex_hr = unsafe {
            (analysis.vtbl().CreateAlphaTexture)(
                analysis.as_raw(),
                texture_type,
                &bounds,
                self.alpha_scratch.as_mut_ptr(),
                byte_len_u32,
            )
        };
        if tex_hr.is_err() {
            return None;
        }

        let pixels = if channels == 3 {
            self.alpha_scratch
                .chunks_exact(3)
                .map(|rgb| ((u16::from(rgb[0]) + u16::from(rgb[1]) + u16::from(rgb[2]) + 1) / 3) as u8)
                .collect()
        } else {
            self.alpha_scratch.clone()
        };
        Some(GlyphMask {
            width: w as u32,
            height: h as u32,
            left: bounds.left,
            top: bounds.top.saturating_neg(),
            pixels,
        })
    }

    pub(super) fn clear_cache(&mut self) {
        self.formats.clear();
        self.faces.clear();
        self.utf16_scratch.clear();
        self.utf16_scratch.shrink_to_fit();
        self.alpha_scratch.clear();
        self.alpha_scratch.shrink_to_fit();
    }

    #[cfg(test)]
    pub(super) fn cached_format_size_bits(&self) -> Vec<u32> {
        self.formats.iter().map(|(k, _)| k.size_bits).collect()
    }

    fn create_analysis(
        &self,
        run: &DWRITE_GLYPH_RUN,
        transform: &DWRITE_MATRIX,
        aa_mode: i32,
    ) -> Option<ComPtr<IDWriteGlyphRunAnalysis>> {
        let mut raw = ptr::null_mut();
        // SAFETY: `self.factory` is live and `run`/`transform` point to valid initialized structs.
        let hr = unsafe {
            (self.factory.vtbl().CreateGlyphRunAnalysis)(
                self.factory.as_raw(),
                run,
                transform,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_GRID_FIT_MODE_ENABLED,
                aa_mode,
                0.0,
                0.0,
                &mut raw,
            )
        };
        if hr.is_err() {
            return None;
        }
        // SAFETY: `CreateGlyphRunAnalysis` succeeded and transferred one owned reference.
        unsafe { ComPtr::<IDWriteGlyphRunAnalysis>::from_raw(raw) }
    }

    fn get_or_create_format(
        &mut self,
        style: SystemFontStyle<'_>,
        wrap: bool,
    ) -> Option<ComPtr<IDWriteTextFormat>> {
        let family_name = match style.family {
            SystemFontFamily::Sans => "Segoe UI",
            SystemFontFamily::Monospace => "Consolas",
            SystemFontFamily::Named(name) if !name.is_empty() => name,
            SystemFontFamily::Named(_) => "Segoe UI",
        };
        let weight = style.weight.clamp(100, 999);
        let size_bits = style.size_px.to_bits();
        if let Some((_, existing)) = self.formats.iter().find(|(k, _)| {
            k.size_bits == size_bits
                && k.weight == weight
                && k.italic == style.italic
                && k.wrap == wrap
                && k.family == family_name
        }) {
            return Some(existing.clone());
        }

        let wide_family = to_wide(family_name);
        let font_style = if style.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL };
        let mut raw_fmt = ptr::null_mut();
        // SAFETY: `wide_family` and `EMPTY_LOCALE` are NUL-terminated UTF-16 slices.
        let hr = unsafe {
            (self.factory.vtbl().base.base.CreateTextFormat)(
                self.factory.as_raw(),
                wide_family.as_ptr(),
                ptr::null_mut(),
                i32::from(weight),
                font_style,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size_px,
                EMPTY_LOCALE.as_ptr(),
                &mut raw_fmt,
            )
        };
        if hr.is_err() {
            return None;
        }
        // SAFETY: `CreateTextFormat` succeeded and transferred one owned reference.
        let fmt = unsafe { ComPtr::<IDWriteTextFormat>::from_raw(raw_fmt) }?;
        let wrapping = if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP };
        // SAFETY: `fmt` is a live `IDWriteTextFormat`.
        if unsafe { (fmt.vtbl().SetWordWrapping)(fmt.as_raw(), wrapping) }.is_err() {
            return None;
        }

        if self.formats.len() >= MAX_CACHED_FORMATS {
            self.formats.pop_front();
        }
        self.formats.push_back((
            FormatKey { family: family_name.to_owned(), size_bits, weight, italic: style.italic, wrap },
            fmt.clone(),
        ));
        Some(fmt)
    }
}
