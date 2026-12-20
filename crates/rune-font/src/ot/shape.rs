use alloc::vec::Vec;
use core::cell::{Cell, OnceCell};

use crate::be::{F2Dot14, Tag, round_f32_to_i32, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::glyf::{GlyphScratch, apply_gvar_glyph_advances};
use crate::latin::ShapedGlyph;
#[cfg(feature = "aat")]
use crate::ot::aat::AatPlan;
use crate::ot::buffer::{
    BufferClusterLevel, LazyContext, enforce_monotone_clusters, flip_rtl_to_native_ltr,
    is_non_decreasing_clusters, merge_grapheme_clusters, populate_glyphs, vec_bytes,
};
use crate::ot::complex::{self, ComplexShaper, collect_staged_lookups, glyph_mask};
use crate::ot::context::{BufEdit, OuterContext};
use crate::ot::fallback::position_marks_fallback;
use crate::ot::features::{
    Feature, RangedPlan, TAG_DNOM, TAG_FRAC, TAG_NUMR, TAG_RAND, TAG_RVRN, globals_match,
    is_kern_enabled_at,
};
use crate::ot::gdef::Gdef;
use crate::ot::gsub::{MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR, MAX_LOOKUP_OPS};
use crate::ot::lang::{LangTags, Language};
use crate::ot::layout::{GlyphInfo, LookupEntry, resolve_feature_value};
use crate::ot::normalize::{
    hide_default_ignorables, mark_hidden_default_ignorables, normalize_missing_glyphs,
    resolve_script_tag, zero_width_default_ignorables,
};
use crate::ot::shaper::{Shaper, ShaperData, ShaperInstance, TableView};
use crate::ot::value::resolve_attachments;
use crate::sfnt::FontRef;
use crate::var::has_non_zero_coords;

/// Default horizontal OpenType features enabled automatically during shaping unless overridden.
///
/// Directional features (`ltra`/`ltrm` for LTR, `rtla`/`rtlm` for RTL) and automatic `U+2044`
/// fraction features (`frac`/`numr`/`dnom`) are enabled alongside these defaults.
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
    tags::ABVM,
    tags::BLWM,
    tags::CURS,
    tags::DIST,
    TAG_RAND,
    TAG_RVRN,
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

impl Direction {
    /// Alias matching `harfrust::Direction::LeftToRight`.
    #[allow(non_upper_case_globals)]
    pub const LeftToRight: Self = Self::Ltr;
    /// Alias matching `harfrust::Direction::RightToLeft`.
    #[allow(non_upper_case_globals)]
    pub const RightToLeft: Self = Self::Rtl;

    /// Returns `true` when this direction is right-to-left.
    #[inline]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }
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

    /// Returns the retained heap capacity in bytes across this buffer's shaping, output, and
    /// accessible `glyf_scratch` vectors (excluding `GlyphScratch`'s private sub-buffers and
    /// inline `size_of::<Self>()`).
    ///
    /// Returns `0` for a freshly constructed [`Self::new`] buffer and remains unchanged across
    /// [`Self::clear`].
    #[inline]
    pub fn allocated_bytes(&self) -> usize {
        let gs = &self.glyf_scratch;
        vec_bytes(&self.glyphs)
            .saturating_add(vec_bytes(&self.complex_scratch))
            .saturating_add(vec_bytes(&self.gsub_edits))
            .saturating_add(vec_bytes(&self.prev_non_mark))
            .saturating_add(vec_bytes(&self.adv_prefix))
            .saturating_add(vec_bytes(&self.attach_stack))
            .saturating_add(vec_bytes(&self.output))
            .saturating_add(vec_bytes(&self.masks))
            .saturating_add(vec_bytes(&gs.points))
            .saturating_add(vec_bytes(&gs.contour_ends))
            .saturating_add(vec_bytes(&gs.local_contour_ends))
            .saturating_add(vec_bytes(&gs.flags))
            .saturating_add(vec_bytes(&gs.gvar.total_dx))
            .saturating_add(vec_bytes(&gs.gvar.total_dy))
            .saturating_add(vec_bytes(&gs.cff.stack))
            .saturating_add(vec_bytes(&gs.cff.scalars))
    }

    #[inline]
    pub(crate) fn reserve_internal(&mut self, capacity: usize) {
        if self.glyphs.capacity() < capacity {
            self.glyphs.reserve(capacity - self.glyphs.len());
        }
    }

    #[inline]
    pub(crate) fn raw_slots(&self) -> &[GlyphInfo] {
        &self.glyphs
    }
}

/// Pre-compiled `GSUB`/`GPOS` and AAT shaping plan; digests fail closed on mismatched fonts.
#[derive(Clone, Debug)]
pub struct ShapePlan {
    script: Tag,
    direction: Direction,
    complex: ComplexShaper,
    has_rphf: bool,
    has_thai_ot: bool,
    pub(super) gsub_digests: super::digest::TableDigests,
    gsub_sig: Option<super::digest::TableSig>,
    pub(super) gsub_lig_luts: OnceCell<super::gsub_lig::GsubLigLuts>,
    pub(super) gpos_digests: super::digest::TableDigests,
    gpos_sig: Option<super::digest::TableSig>,
    pub(super) gpos_pair_luts: OnceCell<super::gpos_pair::GposPairLuts>,
    pair_lut_seen: Cell<u16>,
    pub(super) gsub_lookups: Vec<LookupEntry>,
    pub(super) gpos_lookups: Vec<LookupEntry>,
    global_features: Vec<FeatureSetting>,
    ranged: RangedPlan,
    #[cfg(feature = "aat")]
    aat: AatPlan,
    kern_enabled: bool,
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
        Self::compile(
            font,
            None,
            script,
            language.as_slice(),
            direction,
            features,
            &[],
            coords,
            None,
            None,
        )
    }

    /// Compiles a shaping plan for a borrowed [`Shaper`], resolving BCP-47 `language` candidates,
    /// ranged `features`, and pre-computed `FeatureVariations` indices.
    pub fn for_shaper(
        shaper: &Shaper<'_>,
        direction: Direction,
        script: Option<Tag>,
        language: Option<&Language>,
        features: &[Feature],
    ) -> Result<Self, FontError> {
        let mut globals = Vec::new();
        for f in features {
            if f.is_global() {
                try_reserve(&mut globals, 1)?;
                globals.push(f.to_setting());
            }
        }
        let lang_tags = language.map_or(LangTags::EMPTY, Language::to_opentype_tags);
        let gsub_var = shaper
            .instance()
            .map(ShaperInstance::gsub_feature_variations_index);
        let gpos_var = shaper
            .instance()
            .map(ShaperInstance::gpos_feature_variations_index);
        Self::compile(
            shaper.font(),
            Some(shaper.data()),
            script.unwrap_or(tags::DFLT),
            lang_tags.as_slice(),
            direction,
            &globals,
            features,
            shaper.coords(),
            gsub_var,
            gpos_var,
        )
    }

    fn compile(
        font: &FontRef<'_>,
        tables: Option<&ShaperData>,
        script: Tag,
        languages: &[Tag],
        direction: Direction,
        globals: &[FeatureSetting],
        raw_features: &[Feature],
        coords: &[F2Dot14],
        gsub_var: Option<Option<u32>>,
        gpos_var: Option<Option<u32>>,
    ) -> Result<Self, FontError> {
        let tv = TableView::new(font, tables);
        let is_rtl = direction.is_rtl();
        let gsub = tv.gsub()?;
        let gpos = tv.gpos()?;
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
        let enable_auto_frac = !globals
            .iter()
            .any(|f| matches!(f.tag, TAG_FRAC | TAG_NUMR | TAG_DNOM));
        let ranged = RangedPlan::build(raw_features, is_rtl, enable_auto_frac)?;
        #[cfg(feature = "aat")]
        let aat = AatPlan::compile(tv, gsub.is_some(), globals, raw_features, &ranged)?;
        #[cfg(feature = "aat")]
        let (use_morx, use_kerx) = (aat.use_morx, aat.use_kerx);
        #[cfg(not(feature = "aat"))]
        let (use_morx, use_kerx) = (false, false);
        let mut gsub_lookups = Vec::new();
        if !use_morx && let Some(gsub) = gsub {
            if complex == ComplexShaper::Default {
                gsub.layout.collect_lookups(
                    script, languages, is_rtl, globals, &ranged, gsub_var, coords,
                    &mut gsub_lookups,
                )?;
            } else {
                collect_staged_lookups(
                    &gsub.layout, complex, false, script, languages, is_rtl, globals, &ranged,
                    gsub_var, coords, &mut gsub_lookups,
                )?;
            }
        }
        let mut gpos_lookups = Vec::new();
        let has_gpos_kern = if !use_kerx && let Some(gpos) = gpos {
            if complex == ComplexShaper::Default {
                gpos.layout.collect_lookups(
                    script, languages, is_rtl, globals, &ranged, gpos_var, coords,
                    &mut gpos_lookups,
                )?
            } else {
                collect_staged_lookups(
                    &gpos.layout, complex, true, script, languages, is_rtl, globals, &ranged,
                    gpos_var, coords, &mut gpos_lookups,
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
                languages.first().copied(),
                globals,
                coords,
            );
        let kern_enabled = resolve_feature_value(tags::KERN, false, is_rtl, globals) != 0;
        let use_legacy_kern = (kern_enabled || ranged.is_ranged_tag(tags::KERN))
            && !has_gpos_kern
            && !use_kerx
            && tv.has_kern();
        let mut global_features = Vec::new();
        try_reserve(&mut global_features, globals.len())?;
        global_features.extend_from_slice(globals);
        let active_gsub = gsub.filter(|_| !use_morx);
        let active_gpos = gpos.filter(|_| !use_kerx);
        let gsub_digests = super::digest::TableDigests::build_gsub(active_gsub, tv, &mut gsub_lookups)?;
        let gpos_digests = super::digest::TableDigests::build_gpos(active_gpos, tv, &mut gpos_lookups)?;
        let (gsub_sig, gpos_sig) = (gsub_digests.sig().or_else(|| active_gsub.and_then(|_| tv.data?.gsub_sig)), gpos_digests.sig().or_else(|| active_gpos.and_then(|_| tv.data?.gpos_sig)));
        Ok(Self {
            script, direction, complex, has_rphf, has_thai_ot,
            gsub_digests, gsub_sig, gsub_lig_luts: OnceCell::new(),
            gpos_digests, gpos_sig, gpos_pair_luts: OnceCell::new(), pair_lut_seen: Cell::new(0),
            gsub_lookups, gpos_lookups, global_features, ranged,
            #[cfg(feature = "aat")]
            aat,
            kern_enabled, use_legacy_kern,
        })
    }

    /// True when `script`, `direction`, and compiled global `features` match this plan (matching
    /// the guard in [`crate::Shaper::try_shape`]).
    #[doc(hidden)]
    #[inline]
    pub fn matches_single_glyph_plan(
        &self,
        script: Tag,
        direction: Direction,
        features: &[Feature],
    ) -> bool {
        self.script == script && self.direction == direction && self.matches_features(features)
    }

    /// True when this plan detected an active `rphf` lookup.
    #[doc(hidden)]
    #[inline]
    pub const fn has_rphf(&self) -> bool {
        self.has_rphf
    }

    /// Resolved `GSUB` lookup schedule `(index, value, mask, feat_mask, flags)` in execution order,
    /// after `LangSys`, `required_feature_index`, and user feature override resolution. `flags`
    /// packs `only_rtlm` in bit 0 and `stage` in bits 1..=8.
    #[doc(hidden)]
    #[inline]
    pub fn gsub_plan_entries(&self) -> impl Iterator<Item = (u16, u32, u32, u64, u16)> + '_ {
        self.gsub_lookups.iter().map(|e| {
            (e.index, e.value, e.mask, e.feat_mask, u16::from(e.only_rtlm) | (u16::from(e.stage) << 1))
        })
    }

    /// Resolved `GPOS` lookup schedule `(index, value, mask, feat_mask, flags)` in execution order.
    #[doc(hidden)]
    #[inline]
    pub fn gpos_plan_entries(&self) -> impl Iterator<Item = (u16, u32, u32, u64, u16)> + '_ {
        self.gpos_lookups.iter().map(|e| {
            (e.index, e.value, e.mask, e.feat_mask, u16::from(e.only_rtlm) | (u16::from(e.stage) << 1))
        })
    }

    #[inline]
    pub(crate) fn matches_features(&self, features: &[Feature]) -> bool {
        self.ranged.covers_ranged(features) && globals_match(&self.global_features, features)
    }

    /// Returns `true` when this plan executes an AAT `morx` table (always `false` without `aat`).
    #[inline]
    pub const fn has_morx(&self) -> bool {
        #[cfg(feature = "aat")] { self.aat.use_morx }
        #[cfg(not(feature = "aat"))] { false }
    }

    /// Returns `true` when this plan executes an AAT `kerx` table (always `false` without `aat`).
    #[inline]
    pub const fn has_kerx(&self) -> bool {
        #[cfg(feature = "aat")] { self.aat.use_kerx }
        #[cfg(not(feature = "aat"))] { false }
    }

    /// Returns `true` when this plan has an enabled AAT `trak` table (always `false` without `aat`).
    #[inline]
    pub const fn has_trak(&self) -> bool {
        #[cfg(feature = "aat")] { self.aat.use_trak }
        #[cfg(not(feature = "aat"))] { false }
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
        populate_glyphs(
            text.char_indices().map(|(i, c)| (i as u32, c)), &cmap, None, self.direction.is_rtl(),
            &mut buf.glyphs,
        )?;
        self.shape_slots(
            TableView::new(font, None), &cmap, coords, BufferClusterLevel::MonotoneCharacters,
            OuterContext::EMPTY, &[], None, buf,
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

    pub(crate) fn shape_unicode_into(
        &self,
        font: &FontRef<'_>,
        tables: Option<&ShaperData>,
        coords: &[F2Dot14],
        chars: &[(char, u32)],
        cluster_level: BufferClusterLevel,
        pre_context: &[u32],
        post_context: &[u32],
        features: &[Feature],
        point_size: Option<f32>,
        buf: &mut ShapeBuffer,
    ) -> Result<(), FontError> {
        buf.clear();
        let tv = TableView::new(font, tables);
        let cmap = tv.cmap()?;
        let ascii_cmap = tv.ascii_cmap_lut();
        populate_glyphs(
            chars.iter().map(|&(c, cl)| (cl, c)), &cmap, ascii_cmap, self.direction.is_rtl(),
            &mut buf.glyphs,
        )?;
        let decoded_ctx;
        let outer = if pre_context.is_empty() && post_context.is_empty() {
            OuterContext::EMPTY
        } else {
            decoded_ctx = LazyContext::new(pre_context, post_context, &cmap, self.direction.is_rtl())
                .with_ascii_cmap(ascii_cmap);
            OuterContext::new(&decoded_ctx)
        };
        self.shape_slots(tv, &cmap, coords, cluster_level, outer, features, point_size, buf)
    }

    fn shape_slots(
        &self,
        tv: TableView<'_>,
        cmap: &Cmap<'_>,
        coords: &[F2Dot14],
        cluster_level: BufferClusterLevel,
        outer: OuterContext<'_>,
        features: &[Feature],
        point_size: Option<f32>,
        buf: &mut ShapeBuffer,
    ) -> Result<(), FontError> {
        let target_rtl = self.direction.is_rtl();
        let hmtx = tv.hmtx()?;
        let gdef = tv.gdef()?;
        let varied = has_non_zero_coords(coords);
        let hvar = if varied { tv.hvar()? } else { None };
        let ivs = varied.then(|| gdef.as_ref().and_then(Gdef::item_var_store)).flatten();
        if cluster_level == BufferClusterLevel::MonotoneGraphemes {
            merge_grapheme_clusters(&mut buf.glyphs, &mut buf.attach_stack)?;
        }
        let flipped =
            flip_rtl_to_native_ltr(self.script, target_rtl, cluster_level, &mut buf.glyphs);
        let is_rtl = target_rtl && !flipped;
        let shaping_dir = if is_rtl { Direction::Rtl } else { Direction::Ltr };
        let input_monotone =
            !flipped && cluster_level.is_monotone() && is_non_decreasing_clusters(&buf.glyphs);
        normalize_missing_glyphs(
            cmap, self.complex, self.has_morx(), cluster_level, &mut buf.glyphs,
            &mut buf.complex_scratch,
        )?;
        let has_fraction = self.ranged.apply_masks(&mut buf.glyphs, features, target_rtl, is_rtl);

        let input_len = buf.glyphs.len();
        let max_len = input_len
            .saturating_mul(MAX_GSUB_EXPANSION_FACTOR)
            .saturating_add(MAX_GSUB_EXPANSION_BASE);
        let mut budget = input_len
            .saturating_mul(1024)
            .saturating_add(MAX_LOOKUP_OPS);

        #[cfg(feature = "aat")]
        self.aat.apply_morx(tv, is_rtl, features, input_len, max_len, &mut buf.glyphs)?;
        let ascii_luts = tv.ascii_luts();
        let cached_gdef = if !self.has_morx() {
            complex::preprocess(
                self.complex, self.script, cmap, outer, &mut buf.glyphs,
                &mut buf.complex_scratch, self.has_thai_ot, max_len,
            )?;
            let gsub = if self.gsub_lookups.is_empty() { None } else { tv.gsub()? };
            let lig_luts = lazy_lut(&self.gsub_lig_luts, buf.glyphs.len() >= 2 && gsub.is_some(), tv.data.and_then(|d| d.gsub_sig), self.gsub_sig, |s| super::gsub_lig::GsubLigLuts::build(gsub, tv, Some(s), &self.gsub_lookups))?.and_then(|l| l.for_view(tv));
            complex::run_gsub(
                self.complex, self.script, cmap, gsub, &self.gsub_lookups,
                self.gsub_digests.for_view(tv), lig_luts, gdef.as_ref(),
                ascii_luts, outer, has_fraction, &mut buf.glyphs, &mut buf.complex_scratch,
                &mut buf.next_lig_id, &mut buf.gsub_edits, self.has_rphf, max_len, &mut budget,
            )?
        } else {
            None
        };

        let has_hidden_ignorables = mark_hidden_default_ignorables(cmap, &mut buf.glyphs);
        if input_monotone {
            enforce_monotone_clusters(&mut buf.glyphs);
        }

        for g in &mut buf.glyphs {
            let base = hmtx.advance(g.gid).unwrap_or(0) as i32;
            let delta = hvar.map_or(0, |h| round_f32_to_i32(h.advance_delta(g.gid, coords)));
            g.x_advance = base.saturating_add(delta) as f32;
        }
        if varied && hvar.is_none() && tv.has_gvar_outlines() {
            apply_gvar_glyph_advances(&tv.font, &mut buf.glyphs, coords, &mut buf.glyf_scratch)?;
        }

        let has_gpos_table = tv.has_gpos();
        // Match HarfBuzz `ZeroWidthMarks::ByGdefEarly` for USE (`use_.rs`, `shape.rs`).
        if !self.has_morx() && !self.has_kerx() && self.complex == ComplexShaper::Use
            && let Some(gd) = gdef.as_ref()
        {
            let adjust_offsets = !has_gpos_table && !is_rtl;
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
        if !self.gpos_lookups.is_empty() && let Some(gpos) = tv.gpos()? {
            let tv_sig = tv.data.and_then(|d| d.gpos_sig);
            let pair_on = buf.glyphs.len() >= 2 && !self.has_kerx() && (self.gpos_pair_luts.get().is_some()
                || (tv_sig.is_some() && tv_sig == self.gpos_sig && super::gpos_pair::record_pair_lut_warmup(&self.pair_lut_seen, buf.glyphs.len())));
            let pair_luts = lazy_lut(&self.gpos_pair_luts, pair_on, tv_sig, self.gpos_sig, |s| super::gpos_pair::GposPairLuts::build(Some(gpos), tv, Some(s), &self.gpos_lookups))?.and_then(|l| l.for_view(tv));
            gpos.run_lookups(
                &self.gpos_lookups, self.gpos_digests.for_view_gpos(tv),
                pair_luts, shaping_dir, gdef.as_ref(), ascii_luts,
                cached_gdef, outer, ivs, coords, &mut buf.prev_non_mark, &mut buf.glyphs,
                &mut buf.attach_stack, &mut gpos_budget,
            )?;
        }
        #[cfg(feature = "aat")]
        if self.gpos_lookups.is_empty() {
            self.aat.apply_kerx(
                tv, coords, is_rtl, self.kern_enabled, features, &mut buf.glyphs,
                &mut buf.glyf_scratch,
            );
        }

        if self.use_legacy_kern
            && buf.glyphs.len() >= 2
            && let Some(kern) = tv.kern()?
        {
            let mut prev: Option<usize> = None;
            for i in 0..buf.glyphs.len() {
                if buf.glyphs[i].hidden_ignorable {
                    continue;
                }
                if let Some(p) = prev
                    && is_kern_enabled_at(
                        self.kern_enabled,
                        features,
                        buf.glyphs[p].cluster as usize,
                    )
                    && is_kern_enabled_at(
                        self.kern_enabled,
                        features,
                        buf.glyphs[i].cluster as usize,
                    )
                {
                    buf.glyphs[p].x_advance +=
                        kern.pair_value(buf.glyphs[p].gid, buf.glyphs[i].gid) as f32;
                }
                prev = Some(i);
            }
        }

        if gdef.is_none() && !has_gpos_table {
            position_marks_fallback(
                &tv.font, coords, is_rtl, &mut buf.glyphs, &mut buf.glyf_scratch,
            );
        }

        #[cfg(feature = "aat")]
        self.aat.apply_trak(tv, point_size, features, &mut buf.glyphs);
        #[cfg(not(feature = "aat"))]
        let _ = point_size;

        if has_hidden_ignorables {
            zero_width_default_ignorables(&mut buf.glyphs);
        }

        if is_rtl {
            buf.glyphs.reverse();
            for g in &mut buf.glyphs {
                g.attach_chain = -g.attach_chain;
            }
        }

        resolve_attachments(&mut buf.glyphs, is_rtl, &mut buf.adv_prefix, &mut buf.attach_stack)?;
        if has_hidden_ignorables {
            hide_default_ignorables(cmap, &mut buf.glyphs);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn force_gsub_lig_luts(
        &self,
        font: &FontRef<'_>,
        data: &ShaperData,
    ) -> &super::gsub_lig::GsubLigLuts {
        let tv = TableView::new(font, Some(data));
        let gsub = if self.has_morx() { None } else { tv.gsub().unwrap() };
        self.gsub_lig_luts.get_or_init(|| {
            super::gsub_lig::GsubLigLuts::build(gsub, tv, data.gsub_sig, &self.gsub_lookups)
                .unwrap()
        })
    }

    #[cfg(test)]
    pub(super) fn force_gpos_pair_luts(
        &self,
        font: &FontRef<'_>,
        data: &ShaperData,
    ) -> &super::gpos_pair::GposPairLuts {
        let tv = TableView::new(font, Some(data));
        let gpos = if self.has_kerx() { None } else { tv.gpos().unwrap() };
        self.gpos_pair_luts.get_or_init(|| {
            super::gpos_pair::GposPairLuts::build(gpos, tv, data.gpos_sig, &self.gpos_lookups)
                .unwrap()
        })
    }

    #[cfg(test)]
    pub(crate) fn shape_with_context(
        &self,
        font: &FontRef<'_>,
        chars: &[(char, u32)],
        ctx: &LazyContext<'_>,
        buf: &mut ShapeBuffer,
    ) -> Result<(), FontError> {
        buf.clear();
        let tv = TableView::new(font, None);
        let cmap = tv.cmap()?;
        populate_glyphs(
            chars.iter().map(|&(c, cl)| (cl, c)),
            &cmap,
            None,
            self.direction.is_rtl(),
            &mut buf.glyphs,
        )?;
        let outer = if ctx.is_empty() {
            OuterContext::EMPTY
        } else {
            OuterContext::new(ctx)
        };
        self.shape_slots(
            tv,
            &cmap,
            &[],
            BufferClusterLevel::MonotoneCharacters,
            outer,
            &[],
            None,
            buf,
        )
    }
}

#[inline]
fn lazy_lut<'a, T>(cell: &'a OnceCell<T>, on: bool, tv: Option<super::digest::TableSig>, plan: Option<super::digest::TableSig>, build: impl FnOnce(super::digest::TableSig) -> Result<T, FontError>) -> Result<Option<&'a T>, FontError> {
    if !on { return Ok(None); }
    if let Some(v) = cell.get() { return Ok(Some(v)); }
    let Some(s) = tv.filter(|&s| plan == Some(s)) else { return Ok(None); };
    let v = build(s)?;
    Ok(Some(cell.get_or_init(|| v)))
}
