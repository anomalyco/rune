//! Cache-friendly [`ShaperData`], [`ShaperInstance`], [`ShapeOptions`], and [`Shaper`] entrypoints
//! wrapping [`ShapePlan`] and [`UnicodeBuffer`] / [`GlyphBuffer`].

use alloc::vec::Vec;

use crate::be::{F2Dot14, GlyphId, Tag, round_f32_to_i32, slice_at, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::hvar::Hvar;
use crate::kern::Kern;
use crate::metrics::Hmtx;
#[cfg(feature = "aat")]
use crate::ot::aat::{
    Ankr, Feat, Kerx, Morx, TAG_ANKR, TAG_FEAT, TAG_KERX, TAG_MORX, TAG_TRAK, Trak,
};
use crate::ot::buffer::{GlyphBuffer, GlyphInfo, GlyphPosition, UnicodeBuffer, Variation};
use crate::ot::digest::{TableSig, hash_table};
use crate::ot::features::Feature;
use crate::ot::gdef::Gdef;
use crate::ot::gpos::Gpos;
use crate::ot::gsub::Gsub;
use crate::ot::normalize::guess_script_direction;
use crate::ot::shape::ShapePlan;
use crate::sfnt::FontRef;

/// Owned, pre-validated SFNT table byte ranges cached across shaping calls for a single face.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaperData {
    pub(crate) cmap: Option<(u32, u32)>,
    pub(crate) hmtx: Option<(u32, u32)>,
    pub(crate) gdef: Option<(u32, u32)>,
    pub(crate) gsub: Option<(u32, u32)>,
    pub(crate) gsub_sig: Option<TableSig>,
    pub(crate) gpos: Option<(u32, u32)>,
    pub(crate) gpos_sig: Option<TableSig>,
    pub(crate) hvar: Option<(u32, u32)>,
    pub(crate) kern: Option<(u32, u32)>,
    #[cfg(feature = "aat")]
    pub(crate) morx: Option<(u32, u32)>,
    #[cfg(feature = "aat")]
    pub(crate) feat: Option<(u32, u32)>,
    #[cfg(feature = "aat")]
    pub(crate) kerx: Option<(u32, u32)>,
    #[cfg(feature = "aat")]
    pub(crate) ankr: Option<(u32, u32)>,
    #[cfg(feature = "aat")]
    pub(crate) trak: Option<(u32, u32)>,
    pub(crate) ascii_cmap: [u16; 128],
    pub(crate) ascii_gdef: [u8; 128],
    pub(crate) num_h_metrics: u16,
    pub(crate) num_glyphs: u16,
    pub(crate) units_per_em: u16,
    pub(crate) has_gvar_outlines: bool,
    pub(crate) has_stat: bool,
}

impl Default for ShaperData {
    fn default() -> Self {
        Self {
            cmap: None,
            hmtx: None,
            gdef: None,
            gsub: None,
            gsub_sig: None,
            gpos: None,
            gpos_sig: None,
            hvar: None,
            kern: None,
            #[cfg(feature = "aat")]
            morx: None,
            #[cfg(feature = "aat")]
            feat: None,
            #[cfg(feature = "aat")]
            kerx: None,
            #[cfg(feature = "aat")]
            ankr: None,
            #[cfg(feature = "aat")]
            trak: None,
            ascii_cmap: [0; 128],
            ascii_gdef: [0; 128],
            num_h_metrics: 0,
            num_glyphs: 0,
            units_per_em: 0,
            has_gvar_outlines: false,
            has_stat: false,
        }
    }
}

impl ShaperData {
    /// Scans `font`'s directory and pre-validates shaping table offsets and headers once.
    pub fn new(font: &FontRef<'_>) -> Self {
        let range_of = |tag: Tag| -> Option<(u32, u32)> {
            let rec = font.table_record(tag)?;
            slice_at(font.data(), rec.offset as usize, rec.length as usize)?;
            Some((rec.offset, rec.length))
        };
        let valid = |tag: Tag, ok: bool| if ok { range_of(tag) } else { None };
        let parsed_cmap = font.cmap().ok();
        let cmap = valid(tags::CMAP, parsed_cmap.is_some());
        let parsed_gdef = font.gdef().ok().flatten();
        let gdef = valid(tags::GDEF, parsed_gdef.is_some());
        let gsub = valid(tags::GSUB, font.gsub().is_ok_and(|t| t.is_some()));
        let gsub_sig = gsub
            .and_then(|(off, len)| slice_at(font.data(), off as usize, len as usize))
            .and_then(hash_table);
        let gpos = valid(tags::GPOS, font.gpos().is_ok_and(|t| t.is_some()));
        let gpos_sig = gpos
            .and_then(|(off, len)| slice_at(font.data(), off as usize, len as usize))
            .and_then(hash_table);
        let mut ascii_cmap = [0u16; 128];
        let mut ascii_gdef = [0u8; 128];
        if cmap.is_some()
            && let Some(cm) = parsed_cmap.as_ref()
        {
            for (cp, slot) in ascii_cmap.iter_mut().enumerate() {
                *slot = cm.map_codepoint(cp as u32).unwrap_or(GlyphId::NOTDEF).0;
            }
            if gdef.is_some()
                && let Some(gd) = parsed_gdef.as_ref()
            {
                for (cp, slot) in ascii_gdef.iter_mut().enumerate() {
                    *slot = gd.glyph_class(GlyphId(ascii_cmap[cp])) as u8;
                }
            }
        }
        let hvar = valid(tags::HVAR, font.hvar().is_ok_and(|t| t.is_some()));
        let kern = valid(tags::KERN, font.kern().is_ok_and(|t| t.is_some()));
        #[cfg(feature = "aat")]
        let morx = valid(
            TAG_MORX,
            font.table_data(TAG_MORX)
                .is_some_and(|d| Morx::parse(d).is_ok()),
        );
        #[cfg(feature = "aat")]
        let feat = valid(
            TAG_FEAT,
            font.table_data(TAG_FEAT)
                .is_some_and(|d| Feat::parse(d).is_ok()),
        );
        #[cfg(feature = "aat")]
        let kerx = valid(
            TAG_KERX,
            font.table_data(TAG_KERX)
                .is_some_and(|d| Kerx::parse(d).is_ok()),
        );
        #[cfg(feature = "aat")]
        let ankr = valid(
            TAG_ANKR,
            font.table_data(TAG_ANKR)
                .is_some_and(|d| Ankr::parse(d).is_ok()),
        );
        #[cfg(feature = "aat")]
        let trak = valid(
            TAG_TRAK,
            font.table_data(TAG_TRAK)
                .is_some_and(|d| Trak::parse(d).is_ok()),
        );
        let num_h_metrics = font.hhea().map_or(0, |h| h.number_of_h_metrics);
        let num_glyphs = font.maxp().map_or(0, |m| m.num_glyphs);
        let units_per_em = font.head().map_or(0, |h| h.units_per_em);
        let hmtx = valid(
            tags::HMTX,
            font.table_data(tags::HMTX)
                .is_some_and(|d| Hmtx::parse(d, num_h_metrics, num_glyphs).is_ok()),
        );
        let has_gvar_outlines = range_of(tags::GVAR).is_some()
            && range_of(tags::GLYF).is_some()
            && range_of(tags::LOCA).is_some();
        let has_stat = range_of(tags::STAT).is_some();
        Self {
            cmap,
            hmtx,
            gdef,
            gsub,
            gsub_sig,
            gpos,
            gpos_sig,
            hvar,
            kern,
            #[cfg(feature = "aat")]
            morx,
            #[cfg(feature = "aat")]
            feat,
            #[cfg(feature = "aat")]
            kerx,
            #[cfg(feature = "aat")]
            ankr,
            #[cfg(feature = "aat")]
            trak,
            ascii_cmap,
            ascii_gdef,
            num_h_metrics,
            num_glyphs,
            units_per_em,
            has_gvar_outlines,
            has_stat,
        }
    }

    /// Starts building a borrowed [`Shaper`] bound to `self` and `font`.
    #[inline]
    pub const fn shaper<'a>(&'a self, font: &FontRef<'a>) -> ShaperBuilder<'a> {
        ShaperBuilder {
            data: self,
            font: *font,
            instance: None,
        }
    }

    /// Returns `units_per_em` read from `head` (`0` if `head` was missing or invalid).
    #[inline]
    pub const fn units_per_em(&self) -> u16 {
        self.units_per_em
    }

    /// Returns `true` when a valid `morx` table was found (always `false` without `aat`).
    #[inline]
    pub const fn has_morx(&self) -> bool {
        #[cfg(feature = "aat")]
        {
            self.morx.is_some()
        }
        #[cfg(not(feature = "aat"))]
        {
            false
        }
    }

    /// Returns `true` when a valid `kerx` table was found (always `false` without `aat`).
    #[inline]
    pub const fn has_kerx(&self) -> bool {
        #[cfg(feature = "aat")]
        {
            self.kerx.is_some()
        }
        #[cfg(not(feature = "aat"))]
        {
            false
        }
    }

    /// Returns `true` when a valid `trak` table was found (always `false` without `aat`).
    #[inline]
    pub const fn has_trak(&self) -> bool {
        #[cfg(feature = "aat")]
        {
            self.trak.is_some()
        }
        #[cfg(not(feature = "aat"))]
        {
            false
        }
    }

    /// Returns `true` when a valid `GSUB` table was found.
    #[inline]
    pub const fn has_gsub(&self) -> bool {
        self.gsub.is_some()
    }

    /// Returns `true` when a valid `GPOS` table was found.
    #[inline]
    pub const fn has_gpos(&self) -> bool {
        self.gpos.is_some()
    }

    #[inline]
    pub(crate) fn slice<'a>(
        &self,
        font: &FontRef<'a>,
        range: Option<(u32, u32)>,
    ) -> Option<&'a [u8]> {
        let (off, len) = range?;
        slice_at(font.data(), off as usize, len as usize)
    }

    #[inline]
    pub(crate) fn cmap<'a>(&self, font: &FontRef<'a>) -> Result<Cmap<'a>, FontError> {
        match self.slice(font, self.cmap) {
            Some(d) => Cmap::parse(d),
            None => font.cmap(),
        }
    }

    #[inline]
    pub(crate) fn hmtx<'a>(&self, font: &FontRef<'a>) -> Result<Hmtx<'a>, FontError> {
        match self.slice(font, self.hmtx) {
            Some(d) => Hmtx::parse(d, self.num_h_metrics, self.num_glyphs),
            None => font.hmtx(),
        }
    }

    #[inline]
    pub(crate) fn gdef<'a>(&self, font: &FontRef<'a>) -> Option<Gdef<'a>> {
        self.slice(font, self.gdef)
            .and_then(|d| Gdef::parse(d).ok())
    }

    #[inline]
    pub(crate) fn gsub<'a>(&self, font: &FontRef<'a>) -> Option<Gsub<'a>> {
        self.slice(font, self.gsub)
            .and_then(|d| Gsub::parse(d).ok())
    }

    #[inline]
    pub(crate) fn gpos<'a>(&self, font: &FontRef<'a>) -> Option<Gpos<'a>> {
        self.slice(font, self.gpos)
            .and_then(|d| Gpos::parse(d).ok())
    }

    #[inline]
    pub(crate) fn hvar<'a>(&self, font: &FontRef<'a>) -> Option<Hvar<'a>> {
        self.slice(font, self.hvar)
            .and_then(|d| Hvar::parse(d).ok())
    }

    #[inline]
    pub(crate) fn kern<'a>(&self, font: &FontRef<'a>) -> Option<Kern<'a>> {
        self.slice(font, self.kern)
            .and_then(|d| Kern::parse(d).ok())
    }

    #[cfg(feature = "aat")]
    #[inline]
    pub(crate) fn morx<'a>(&self, font: &FontRef<'a>) -> Option<Morx<'a>> {
        self.slice(font, self.morx)
            .and_then(|d| Morx::parse(d).ok())
    }

    #[cfg(feature = "aat")]
    #[inline]
    pub(crate) fn feat<'a>(&self, font: &FontRef<'a>) -> Option<Feat<'a>> {
        self.slice(font, self.feat)
            .and_then(|d| Feat::parse(d).ok())
    }

    #[cfg(feature = "aat")]
    #[inline]
    pub(crate) fn kerx<'a>(&self, font: &FontRef<'a>) -> Option<Kerx<'a>> {
        self.slice(font, self.kerx)
            .and_then(|d| Kerx::parse(d).ok())
    }

    #[cfg(feature = "aat")]
    #[inline]
    pub(crate) fn ankr<'a>(&self, font: &FontRef<'a>) -> Option<Ankr<'a>> {
        self.slice(font, self.ankr)
            .and_then(|d| Ankr::parse(d).ok())
    }

    #[cfg(feature = "aat")]
    #[inline]
    pub(crate) fn trak<'a>(&self, font: &FontRef<'a>) -> Option<Trak<'a>> {
        self.slice(font, self.trak)
            .and_then(|d| Trak::parse(d).ok())
    }
}

/// Normalized variation coordinates paired with pre-resolved `GSUB`/`GPOS` `FeatureVariations`
/// record indices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShaperInstance {
    coords: Vec<F2Dot14>,
    gsub_variation_index: Option<u32>,
    gpos_variation_index: Option<u32>,
}

impl ShaperInstance {
    /// Normalizes user-space `variations` against `font`'s `fvar`/`avar` tables and resolves
    /// matching `FeatureVariations` indices for `GSUB` and `GPOS`.
    pub fn from_variations<I>(font: &FontRef<'_>, variations: I) -> Self
    where
        I: IntoIterator<Item = Variation>,
    {
        let mut settings: Vec<(Tag, f32)> = Vec::new();
        for v in variations {
            settings.push((v.tag, v.value));
        }
        let mut coords = Vec::new();
        if !settings.is_empty() && font.normalize_coords(&settings, &mut coords).is_err() {
            coords.clear();
        }
        Self::from_coords(font, &coords)
    }

    /// Constructs an instance from already-normalized `F2Dot14` coordinates and resolves matching
    /// `FeatureVariations` indices for `GSUB` and `GPOS`.
    pub fn from_coords(font: &FontRef<'_>, coords: &[F2Dot14]) -> Self {
        let gsub_variation_index = font
            .gsub()
            .ok()
            .flatten()
            .and_then(|t| t.layout.matching_feature_variations_index(coords));
        let gpos_variation_index = font
            .gpos()
            .ok()
            .flatten()
            .and_then(|t| t.layout.matching_feature_variations_index(coords));
        Self {
            coords: coords.to_vec(),
            gsub_variation_index,
            gpos_variation_index,
        }
    }

    /// Returns the normalized `F2Dot14` axis coordinates.
    #[inline]
    pub fn coords(&self) -> &[F2Dot14] {
        &self.coords
    }

    /// Returns the matching `GSUB` `FeatureVariations` record index, if any.
    #[inline]
    pub const fn gsub_feature_variations_index(&self) -> Option<u32> {
        self.gsub_variation_index
    }

    /// Returns the matching `GPOS` `FeatureVariations` record index, if any.
    #[inline]
    pub const fn gpos_feature_variations_index(&self) -> Option<u32> {
        self.gpos_variation_index
    }
}

/// Per-call shaping options passed to [`Shaper::shape`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ShapeOptions<'a> {
    pub plan: Option<&'a ShapePlan>,
    pub features: &'a [Feature],
    pub point_size: Option<f32>,
}

impl<'a> ShapeOptions<'a> {
    /// Creates default options with no cached plan, no feature overrides, and no point size.
    #[inline]
    pub const fn new() -> Self {
        Self {
            plan: None,
            features: &[],
            point_size: None,
        }
    }

    /// Supplies a pre-compiled [`ShapePlan`] for reuse across runs.
    #[inline]
    pub const fn plan(mut self, plan: Option<&'a ShapePlan>) -> Self {
        self.plan = plan;
        self
    }

    /// Supplies global or ranged [`Feature`] overrides for this shaping call.
    #[inline]
    pub const fn features(mut self, features: &'a [Feature]) -> Self {
        self.features = features;
        self
    }

    /// Sets the optical/tracking point size used by the AAT `trak` table.
    #[inline]
    pub const fn point_size(mut self, point_size: Option<f32>) -> Self {
        self.point_size = point_size;
        self
    }
}

/// Builder returned by [`ShaperData::shaper`].
#[derive(Clone, Copy, Debug)]
pub struct ShaperBuilder<'a> {
    data: &'a ShaperData,
    font: FontRef<'a>,
    instance: Option<&'a ShaperInstance>,
}

impl<'a> ShaperBuilder<'a> {
    /// Attaches an optional normalized [`ShaperInstance`].
    #[inline]
    pub const fn instance(mut self, instance: Option<&'a ShaperInstance>) -> Self {
        self.instance = instance;
        self
    }

    /// Finalizes and returns the [`Shaper`].
    #[inline]
    pub const fn build(self) -> Shaper<'a> {
        Shaper {
            data: self.data,
            font: self.font,
            instance: self.instance,
        }
    }
}

/// Borrowed face shaper executing OpenType and AAT shaping in unscaled `i32` design units.
#[derive(Clone, Copy, Debug)]
pub struct Shaper<'a> {
    data: &'a ShaperData,
    font: FontRef<'a>,
    instance: Option<&'a ShaperInstance>,
}

impl<'a> Shaper<'a> {
    /// Returns the underlying borrowed [`FontRef`].
    #[inline]
    pub const fn font(&self) -> &FontRef<'a> {
        &self.font
    }

    /// Returns the pre-validated [`ShaperData`] handle.
    #[inline]
    pub const fn data(&self) -> &'a ShaperData {
        self.data
    }

    /// Returns the attached [`ShaperInstance`], if any.
    #[inline]
    pub const fn instance(&self) -> Option<&'a ShaperInstance> {
        self.instance
    }

    /// Returns the active normalized `F2Dot14` coordinates (empty for static/default faces).
    #[inline]
    pub fn coords(&self) -> &'a [F2Dot14] {
        self.instance.map_or(&[], ShaperInstance::coords)
    }

    /// Shapes `buffer` in unscaled `i32` design units, returning a [`GlyphBuffer`] that retains
    /// `buffer`'s heap allocations for reuse via [`GlyphBuffer::clear`].
    pub fn shape(&self, buffer: UnicodeBuffer, options: ShapeOptions<'_>) -> GlyphBuffer {
        self.try_shape(buffer, options).unwrap_or_default()
    }

    /// Fallible variant of [`Self::shape`] that propagates [`FontError`] (for example
    /// [`FontError::ExpansionLimitExceeded`] on pathological inputs).
    pub fn try_shape(
        &self,
        mut buffer: UnicodeBuffer,
        options: ShapeOptions<'_>,
    ) -> Result<GlyphBuffer, FontError> {
        buffer.infos.clear();
        buffer.positions.clear();
        buffer.scratch.clear();
        if buffer.chars.is_empty() {
            return Ok(GlyphBuffer { inner: buffer });
        }

        let owned_plan;
        let plan = if let Some(cached) = options.plan
            && cached.matches_features(options.features)
        {
            cached
        } else {
            let script = buffer
                .script
                .unwrap_or_else(|| guess_buffer_script(&buffer));
            owned_plan = ShapePlan::for_shaper(
                self,
                buffer.direction,
                Some(script),
                buffer.language.as_ref(),
                options.features,
            )?;
            &owned_plan
        };

        let pre = &buffer.pre_context[..buffer.pre_len as usize];
        let post = &buffer.post_context[..buffer.post_len as usize];
        plan.shape_unicode_into(
            &self.font,
            Some(self.data),
            self.coords(),
            &buffer.chars,
            buffer.cluster_level,
            pre,
            post,
            options.features,
            options.point_size,
            &mut buffer.scratch,
        )?;

        let slots = buffer.scratch.raw_slots();
        try_reserve(&mut buffer.infos, slots.len())?;
        try_reserve(&mut buffer.positions, slots.len())?;
        for g in slots {
            buffer.infos.push(GlyphInfo {
                glyph_id: g.gid.0 as u32,
                cluster: g.cluster,
            });
            buffer.positions.push(GlyphPosition {
                x_advance: round_f32_to_i32(g.x_advance),
                y_advance: round_f32_to_i32(g.y_advance),
                x_offset: round_f32_to_i32(g.x_offset),
                y_offset: round_f32_to_i32(g.y_offset),
            });
        }
        Ok(GlyphBuffer { inner: buffer })
    }
}

fn guess_buffer_script(buffer: &UnicodeBuffer) -> Tag {
    let mut tmp = [0u8; 4];
    for &(ch, _) in &buffer.chars {
        let sc = rune_unicode::script(ch);
        if !sc.is_neutral() {
            return guess_script_direction(ch.encode_utf8(&mut tmp)).0;
        }
    }
    tags::LATN
}
/// Lightweight optional-`ShaperData` wrapper avoiding repeated table-lookup branches in `shape.rs`.
#[derive(Clone, Copy)]
pub(crate) struct TableView<'a> {
    pub font: FontRef<'a>,
    pub data: Option<&'a ShaperData>,
}

impl<'a> TableView<'a> {
    #[inline]
    pub const fn new(font: &FontRef<'a>, data: Option<&'a ShaperData>) -> Self {
        Self { font: *font, data }
    }
    #[inline]
    pub fn cmap(self) -> Result<Cmap<'a>, FontError> {
        self.data
            .map_or_else(|| self.font.cmap(), |d| d.cmap(&self.font))
    }
    #[inline]
    pub fn ascii_cmap_lut(self) -> Option<&'a [u16; 128]> {
        let data = self.data?;
        data.slice(&self.font, data.cmap).map(|_| &data.ascii_cmap)
    }
    #[inline]
    pub fn ascii_luts(self) -> Option<(&'a [u16; 128], &'a [u8; 128])> {
        let data = self.data?;
        (data.slice(&self.font, data.cmap).is_some()
            && data.slice(&self.font, data.gdef).is_some())
        .then_some((&data.ascii_cmap, &data.ascii_gdef))
    }
    #[inline]
    pub fn hmtx(self) -> Result<Hmtx<'a>, FontError> {
        self.data
            .map_or_else(|| self.font.hmtx(), |d| d.hmtx(&self.font))
    }
    #[inline]
    pub fn gdef(self) -> Result<Option<Gdef<'a>>, FontError> {
        self.data
            .map_or_else(|| self.font.gdef(), |d| Ok(d.gdef(&self.font)))
    }
    #[inline]
    pub fn gsub(self) -> Result<Option<Gsub<'a>>, FontError> {
        self.data
            .map_or_else(|| self.font.gsub(), |d| Ok(d.gsub(&self.font)))
    }
    #[inline]
    pub fn gpos(self) -> Result<Option<Gpos<'a>>, FontError> {
        self.data
            .map_or_else(|| self.font.gpos(), |d| Ok(d.gpos(&self.font)))
    }
    #[inline]
    pub fn hvar(self) -> Result<Option<Hvar<'a>>, FontError> {
        self.data
            .map_or_else(|| self.font.hvar(), |d| Ok(d.hvar(&self.font)))
    }
    #[inline]
    pub fn kern(self) -> Result<Option<Kern<'a>>, FontError> {
        self.data
            .map_or_else(|| self.font.kern(), |d| Ok(d.kern(&self.font)))
    }
    #[cfg(feature = "aat")]
    #[inline]
    pub fn morx(self) -> Option<Morx<'a>> {
        self.data.map_or_else(
            || {
                self.font
                    .table_data(TAG_MORX)
                    .and_then(|d| Morx::parse(d).ok())
            },
            |d| d.morx(&self.font),
        )
    }
    #[cfg(feature = "aat")]
    #[inline]
    pub fn feat(self) -> Option<Feat<'a>> {
        self.data.map_or_else(
            || {
                self.font
                    .table_data(TAG_FEAT)
                    .and_then(|d| Feat::parse(d).ok())
            },
            |d| d.feat(&self.font),
        )
    }
    #[cfg(feature = "aat")]
    #[inline]
    pub fn kerx(self) -> Option<Kerx<'a>> {
        self.data.map_or_else(
            || {
                self.font
                    .table_data(TAG_KERX)
                    .and_then(|d| Kerx::parse(d).ok())
            },
            |d| d.kerx(&self.font),
        )
    }
    #[cfg(feature = "aat")]
    #[inline]
    pub fn ankr(self) -> Option<Ankr<'a>> {
        self.data.map_or_else(
            || {
                self.font
                    .table_data(TAG_ANKR)
                    .and_then(|d| Ankr::parse(d).ok())
            },
            |d| d.ankr(&self.font),
        )
    }
    #[cfg(feature = "aat")]
    #[inline]
    pub fn trak(self) -> Option<Trak<'a>> {
        self.data.map_or_else(
            || {
                self.font
                    .table_data(TAG_TRAK)
                    .and_then(|d| Trak::parse(d).ok())
            },
            |d| d.trak(&self.font),
        )
    }
    #[inline]
    pub fn has_gpos(self) -> bool {
        self.data.map_or_else(
            || self.font.table_record(tags::GPOS).is_some(),
            ShaperData::has_gpos,
        )
    }
    #[cfg(feature = "aat")]
    #[inline]
    pub fn has_trak(self) -> bool {
        self.data.map_or_else(
            || self.font.table_record(TAG_TRAK).is_some(),
            ShaperData::has_trak,
        )
    }
    #[inline]
    pub fn has_kern(self) -> bool {
        self.data.map_or_else(
            || self.font.table_record(tags::KERN).is_some(),
            |d| d.kern.is_some(),
        )
    }
    #[inline]
    pub fn has_gvar_outlines(self) -> bool {
        self.data.map_or_else(
            || {
                self.font.table_record(tags::GVAR).is_some()
                    && self.font.table_record(tags::GLYF).is_some()
                    && self.font.table_record(tags::LOCA).is_some()
            },
            |d| d.has_gvar_outlines,
        )
    }
}
