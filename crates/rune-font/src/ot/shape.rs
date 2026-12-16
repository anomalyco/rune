use alloc::vec::Vec;

use crate::be::{F2Dot14, GlyphId, Tag, tags, try_reserve};
use crate::cmap::VariationGlyph;
use crate::error::FontError;
use crate::glyf::{GlyphScratch, apply_gvar_glyph_advances};
use crate::latin::ShapedGlyph;
use crate::ot::value::resolve_attachments;
use crate::ot::gsub::{MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR};
use crate::ot::layout::{GlyphInfo, LookupEntry, resolve_feature_value};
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
    output: Vec<ShapedGlyph>,
    glyf_scratch: GlyphScratch,
    next_lig_id: u16,
}

impl ShapeBuffer {
    /// Creates an empty buffer with zero initial heap allocations.
    #[inline]
    pub const fn new() -> Self {
        Self {
            glyphs: Vec::new(),
            output: Vec::new(),
            glyf_scratch: GlyphScratch::new(),
            next_lig_id: 1,
        }
    }

    /// Clears all buffered glyphs while retaining allocated heap capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.glyphs.clear();
        self.output.clear();
        self.next_lig_id = 1;
    }

    /// Returns the shaped glyphs in visual order from the most recent shaping call.
    #[inline]
    pub fn glyphs(&self) -> &[ShapedGlyph] {
        &self.output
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
    direction: Direction,
    gsub_lookups: Vec<LookupEntry>,
    gpos_lookups: Vec<LookupEntry>,
    use_legacy_kern: bool,
}

impl ShapePlan {
    /// Compiles a shaping plan for `font`, resolving `FeatureVariations` at `coords`.
    pub fn new(
        font: &FontRef<'_>,
        script: Tag,
        language: Option<Tag>,
        direction: Direction,
        features: &[FeatureSetting],
        coords: &[F2Dot14],
    ) -> Result<Self, FontError> {
        let is_rtl = direction == Direction::Rtl;
        let mut gsub_lookups = Vec::new();
        if let Some(gsub) = font.gsub()? {
            gsub.layout
                .collect_lookups(script, language, is_rtl, features, coords, &mut gsub_lookups)?;
        }
        let mut gpos_lookups = Vec::new();
        let has_gpos_kern = if let Some(gpos) = font.gpos()? {
            gpos.layout
                .collect_lookups(script, language, is_rtl, features, coords, &mut gpos_lookups)?
        } else {
            false
        };
        let kern_enabled = resolve_feature_value(tags::KERN, false, is_rtl, features) != 0;
        let use_legacy_kern = kern_enabled && !has_gpos_kern && font.table_record(tags::KERN).is_some();
        Ok(Self {
            direction,
            gsub_lookups,
            gpos_lookups,
            use_legacy_kern,
        })
    }

    /// Returns the text direction configured on this plan.
    #[inline]
    pub const fn direction(&self) -> Direction {
        self.direction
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

        let mut iter = text.char_indices().peekable();
        while let Some((byte_idx, ch)) = iter.next() {
            if is_variation_selector(ch) {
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
            if let Some(&(_, next_ch)) = iter.peek() && is_variation_selector(next_ch) {
                if let Some(VariationGlyph::Found(vg)) = cmap.map_variant(mapped_ch, next_ch) {
                    gid = vg;
                }
                let _ = iter.next();
            }
            try_reserve(&mut buf.glyphs, 1)?;
            buf.glyphs.push(GlyphInfo {
                gid,
                cluster: byte_idx as u32,
                allow_rtlm,
                ..GlyphInfo::default()
            });
        }

        let input_len = buf.glyphs.len();
        let max_len = input_len
            .saturating_mul(MAX_GSUB_EXPANSION_FACTOR)
            .saturating_add(MAX_GSUB_EXPANSION_BASE);
        let mut budget = max_len.saturating_mul(64).saturating_add(65_536);

        if !self.gsub_lookups.is_empty() {
            if let Some(gsub) = font.gsub()? {
                for &entry in &self.gsub_lookups {
                    gsub.apply_lookup(
                        entry.index,
                        entry.value,
                        entry.only_rtlm,
                        gdef.as_ref(),
                        &mut buf.glyphs,
                        &mut buf.next_lig_id,
                        max_len,
                        &mut budget,
                    )?;
                }
            }
        }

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

        let mut gpos_budget = buf.glyphs.len().saturating_mul(64).saturating_add(65_536);
        if !self.gpos_lookups.is_empty() {
            if let Some(gpos) = font.gpos()? {
                for &entry in &self.gpos_lookups {
                    gpos.apply_lookup(
                        entry.index,
                        self.direction,
                        gdef.as_ref(),
                        ivs,
                        coords,
                        &mut buf.glyphs,
                        &mut gpos_budget,
                    );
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

        resolve_attachments(&mut buf.glyphs, is_rtl);

        try_reserve(&mut buf.output, buf.glyphs.len())?;
        for g in &buf.glyphs {
            buf.output.push(ShapedGlyph {
                gid: g.gid,
                cluster: g.cluster,
                x_advance: g.x_advance * scale,
                y_advance: g.y_advance * scale,
                x_offset: g.x_offset * scale,
                y_offset: g.y_offset * scale,
            });
        }
        Ok(())
    }
}

#[inline]
const fn is_variation_selector(ch: char) -> bool {
    let cp = ch as u32;
    (cp >= 0xFE00 && cp <= 0xFE0F)
        || (cp >= 0xE0100 && cp <= 0xE01EF)
        || (cp >= 0x180B && cp <= 0x180D)
        || cp == 0x180F
}