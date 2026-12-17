//! Apple CoreText + CoreGraphics backend for [`crate::system_text::SystemTextEngine`].
//!
//! Uses `CTFontCreateUIFontForLanguage`, `CFAttributedString`, `CTLine` / `CTTypesetter`, `CTRun`,
//! and 8-bit grayscale `CGBitmapContextCreate` with font smoothing enabled.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use rune_objc::cf::CFGetTypeID;
use rune_objc::core_graphics::{CGColorSpace, CGContext, CGImageAlphaInfo};
use rune_objc::core_text::{
    CTFont, CTFontDescriptor, CTFontOrientation, CTFontSymbolicTraits, CTFontUIFontType, CTLine,
    CTRun, CTTypesetter, kCTFontAttributeName, kCTFontTraitsAttribute, kCTFontWeightTrait,
};
use rune_objc::{
    CFAttributedString, CFDictionary, CFIndex, CFNumber, CFRange, CFString, CGFloat, CGPoint,
    CGSize, CfRef,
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
    faces: Vec<CfRef<CTFont>>,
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
            let (ascent, descent, leading) =
                (base_font.ascent(), base_font.descent(), base_font.leading());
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

        let cf_text = CFString::from_str(text);
        // SAFETY: `kCTFontAttributeName` is a read-only CoreText static `CFStringRef`, and
        // `base_font` and `cf_text` are live CoreFoundation objects.
        let (attrs, attr_str) = unsafe {
            let attrs =
                CFDictionary::from_pairs(&[kCTFontAttributeName.cast()], &[base_font.as_type_ref()]);
            let attr_str = CFAttributedString::create(&cf_text, Some(&attrs))?;
            (attrs, attr_str)
        };

        let mut ct_lines: Vec<(CfRef<CTLine>, usize)> = Vec::new();
        if let Some(mw) = max_width {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            let typesetter = CTTypesetter::with_attributed_string(&attr_str)?;
            let mut start: CFIndex = 0;
            while start < utf16_len_cf {
                // SAFETY: `typesetter` is live and `start` is within `0..utf16_len_cf`.
                let count = unsafe { typesetter.suggest_line_break(start, f64::from(mw)) };
                let step = utf16_safe_step(&utf16, start as usize, count as isize) as CFIndex;
                if step == 0 {
                    break;
                }
                // SAFETY: `CFRange { location: start, length: step }` stays within `attr_str`.
                let line = unsafe { typesetter.line(CFRange::new(start, step)) }?;
                ct_lines.push((line, start as usize));
                start += step;
            }
            if text.ends_with('\n') {
                let empty_cf = CFString::from_str("");
                // SAFETY: `empty_cf` and `attrs` are live CoreFoundation objects.
                let empty_attr = unsafe { CFAttributedString::create(&empty_cf, Some(&attrs)) }?;
                ct_lines.push((CTLine::with_attributed_string(&empty_attr)?, utf16_len));
            }
        } else if !text.contains('\n') {
            let line = CTLine::with_attributed_string(&attr_str)?;
            ct_lines.push((line, 0));
        } else {
            let mut utf16_start = 0usize;
            for part in text.split('\n') {
                let part_u16: usize = part.chars().map(char::len_utf16).sum();
                let part_cf = CFString::from_str(part);
                // SAFETY: `part_cf` and `attrs` are live CoreFoundation objects.
                let part_attr = unsafe { CFAttributedString::create(&part_cf, Some(&attrs)) }?;
                let line = CTLine::with_attributed_string(&part_attr)?;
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
            let width =
                line.typographic_bounds(Some(&mut ascent), Some(&mut descent), Some(&mut leading));
            let ascent = (ascent as f32).max(0.0);
            let descent = (descent as f32).max(0.0);
            let line_height = (ascent + descent + (leading as f32).max(0.0)).max(style.size_px);
            let baseline_y = y_cursor + ascent;

            let mut glyphs = Vec::new();
            if let Some(runs) = line.glyph_runs() {
                let run_ty = CTRun::cf_type_id();
                for run_idx in 0..runs.len() {
                    let Some(run_raw) = runs.get_raw(run_idx).filter(|p| !p.is_null()) else {
                        continue;
                    };
                    // SAFETY: `CTLineGetGlyphRuns` returns `CTRun` objects kept alive by `runs`,
                    // and `CFGetTypeID` verifies the element type before borrowing as `&CTRun`.
                    let run = unsafe {
                        if CFGetTypeID(run_raw) != run_ty {
                            continue;
                        }
                        &*run_raw.cast::<CTRun>()
                    };
                    let count_cf = run.glyph_count();
                    if count_cf <= 0 {
                        continue;
                    }
                    let count = count_cf as usize;
                    let range = CFRange::new(0, count_cf);

                    let run_font = run_font_or_default(run, &base_font);
                    let raw_em = run_font.size() as f32;
                    let run_em_size = if is_valid_size(raw_em) { raw_em } else { style.size_px };
                    let run_font_id = self.intern_font(run_font)?;

                    self.glyph_scratch.resize(count, 0);
                    self.pos_scratch.resize(count, CGPoint::default());
                    self.adv_scratch.resize(count, CGSize::default());
                    self.idx_scratch.resize(count, 0);

                    run.glyphs(range, &mut self.glyph_scratch);
                    run.positions(range, &mut self.pos_scratch);
                    run.advances(range, &mut self.adv_scratch);
                    run.string_indices(range, &mut self.idx_scratch);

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
        let font = if (cached.size() as f32 - size_px).abs() > 1e-3 {
            cached.copy_with_attributes(f64::from(size_px), None, None)?
        } else {
            cached
        };

        let bounds = font.bounding_rects_for_glyphs(CTFontOrientation::Default, &[glyph_id], None);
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
        // SAFETY: `pixels` holds `h` rows of `w` 8-bit gray samples and `context` is dropped before
        // `pixels` is returned.
        let context = unsafe {
            CGContext::new_bitmap(
                pixels.as_mut_ptr().cast(),
                w,
                h,
                8,
                w,
                Some(&space),
                CGImageAlphaInfo::None.0,
            )
        }?;
        context.set_should_antialias(true);
        context.set_allows_font_smoothing(true);
        context.set_should_smooth_fonts(true);
        context.set_gray_fill_color(1.0, 1.0);
        let at = CGPoint::new(-x0, -y0);
        font.draw_glyphs(&[glyph_id], &[at], &context);
        drop(context);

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
            0 => CTFont::new_ui_font_for_language(CTFontUIFontType::System, size, None)?,
            1 => CTFont::new_ui_font_for_language(CTFontUIFontType::UserFixedPitch, size, None)?,
            _ => {
                let cf_name = CFString::from_str(name);
                CTFont::with_name(&cf_name, size, None)?
            }
        };

        if weight != 400 {
            let ct_weight = css_weight_to_ct(weight);
            let num = CFNumber::from_cgfloat(ct_weight);
            // SAFETY: `kCTFontWeightTrait` and `kCTFontTraitsAttribute` are static `CFStringRef`s,
            // and `num` and `traits` are live CoreFoundation objects matching CoreText's descriptor
            // attribute schema.
            let desc = unsafe {
                let traits =
                    CFDictionary::from_pairs(&[kCTFontWeightTrait.cast()], &[num.as_type_ref()]);
                let attrs = CFDictionary::from_pairs(
                    &[kCTFontTraitsAttribute.cast()],
                    &[traits.as_type_ref()],
                );
                CTFontDescriptor::with_attributes(&attrs)?
            };
            font = font.copy_with_attributes(size, None, Some(&desc))?;
        }

        if style.italic {
            if let Some(italic_font) = font.copy_with_symbolic_traits(
                size,
                None,
                CTFontSymbolicTraits::TraitItalic,
                CTFontSymbolicTraits::TraitItalic,
            ) {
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

    fn intern_font(&mut self, font: CfRef<CTFont>) -> Option<u32> {
        let needle = font.as_ptr();
        if let Some(pos) = self.faces.iter().position(|f| f.as_ptr() == needle) {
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

fn run_font_or_default(run: &CTRun, fallback: &CfRef<CTFont>) -> CfRef<CTFont> {
    let Some(attrs) = run.attributes() else {
        return fallback.clone();
    };
    // SAFETY: `kCTFontAttributeName` is a read-only CoreText static `CFStringRef`, and
    // `CTRunGetAttributes` stores valid CoreFoundation values.
    let raw = unsafe { attrs.get_raw(kCTFontAttributeName.cast()) }.filter(|p| !p.is_null());
    if let Some(raw) = raw {
        // SAFETY: `raw` is a non-null CoreFoundation object stored in `attrs`.
        let is_font = unsafe { CFGetTypeID(raw) } == CTFont::cf_type_id();
        if is_font {
            // SAFETY: `raw` matched `CTFont::cf_type_id()` and follows the Get Rule.
            if let Some(font) = unsafe { CfRef::from_get_rule(raw.cast::<CTFont>()) } {
                return font;
            }
        }
    }
    fallback.clone()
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
