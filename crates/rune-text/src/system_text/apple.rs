//! Apple CoreText + CoreGraphics backend for [`crate::system_text::SystemTextEngine`].
//!
//! Uses `CTFontCreateUIFontForLanguage`, `CFAttributedString`, `CTLine` / `CTTypesetter`, `CTRun`,
//! and 8-bit grayscale `CGBitmapContextCreate` with font smoothing enabled.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use core::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFArray, CFAttributedString, CFDictionary, CFIndex, CFNumber, CFRange, CFRetained, CFString,
    CFType, CGFloat, CGPoint, CGSize,
};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontOrientation, CTFontSymbolicTraits, CTFontUIFontType, CTLine,
    CTRun, CTTypesetter, kCTFontAttributeName, kCTFontTraitsAttribute, kCTFontWeightTrait,
};

use super::{
    GlyphMask, GlyphPlacement, MAX_CACHED_FACES, MAX_GLYPH_SIDE, ShapedLine, SystemFontFamily,
    SystemFontStyle, is_valid_size, utf16_safe_step, utf16_to_utf8_offsets,
};

const GLYPH_MARGIN: f64 = 1.0;

#[derive(Clone, PartialEq, Eq)]
struct ResolvedKey {
    family: String,
    kind: u8,
    size_bits: u32,
    weight: u16,
    italic: bool,
}

pub(super) struct AppleEngine {
    faces: Vec<CFRetained<CTFont>>,
    resolved: Vec<(ResolvedKey, u32)>,
    glyph_scratch: Vec<u16>,
    pos_scratch: Vec<CGPoint>,
    adv_scratch: Vec<CGSize>,
    idx_scratch: Vec<CFIndex>,
}

impl AppleEngine {
    #[allow(clippy::unnecessary_wraps)]
    pub(super) fn new() -> Option<Self> {
        Some(Self {
            faces: Vec::new(),
            resolved: Vec::new(),
            glyph_scratch: Vec::new(),
            pos_scratch: Vec::new(),
            adv_scratch: Vec::new(),
            idx_scratch: Vec::new(),
        })
    }

    pub(super) fn shape_lines(
        &mut self,
        text: &str,
        style: SystemFontStyle<'_>,
        max_width: Option<f32>,
    ) -> Option<Vec<ShapedLine>> {
        let base_font_id = self.resolve_font(style)?;
        let base_font = self.faces.get(base_font_id as usize)?.clone();

        if text.is_empty() {
            // SAFETY: `base_font` is a live `CTFont`.
            let (ascent, descent, leading) =
                unsafe { (base_font.ascent(), base_font.descent(), base_font.leading()) };
            let ascent = (ascent as f32).max(0.0);
            let descent = (descent as f32).max(0.0);
            let line_height = (ascent + descent + (leading as f32).max(0.0)).max(style.size_px);
            return Some(vec![ShapedLine {
                glyphs: Vec::new(),
                width: 0.0,
                ascent,
                descent,
                line_height,
                baseline_y: ascent,
            }]);
        }

        let utf16_to_utf8 = utf16_to_utf8_offsets(text);
        let utf16_len = utf16_to_utf8.len().saturating_sub(1);
        let utf16_len_cf = CFIndex::try_from(utf16_len).ok()?;

        // SAFETY: `kCTFontAttributeName` is a read-only CoreText static string.
        let font_key: &CFString = unsafe { kCTFontAttributeName };
        let attrs = CFDictionary::<CFString, CTFont>::from_slices(&[font_key], &[base_font.as_ref()]);
        let cf_text = CFString::from_str(text);
        // SAFETY: `cf_text` and `attrs` are live CoreFoundation objects.
        let attr_str = unsafe { CFAttributedString::new(None, Some(&cf_text), Some(attrs.as_opaque())) }?;

        let mut ct_lines: Vec<(CFRetained<CTLine>, usize)> = Vec::new();
        if let Some(mw) = max_width {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            // SAFETY: `attr_str` is a live `CFAttributedString`.
            let typesetter = unsafe { CTTypesetter::with_attributed_string(&attr_str) };
            let mut start: CFIndex = 0;
            while start < utf16_len_cf {
                // SAFETY: `typesetter` is live and `start` is within `0..utf16_len_cf`.
                let count = unsafe { typesetter.suggest_line_break(start, f64::from(mw)) };
                let step = utf16_safe_step(&utf16, start as usize, count as isize) as CFIndex;
                if step == 0 {
                    break;
                }
                // SAFETY: `CFRange { location: start, length: step }` stays within `attr_str`.
                let line = unsafe { typesetter.line(CFRange::new(start, step)) };
                ct_lines.push((line, start as usize));
                start += step;
            }
            if text.ends_with('\n') {
                let empty_cf = CFString::from_str("");
                // SAFETY: `empty_cf` and `attrs` are live CoreFoundation objects.
                let empty_attr = unsafe {
                    CFAttributedString::new(None, Some(&empty_cf), Some(attrs.as_opaque()))
                }?;
                // SAFETY: `empty_attr` is a live `CFAttributedString`.
                ct_lines.push((unsafe { CTLine::with_attributed_string(&empty_attr) }, utf16_len));
            }
        } else if !text.contains('\n') {
            // SAFETY: `attr_str` is a live `CFAttributedString`.
            let line = unsafe { CTLine::with_attributed_string(&attr_str) };
            ct_lines.push((line, 0));
        } else {
            let mut utf16_start = 0usize;
            for part in text.split('\n') {
                let part_u16: usize = part.chars().map(char::len_utf16).sum();
                let part_cf = CFString::from_str(part);
                // SAFETY: `part_cf` and `attrs` are live CoreFoundation objects.
                let part_attr =
                    unsafe { CFAttributedString::new(None, Some(&part_cf), Some(attrs.as_opaque())) }?;
                // SAFETY: `part_attr` is a live `CFAttributedString`.
                let line = unsafe { CTLine::with_attributed_string(&part_attr) };
                ct_lines.push((line, utf16_start));
                utf16_start = utf16_start.saturating_add(part_u16).saturating_add(1);
            }
        }

        let mut out = Vec::with_capacity(ct_lines.len());
        let mut y_cursor = 0.0f32;
        for (line, line_u16_base) in ct_lines {
            let mut ascent: CGFloat = 0.0;
            let mut descent: CGFloat = 0.0;
            let mut leading: CGFloat = 0.0;
            // SAFETY: `line` is live and metric out pointers are writable.
            let width = unsafe { line.typographic_bounds(&mut ascent, &mut descent, &mut leading) };
            let ascent = (ascent as f32).max(0.0);
            let descent = (descent as f32).max(0.0);
            let line_height = (ascent + descent + (leading as f32).max(0.0)).max(style.size_px);
            let baseline_y = y_cursor + ascent;

            // SAFETY: `CTLine::glyph_runs` returns a `CFArray` containing `CTRun` elements.
            let runs: CFRetained<CFArray<CTRun>> =
                unsafe { CFRetained::cast_unchecked(line.glyph_runs()) };
            let mut glyphs = Vec::new();
            for run_idx in 0..runs.len() {
                let Some(run) = runs.get(run_idx) else { continue };
                // SAFETY: `run` is a live `CTRun`.
                let count_cf = unsafe { run.glyph_count() };
                if count_cf <= 0 {
                    continue;
                }
                let count = count_cf as usize;
                let range = CFRange::new(0, count_cf);

                let run_font = run_font_or_default(&run, &base_font);
                // SAFETY: `run_font` is a live `CTFont`.
                let raw_em = unsafe { run_font.size() } as f32;
                let run_em_size = if is_valid_size(raw_em) { raw_em } else { style.size_px };
                let run_font_id = self.intern_font(run_font)?;

                self.glyph_scratch.resize(count, 0);
                self.pos_scratch.resize(count, CGPoint::ZERO);
                self.adv_scratch.resize(count, CGSize::ZERO);
                self.idx_scratch.resize(count, 0);

                let g_ptr = NonNull::new(self.glyph_scratch.as_mut_ptr())?;
                let p_ptr = NonNull::new(self.pos_scratch.as_mut_ptr())?;
                let a_ptr = NonNull::new(self.adv_scratch.as_mut_ptr())?;
                let i_ptr = NonNull::new(self.idx_scratch.as_mut_ptr())?;
                // SAFETY: All four scratch buffers hold `count` writable elements matching `range`.
                unsafe {
                    run.glyphs(range, g_ptr);
                    run.positions(range, p_ptr);
                    run.advances(range, a_ptr);
                    run.string_indices(range, i_ptr);
                }

                let last_byte = utf16_to_utf8.last().copied().unwrap_or(0);
                let is_split = max_width.is_none() && text.contains('\n');
                for k in 0..count {
                    let raw_idx = self.idx_scratch[k].max(0) as usize;
                    let u16_idx = if is_split { line_u16_base.saturating_add(raw_idx) } else { raw_idx };
                    let cluster = utf16_to_utf8.get(u16_idx).copied().unwrap_or(last_byte);
                    glyphs.push(GlyphPlacement {
                        font_id: run_font_id,
                        glyph_id: self.glyph_scratch[k],
                        x: self.pos_scratch[k].x as f32,
                        y: baseline_y - self.pos_scratch[k].y as f32,
                        advance: (self.adv_scratch[k].width as f32).max(0.0),
                        em_size: run_em_size,
                        cluster,
                    });
                }
            }

            out.push(ShapedLine {
                glyphs,
                width: (width as f32).max(0.0),
                ascent,
                descent,
                line_height,
                baseline_y,
            });
            y_cursor += line_height;
        }
        Some(out)
    }

    pub(super) fn rasterize_alpha_mask(
        &mut self,
        font_id: u32,
        glyph_id: u16,
        size_px: f32,
    ) -> Option<GlyphMask> {
        let cached = self.faces.get(font_id as usize)?.clone();
        // SAFETY: `cached` is a live `CTFont`.
        let font = if ((unsafe { cached.size() }) as f32 - size_px).abs() > 1e-3 {
            // SAFETY: `cached` is live; passing null matrix and attributes rescales the face.
            unsafe { cached.copy_with_attributes(f64::from(size_px), ptr::null(), None) }
        } else {
            cached
        };

        // SAFETY: `font` is live and `glyph_id` is a single readable `CGGlyph`.
        let bounds = unsafe {
            font.bounding_rects_for_glyphs(
                CTFontOrientation::Default,
                NonNull::from(&glyph_id),
                ptr::null_mut(),
                1,
            )
        };
        if !(bounds.origin.x.is_finite()
            && bounds.origin.y.is_finite()
            && bounds.size.width.is_finite()
            && bounds.size.height.is_finite())
        {
            return None;
        }
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return Some(GlyphMask::default());
        }

        let x0 = bounds.origin.x.floor() - GLYPH_MARGIN;
        let y0 = bounds.origin.y.floor() - GLYPH_MARGIN;
        let x1 = (bounds.origin.x + bounds.size.width).ceil() + GLYPH_MARGIN;
        let y1 = (bounds.origin.y + bounds.size.height).ceil() + GLYPH_MARGIN;
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        if w == 0 || h == 0 || w > MAX_GLYPH_SIDE || h > MAX_GLYPH_SIDE {
            return None;
        }

        let mut pixels = vec![0u8; w.checked_mul(h)?];
        let space = CGColorSpace::new_device_gray()?;
        // SAFETY: `pixels` holds `h` rows of `w` 8-bit gray samples and outlives `context`.
        unsafe {
            let context = CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                w,
                h,
                8,
                w,
                Some(&space),
                CGImageAlphaInfo::None.0,
            )?;
            CGContext::set_should_antialias(Some(&context), true);
            CGContext::set_allows_font_smoothing(Some(&context), true);
            CGContext::set_should_smooth_fonts(Some(&context), true);
            CGContext::set_gray_fill_color(Some(&context), 1.0, 1.0);
            let at = CGPoint::new(-x0, -y0);
            font.draw_glyphs(NonNull::from(&glyph_id), NonNull::from(&at), 1, &context);
        }

        Some(GlyphMask {
            width: w as u32,
            height: h as u32,
            left: x0 as i32,
            top: y1 as i32,
            pixels,
        })
    }

    pub(super) fn clear_cache(&mut self) {
        self.faces.clear();
        self.resolved.clear();
        self.glyph_scratch.clear();
        self.glyph_scratch.shrink_to_fit();
        self.pos_scratch.clear();
        self.pos_scratch.shrink_to_fit();
        self.adv_scratch.clear();
        self.adv_scratch.shrink_to_fit();
        self.idx_scratch.clear();
        self.idx_scratch.shrink_to_fit();
    }

    fn resolve_font(&mut self, style: SystemFontStyle<'_>) -> Option<u32> {
        let (kind, name) = match style.family {
            SystemFontFamily::Sans => (0u8, ""),
            SystemFontFamily::Monospace => (1u8, ""),
            SystemFontFamily::Named(n) if !n.is_empty() => (2u8, n),
            SystemFontFamily::Named(_) => (0u8, ""),
        };
        let weight = style.weight.clamp(100, 900);
        let size_bits = style.size_px.to_bits();
        if let Some((_, id)) = self.resolved.iter().find(|(k, _)| {
            k.kind == kind
                && k.size_bits == size_bits
                && k.weight == weight
                && k.italic == style.italic
                && k.family == name
        }) {
            return Some(*id);
        }

        let size = f64::from(style.size_px);
        let mut font = match kind {
            // SAFETY: CoreText UI font creation with `None` locale uses the default UI language.
            0 => unsafe { CTFont::new_ui_font_for_language(CTFontUIFontType::System, size, None) }?,
            // SAFETY: Same as above for the user fixed-pitch UI font.
            1 => unsafe { CTFont::new_ui_font_for_language(CTFontUIFontType::UserFixedPitch, size, None) }?,
            _ => {
                let cf_name = CFString::from_str(name);
                // SAFETY: `cf_name` is a live `CFString`; null matrix uses identity.
                unsafe { CTFont::with_name(&cf_name, size, ptr::null()) }
            }
        };

        if weight != 400 {
            let ct_weight = css_weight_to_ct(weight);
            let num = CFNumber::new_cgfloat(ct_weight);
            // SAFETY: `kCTFontWeightTrait` and `kCTFontTraitsAttribute` are static CFStrings.
            let traits = unsafe {
                CFDictionary::<CFString, CFNumber>::from_slices(&[kCTFontWeightTrait], &[num.as_ref()])
            };
            // SAFETY: `kCTFontTraitsAttribute` is a static CFString and `traits` is valid.
            let attrs = unsafe {
                CFDictionary::<CFString, CFDictionary>::from_slices(
                    &[kCTFontTraitsAttribute],
                    &[traits.as_opaque()],
                )
            };
            // SAFETY: `attrs` is a valid CoreText descriptor attribute dictionary.
            let desc = unsafe { CTFontDescriptor::with_attributes(attrs.as_opaque()) };
            // SAFETY: `font` and `desc` are live.
            font = unsafe { font.copy_with_attributes(size, ptr::null(), Some(&desc)) };
        }

        if style.italic {
            // SAFETY: `font` is a live `CTFont`.
            if let Some(italic_font) = unsafe {
                font.copy_with_symbolic_traits(
                    size,
                    ptr::null(),
                    CTFontSymbolicTraits::TraitItalic,
                    CTFontSymbolicTraits::TraitItalic,
                )
            } {
                font = italic_font;
            }
        }

        let id = self.intern_font(font)?;
        self.resolved.push((
            ResolvedKey { family: name.to_owned(), kind, size_bits, weight, italic: style.italic },
            id,
        ));
        Some(id)
    }

    fn intern_font(&mut self, font: CFRetained<CTFont>) -> Option<u32> {
        let needle = CFRetained::as_ptr(&font);
        if let Some(pos) = self.faces.iter().position(|f| CFRetained::as_ptr(f) == needle) {
            return u32::try_from(pos).ok();
        }
        if self.faces.len() >= MAX_CACHED_FACES {
            return None;
        }
        let id = u32::try_from(self.faces.len()).ok()?;
        self.faces.push(font);
        Some(id)
    }
}

fn run_font_or_default(run: &CTRun, fallback: &CFRetained<CTFont>) -> CFRetained<CTFont> {
    // SAFETY: `CTRun::attributes` returns a `CFDictionary` keyed by `CFString`.
    let attrs: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(run.attributes()) };
    // SAFETY: `kCTFontAttributeName` is a read-only CoreText static string.
    let key: &CFString = unsafe { kCTFontAttributeName };
    attrs
        .get(key)
        .and_then(|v| v.downcast::<CTFont>().ok())
        .unwrap_or_else(|| fallback.clone())
}

fn css_weight_to_ct(weight: u16) -> f64 {
    const STOPS: [(u16, f64); 9] = [
        (100, -0.8),
        (200, -0.6),
        (300, -0.4),
        (400, 0.0),
        (500, 0.23),
        (600, 0.3),
        (700, 0.4),
        (800, 0.56),
        (900, 0.62),
    ];
    for pair in STOPS.windows(2) {
        let ((w0, v0), (w1, v1)) = (pair[0], pair[1]);
        if weight <= w1 {
            let t = f64::from(weight.saturating_sub(w0)) / f64::from(w1 - w0);
            return v0 + (v1 - v0) * t;
        }
    }
    0.62
}
