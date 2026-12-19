//! Apple Advanced Typography (AAT) layout tables: `morx` (with `feat`), `kerx` (with `ankr`),
//! and `trak`.

pub mod feat;
pub mod kerx;
pub mod morx;
pub(crate) mod state;
pub mod trak;

use alloc::vec::Vec;

use crate::be::{F2Dot14, Tag, try_reserve};
use crate::error::FontError;
use crate::glyf::GlyphScratch;
use crate::ot::features::{Feature, RangedPlan, is_kern_enabled_at, is_trak_enabled_at};
use crate::ot::layout::GlyphInfo;
use crate::ot::shape::FeatureSetting;
use crate::ot::shaper::TableView;

pub use feat::{Feat, FeatureSelector, collect_aat_selectors};
pub use kerx::{Ankr, Kerx};
pub use morx::Morx;
pub use trak::Trak;

/// AAT extended glyph metamorphosis table tag (`morx`).
pub const TAG_MORX: Tag = Tag::new(*b"morx");
/// AAT extended kerning table tag (`kerx`).
pub const TAG_KERX: Tag = Tag::new(*b"kerx");
/// AAT anchor point table tag (`ankr`).
pub const TAG_ANKR: Tag = Tag::new(*b"ankr");
/// AAT tracking table tag (`trak`).
pub const TAG_TRAK: Tag = Tag::new(*b"trak");
/// AAT feature name table tag (`feat`).
pub const TAG_FEAT: Tag = Tag::new(*b"feat");

/// Sentinel glyph ID marking a glyph deleted by an AAT `morx` subtable.
pub const DELETED_GLYPH: u16 = 0xFFFF;
/// Maximum number of `morx` chains visited per shaping call.
pub const MAX_AAT_CHAINS: usize = 64;
/// Maximum number of subtables visited per `morx` chain or `kerx` table.
pub const MAX_AAT_SUBTABLES: usize = 256;
/// Maximum number of entries pushed onto the `morx` Type 2 ligature component stack.
pub const MAX_AAT_LIG_STACK: usize = 16;
/// Maximum number of ligature actions executed in a single `morx` Type 2 transition.
pub const MAX_AAT_LIG_ACTIONS: usize = 64;
/// Base state-machine transition budget added to `len * MAX_AAT_STEPS_FACTOR`.
pub const MAX_AAT_STEPS_BASE: usize = 4096;
/// Per-glyph state-machine transition budget multiplier.
pub const MAX_AAT_STEPS_FACTOR: usize = 64;

/// Computes the step budget for an AAT state-machine pass over `len` glyphs.
#[inline]
pub(crate) const fn step_budget(len: usize) -> usize {
    len.saturating_mul(MAX_AAT_STEPS_FACTOR)
        .saturating_add(MAX_AAT_STEPS_BASE)
}

/// Selects horizontal AAT `morx` / `kerx` versus OpenType `GSUB` / `GPOS`, matching HarfBuzz:
/// `morx` beats `GSUB`, and `kerx` beats `GPOS` unless OpenType substitution (`!use_morx && has_gsub`)
/// is active (HarfBuzz #3008).
#[inline]
pub(crate) const fn select_aat_tables(
    has_morx: bool,
    has_kerx: bool,
    has_gsub: bool,
    has_gpos: bool,
) -> (bool, bool) {
    let use_morx = has_morx;
    let use_kerx = has_kerx && (use_morx || !has_gpos || !has_gsub);
    (use_morx, use_kerx)
}

/// Pre-compiled AAT `morx` / `kerx` / `trak` plan embedded in [`crate::ShapePlan`].
#[derive(Clone, Debug)]
pub(crate) struct AatPlan {
    selectors: Vec<FeatureSelector>,
    pub(crate) use_morx: bool,
    pub(crate) use_kerx: bool,
    pub(crate) use_trak: bool,
    trak_default: bool,
}

impl AatPlan {
    pub(crate) fn compile(
        tv: TableView<'_>,
        has_gsub: bool,
        globals: &[FeatureSetting],
        raw_features: &[Feature],
        ranged: &RangedPlan,
    ) -> Result<Self, FontError> {
        let (use_morx, use_kerx) =
            select_aat_tables(tv.morx().is_some(), tv.kerx().is_some(), has_gsub, tv.has_gpos());
        let trak_default = globals
            .iter()
            .rev()
            .find(|s| s.tag == TAG_TRAK)
            .is_none_or(|s| s.value != 0);
        let use_trak = tv.has_trak() && (trak_default || ranged.is_ranged_tag(TAG_TRAK));
        let mut selectors = Vec::new();
        if use_morx {
            let feat = tv.feat();
            if !raw_features.is_empty() {
                collect_aat_selectors(raw_features, feat.as_ref(), &mut selectors)?;
            } else if !globals.is_empty() {
                let mut conv = Vec::new();
                try_reserve(&mut conv, globals.len())?;
                for &g in globals {
                    conv.push(Feature::from(g));
                }
                collect_aat_selectors(&conv, feat.as_ref(), &mut selectors)?;
            }
        }
        Ok(Self { selectors, use_morx, use_kerx, use_trak, trak_default })
    }

    pub(crate) fn apply_morx(
        &self,
        tv: TableView<'_>,
        is_rtl: bool,
        features: &[Feature],
        input_len: usize,
        max_len: usize,
        glyphs: &mut Vec<GlyphInfo>,
    ) -> Result<(), FontError> {
        if self.use_morx
            && let Some(morx) = tv.morx()
        {
            let feat = feat::has_ranged_aat_feature(features).then(|| tv.feat()).flatten();
            let mut budget = step_budget(input_len);
            morx.apply(is_rtl, &self.selectors, features, feat.as_ref(), glyphs, max_len, &mut budget)?;
        }
        Ok(())
    }

    pub(crate) fn apply_kerx(
        &self,
        tv: TableView<'_>,
        coords: &[F2Dot14],
        is_rtl: bool,
        kern_enabled: bool,
        features: &[Feature],
        glyphs: &mut [GlyphInfo],
        scratch: &mut GlyphScratch,
    ) {
        if self.use_kerx
            && glyphs.len() >= 2
            && let Some(kerx) = tv.kerx()
        {
            let ankr = tv.ankr();
            let mut budget = step_budget(glyphs.len());
            kerx.apply(
                &tv.font,
                ankr.as_ref(),
                coords,
                is_rtl,
                |cl| is_kern_enabled_at(kern_enabled, features, cl as usize),
                glyphs,
                scratch,
                &mut budget,
            );
        }
    }

    pub(crate) fn apply_trak(
        &self,
        tv: TableView<'_>,
        point_size: Option<f32>,
        features: &[Feature],
        glyphs: &mut [GlyphInfo],
    ) {
        if let Some(pt) = point_size
            && self.use_trak
            && let Some(trak) = tv.trak()
        {
            trak.apply_horizontal(pt, |cl| is_trak_enabled_at(self.trak_default, features, cl), glyphs);
        }
    }
}
