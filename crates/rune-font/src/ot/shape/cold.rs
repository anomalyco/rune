//! Plan compilation and outlined cold/fallback paths for [`super::ShapePlan`].

use alloc::vec::Vec;
use core::cell::{Cell, OnceCell};

use crate::be::{F2Dot14, Tag, round_f32_to_i32, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::glyf::apply_gvar_glyph_advances;
use crate::hvar::Hvar;
use crate::metrics::Hmtx;
#[cfg(feature = "aat")]
use crate::ot::aat::AatPlan;
use crate::ot::complex::{self, ComplexShaper, collect_staged_lookups, glyph_mask};
use crate::ot::context::OuterContext;
use crate::ot::digest::TableDigests;
use crate::ot::fallback::position_marks_fallback;
use crate::ot::features::{
    Feature, RangedPlan, TAG_DNOM, TAG_FRAC, TAG_NUMR, is_kern_enabled_at,
};
use crate::ot::gdef::Gdef;
use crate::ot::gpos::{
    GPOS_EXTENSION, GPOS_MARK_TO_BASE, GPOS_MARK_TO_LIG, GPOS_MARK_TO_MARK, Gpos,
};
use crate::ot::layout::{GlyphInfo, LayoutTable, LookupEntry, resolve_feature_value};
use crate::ot::normalize::resolve_script_tag;
use crate::ot::shaper::TableView;

use super::{Direction, FeatureSetting, ShapeBuffer, ShapePlan};

pub(super) struct PlanSpec<'a> {
    pub(super) script: Tag,
    pub(super) languages: &'a [Tag],
    pub(super) direction: Direction,
    pub(super) globals: &'a [FeatureSetting],
    pub(super) raw_features: &'a [Feature],
    pub(super) coords: &'a [F2Dot14],
    pub(super) gsub_var: Option<Option<u32>>,
    pub(super) gpos_var: Option<Option<u32>>,
}

pub(super) struct GsubCtx<'a> {
    pub(super) cmap: &'a Cmap<'a>,
    pub(super) ascii_luts: Option<(&'a [u16; 128], &'a [u8; 128])>,
    pub(super) outer: OuterContext<'a>,
    pub(super) has_fraction: bool,
    pub(super) max_len: usize,
}

#[inline(never)]
pub(super) fn compile_plan(tv: TableView<'_>, spec: PlanSpec<'_>) -> Result<ShapePlan, FontError> {
    let is_rtl = spec.direction.is_rtl();
    let gsub = tv.gsub()?;
    let gpos = tv.gpos()?;
    let script = resolve_script_tag(gsub.as_ref(), gpos.as_ref(), spec.script);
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
    let enable_auto_frac = !spec
        .globals
        .iter()
        .any(|f| matches!(f.tag, TAG_FRAC | TAG_NUMR | TAG_DNOM));
    let ranged = RangedPlan::build(spec.raw_features, is_rtl, enable_auto_frac)?;
    #[cfg(feature = "aat")]
    let aat = AatPlan::compile(tv, gsub.is_some(), spec.globals, spec.raw_features, &ranged)?;
    #[cfg(feature = "aat")]
    let (use_morx, use_kerx) = (aat.use_morx, aat.use_kerx);
    #[cfg(not(feature = "aat"))]
    let (use_morx, use_kerx) = (false, false);
    let mut gsub_lookups = Vec::new();
    if !use_morx && let Some(gsub) = gsub {
        collect_table_lookups(&gsub.layout, complex, false, script, &spec, &ranged, &mut gsub_lookups)?;
    }
    let mut gpos_lookups = Vec::new();
    let has_gpos_kern = if !use_kerx && let Some(gpos) = gpos {
        collect_table_lookups(&gpos.layout, complex, true, script, &spec, &ranged, &mut gpos_lookups)?
    } else {
        false
    };
    let has_rphf = matches!(complex, ComplexShaper::Indic { .. } | ComplexShaper::Use)
        && gsub_lookups.iter().any(|e| (e.mask & glyph_mask::RPHF) != 0);
    let has_thai_ot = matches!(complex, ComplexShaper::ThaiLao { is_lao: false })
        && complex::thai_lao::has_ot_shaping(
            gsub.as_ref(), gpos.as_ref(), script, spec.languages.first().copied(),
            spec.globals, spec.coords,
        );
    let kern_enabled = resolve_feature_value(tags::KERN, false, is_rtl, spec.globals) != 0;
    let use_legacy_kern = (kern_enabled || ranged.is_ranged_tag(tags::KERN))
        && !has_gpos_kern && !use_kerx && tv.has_kern();
    let mut global_features = Vec::new();
    try_reserve(&mut global_features, spec.globals.len())?;
    global_features.extend_from_slice(spec.globals);
    let active_gsub = gsub.filter(|_| !use_morx);
    let active_gpos = gpos.filter(|_| !use_kerx);
    let has_mark_pos = active_gpos.is_some_and(|g| has_mark_and_mkmk(&g, &gpos_lookups));
    let gsub_digests = TableDigests::build_gsub(active_gsub, tv, &mut gsub_lookups)?;
    let gpos_digests = TableDigests::build_gpos(active_gpos, tv, &mut gpos_lookups)?;
    let gsub_sig = gsub_digests.sig().or_else(|| active_gsub.and_then(|_| tv.data?.gsub_sig));
    let gpos_sig = gpos_digests.sig().or_else(|| active_gpos.and_then(|_| tv.data?.gpos_sig));
    Ok(ShapePlan {
        script, direction: spec.direction, complex, has_rphf, has_thai_ot, has_mark_pos,
        gsub_digests, gsub_sig, gsub_lig_luts: OnceCell::new(),
        gpos_digests, gpos_sig, gpos_pair_luts: OnceCell::new(), pair_lut_seen: Cell::new(0),
        gsub_lookups, gpos_lookups, global_features, ranged,
        #[cfg(feature = "aat")]
        aat,
        kern_enabled, use_legacy_kern,
    })
}

fn has_mark_and_mkmk(gpos: &Gpos<'_>, lookups: &[LookupEntry]) -> bool {
    let mut has_base = false;
    let mut has_mkmk = false;
    for entry in lookups {
        if entry.feat_mask != 0 {
            continue;
        }
        let Some(header) = gpos.layout.lookup(entry.index) else { continue };
        let Some((kind, _)) = header.subtable(0, GPOS_EXTENSION) else { continue };
        match kind {
            GPOS_MARK_TO_BASE | GPOS_MARK_TO_LIG => has_base = true,
            GPOS_MARK_TO_MARK => has_mkmk = true,
            _ => {}
        }
        if has_base && has_mkmk {
            return true;
        }
    }
    false
}

fn collect_table_lookups(
    layout: &LayoutTable<'_>, complex: ComplexShaper, is_gpos: bool, script: Tag,
    spec: &PlanSpec<'_>, ranged: &RangedPlan, out: &mut Vec<LookupEntry>,
) -> Result<bool, FontError> {
    let is_rtl = spec.direction.is_rtl();
    let var = if is_gpos { spec.gpos_var } else { spec.gsub_var };
    if complex == ComplexShaper::Default {
        layout.collect_lookups(script, spec.languages, is_rtl, spec.globals, ranged, var, spec.coords, out)
    } else {
        collect_staged_lookups(
            layout, complex, is_gpos, script, spec.languages, is_rtl, spec.globals, ranged, var,
            spec.coords, out,
        )
    }
}

#[cold]
#[inline(never)]
pub(super) fn run_complex_gsub(
    plan: &ShapePlan, tv: TableView<'_>, ctx: &GsubCtx<'_>, gdef: Option<&Gdef<'_>>,
    buf: &mut ShapeBuffer, budget: &mut usize,
) -> Result<Option<bool>, FontError> {
    complex::preprocess(
        plan.complex, plan.script, ctx.cmap, ctx.outer, &mut buf.glyphs,
        &mut buf.complex_scratch, plan.has_thai_ot, ctx.max_len,
    )?;
    let gsub = if plan.gsub_lookups.is_empty() { None } else { tv.gsub()? };
    let lig_luts = plan.resolve_lig_luts(tv, gsub, buf.glyphs.len())?;
    complex::run_gsub(
        plan.complex, plan.script, ctx.cmap, gsub, &plan.gsub_lookups,
        plan.gsub_digests.for_view(tv), lig_luts, gdef, ctx.ascii_luts, ctx.outer,
        ctx.has_fraction, &mut buf.glyphs, &mut buf.complex_scratch, &mut buf.next_lig_id,
        &mut buf.gsub_edits, plan.has_rphf, ctx.max_len, budget,
    )
}

#[inline(never)]
pub(super) fn fill_hvar_advances(hmtx: Hmtx<'_>, hvar: Hvar<'_>, coords: &[F2Dot14], glyphs: &mut [GlyphInfo]) {
    for g in glyphs {
        let base = hmtx.advance(g.gid).unwrap_or(0) as i32;
        let delta = round_f32_to_i32(hvar.advance_delta(g.gid, coords));
        g.x_advance = base.saturating_add(delta) as f32;
    }
}

#[cold]
#[inline(never)]
pub(super) fn apply_gvar_advances(tv: TableView<'_>, coords: &[F2Dot14], buf: &mut ShapeBuffer) -> Result<(), FontError> {
    apply_gvar_glyph_advances(&tv.font, &mut buf.glyphs, coords, &mut buf.glyf_scratch)
}

/// Match HarfBuzz `ZeroWidthMarks::ByGdefEarly` for USE (`use_.rs`, `shape.rs`).
#[cold]
#[inline(never)]
pub(super) fn zero_use_marks_early(gdef: &Gdef<'_>, adjust_offsets: bool, glyphs: &mut [GlyphInfo]) {
    for g in glyphs {
        if gdef.is_mark(g.gid) {
            if adjust_offsets {
                g.x_offset -= g.x_advance;
                g.y_offset -= g.y_advance;
            }
            g.x_advance = 0.0;
            g.y_advance = 0.0;
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn apply_legacy_kern(
    tv: TableView<'_>, kern_enabled: bool, features: &[Feature], glyphs: &mut [GlyphInfo],
) -> Result<(), FontError> {
    let Some(kern) = tv.kern()? else { return Ok(()) };
    let mut prev: Option<usize> = None;
    for i in 0..glyphs.len() {
        if glyphs[i].hidden_ignorable {
            continue;
        }
        if let Some(p) = prev
            && is_kern_enabled_at(kern_enabled, features, glyphs[p].cluster as usize)
            && is_kern_enabled_at(kern_enabled, features, glyphs[i].cluster as usize)
        {
            glyphs[p].x_advance += kern.pair_value(glyphs[p].gid, glyphs[i].gid) as f32;
        }
        prev = Some(i);
    }
    Ok(())
}

#[cold]
#[inline(never)]
pub(super) fn apply_fallback_marks(tv: TableView<'_>, coords: &[F2Dot14], is_rtl: bool, buf: &mut ShapeBuffer) {
    position_marks_fallback(&tv.font, coords, is_rtl, &mut buf.glyphs, &mut buf.glyf_scratch);
}

#[cold]
#[inline(never)]
pub(super) fn finish_rtl(glyphs: &mut [GlyphInfo]) {
    glyphs.reverse();
    for g in glyphs {
        g.attach_chain = -g.attach_chain;
    }
}
