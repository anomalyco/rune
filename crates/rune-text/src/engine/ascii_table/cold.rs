//! Cold [`super::AsciiShapeTable`] construction, probing, variable-coordinate, and cached
//! `GSUB`/`GPOS` audit helpers outlined from [`super`].

#![forbid(unsafe_code)]

use rune_font::audit::{Gdef, Gpos, Gsub};
use rune_font::{
    BufferClusterLevel, Direction, F2Dot14, Feature, FontRef, GlyphId, Hmtx, Hvar,
    ItemVariationStore, Language, ShapeOptions, ShapePlan, Shaper, UnicodeBuffer, tags,
};

use super::index::{GlyphIndex, SlotReach};
use super::{
    ALL_AUDITED_MASK, ASCII_COUNT, AsciiShapeTable, FaceAuditCache, MIN_ELIGIBLE_PRINTABLE,
    PRINTABLE_MASK, PunctSeed, TOTAL_SLOTS, audit, context, face_cache, gpos_var_mode, has_byte,
    punct, round_font_f32_to_i32, slot_to_byte,
};

/// Upper bound on variation regions eagerly cached per `AsciiShapeTable` build (16 KiB of `f32`).
const MAX_CACHED_IVS_REGIONS: u16 = 4096;

#[inline]
pub(super) fn compute_ivs_scalars(
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
) -> Option<Vec<f32>> {
    let ivs = ivs?;
    if ivs.region_count() > MAX_CACHED_IVS_REGIONS {
        return None;
    }
    ivs.all_region_scalars(coords).ok()
}

#[inline]
fn direct_advance_cached(
    hmtx: &Hmtx<'_>,
    hvar: Option<Hvar<'_>>,
    coords: &[F2Dot14],
    hvar_scalars: Option<&[f32]>,
    sg: GlyphId,
) -> i32 {
    let base = i32::from(hmtx.advance(sg).unwrap_or(0));
    let delta = hvar.map_or(0, |h| {
        let d = match hvar_scalars {
            Some(scalars) => h.advance_delta_with_scalars(sg, scalars),
            None => h.advance_delta(sg, coords),
        };
        round_font_f32_to_i32(d)
    });
    round_font_f32_to_i32(base.saturating_add(delta) as f32)
}

pub(super) struct PunctBuildCtx<'a, 'f, 's> {
    pub font: &'a FontRef<'f>,
    pub font_index: u32,
    pub harf_shaper: &'a Shaper<'s>,
    pub shaper_plan: &'a ShapePlan,
    pub language: Option<&'a Language>,
    pub features: &'a [Feature],
}

pub(super) struct ProbeEnv<'a, 'f, 's> {
    pub font: FontRef<'f>,
    pub font_index: u32,
    pub harf_shaper: &'a Shaper<'s>,
    pub shaper_plan: &'a ShapePlan,
    pub language: Option<&'a Language>,
    pub features: &'a [Feature],
    pub coords: &'a [F2Dot14],
    pub hmtx: Option<Hmtx<'f>>,
    pub hvar: Option<Hvar<'f>>,
    pub gsub: Option<&'a Gsub<'f>>,
    pub gpos: Option<&'a Gpos<'f>>,
    pub can_cache_probe: bool,
    pub is_mark: &'a dyn Fn(GlyphId) -> bool,
}

pub(super) struct ProbeOut {
    pub glyph_id: [u16; ASCII_COUNT],
    pub base_x_advance: [i32; ASCII_COUNT],
    pub cmap_gids: [GlyphId; ASCII_COUNT],
    pub slot_gid: [GlyphId; TOTAL_SLOTS],
    pub reachable: Vec<SlotReach>,
    pub eligible: u128,
}

#[cold]
#[inline(never)]
pub(super) fn ensure_punct_cold(
    table: &AsciiShapeTable,
    ctx: &PunctBuildCtx<'_, '_, '_>,
    seed: &PunctSeed,
    audit_cache: Option<(u64, &mut FaceAuditCache)>,
    buffer: &mut UnicodeBuffer,
) {
    let built = (|| {
        let gdef = Gdef::from_font(ctx.font).ok()?;
        let mark_cd = gdef.and_then(|g| g.glyph_class_def());
        let item_var_store = gdef.and_then(|g| g.item_var_store());
        let is_mark = |g: GlyphId| mark_cd.is_some_and(|cd| cd.get(g) == 3);
        let gsub = Gsub::from_font(ctx.font).ok()?;
        let gpos = Gpos::from_font(ctx.font).ok()?;
        let coords = ctx.harf_shaper.coords();
        let mut gpos_var = build_gpos_var(ctx.font, item_var_store, coords);
        let gpos_scalars = if gpos.is_some() { compute_ivs_scalars(gpos_var.ivs, coords) } else { None };
        gpos_var.region_scalars = gpos_scalars.as_deref();
        let ascii_view = punct::AsciiAuditView {
            gsub_active: &seed.gsub_active, gpos_active: &seed.gpos_active,
            has_legacy_kern_active: seed.has_legacy_kern_active,
            gpos_has_alt_rvrn: seed.gpos_has_alt_rvrn, has_gdef: gdef.is_some(),
            eligible: table.eligible_mask, slot_gid: &seed.slot_gid,
            base_x_advance: &table.base_x_advance, reachable: seed.as_reach(),
        };
        punct::build(
            ctx.font, ctx.font_index, ctx.harf_shaper, ctx.shaper_plan, ctx.language, ctx.features,
            gsub.as_ref(), gpos.as_ref(), gpos_var, &ascii_view, &is_mark, audit_cache, buffer,
        )
    })();
    drop(table.punct.set(built));
}

#[cold]
#[inline(never)]
pub(super) fn build_gpos_var<'a>(
    font: &FontRef<'a>,
    item_var_store: Option<ItemVariationStore<'a>>,
    coords: &'a [F2Dot14],
) -> audit::GposVar<'a> {
    let has_nonzero_coords = coords.iter().any(|c| c.to_raw() != 0);
    // Without a valid `HVAR`, `rune-font` writes unrounded `gvar` phantom-point `f32` advances
    // (matching `TableView::has_gvar_outlines`), which the singleton probe rounds.
    let unrounded_gvar_adv = has_nonzero_coords
        && font.table_record(tags::GVAR).is_some()
        && font.table_record(tags::GLYF).is_some()
        && font.table_record(tags::LOCA).is_some()
        && !font.hvar().is_ok_and(|t| t.is_some());
    audit::GposVar {
        has_nonzero_coords,
        ivs: item_var_store.filter(|_| has_nonzero_coords && !unrounded_gvar_adv),
        coords,
        region_scalars: None,
    }
}

#[cold]
#[inline(never)]
fn probe_one(env: &ProbeEnv<'_, '_, '_>, byte: u8, cmap_gid: GlyphId, buffer: &mut UnicodeBuffer) -> Option<(GlyphId, i32)> {
    let mut probe = std::mem::take(buffer);
    probe.clear();
    probe.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
    probe.add(char::from(byte), 0);
    probe.set_direction(Direction::LeftToRight);
    probe.set_script(tags::LATN);
    if let Some(&lang) = env.language { probe.set_language(lang); }
    let gbuf = env.harf_shaper.shape(probe, ShapeOptions::new().plan(Some(env.shaper_plan)).features(env.features));
    let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
    let out = if infos.len() == 1 && positions.len() == 1 && let Ok(gid16) = u16::try_from(infos[0].glyph_id) {
        let (sg, pos) = (GlyphId::new(gid16), positions[0]);
        (pos.x_offset == 0 && pos.y_offset == 0 && pos.y_advance == 0 && !(env.is_mark)(cmap_gid) && !(env.is_mark)(sg))
            .then_some((sg, pos.x_advance))
    } else {
        None
    };
    *buffer = gbuf.clear();
    out
}

#[cold]
#[inline(never)]
fn replay_cached_probe(
    env: &ProbeEnv<'_, '_, '_>,
    snap: face_cache::ProbeSnapshot,
    hmtx_ref: &Hmtx<'_>,
    hvar_scalars: Option<&[f32]>,
    out: &mut ProbeOut,
    buffer: &mut UnicodeBuffer,
) {
    out.cmap_gids = snap.cmap_gids;
    out.slot_gid = snap.slot_gid;
    out.glyph_id = snap.glyph_id;
    out.eligible = snap.init_eligible & !snap.reprobe_mask;
    let charmap = (snap.reprobe_mask != 0).then(|| env.font.cmap().ok()).flatten();
    for slot in 0..TOTAL_SLOTS {
        let byte = slot_to_byte(slot);
        if has_byte(snap.reprobe_mask, byte) {
            let cg = if slot < ASCII_COUNT {
                out.cmap_gids[slot]
            } else {
                charmap.as_ref().and_then(|c| c.map(char::from(byte))).unwrap_or(GlyphId::NOTDEF)
            };
            out.slot_gid[slot] = cg;
            out.reachable[slot].push(cg);
            if let Some((sg, adv)) = probe_one(env, byte, cg, buffer) {
                out.eligible |= 1_u128 << byte;
                out.slot_gid[slot] = sg;
                if slot < ASCII_COUNT {
                    out.glyph_id[slot] = sg.0;
                    out.base_x_advance[slot] = adv;
                }
                if sg != cg { out.reachable[slot].push(sg); }
            } else if slot < ASCII_COUNT {
                out.glyph_id[slot] = 0;
                out.base_x_advance[slot] = 0;
            }
        } else {
            let sg = out.slot_gid[slot];
            if slot < ASCII_COUNT {
                let cg = out.cmap_gids[slot];
                out.reachable[slot].push(cg);
                if has_byte(out.eligible, byte) {
                    if sg != cg { out.reachable[slot].push(sg); }
                    out.base_x_advance[slot] =
                        direct_advance_cached(hmtx_ref, env.hvar, env.coords, hvar_scalars, sg);
                }
            } else {
                out.reachable[slot].push(sg);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn probe_uncached(
    env: &ProbeEnv<'_, '_, '_>,
    hvar_scalars: Option<&[f32]>,
    out: &mut ProbeOut,
    buffer: &mut UnicodeBuffer,
) -> u128 {
    let charmap = env.font.cmap().ok();
    if let Some(cm) = charmap.as_ref() {
        for (slot, dst) in out.cmap_gids.iter_mut().enumerate() {
            *dst = cm.map(char::from(slot_to_byte(slot))).unwrap_or(GlyphId::NOTDEF);
        }
    }
    let must_probe = if env.can_cache_probe && charmap.is_some() && env.harf_shaper.data().units_per_em() != 0 {
        audit::single_glyph_probe_mask(
            env.shaper_plan, env.gsub, env.gpos, &out.cmap_gids, slot_to_byte, PRINTABLE_MASK,
        )
        .unwrap_or(ALL_AUDITED_MASK) | !PRINTABLE_MASK
    } else {
        ALL_AUDITED_MASK
    };
    let mut mismatch = 0_u128;
    for slot in 0..TOTAL_SLOTS {
        let byte = slot_to_byte(slot);
        let cmap_gid = if slot < ASCII_COUNT {
            out.cmap_gids[slot]
        } else {
            charmap.as_ref().and_then(|c| c.map(char::from(byte))).unwrap_or(GlyphId::NOTDEF)
        };
        out.slot_gid[slot] = cmap_gid;
        out.reachable[slot].push(cmap_gid);
        let (probed, was_direct) = if slot < ASCII_COUNT
            && cmap_gid != GlyphId::NOTDEF
            && !(env.is_mark)(cmap_gid)
            && !has_byte(must_probe, byte)
            && let Some(hmtx_ref) = env.hmtx.as_ref()
        {
            (
                Some((cmap_gid, direct_advance_cached(hmtx_ref, env.hvar, env.coords, hvar_scalars, cmap_gid))),
                true,
            )
        } else {
            (probe_one(env, byte, cmap_gid, buffer), false)
        };
        if let Some((sg, adv)) = probed {
            out.eligible |= 1_u128 << byte;
            out.slot_gid[slot] = sg;
            if slot < ASCII_COUNT {
                out.glyph_id[slot] = sg.0;
                out.base_x_advance[slot] = adv;
                if !was_direct
                    && env.can_cache_probe
                    && let Some(hmtx_ref) = env.hmtx.as_ref()
                    && direct_advance_cached(hmtx_ref, env.hvar, env.coords, hvar_scalars, sg) != adv
                {
                    mismatch |= 1_u128 << byte;
                }
            } else if sg != cmap_gid {
                mismatch |= 1_u128 << byte;
            }
            if sg != cmap_gid { out.reachable[slot].push(sg); }
        }
    }
    mismatch
}

#[cold]
#[inline(never)]
fn store_cached_probe(
    env: &ProbeEnv<'_, '_, '_>,
    out: &ProbeOut,
    mismatch: u128,
    key: (Vec<u64>, usize, bool),
    blob_id: u64,
    cache: &mut FaceAuditCache,
) {
    let (scratch, prev_cap, has_single_gpos) = key;
    if (out.eligible & PRINTABLE_MASK).count_ones() >= MIN_ELIGIBLE_PRINTABLE {
        let gpos_mask = if has_single_gpos && let Some(gr) = env.gpos {
            let mut plan_gpos: Vec<u16> = env.shaper_plan.gpos_plan_entries().map(|e| e.0).collect();
            rune_core::sort::small_sort_unstable_by(&mut plan_gpos, |a, b| a < b);
            plan_gpos.dedup();
            audit::probe_gpos_reprobe_mask(gr, &plan_gpos, &out.slot_gid, slot_to_byte, ALL_AUDITED_MASK)
                .unwrap_or(ALL_AUDITED_MASK)
        } else {
            0
        };
        // Also re-probe initially ineligible slots so a GSUB-substituted glyph rejected for a
        // variable nonzero GPOS offset at one weight is not permanently hidden at another weight.
        let ineligible_mask = ALL_AUDITED_MASK & !out.eligible;
        cache.insert_probe(
            blob_id, env.font_index, &scratch,
            face_cache::ProbeSnapshot {
                init_eligible: out.eligible,
                reprobe_mask: mismatch | gpos_mask | ineligible_mask,
                cmap_gids: out.cmap_gids,
                slot_gid: out.slot_gid,
                glyph_id: out.glyph_id,
            },
        );
    }
    cache.restore_probe_scratch(scratch, prev_cap);
}

#[cold]
#[inline(never)]
pub(super) fn probe_ascii_slots(
    env: &ProbeEnv<'_, '_, '_>,
    mut audit_cache: Option<(u64, &mut FaceAuditCache)>,
    buffer: &mut UnicodeBuffer,
) -> Option<ProbeOut> {
    let mut probe_key: Option<(Vec<u64>, usize, bool)> = None;
    let cached_probe = if env.can_cache_probe && let Some((blob_id, cache)) = audit_cache.as_mut() {
        let mut scratch = std::mem::take(&mut cache.probe_scratch);
        let prev_cap = scratch.capacity();
        let Some(has_single_gpos) = audit::collect_plan_probe_key(env.shaper_plan, env.gsub, env.gpos, &mut scratch) else {
            cache.restore_probe_scratch(scratch, prev_cap);
            return None;
        };
        let hit = cache.get_probe(*blob_id, env.font_index, &scratch);
        if hit.is_some() {
            cache.restore_probe_scratch(scratch, prev_cap);
        } else {
            probe_key = Some((scratch, prev_cap, has_single_gpos));
        }
        hit
    } else {
        None
    };
    let mut out = ProbeOut {
        glyph_id: [0_u16; ASCII_COUNT],
        base_x_advance: [0_i32; ASCII_COUNT],
        cmap_gids: [GlyphId::NOTDEF; ASCII_COUNT],
        slot_gid: [GlyphId::NOTDEF; TOTAL_SLOTS],
        reachable: vec![SlotReach::new(); TOTAL_SLOTS],
        eligible: 0,
    };
    let hvar_scalars = env
        .hvar
        .filter(|h| h.region_count() <= MAX_CACHED_IVS_REGIONS)
        .and_then(|h| h.all_region_scalars(env.coords).ok());
    let mismatch = if let (Some(snap), Some(hmtx_ref)) = (cached_probe, env.hmtx.as_ref()) {
        replay_cached_probe(env, snap, hmtx_ref, hvar_scalars.as_deref(), &mut out, buffer);
        0
    } else {
        probe_uncached(env, hvar_scalars.as_deref(), &mut out, buffer)
    };
    if let (Some(key), Some((blob_id, cache))) = (probe_key.take(), audit_cache.as_mut()) {
        store_cached_probe(env, &out, mismatch, key, *blob_id, cache);
    }
    Some(out)
}

#[cold]
#[inline(never)]
pub(super) fn audit_gsub_stage(
    gsub_ref: &Gsub<'_>,
    active: Vec<u16>,
    env: &ProbeEnv<'_, '_, '_>,
    out: &mut ProbeOut,
    st: &mut audit::AuditState,
    mut audit_cache: Option<(u64, &mut FaceAuditCache)>,
) -> Option<Option<GlyphIndex>> {
    let init_eligible = st.eligible;
    let hit = match audit_cache.as_mut() {
        Some((blob_id, cache)) => cache.apply_gsub(
            *blob_id, env.font_index, init_eligible, &out.slot_gid, &active, st, &mut out.reachable,
        ),
        None => None,
    };
    match hit {
        Some(true) => Some(None),
        Some(false) => None,
        None => {
            let active_key = active.clone();
            let res = audit::audit_gsub_lookups(gsub_ref, active, &|g| (env.is_mark)(g), &mut out.reachable, st);
            if let Some((blob_id, cache)) = audit_cache.as_mut() {
                cache.insert_gsub(
                    *blob_id, env.font_index, init_eligible, out.slot_gid, &active_key,
                    res.as_ref().map(|_| (&*st, out.reachable.as_slice())),
                );
            }
            res
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn audit_gpos_stage(
    gpos_ref: &Gpos<'_>,
    resolved: audit::ResolvedGpos,
    gpos_var: audit::GposVar<'_>,
    font_index: u32,
    out: &ProbeOut,
    st: &mut audit::AuditState,
    mut audit_cache: Option<(u64, &mut FaceAuditCache)>,
) -> Option<(bool, bool)> {
    if !resolved.active.is_empty() {
        let (var_mode, in_eligible) = (gpos_var_mode(gpos_var), st.eligible);
        let hit = match audit_cache.as_mut() {
            Some((blob_id, cache)) => cache.apply_gpos(
                *blob_id, font_index, var_mode, in_eligible, &out.slot_gid, &resolved.active,
                gpos_var, &out.base_x_advance, st,
            ),
            None => None,
        };
        match hit {
            Some(true) => {}
            Some(false) => return None,
            None => if let Some((blob_id, cache)) = audit_cache.as_mut() {
                let active_key = resolved.active.clone();
                let mut gpos_st = audit::AuditState::new();
                gpos_st.eligible = in_eligible;
                let mut recorder = face_cache::PairRecorder::new();
                match audit::audit_gpos_lookups(
                    gpos_ref, resolved.active, gpos_var, &out.slot_gid, &out.base_x_advance,
                    &mut gpos_st, Some(&mut recorder),
                ) {
                    Some((eligible_after_loop, var_single_mask)) => {
                        let fits_rules = gpos_st.context_rules.is_empty()
                            || (gpos_st.context_rules.len() < context::MAX_CONTEXT_RULES
                                && st.context_rules.len().saturating_add(gpos_st.context_rules.len())
                                    <= context::MAX_CONTEXT_RULES);
                        if recorder.cacheable && gpos_st.context_rules.len() < context::MAX_CONTEXT_RULES {
                            cache.insert_gpos(
                                *blob_id, font_index, var_mode, in_eligible, out.slot_gid, &active_key,
                                Some((&gpos_st, eligible_after_loop, var_single_mask, recorder.steps)),
                            );
                        }
                        if fits_rules {
                            st.eligible = gpos_st.eligible;
                            st.ctx_unsafe |= gpos_st.ctx_unsafe;
                            st.edge_unsafe |= gpos_st.edge_unsafe;
                            for (dst, &src) in st.fallback_next_mask.iter_mut().zip(&gpos_st.fallback_next_mask) { *dst |= src; }
                            for rule in gpos_st.context_rules {
                                let pushed = context::push_or_merge_rule(&mut st.context_rules, rule);
                                debug_assert!(pushed);
                            }
                            st.any_skip_non_marks |= gpos_st.any_skip_non_marks;
                            st.nested_unsafe |= gpos_st.nested_unsafe;
                            st.max_back = st.max_back.max(gpos_st.max_back);
                            st.max_look = st.max_look.max(gpos_st.max_look);
                            st.max_input_tail = st.max_input_tail.max(gpos_st.max_input_tail);
                            st.pair_advances = gpos_st.pair_advances;
                            st.pair_dirty_rows = gpos_st.pair_dirty_rows;
                            st.gpos_active = gpos_st.gpos_active;
                        } else {
                            audit::audit_gpos_lookups(
                                gpos_ref, gpos_st.gpos_active, gpos_var, &out.slot_gid,
                                &out.base_x_advance, st, None,
                            )?;
                        }
                    }
                    None => {
                        if recorder.cacheable {
                            cache.insert_gpos(*blob_id, font_index, var_mode, in_eligible, out.slot_gid, &active_key, None);
                        }
                        return None;
                    }
                }
            } else {
                audit::audit_gpos_lookups(
                    gpos_ref, resolved.active, gpos_var, &out.slot_gid, &out.base_x_advance, st, None,
                )?;
            },
        }
    }
    Some((resolved.has_optional_kern, resolved.has_any_kern))
}
