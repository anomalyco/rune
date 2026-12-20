//! Single-glyph probing and cached probe replay for [`super::PUNCT_CHARS`].

#![forbid(unsafe_code)]

use rune_font::audit::{Gpos, Gsub};
use rune_font::{
    BufferClusterLevel, Direction, Feature, FontRef, GlyphId, Language, ShapeOptions, ShapePlan,
    Shaper, UnicodeBuffer, tags,
};

use super::super::audit::{
    collect_plan_probe_key, probe_gpos_reprobe_mask, single_glyph_probe_mask,
};
use super::super::{direct_advance, has_byte};
use super::super::face_cache::FaceAuditCache;
use super::{
    AsciiAuditView, DEFAULT_IGNORABLE_PUNCT_MASK, PUNCT_ALL_MASK, PUNCT_CHARS, PUNCT_COUNT,
    PUNCT_VIRTUAL_MASK, is_format_ignorable_punct, punct_tok, scan_punct_bits,
};

#[derive(Clone, Copy)]
pub(super) struct PunctProbeSnapshot {
    init_eligible: u16,
    reprobe_mask: u16,
    hidden_ignorable_mask: u16,
    cmap_gids: [GlyphId; PUNCT_COUNT],
    punct_gid: [GlyphId; PUNCT_COUNT],
}

pub(super) struct PunctProbe {
    pub glyph_id: [u16; PUNCT_COUNT],
    pub base_x_advance: [i32; PUNCT_COUNT],
    pub cmap_gids: [GlyphId; PUNCT_COUNT],
    pub punct_gid: [GlyphId; PUNCT_COUNT],
    pub punct_eligible: u16,
    pub hidden_ignorable_mask: u16,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn probe_punct(
    font: &FontRef<'_>,
    font_index: u32,
    harf_shaper: &Shaper<'_>,
    shaper_plan: &ShapePlan,
    language: Option<&Language>,
    features: &[Feature],
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    has_nonzero_coords: bool,
    ascii: &AsciiAuditView<'_>,
    is_mark: &impl Fn(GlyphId) -> bool,
    mut audit_cache: Option<(u64, &mut FaceAuditCache)>,
    buffer: &mut UnicodeBuffer,
) -> Option<PunctProbe> {
    let coords = harf_shaper.coords();
    let hmtx = font.hmtx().ok();
    let hvar = if has_nonzero_coords { font.hvar().ok().flatten() } else { None };
    let metrics_direct = hmtx.is_some() && (!has_nonzero_coords || hvar.is_some());
    let can_cache_probe = metrics_direct
        && !ascii.gpos_has_alt_rvrn
        && (ascii.has_gdef || gpos.is_some())
        && features.iter().all(Feature::is_global)
        && shaper_plan.matches_single_glyph_plan(tags::LATN, Direction::LeftToRight, features);
    let mut probe_key: Option<(Vec<u64>, usize, bool)> = None;
    let cached_probe = if can_cache_probe
        && let Some((blob_id, cache)) = audit_cache.as_mut()
    {
        let mut scratch = std::mem::take(&mut cache.probe_scratch);
        let prev_cap = scratch.capacity();
        if let Some(has_single_gpos) = collect_plan_probe_key(shaper_plan, gsub, gpos, &mut scratch)
        {
            let hit = cache.punct_mut().0.get_probe(*blob_id, font_index, &scratch);
            if hit.is_some() {
                cache.restore_probe_scratch(scratch, prev_cap);
            } else {
                probe_key = Some((scratch, prev_cap, has_single_gpos));
            }
            hit
        } else {
            cache.restore_probe_scratch(scratch, prev_cap);
            None
        }
    } else {
        None
    };

    let (mut glyph_id, mut base_x_advance) = ([0_u16; PUNCT_COUNT], [0_i32; PUNCT_COUNT]);
    let (mut cmap_gids, mut punct_gid) =
        ([GlyphId::NOTDEF; PUNCT_COUNT], [GlyphId::NOTDEF; PUNCT_COUNT]);
    let (mut punct_eligible, mut hidden_ignorable_mask) = (0_u16, 0_u16);
    let (mut valid_cmap_mask, mut probe_mismatch_mask) = (0_u16, 0_u16);
    let probe_one = |ch: char, buffer: &mut UnicodeBuffer| -> Option<(GlyphId, i32)> {
        let mut probe = std::mem::take(buffer);
        probe.clear();
        probe.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
        probe.add(ch, 0);
        probe.set_direction(Direction::LeftToRight);
        probe.set_script(tags::LATN);
        if let Some(&lang) = language {
            probe.set_language(lang);
        }
        let gbuf = harf_shaper
            .shape(probe, ShapeOptions::new().plan(Some(shaper_plan)).features(features));
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        let out = if infos.len() == 1
            && positions.len() == 1
            && let Ok(gid16) = u16::try_from(infos[0].glyph_id)
            && gid16 != 0
        {
            let (sg, pos) = (GlyphId::new(gid16), positions[0]);
            (pos.x_offset == 0 && pos.y_offset == 0 && pos.y_advance == 0 && !is_mark(sg))
                .then_some((sg, pos.x_advance))
        } else {
            None
        };
        *buffer = gbuf.clear();
        out
    };

    let mut cmap_ok = true;
    if let (Some(snap), Some(hmtx_ref)) = (cached_probe, hmtx.as_ref()) {
        cmap_gids = snap.cmap_gids;
        punct_gid = snap.punct_gid;
        hidden_ignorable_mask = snap.hidden_ignorable_mask;
        punct_eligible = snap.init_eligible & !snap.reprobe_mask;
        let space_gid = if (snap.reprobe_mask & DEFAULT_IGNORABLE_PUNCT_MASK) != 0 {
            font.cmap().ok().and_then(|cm| cm.map(' ')).filter(|&g| g != GlyphId::NOTDEF)
        } else {
            None
        };
        for (p, &ch) in PUNCT_CHARS.iter().enumerate() {
            let bit = 1_u16 << p;
            let is_hidden = (snap.hidden_ignorable_mask & bit) != 0;
            if !is_hidden && (snap.reprobe_mask & bit) == 0 && cmap_gids[p] == GlyphId::NOTDEF {
                continue;
            }
            if (snap.reprobe_mask & bit) != 0 {
                punct_gid[p] = GlyphId::NOTDEF;
                let is_ign = is_format_ignorable_punct(p);
                if let Some((sg, adv)) = probe_one(ch, buffer)
                    && (!is_ign || (adv == 0 && space_gid == Some(sg)))
                {
                    punct_eligible |= bit;
                    if is_ign {
                        hidden_ignorable_mask |= bit;
                    }
                    glyph_id[p] = sg.0;
                    base_x_advance[p] = adv;
                    punct_gid[p] = sg;
                }
            } else if is_hidden {
                glyph_id[p] = punct_gid[p].0;
                base_x_advance[p] = 0;
            } else if (punct_eligible & bit) != 0 {
                let sg = punct_gid[p];
                glyph_id[p] = sg.0;
                base_x_advance[p] = direct_advance(hmtx_ref, hvar, coords, sg);
            }
        }
    } else if let Ok(charmap) = font.cmap() {
        for (p, &ch) in PUNCT_CHARS.iter().enumerate() {
            if !is_format_ignorable_punct(p)
                && let Some(cg) = charmap.map(ch)
                && cg != GlyphId::NOTDEF
                && !is_mark(cg)
            {
                cmap_gids[p] = cg;
            }
        }
        let must_probe = if can_cache_probe && harf_shaper.data().units_per_em() != 0 {
            single_glyph_probe_mask(
                shaper_plan, gsub, gpos, &cmap_gids, punct_tok, PUNCT_VIRTUAL_MASK,
            )
            .unwrap_or(PUNCT_VIRTUAL_MASK)
        } else {
            PUNCT_VIRTUAL_MASK
        };
        let space_gid = charmap.map(' ').filter(|&g| g != GlyphId::NOTDEF);
        for (p, &ch) in PUNCT_CHARS.iter().enumerate() {
            let bit = 1_u16 << p;
            if is_format_ignorable_punct(p) {
                // Space-less fonts drop unmapped default-ignorables instead of replacing them with
                // a zero-advance space glyph, so require a mapped non-`.notdef` space.
                let Some(space) = space_gid else {
                    continue;
                };
                let cg = charmap.map(ch).unwrap_or(GlyphId::NOTDEF);
                if is_mark(cg) {
                    continue;
                }
                cmap_gids[p] = cg;
                valid_cmap_mask |= bit;
                if let Some((sg, adv)) = probe_one(ch, buffer)
                    && sg == space
                    && adv == 0
                {
                    punct_eligible |= bit;
                    hidden_ignorable_mask |= bit;
                    glyph_id[p] = sg.0;
                    base_x_advance[p] = 0;
                    punct_gid[p] = sg;
                }
                continue;
            }
            let cg = cmap_gids[p];
            if cg == GlyphId::NOTDEF {
                continue;
            }
            valid_cmap_mask |= bit;
            let probed = if !has_byte(must_probe, punct_tok(p))
                && let Some(hmtx_ref) = hmtx.as_ref()
            {
                Some((cg, direct_advance(hmtx_ref, hvar, coords, cg)))
            } else {
                probe_one(ch, buffer)
            };
            if let Some((sg, adv)) = probed {
                punct_eligible |= bit;
                glyph_id[p] = sg.0;
                base_x_advance[p] = adv;
                punct_gid[p] = sg;
                if can_cache_probe
                    && let Some(hmtx_ref) = hmtx.as_ref()
                    && direct_advance(hmtx_ref, hvar, coords, sg) != adv
                {
                    probe_mismatch_mask |= bit;
                }
            }
        }
    } else {
        cmap_ok = false;
    }

    if let (Some((scratch, prev_cap, has_single_gpos)), Some((blob_id, cache))) =
        (probe_key, audit_cache.as_mut())
    {
        if cmap_ok && punct_eligible != 0 {
            let gpos_mask = if has_single_gpos
                && let Some(gr) = gpos
            {
                let mut plan_gpos: Vec<u16> =
                    shaper_plan.gpos_plan_entries().map(|e| e.0).collect();
                rune_core::sort::small_sort_unstable_by(&mut plan_gpos, |a, b| a < b);
                plan_gpos.dedup();
                probe_gpos_reprobe_mask(gr, &plan_gpos, &punct_gid, punct_tok, PUNCT_VIRTUAL_MASK)
                    .map_or(PUNCT_ALL_MASK, scan_punct_bits)
            } else {
                0
            };
            let snap = PunctProbeSnapshot {
                init_eligible: punct_eligible,
                reprobe_mask: (probe_mismatch_mask | gpos_mask | !punct_eligible)
                    & valid_cmap_mask
                    & !hidden_ignorable_mask,
                hidden_ignorable_mask,
                cmap_gids,
                punct_gid,
            };
            let (pc, dirty) = cache.punct_mut();
            pc.insert_probe(*blob_id, font_index, &scratch, snap, dirty);
        }
        cache.restore_probe_scratch(scratch, prev_cap);
    }

    (cmap_ok && punct_eligible != 0).then_some(PunctProbe {
        glyph_id,
        base_x_advance,
        cmap_gids,
        punct_gid,
        punct_eligible,
        hidden_ignorable_mask,
    })
}
