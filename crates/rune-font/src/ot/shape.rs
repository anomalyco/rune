use alloc::vec::Vec;

use crate::be::{F2Dot14, GlyphId, Tag, tags, try_reserve};
use crate::cmap::VariationGlyph;
use crate::error::FontError;
use crate::glyf::{GlyphScratch, apply_gvar_glyph_advances};
use crate::latin::ShapedGlyph;
use crate::ot::complex::{self, ComplexShaper, collect_staged_lookups, glyph_mask};
use crate::ot::context::BufEdit;
use crate::ot::gdef::GlyphClass;
use crate::ot::gsub::{MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR, MAX_LOOKUP_OPS};
use crate::ot::layout::{GlyphInfo, LookupEntry, resolve_feature_value};
use crate::ot::normalize::{compose_missing_marks, is_default_ignorable, resolve_script_tag};
use crate::ot::value::resolve_attachments;
use crate::sfnt::FontRef;
use crate::var::has_non_zero_coords;

/// Default OpenType features enabled automatically during shaping unless overridden.
pub const DEFAULT_FEATURES: &[Tag] = &[
    tags::CCMP,
    tags::LOCL,
    tags::LIGA,
    tags::CLIG,
    tags::CALT,
    tags::KERN,
    tags::MARK,
    tags::MKMK,
    tags::RCLT,
    tags::RLIG,
];

/// Text run direction for OpenType shaping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Left-to-right visual order.
    #[default]
    Ltr,
    /// Right-to-left visual order (applies Unicode bidi mirroring and reverses visual output).
    Rtl,
}

/// Explicit OpenType feature toggle or alternate selector passed to [`ShapePlan::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FeatureSetting {
    /// Four-byte OpenType feature tag (e.g. `tags::LIGA`, `tags::TNUM`, `Tag::new(*b"ss01")`).
    pub tag: Tag,
    /// `0` disables the feature; `1` enables it; values `>= 1` select 1-based alternates in `GSUB` Type 3.
    pub value: u32,
}

impl FeatureSetting {
    /// Creates a feature setting with an explicit numeric parameter.
    #[inline]
    pub const fn new(tag: Tag, value: u32) -> Self {
        Self { tag, value }
    }

    /// Enables `tag` (`value = 1`).
    #[inline]
    pub const fn on(tag: Tag) -> Self {
        Self { tag, value: 1 }
    }

    /// Disables `tag` (`value = 0`).
    #[inline]
    pub const fn off(tag: Tag) -> Self {
        Self { tag, value: 0 }
    }
}

/// Reusable shaping buffer achieving zero heap allocations after warmup.
#[derive(Clone, Debug, Default)]
pub struct ShapeBuffer {
    glyphs: Vec<GlyphInfo>,
    complex_scratch: Vec<GlyphInfo>,
    gsub_edits: Vec<BufEdit>,
    prev_non_mark: Vec<u32>,
    adv_prefix: Vec<(f64, f64)>,
    attach_stack: Vec<(u32, u32, i32)>,
    output: Vec<ShapedGlyph>,
    masks: Vec<u32>,
    glyf_scratch: GlyphScratch,
    next_lig_id: u16,
}

impl ShapeBuffer {
    /// Creates an empty buffer with zero initial heap allocations.
    #[inline]
    pub const fn new() -> Self {
        Self {
            glyphs: Vec::new(),
            complex_scratch: Vec::new(),
            gsub_edits: Vec::new(),
            prev_non_mark: Vec::new(),
            adv_prefix: Vec::new(),
            attach_stack: Vec::new(),
            output: Vec::new(),
            masks: Vec::new(),
            glyf_scratch: GlyphScratch::new(),
            next_lig_id: 1,
        }
    }

    /// Clears all buffered glyphs and masks while retaining allocated heap capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.glyphs.clear();
        self.complex_scratch.clear();
        self.gsub_edits.clear();
        self.prev_non_mark.clear();
        self.adv_prefix.clear();
        self.attach_stack.clear();
        self.output.clear();
        self.masks.clear();
        self.next_lig_id = 1;
    }

    /// Returns the shaped glyphs in visual order from the most recent shaping call.
    #[inline]
    pub fn glyphs(&self) -> &[ShapedGlyph] {
        &self.output
    }

    /// Returns the per-glyph feature bitmasks (in visual order, 1-to-1 with [`Self::glyphs`]).
    #[inline]
    pub fn masks(&self) -> &[u32] {
        &self.masks
    }

    /// Returns the per-glyph feature bitmask at visual `index`, if in range.
    #[inline]
    pub fn mask(&self, index: usize) -> Option<u32> {
        self.masks.get(index).copied()
    }

    /// Updates the stored per-glyph feature bitmask at visual `index`, if in range.
    #[inline]
    pub fn set_mask(&mut self, index: usize, mask: u32) {
        if let Some(slot) = self.masks.get_mut(index) {
            *slot = mask;
        }
        if let Some(slot) = self.glyphs.get_mut(index) {
            slot.mask = mask;
        }
    }

    /// Returns the number of shaped output glyphs.
    #[inline]
    pub fn len(&self) -> usize {
        self.output.len()
    }

    /// Returns `true` when the output buffer contains zero glyphs.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.output.is_empty()
    }

    /// Returns the retained output glyph capacity (useful for verifying reuse).
    #[inline]
    pub fn capacity(&self) -> usize {
        self.output.capacity()
    }
}

/// Pre-compiled OpenType `GSUB`/`GPOS` lookup plan for a `(font, script, language, direction, features, coords)` tuple.
#[derive(Clone, Debug)]
pub struct ShapePlan {
    script: Tag,
    direction: Direction,
    complex: ComplexShaper,
    has_rphf: bool,
    has_thai_ot: bool,
    gsub_lookups: Vec<LookupEntry>,
    gpos_lookups: Vec<LookupEntry>,
    use_legacy_kern: bool,
}

impl ShapePlan {
    /// Compiles a shaping plan for `font`, resolving `FeatureVariations` at `coords` and
    /// selecting a [`ComplexShaper`] automatically from `script`.
    pub fn new(
        font: &FontRef<'_>,
        script: Tag,
        language: Option<Tag>,
        direction: Direction,
        features: &[FeatureSetting],
        coords: &[F2Dot14],
    ) -> Result<Self, FontError> {
        let is_rtl = direction == Direction::Rtl;
        let gsub = font.gsub()?;
        let gpos = font.gpos()?;
        let script = resolve_script_tag(gsub.as_ref(), gpos.as_ref(), script);
        let mut complex = ComplexShaper::from_script(script);
        // Match HarfBuzz `ot/shaper/mod.rs`: fall back to the default shaper when USE's `GSUB`
        // table resolves only to `DFLT`.
        if complex == ComplexShaper::Use
            && let Some(gsub) = gsub.as_ref()
            && !gsub.layout.has_script(script)
            && gsub.layout.has_script(tags::DFLT)
        {
            complex = ComplexShaper::Default;
        }
        let mut gsub_lookups = Vec::new();
        if let Some(gsub) = gsub {
            if complex == ComplexShaper::Default {
                gsub.layout.collect_lookups(
                    script,
                    language,
                    is_rtl,
                    features,
                    coords,
                    &mut gsub_lookups,
                )?;
            } else {
                collect_staged_lookups(
                    &gsub.layout,
                    complex,
                    false,
                    script,
                    language,
                    is_rtl,
                    features,
                    coords,
                    &mut gsub_lookups,
                )?;
            }
        }
        let mut gpos_lookups = Vec::new();
        let has_gpos_kern = if let Some(gpos) = gpos {
            if complex == ComplexShaper::Default {
                gpos.layout.collect_lookups(
                    script,
                    language,
                    is_rtl,
                    features,
                    coords,
                    &mut gpos_lookups,
                )?
            } else {
                collect_staged_lookups(
                    &gpos.layout,
                    complex,
                    true,
                    script,
                    language,
                    is_rtl,
                    features,
                    coords,
                    &mut gpos_lookups,
                )?
            }
        } else {
            false
        };
        let has_rphf = matches!(complex, ComplexShaper::Indic { .. } | ComplexShaper::Use)
            && gsub_lookups
                .iter()
                .any(|e| (e.mask & glyph_mask::RPHF) != 0);
        let has_thai_ot = matches!(complex, ComplexShaper::ThaiLao { is_lao: false })
            && complex::thai_lao::has_ot_shaping(
                gsub.as_ref(),
                gpos.as_ref(),
                script,
                language,
                features,
                coords,
            );
        let kern_enabled = resolve_feature_value(tags::KERN, false, is_rtl, features) != 0;
        let use_legacy_kern =
            kern_enabled && !has_gpos_kern && font.table_record(tags::KERN).is_some();
        Ok(Self {
            script,
            direction,
            complex,
            has_rphf,
            has_thai_ot,
            gsub_lookups,
            gpos_lookups,
            use_legacy_kern,
        })
    }

    /// Returns the OpenType script tag configured on this plan.
    #[inline]
    pub const fn script(&self) -> Tag {
        self.script
    }

    /// Returns the text direction configured on this plan.
    #[inline]
    pub const fn direction(&self) -> Direction {
        self.direction
    }

    /// Returns the complex shaper selected for this plan's script.
    #[inline]
    pub const fn complex_shaper(&self) -> ComplexShaper {
        self.complex
    }

    /// Returns the number of active `GSUB` lookups compiled into this plan.
    #[inline]
    pub fn gsub_lookup_count(&self) -> usize {
        self.gsub_lookups.len()
    }

    /// Returns the number of active `GPOS` lookups compiled into this plan.
    #[inline]
    pub fn gpos_lookup_count(&self) -> usize {
        self.gpos_lookups.len()
    }

    /// Shapes `text` in unscaled font units into `buf` (zero allocations once `buf` is warmed up).
    pub fn shape(
        &self,
        font: &FontRef<'_>,
        text: &str,
        coords: &[F2Dot14],
        buf: &mut ShapeBuffer,
    ) -> Result<(), FontError> {
        self.shape_scaled(font, text, coords, 1.0, buf)
    }

    /// Shapes `text` scaled by `scale` into `buf` (zero allocations once `buf` is warmed up).
    pub fn shape_scaled(
        &self,
        font: &FontRef<'_>,
        text: &str,
        coords: &[F2Dot14],
        scale: f32,
        buf: &mut ShapeBuffer,
    ) -> Result<(), FontError> {
        buf.clear();
        if text.is_empty() {
            return Ok(());
        }
        let cmap = font.cmap()?;
        let hmtx = font.hmtx()?;
        let gdef = font.gdef()?;
        let varied = has_non_zero_coords(coords);
        let hvar = if varied { font.hvar()? } else { None };
        let ivs = if varied {
            gdef.as_ref().and_then(|g| g.item_var_store())
        } else {
            None
        };
        let is_rtl = self.direction == Direction::Rtl;

        // Preserve Mongolian FVS (`U+180B..=U+180D`, `U+180F`) for USE so joining masks and
        // contextual GSUB rules see them (matching HarfBuzz `is_variation_selector`).
        let keep_mongolian_vs = self.complex == ComplexShaper::Use;
        let mut iter = text.char_indices().peekable();
        while let Some((byte_idx, ch)) = iter.next() {
            if is_variation_selector(ch, keep_mongolian_vs) {
                continue;
            }
            // Match HarfBuzz `rotate_chars`: skip `rtlm` on glyphs already mirrored via cmap.
            let (mapped_ch, allow_rtlm) = if is_rtl {
                match rune_unicode::bidi_mirroring_glyph(ch)
                    .mirroring_glyph
                    .filter(|&m| cmap.map(m).is_some())
                {
                    Some(m) => (m, false),
                    None => (ch, true),
                }
            } else {
                (ch, false)
            };
            let mut gid = cmap.map(mapped_ch).unwrap_or(GlyphId::NOTDEF);
            if let Some(&(_, next_ch)) = iter.peek()
                && is_variation_selector(next_ch, keep_mongolian_vs)
            {
                if let Some(VariationGlyph::Found(vg)) = cmap.map_variant(mapped_ch, next_ch) {
                    gid = vg;
                }
                let _ = iter.next();
            }
            try_reserve(&mut buf.glyphs, 1)?;
            buf.glyphs.push(GlyphInfo {
                gid,
                cluster: byte_idx as u32,
                codepoint: mapped_ch,
                allow_rtlm,
                ..GlyphInfo::default()
            });
        }

        compose_missing_marks(&cmap, &mut buf.glyphs);

        let input_len = buf.glyphs.len();
        let max_len = input_len
            .saturating_mul(MAX_GSUB_EXPANSION_FACTOR)
            .saturating_add(MAX_GSUB_EXPANSION_BASE);
        let mut budget = input_len
            .saturating_mul(1024)
            .saturating_add(MAX_LOOKUP_OPS);

        complex::preprocess(
            self.complex,
            self.script,
            &cmap,
            &mut buf.glyphs,
            &mut buf.complex_scratch,
            self.has_rphf,
            self.has_thai_ot,
            max_len,
        )?;
        let gsub = if self.gsub_lookups.is_empty() {
            None
        } else {
            font.gsub()?
        };
        complex::run_gsub(
            self.complex,
            self.script,
            &cmap,
            gsub,
            &self.gsub_lookups,
            gdef.as_ref(),
            &mut buf.glyphs,
            &mut buf.complex_scratch,
            &mut buf.next_lig_id,
            &mut buf.gsub_edits,
            self.has_rphf,
            max_len,
            &mut budget,
        )?;

        // Hide unmapped default-ignorables (.notdef) after GSUB so shaping saw them without boxes.
        buf.glyphs
            .retain(|g| !(is_default_ignorable(g.codepoint) && g.gid == GlyphId::NOTDEF));

        for g in &mut buf.glyphs {
            let base = hmtx.advance(g.gid).unwrap_or(0) as f32;
            let delta = hvar.map_or(0.0, |h| h.advance_delta(g.gid, coords));
            g.x_advance = base + delta;
        }
        if varied
            && hvar.is_none()
            && font.table_record(tags::GVAR).is_some()
            && font.table_record(tags::GLYF).is_some()
            && font.table_record(tags::LOCA).is_some()
        {
            apply_gvar_glyph_advances(font, &mut buf.glyphs, coords, &mut buf.glyf_scratch)?;
        }
        for g in &mut buf.glyphs {
            if is_default_ignorable(g.codepoint)
                && g.lig_id == 0
                && cmap.map(g.codepoint) == Some(g.gid)
            {
                g.x_advance = 0.0;
                g.y_advance = 0.0;
                g.x_offset = 0.0;
                g.y_offset = 0.0;
            }
        }

        // Match HarfBuzz `ZeroWidthMarks::ByGdefEarly` for USE (`use_.rs`, `shape.rs`): zero
        // GDEF-classified mark advances (class 3) before GPOS positioning.
        if self.complex == ComplexShaper::Use
            && let Some(gd) = gdef.as_ref()
        {
            let adjust_offsets = font.table_record(tags::GPOS).is_none() && !is_rtl;
            for g in &mut buf.glyphs {
                if gd.is_mark(g.gid) {
                    if adjust_offsets {
                        g.x_offset -= g.x_advance;
                        g.y_offset -= g.y_advance;
                    }
                    g.x_advance = 0.0;
                    g.y_advance = 0.0;
                }
            }
        }

        let mut gpos_budget = buf
            .glyphs
            .len()
            .saturating_mul(1024)
            .saturating_add(MAX_LOOKUP_OPS);
        if !self.gpos_lookups.is_empty() {
            if let Some(gpos) = font.gpos()? {
                buf.prev_non_mark.clear();
                try_reserve(&mut buf.prev_non_mark, buf.glyphs.len())?;
                let mut last_non_mark = u32::MAX;
                for (i, g) in buf.glyphs.iter().enumerate() {
                    buf.prev_non_mark.push(last_non_mark);
                    let cls = gdef
                        .as_ref()
                        .map_or(GlyphClass::Unclassified, |gd| gd.glyph_class(g.gid));
                    if cls != GlyphClass::Mark {
                        last_non_mark = i as u32;
                    }
                }
                for &entry in &self.gpos_lookups {
                    if gpos_budget == 0 {
                        break;
                    }
                    gpos.apply_lookup(
                        entry.index,
                        entry.mask,
                        self.direction,
                        gdef.as_ref(),
                        ivs,
                        coords,
                        &buf.prev_non_mark,
                        &mut buf.glyphs,
                        &mut buf.attach_stack,
                        &mut gpos_budget,
                    )?;
                }
            }
        }

        if self.use_legacy_kern && buf.glyphs.len() >= 2 {
            if let Some(kern) = font.kern()? {
                for i in 0..buf.glyphs.len() - 1 {
                    let delta = kern.pair_value(buf.glyphs[i].gid, buf.glyphs[i + 1].gid);
                    buf.glyphs[i].x_advance += delta as f32;
                }
            }
        }

        if is_rtl {
            buf.glyphs.reverse();
            for g in &mut buf.glyphs {
                g.attach_chain = -g.attach_chain;
            }
        }

        resolve_attachments(
            &mut buf.glyphs,
            is_rtl,
            &mut buf.adv_prefix,
            &mut buf.attach_stack,
        )?;

        try_reserve(&mut buf.output, buf.glyphs.len())?;
        try_reserve(&mut buf.masks, buf.glyphs.len())?;
        for g in &buf.glyphs {
            buf.output.push(ShapedGlyph {
                gid: g.gid,
                cluster: g.cluster,
                x_advance: g.x_advance * scale,
                y_advance: g.y_advance * scale,
                x_offset: g.x_offset * scale,
                y_offset: g.y_offset * scale,
            });
            buf.masks.push(g.mask);
        }
        Ok(())
    }
}

#[inline]
const fn is_variation_selector(ch: char, keep_mongolian: bool) -> bool {
    let cp = ch as u32;
    (cp >= 0xFE00 && cp <= 0xFE0F)
        || (cp >= 0xE0100 && cp <= 0xE01EF)
        || (!keep_mongolian && ((cp >= 0x180B && cp <= 0x180D) || cp == 0x180F))
}
