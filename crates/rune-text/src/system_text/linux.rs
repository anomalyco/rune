//! Unix (Linux / BSD) backend for [`crate::system_text::SystemTextEngine`].
//!
//! Resolves system font files through runtime-loaded `libfontconfig.so.1` and rasterizes glyphs
//! into `R8Unorm` masks through runtime-loaded `libfreetype.so.6` with strict bitmap bounds
//! checks and process-lifetime `OnceLock` library handles.
//!
//! # Scope contract
//!
//! This opt-in lean backend performs **single-font, left-to-right (LTR), simple-script** glyph
//! lookup (`FT_Get_Char_Index`) plus pairwise kerning (`FT_Get_Kerning`) and simple
//! whitespace/character wrapping. It intentionally does not perform complex-script shaping,
//! OpenType contextual substitution/positioning, Unicode bidirectional reordering, or
//! multi-font fallback (missing codepoints map to glyph `0` of the resolved Fontconfig face).
//! Applications that need those features must enable the default-on `text-full` feature.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use core::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use core::ptr;
use core::slice;
use std::collections::VecDeque;
use std::ffi::CString;

use super::linux_ffi::{
    FC_MATCH_PATTERN, FC_RESULT_MATCH, FC_SLANT_ITALIC, FC_SLANT_ROMAN, FT_FACE_FLAG_KERNING,
    FT_KERNING_DEFAULT, FT_LOAD_DEFAULT, FT_PIXEL_MODE_GRAY, FT_PIXEL_MODE_MONO,
    FT_RENDER_MODE_NORMAL, FcLib, FtFaceRec, FtLib, FtVector, fc_lib, ft_lib,
};
use super::{
    GlyphMask, GlyphPlacement, MAX_CACHED_FACES, MAX_GLYPH_SIDE, ShapedLine, SystemFontFamily,
    SystemFontStyle,
};

pub(super) const MAX_MATCH_CACHE: usize = 64;
struct CachedFace {
    path: CString,
    face_index: c_long,
    face: *mut FtFaceRec,
    last_px: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct MatchKey {
    family: String,
    weight: u16,
    italic: bool,
}

pub(super) struct LinuxEngine {
    ft: &'static FtLib,
    fc: &'static FcLib,
    ft_library: *mut c_void,
    fc_config: *mut c_void,
    faces: Vec<CachedFace>,
    matches: VecDeque<(MatchKey, Option<(CString, c_long)>)>,
}

impl Drop for LinuxEngine {
    fn drop(&mut self) {
        self.release_faces();
        if !self.ft_library.is_null() {
            // SAFETY: All `FT_Face` handles from `self.ft_library` were freed above.
            unsafe { (self.ft.done_freetype)(self.ft_library) };
            self.ft_library = ptr::null_mut();
        }
        if !self.fc_config.is_null() {
            // SAFETY: `self.fc_config` was returned by `FcInitLoadConfigAndFonts`.
            unsafe { (self.fc.config_destroy)(self.fc_config) };
            self.fc_config = ptr::null_mut();
        }
    }
}

impl LinuxEngine {
    pub(super) fn new() -> Option<Self> {
        let ft = ft_lib()?;
        let fc = fc_lib()?;
        // SAFETY: `FcInitLoadConfigAndFonts` takes no arguments and returns an owned config.
        let fc_config = unsafe { (fc.init_load_config_and_fonts)() };
        if fc_config.is_null() {
            return None;
        }
        let mut ft_library = ptr::null_mut();
        // SAFETY: `ft_library` is a valid out pointer for `FT_Init_FreeType`.
        if unsafe { (ft.init_freetype)(&mut ft_library) } != 0 || ft_library.is_null() {
            // SAFETY: `fc_config` is non-null and owned by this function.
            unsafe { (fc.config_destroy)(fc_config) };
            return None;
        }
        let mut engine =
            Self { ft, fc, ft_library, fc_config, faces: Vec::new(), matches: VecDeque::new() };
        // Fail fast if Fontconfig cannot resolve even the default `sans-serif` font (and prime
        // the match cache when it can); `Drop` releases `ft_library` and `fc_config` on `None`.
        engine.resolve_path(SystemFontStyle::default())?;
        Some(engine)
    }

    pub(super) fn shape_lines(
        &mut self,
        text: &str,
        style: SystemFontStyle<'_>,
        max_width: Option<f32>,
    ) -> Option<Vec<ShapedLine>> {
        let (path, face_index) = self.resolve_path(style)?;
        let font_id = self.get_or_load_face(&path, face_index)?;
        let px = size_to_px(style.size_px);
        let face = self.select_face_size(font_id, px)?;

        // SAFETY: `face` is a live `FT_Face` owned by `self.faces`.
        let (face_flags, metrics) = unsafe {
            let size_ptr = (*face).size;
            if size_ptr.is_null() {
                return None;
            }
            ((*face).face_flags, (*size_ptr).metrics)
        };
        let has_kerning = (face_flags & FT_FACE_FLAG_KERNING) != 0;
        let ascent = (metrics.ascender as f32 / 64.0).max(0.0);
        let descent = (-(metrics.descender as f32) / 64.0).max(0.0);
        let line_height = (metrics.height as f32 / 64.0).max(ascent + descent).max(style.size_px);

        let mut lines = Vec::new();
        let mut y_cursor = 0.0f32;
        let mut base_byte = 0usize;

        for hard_line in text.split('\n') {
            let mut baseline_y = y_cursor + ascent;
            let mut cur_glyphs: Vec<GlyphPlacement> = Vec::new();
            let mut pen_x = 0.0f32;
            let mut prev_gid = 0u32;
            let mut last_break: Option<usize> = None;

            for (rel_byte, ch) in hard_line.char_indices() {
                if ch == '\r' {
                    continue;
                }
                // SAFETY: `face` is live and `ch as c_ulong` is a Unicode scalar value.
                let gid = unsafe { (self.ft.get_char_index)(face, ch as c_ulong) };
                let Ok(glyph_id) = u16::try_from(gid) else { continue };
                let mut kern = 0.0f32;
                if has_kerning && prev_gid != 0 && gid != 0 {
                    let mut delta = FtVector::default();
                    // SAFETY: `face` is live and `delta` is writable.
                    if unsafe { (self.ft.get_kerning)(face, prev_gid, gid, FT_KERNING_DEFAULT, &mut delta) } == 0 {
                        kern = delta.x as f32 / 64.0;
                    }
                }
                // SAFETY: `face` is live and `gid` is a valid glyph index from `FT_Get_Char_Index`.
                let advance = if unsafe { (self.ft.load_glyph)(face, gid, FT_LOAD_DEFAULT) } == 0 {
                    // SAFETY: `load_glyph` succeeded so `(*face).glyph` points to the slot.
                    unsafe {
                        let slot = (*face).glyph;
                        if slot.is_null() { 0.0 } else { ((*slot).advance.x as f32 / 64.0).max(0.0) }
                    }
                } else {
                    0.0
                };

                let is_ws = ch.is_whitespace();
                if let Some(mw) = max_width {
                    if !is_ws && !cur_glyphs.is_empty() && pen_x + kern + advance > mw {
                        if let Some(split_at) = last_break.filter(|&i| i > 0 && i <= cur_glyphs.len()) {
                            let tail = cur_glyphs.split_off(split_at);
                            lines.push(finish_line(cur_glyphs, ascent, descent, line_height, baseline_y));
                            y_cursor += line_height;
                            baseline_y = y_cursor + ascent;
                            cur_glyphs = tail;
                            let shift = cur_glyphs.first().map_or(0.0, |g| g.x);
                            pen_x = 0.0;
                            for g in &mut cur_glyphs {
                                g.x -= shift;
                                g.y = baseline_y;
                                pen_x = pen_x.max(g.x + g.advance);
                            }
                            if cur_glyphs.is_empty() {
                                kern = 0.0;
                            }
                            last_break = None;
                        } else {
                            lines.push(finish_line(cur_glyphs, ascent, descent, line_height, baseline_y));
                            y_cursor += line_height;
                            baseline_y = y_cursor + ascent;
                            cur_glyphs = Vec::new();
                            pen_x = 0.0;
                            kern = 0.0;
                            last_break = None;
                        }
                    }
                }

                pen_x += kern;
                let cluster = u32::try_from(base_byte.saturating_add(rel_byte)).unwrap_or(u32::MAX);
                cur_glyphs.push(GlyphPlacement {
                    font_id,
                    glyph_id,
                    x: pen_x,
                    y: baseline_y,
                    advance,
                    em_size: style.size_px,
                    cluster,
                });
                pen_x += advance;
                prev_gid = gid;
                if is_ws {
                    last_break = Some(cur_glyphs.len());
                }
            }

            lines.push(finish_line(cur_glyphs, ascent, descent, line_height, baseline_y));
            y_cursor += line_height;
            base_byte = base_byte.saturating_add(hard_line.len()).saturating_add(1);
        }

        Some(lines)
    }

    pub(super) fn rasterize_alpha_mask(
        &mut self,
        font_id: u32,
        glyph_id: u16,
        size_px: f32,
    ) -> Option<GlyphMask> {
        let px = size_to_px(size_px);
        let face = self.select_face_size(font_id, px)?;
        // SAFETY: `face` is live; `FT_Load_Glyph` populates `(*face).glyph`.
        if unsafe { (self.ft.load_glyph)(face, c_uint::from(glyph_id), FT_LOAD_DEFAULT) } != 0 {
            return None;
        }
        // SAFETY: `face` is live and `load_glyph` succeeded.
        let slot = unsafe { (*face).glyph };
        if slot.is_null() {
            return None;
        }
        // SAFETY: `slot` is non-null and owned by `face`.
        if unsafe { (self.ft.render_glyph)(slot, FT_RENDER_MODE_NORMAL) } != 0 {
            return None;
        }
        // SAFETY: `render_glyph` succeeded; copy bitmap descriptor and bearings.
        let (bitmap, left, top) = unsafe { ((*slot).bitmap, (*slot).bitmap_left, (*slot).bitmap_top) };
        let (w, h) = (bitmap.width as usize, bitmap.rows as usize);
        if w == 0 || h == 0 {
            return Some(GlyphMask::default());
        }
        if w > MAX_GLYPH_SIDE || h > MAX_GLYPH_SIDE || bitmap.buffer.is_null() {
            return None;
        }
        let abs_pitch = bitmap.pitch.unsigned_abs() as usize;
        let src_len = abs_pitch.checked_mul(h)?;
        // SAFETY: FreeType guarantees `bitmap.buffer` holds `h` rows of `abs_pitch` bytes.
        let src = unsafe { slice::from_raw_parts(bitmap.buffer, src_len) };

        let mut pixels = vec![0u8; w.checked_mul(h)?];
        match bitmap.pixel_mode {
            FT_PIXEL_MODE_GRAY => {
                if abs_pitch < w {
                    return None;
                }
                let max_gray = u32::from(bitmap.num_grays.saturating_sub(1));
                for row in 0..h {
                    let src_row = if bitmap.pitch >= 0 { row } else { h - 1 - row };
                    let s = &src[src_row * abs_pitch..src_row * abs_pitch + w];
                    let d = &mut pixels[row * w..(row + 1) * w];
                    if bitmap.num_grays == 0 || bitmap.num_grays == 256 {
                        d.copy_from_slice(s);
                    } else {
                        for (dst_px, &src_px) in d.iter_mut().zip(s.iter()) {
                            let scaled = (u32::from(src_px) * 255 + max_gray / 2)
                                .checked_div(max_gray)
                                .unwrap_or(0);
                            *dst_px = scaled as u8;
                        }
                    }
                }
            }
            FT_PIXEL_MODE_MONO => {
                if abs_pitch < w.div_ceil(8) {
                    return None;
                }
                for row in 0..h {
                    let src_row = if bitmap.pitch >= 0 { row } else { h - 1 - row };
                    let s = &src[src_row * abs_pitch..src_row * abs_pitch + abs_pitch];
                    let d = &mut pixels[row * w..(row + 1) * w];
                    for (col, dst_px) in d.iter_mut().enumerate() {
                        *dst_px = if (s[col >> 3] & (0x80 >> (col & 7))) != 0 { 255 } else { 0 };
                    }
                }
            }
            _ => return None,
        }

        Some(GlyphMask { width: w as u32, height: h as u32, left, top, pixels })
    }

    pub(super) fn clear_cache(&mut self) {
        self.release_faces();
        self.matches.clear();
    }

    #[cfg(test)]
    pub(super) fn cached_match_weights(&self) -> Vec<u16> {
        self.matches.iter().map(|(k, _)| k.weight).collect()
    }

    fn release_faces(&mut self) {
        for entry in self.faces.drain(..) {
            if !entry.face.is_null() {
                // SAFETY: Each entry owns one `FT_Face` created with `FT_New_Face`.
                unsafe { (self.ft.done_face)(entry.face) };
            }
        }
    }

    fn resolve_path(&mut self, style: SystemFontStyle<'_>) -> Option<(CString, c_long)> {
        let family = match style.family {
            SystemFontFamily::Sans => "sans-serif",
            SystemFontFamily::Monospace => "monospace",
            SystemFontFamily::Named(name) if !name.is_empty() => name,
            SystemFontFamily::Named(_) => "sans-serif",
        };
        let weight = style.weight.clamp(100, 900);
        if let Some((_, cached)) = self.matches.iter().find(|(k, _)| {
            k.weight == weight && k.italic == style.italic && k.family == family
        }) {
            return cached.clone();
        }
        let resolved = self.query_fontconfig(family, weight, style.italic);
        if self.matches.len() >= MAX_MATCH_CACHE {
            self.matches.pop_front();
        }
        self.matches.push_back((
            MatchKey { family: family.to_owned(), weight, italic: style.italic },
            resolved.clone(),
        ));
        resolved
    }

    fn query_fontconfig(&self, family: &str, weight: u16, italic: bool) -> Option<(CString, c_long)> {
        let fc = self.fc;
        if self.fc_config.is_null() {
            return None;
        }
        let family_c = CString::new(family).ok()?;
        // SAFETY: `FcPatternCreate` returns an owned `FcPattern` or null.
        let pat = unsafe { (fc.pattern_create)() };
        if pat.is_null() {
            return None;
        }
        struct PatGuard(&'static FcLib, *mut c_void);
        impl Drop for PatGuard {
            fn drop(&mut self) {
                if !self.1.is_null() {
                    // SAFETY: `self.1` is an owned `FcPattern`.
                    unsafe { (self.0.pattern_destroy)(self.1) };
                }
            }
        }
        let _pat_guard = PatGuard(fc, pat);

        let slant = if italic { FC_SLANT_ITALIC } else { FC_SLANT_ROMAN };
        let mut result: c_int = -1;
        // SAFETY: `self.fc_config`, `pat`, and `family_c` are valid live pointers.
        let matched = unsafe {
            (fc.pattern_add_string)(pat, c"family".as_ptr(), family_c.as_ptr().cast::<u8>());
            (fc.pattern_add_integer)(pat, c"weight".as_ptr(), css_weight_to_fc(weight));
            (fc.pattern_add_integer)(pat, c"slant".as_ptr(), slant);
            (fc.config_substitute)(self.fc_config, pat, FC_MATCH_PATTERN);
            (fc.default_substitute)(pat);
            (fc.font_match)(self.fc_config, pat, &mut result)
        };
        let _match_guard = PatGuard(fc, matched);
        if matched.is_null() || result != FC_RESULT_MATCH {
            return None;
        }
        let mut file_ptr: *const c_char = ptr::null();
        // SAFETY: `matched` is live; `file_ptr` receives a borrowed pointer into `matched`.
        if unsafe { (fc.pattern_get_string)(matched, c"file".as_ptr(), 0, &mut file_ptr) }
            != FC_RESULT_MATCH
            || file_ptr.is_null()
        {
            return None;
        }
        // SAFETY: Fontconfig guarantees `file_ptr` is NUL-terminated for the lifetime of `matched`.
        let path = unsafe { CStr::from_ptr(file_ptr) }.to_owned();
        let mut index: c_int = 0;
        // SAFETY: `matched` is live and `index` is writable.
        if unsafe { (fc.pattern_get_integer)(matched, c"index".as_ptr(), 0, &mut index) }
            != FC_RESULT_MATCH
        {
            index = 0;
        }
        Some((path, c_long::from(index.max(0))))
    }

    fn get_or_load_face(&mut self, path: &CStr, face_index: c_long) -> Option<u32> {
        if let Some(pos) = self
            .faces
            .iter()
            .position(|f| f.face_index == face_index && f.path.as_c_str() == path)
        {
            return u32::try_from(pos).ok();
        }
        if self.faces.len() >= MAX_CACHED_FACES {
            return None;
        }
        let mut face = ptr::null_mut();
        // SAFETY: `self.ft_library` is live and `path` is a NUL-terminated filesystem path.
        if unsafe { (self.ft.new_face)(self.ft_library, path.as_ptr(), face_index, &mut face) } != 0
            || face.is_null()
        {
            return None;
        }
        let id = u32::try_from(self.faces.len()).ok()?;
        self.faces.push(CachedFace { path: path.to_owned(), face_index, face, last_px: 0 });
        Some(id)
    }

    fn select_face_size(&mut self, font_id: u32, px: u32) -> Option<*mut FtFaceRec> {
        let entry = self.faces.get_mut(font_id as usize)?;
        if entry.last_px != px {
            // SAFETY: `entry.face` is live; `0` width requests square pixels matching `px`.
            if unsafe { (self.ft.set_pixel_sizes)(entry.face, 0, px) } != 0 {
                return None;
            }
            entry.last_px = px;
        }
        Some(entry.face)
    }
}

fn finish_line(
    glyphs: Vec<GlyphPlacement>,
    ascent: f32,
    descent: f32,
    line_height: f32,
    baseline_y: f32,
) -> ShapedLine {
    let width = glyphs.iter().map(|g| g.x + g.advance).fold(0.0f32, f32::max);
    ShapedLine { glyphs, width, ascent, descent, line_height, baseline_y }
}

#[inline]
fn size_to_px(size_px: f32) -> u32 {
    size_px.round().clamp(1.0, MAX_GLYPH_SIDE as f32) as u32
}

fn css_weight_to_fc(weight: u16) -> c_int {
    match weight {
        ..=150 => 0,
        151..=250 => 40,
        251..=350 => 50,
        351..=450 => 80,
        451..=550 => 100,
        551..=650 => 180,
        651..=750 => 200,
        751..=850 => 205,
        851.. => 210,
    }
}
