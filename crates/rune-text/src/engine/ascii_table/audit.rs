//! Fail-closed OpenType `GSUB` / `GPOS` / legacy `kern` static auditor over `rune_font::audit`.

#![forbid(unsafe_code)]

mod cold;

use rune_font::audit::{
    ChainedSequenceContext, Coverage, DeviceOrVariationIndex, FeatureList, Gpos, Gsub,
    GsubLookupList, LangSys, LigatureSubst, LookupFlag, PairPos, PairPosFormat2, PositionSubtables,
    Script, ScriptList, SeqLookupArray, SingleSubst, SubstitutionSubtables, Subtables, ValueFormat,
    ValueRecord, parse_device_table,
};
use rune_font::{F2Dot14, Feature, FontError, GlyphId, ItemVariationStore, Tag, tags};

pub(super) use cold::{audit_legacy_kern_pairs, check_legacy_kern, collect_plan_probe_key};
use super::context::{
    ContextRule, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, compute_adj_mask, push_or_merge_rule,
};
use super::face_cache::PairRecorder;
use super::index::{GlyphIndex, SlotByGid, SlotReach};
use super::{
    ALL_AUDITED_MASK, ASCII_BIT_LUT, ASCII_COUNT, PRINTABLE_MASK, TOTAL_SLOTS, has_byte,
    slot_to_byte,
};

pub(super) struct AuditState {
    pub eligible: u128,
    pub ctx_unsafe: u128,
    pub edge_unsafe: u128,
    pub fallback_next_mask: [u128; ASCII_COUNT],
    pub context_rules: Vec<ContextRule>,
    pub ignore_rules: Vec<ContextRule>,
    pub ignore_anchor_unsafe: u128,
    pub ignore_neighbor_unsafe: u128,
    pub pair_advances: Option<Vec<f32>>,
    pub pair_dirty_rows: u128,
    pub any_skip_non_marks: bool,
    pub nested_unsafe: bool,
    pub max_back: u8,
    pub max_look: u8,
    pub max_input_tail: u8,
    pub gsub_active: Vec<u16>,
    pub gsub_nested: Vec<u16>,
    pub gpos_active: Vec<u16>,
}

impl AuditState {
    pub fn new() -> Self {
        Self {
            eligible: 0, ctx_unsafe: 0, edge_unsafe: 0, fallback_next_mask: [0; ASCII_COUNT],
            context_rules: Vec::new(), ignore_rules: Vec::new(), pair_advances: None, pair_dirty_rows: 0,
            ignore_anchor_unsafe: 0, ignore_neighbor_unsafe: 0, any_skip_non_marks: false,
            nested_unsafe: false, max_back: 0, max_look: 0, max_input_tail: 0,
            gsub_active: Vec::new(), gsub_nested: Vec::new(), gpos_active: Vec::new(),
        }
    }
}

#[inline]
fn bump_u8(dst: &mut u8, val: usize) {
    let clamped = u8::try_from(val).unwrap_or(u8::MAX);
    if clamped > *dst { *dst = clamped; }
}

pub(super) fn active_feature_tags(user_features: &[Feature]) -> Vec<Tag> {
    let mut active: Vec<Tag> = [
        *b"abvm", *b"blwm", *b"calt", *b"ccmp", *b"clig", *b"curs", *b"dist", *b"kern", *b"liga", *b"locl",
        *b"ltra", *b"ltrm", *b"mark", *b"mkmk", *b"rand", *b"rclt", *b"rlig", *b"rvrn", *b"trak", *b"Harf",
        *b"HARF", *b"Buzz", *b"BUZZ",
    ].into_iter().map(Tag::new).collect();
    for feat in user_features {
        if feat.value != 0 {
            if !active.contains(&feat.tag) { active.push(feat.tag); }
        } else {
            active.retain(|&t| t != feat.tag);
        }
    }
    active
}

struct LangSysResult { lookups: Vec<u16>, has_optional_kern: bool, has_any_kern: bool, has_rvrn_lookups: bool }

fn select_latin<'a>(sl: &ScriptList<'a>) -> Option<Option<Script<'a>>> {
    let Some(sel) = sl.select(&[tags::LATN]) else { return Some(None) };
    let rec = sl.get(usize::from(sel.index))?;
    Some(Some(rec.script().ok()?))
}

fn select_default_lang_sys<'a>(script: &Script<'a>) -> Option<Option<LangSys<'a>>> {
    if let Some(idx) = script.lang_sys_index_for_tag(Tag::new(*b"dflt")) {
        let rec = script.lang_sys_record(usize::from(idx))?;
        return Some(Some(rec.lang_sys().ok()?));
    }
    Some(script.default_lang_sys().ok()?)
}

fn lang_sys_lookups(lang_sys: &LangSys<'_>, fl: &FeatureList<'_>, active_tags: &[Tag]) -> Option<LangSysResult> {
    let mut lookups = Vec::new();
    let (mut has_optional_kern, mut has_any_kern, mut has_rvrn_lookups) = (false, false, false);
    let (kern_tag, rvrn_tag, trak_tag) = (tags::KERN, Tag::new(*b"rvrn"), Tag::new(*b"trak"));
    let mut add = |fi: u16, req: bool| -> Option<()> {
        let rec = fl.get(usize::from(fi))?;
        let tag = rec.tag;
        if !req && !active_tags.contains(&tag) { return Some(()); }
        if tag == kern_tag { has_any_kern = true; if !req { has_optional_kern = true; } }
        let indices = rec.feature().ok()?.lookup_list_indices();
        if (tag == rvrn_tag || tag == trak_tag) && !indices.is_empty() { has_rvrn_lookups = true; }
        lookups.extend(indices.iter());
        Some(())
    };
    if let Some(req_idx) = lang_sys.required_feature_index() { add(req_idx, true)?; }
    for fi in lang_sys.feature_indices().iter() { add(fi, false)?; }
    rune_core::sort::small_sort_unstable_by(&mut lookups, |a, b| a < b);
    lookups.dedup();
    Some(LangSysResult { lookups, has_optional_kern, has_any_kern, has_rvrn_lookups })
}

/// Returns the sorted, deduplicated active `latn` default-`LangSys` lookup indices for a `GSUB` or
/// `GPOS` table (used on demand by `Latin1Table::build` so pure-ASCII `AdvanceBounds` stores zero
/// lookup lists). Returns `None` on malformed tables or when `rvrn`/`trak` lookups are present.
pub(super) fn default_latin_lookups(
    sl: &ScriptList<'_>,
    fl: &FeatureList<'_>,
    active_tags: &[Tag],
) -> Option<Vec<u16>> {
    let Some(script) = select_latin(sl)? else { return Some(Vec::new()) };
    let Some(dflt) = select_default_lang_sys(&script)? else { return Some(Vec::new()) };
    let res = lang_sys_lookups(&dflt, fl, active_tags)?;
    if res.has_rvrn_lookups { return None; }
    Some(res.lookups)
}

fn record_pair_masks(left_mask: u128, right_mask: u128, st: &mut AuditState) {
    let (left, right) = (left_mask & st.eligible, right_mask & st.eligible);
    if left == 0 || right == 0 { return; }
    let non_print = left & !PRINTABLE_MASK;
    if non_print != 0 { st.eligible &= !non_print; }
    let print_left = left & PRINTABLE_MASK;
    for s1 in 0..ASCII_COUNT {
        if has_byte(print_left, slot_to_byte(s1)) { st.fallback_next_mask[s1] |= right; }
    }
}

fn record_rule_pair_fallback(
    hits: u128,
    first_back: Option<u128>,
    first_rest: Option<u128>,
    first_look: Option<u128>,
    st: &mut AuditState,
) {
    if let Some(in1) = first_rest { record_pair_masks(hits, in1, st); return; }
    match (first_back, first_look) {
        (Some(b0), Some(l0)) => {
            let (bs, ls) = (has_byte(b0, b' '), has_byte(l0, b' '));
            if if bs != ls { !bs } else { b0.count_ones() <= l0.count_ones() } {
                record_pair_masks(b0, hits, st);
            } else {
                record_pair_masks(hits, l0, st);
            }
        }
        (Some(b0), None) => record_pair_masks(b0, hits, st),
        (None, Some(l0)) => record_pair_masks(hits, l0, st),
        (None, None) => st.eligible &= !hits,
    }
}

type MaskIter<'a> = dyn Iterator<Item = Result<u128, FontError>> + 'a;

fn read_masks(iter: &mut MaskIter<'_>, dst: &mut [u128]) -> Option<Option<usize>> {
    let mut len = 0_usize;
    for m in iter {
        let m = m.ok()?;
        if m == 0 { return Some(None); }
        if len < dst.len() { dst[len] = m; }
        len += 1;
    }
    Some(Some(len))
}

#[inline]
pub(super) fn audit_rule_masks(
    in0: u128, mut backtrack: impl Iterator<Item = Result<u128, FontError>>,
    mut rest_inputs: impl Iterator<Item = Result<u128, FontError>>,
    mut lookahead: impl Iterator<Item = Result<u128, FontError>>, skips: bool, st: &mut AuditState,
) -> Option<()> {
    audit_rule_masks_inner(in0, &mut backtrack, &mut rest_inputs, &mut lookahead, skips, None, st)
}

#[cfg(test)]
#[inline]
pub(super) fn audit_rule_masks_with_ignore(
    in0: u128, mut backtrack: impl Iterator<Item = Result<u128, FontError>>,
    mut rest_inputs: impl Iterator<Item = Result<u128, FontError>>,
    mut lookahead: impl Iterator<Item = Result<u128, FontError>>,
    skips: bool, ignore_mask: u32, st: &mut AuditState,
) -> Option<()> {
    audit_rule_masks_inner(in0, &mut backtrack, &mut rest_inputs, &mut lookahead, skips, (ignore_mask != 0).then_some(ignore_mask), st)
}

#[inline(never)]
fn audit_rule_masks_inner(
    in0: u128, backtrack: &mut MaskIter<'_>, rest_inputs: &mut MaskIter<'_>,
    lookahead: &mut MaskIter<'_>, skips: bool, ignore_mask: Option<u32>, st: &mut AuditState,
) -> Option<()> {
    let hits = in0 & st.eligible;
    if hits == 0 { return Some(()); }
    let (mut rest, mut back, mut look) = ([0_u128; MAX_CTX_REST], [0_u128; MAX_CTX_BACK], [0_u128; MAX_CTX_LOOK]);
    let Some(rest_len) = read_masks(rest_inputs, &mut rest)? else { return Some(()) };
    let Some(back_len) = read_masks(backtrack, &mut back)? else { st.ctx_unsafe |= hits; return Some(()) };
    let Some(look_len) = read_masks(lookahead, &mut look)? else { st.ctx_unsafe |= hits; return Some(()) };
    bump_u8(&mut st.max_back, back_len);
    bump_u8(&mut st.max_input_tail, rest_len);
    bump_u8(&mut st.max_look, look_len);
    if skips { st.eligible &= !hits; return Some(()); }
    let total_pos = 1_usize.saturating_add(back_len).saturating_add(rest_len).saturating_add(look_len);
    if back_len > 0 || look_len > 0 || (total_pos >= 3 && rest_len > 0) {
        st.edge_unsafe |= hits;
    }
    if total_pos == 1 { st.eligible &= !hits; return Some(()); }
    let first_back = (back_len > 0).then_some(back[0]);
    let first_rest = (rest_len > 0).then_some(rest[0]);
    let first_look = (look_len > 0).then_some(look[0]);
    if total_pos == 2 && ignore_mask.is_none() {
        record_rule_pair_fallback(hits, first_back, first_rest, first_look, st);
        return Some(());
    }
    let non_print = hits & !PRINTABLE_MASK;
    if non_print != 0 { st.eligible &= !non_print; }
    let print_hits = hits & PRINTABLE_MASK;
    if print_hits == 0 { return Some(()); }
    if back_len <= MAX_CTX_BACK && rest_len <= MAX_CTX_REST && look_len <= MAX_CTX_LOOK {
        let (bl, rl, ll) = (back_len as u8, rest_len as u8, look_len as u8);
        let rule = ContextRule {
            in0: print_hits,
            adj_mask: compute_adj_mask(bl, rl, ll, &back, &rest, &look),
            back_len: bl, rest_len: rl, look_len: ll, ignore_mask: ignore_mask.unwrap_or(0), back, rest, look,
        };
        if push_or_merge_rule(&mut st.context_rules, rule) { return Some(()); }
    }
    record_rule_pair_fallback(print_hits, first_back, first_rest, first_look, st);
    Some(())
}

#[derive(Clone, Copy)]
enum GlyphSets<'a> { Multi(&'a [SlotReach]), Single(&'a [GlyphId]) }

impl GlyphSets<'_> {
    fn len(self) -> usize { match self { Self::Multi(s) => s.len(), Self::Single(s) => s.len() } }
    fn get(&self, i: usize) -> &[GlyphId] {
        match *self { Self::Multi(s) => &s[i], Self::Single(s) => std::slice::from_ref(&s[i]) }
    }
}

pub(super) fn audit_gsub(
    gsub: &Gsub<'_>,
    active_tags: &[Tag],
    has_language: bool,
    is_mark: &impl Fn(GlyphId) -> bool,
    reachable: &mut [SlotReach],
    st: &mut AuditState,
) -> Option<()> {
    let active = resolve_gsub_active(gsub, active_tags, has_language)?;
    audit_gsub_lookups(gsub, active, is_mark, reachable, st)?;
    Some(())
}

pub(super) fn resolve_gsub_active(
    gsub: &Gsub<'_>,
    active_tags: &[Tag],
    has_language: bool,
) -> Option<Vec<u16>> {
    if gsub.has_feature_variations() { return None; }
    let Some(script) = select_latin(&gsub.script_list().ok()?)? else { return Some(Vec::new()) };
    let fl = gsub.feature_list().ok()?;
    let _ = gsub.lookup_list().ok()?;
    let mut active = Vec::new();
    let mut add_ls = |ls: &LangSys<'_>| -> Option<()> {
        let res = lang_sys_lookups(ls, &fl, active_tags)?;
        if res.has_rvrn_lookups { return None; }
        active.extend(res.lookups);
        Some(())
    };
    if let Some(dflt) = select_default_lang_sys(&script)? { add_ls(&dflt)?; }
    if has_language {
        for rec in script.lang_sys_records() { add_ls(&rec.lang_sys().ok()?)?; }
        if let Some(dflt) = script.default_lang_sys().ok()? { add_ls(&dflt)?; }
    }
    rune_core::sort::small_sort_unstable_by(&mut active, |a, b| a < b);
    active.dedup();
    Some(active)
}

const MAX_IGN_REACH: usize = 32;
const MAX_IGN_NESTED: usize = 64;

/// Local `ignore sub` reachability (tracks nested `Single` outputs) without altering `reachable`.
#[derive(Default)]
struct IgnoreTrack { reach: Option<Vec<SlotReach>>, gidx: Option<GlyphIndex>, ns: u128, in_excl: u128, raw_ign: Vec<ContextRule>, poison: bool }
impl IgnoreTrack {
    fn gidx_ref<'a>(&'a mut self, base: &'a [SlotReach], bi: &'a GlyphIndex) -> (&'a [SlotReach], &'a GlyphIndex) {
        match self.reach.as_deref() { Some(f) => (f, &*self.gidx.get_or_insert_with(|| GlyphIndex::from_sets(f, slot_to_byte))), None => (base, bi) }
    }
    fn excl_cov(&mut self, cov: &Coverage<'_>, base: &[SlotReach], bi: &GlyphIndex, elig: &mut u128) {
        *elig &= !bi.covered_mask(cov, *elig);
        if self.reach.is_some() { let m = self.gidx_ref(base, bi).1.covered_mask(cov, ALL_AUDITED_MASK); self.ns |= m; self.in_excl |= m; }
    }
    fn apply_nested(&mut self, lookups: &GsubLookupList<'_>, ids: &[u16], base: &[SlotReach], bi: Option<&GlyphIndex>, is_mark: &dyn Fn(GlyphId) -> bool) -> Option<bool> {
        let (mut uniq, mut singles, mut ligs, mut grew, mut excl) = (Vec::new(), Vec::new(), Vec::new(), false, 0_u128);
        for &li in ids {
            if uniq.contains(&li) { continue; }
            if uniq.len() >= MAX_IGN_NESTED { self.poison = true; return Some(false); }
            let Ok(sub_l) = lookups.get(usize::from(li)) else { self.poison = true; return Some(false) };
            if sub_l.lookup_flag().skips_base_or_ligature() { self.poison = true; return Some(false); }
            uniq.push(li);
            match sub_l.subtables().ok()? {
                SubstitutionSubtables::EmptyExtension => {}
                SubstitutionSubtables::Single(s) => singles.push(s),
                SubstitutionSubtables::Ligature(s) => ligs.push(s),
                _ => { self.poison = true; return Some(false); }
            }
        }
        if !singles.is_empty() {
            let r = self.reach.get_or_insert_with(|| base.to_vec());
            for p in 0..=MAX_IGN_REACH {
                let mut pass = false;
                for &s in &singles { pass |= apply_single_reach(s, r, is_mark, ALL_AUDITED_MASK, &mut excl, false)?; }
                grew |= pass; if !pass { break; }
                if p == MAX_IGN_REACH { self.poison = true; return Some(true); }
            }
            if grew { self.gidx = None; }
        }
        if !ligs.is_empty() { let owned; let (r, idx) = match self.reach.as_deref() { Some(f) => (f, &*self.gidx.get_or_insert_with(|| GlyphIndex::from_sets(f, slot_to_byte))), None => (base, if let Some(b) = bi { b } else { owned = GlyphIndex::from_sets(base, slot_to_byte); &owned }) }; for &s in &ligs { self.ns |= lig_reach_mask(s, r, idx)?; } }
        self.ns |= excl; self.in_excl |= excl; Some(grew)
    }
}

fn apply_single_reach(subs: Subtables<'_, SingleSubst<'_>>, reach: &mut [SlotReach], is_mark: &dyn Fn(GlyphId) -> bool, elig: u128, excl: &mut u128, evict: bool) -> Option<bool> {
    let mut grew = false;
    for sub in subs.iter() { let sub = sub.ok()?; for (slot, gids) in reach.iter_mut().enumerate().take(TOTAL_SLOTS) {
        let bit = 1_u128 << slot_to_byte(slot); if (elig & bit) == 0 || (evict && (*excl & bit) != 0) { continue; }
        for i in 0..gids.len() {
            let Some(next) = sub.apply(gids[i]).ok()? else { continue };
            if is_mark(next) { *excl |= bit; if evict { break; } }
            if !gids.contains(&next) { if !evict && gids.len() >= MAX_IGN_REACH { *excl |= bit; break; } gids.push(next); grew = true; }
        }
    } }
    Some(grew)
}

fn lig_reach_mask(subs: Subtables<'_, LigatureSubst<'_>>, reach: &[SlotReach], idx: &GlyphIndex) -> Option<u128> {
    let mut out = 0_u128;
    for sub in subs.iter() {
        let sub = sub.ok()?; let (cov, lsets) = (sub.coverage(), sub.ligature_sets()); let cov_m = idx.covered_mask(&cov, ALL_AUDITED_MASK);
        if cov_m == 0 { continue; }
        for (s, gs) in reach.iter().enumerate().take(TOTAL_SLOTS) {
            let bit = 1_u128 << slot_to_byte(s); if (cov_m & bit) == 0 { continue; }
            for ci in gs.iter().filter_map(|&g| cov.get(g)) { for lig in lsets.get(usize::from(ci)).ok()?.ligatures().iter() {
                out |= lig.ok()?.component_glyph_ids().iter().try_fold(bit, |m, c| { let cm = idx.glyph_mask(c, ALL_AUDITED_MASK); (cm != 0).then_some(m | cm) }).unwrap_or(0);
            } }
        }
    }
    Some(out)
}

fn scan_chain_nested(subs: Subtables<'_, ChainedSequenceContext<'_>>, out: &mut Vec<u16>) -> Option<(bool, bool, bool)> {
    out.clear(); let (mut has_ign, mut seq_gt0, mut over) = (false, false, false);
    let mut push = |recs: SeqLookupArray<'_>| for r in recs.iter() { seq_gt0 |= r.sequence_index() != 0; let li = r.lookup_list_index(); if !over && !out.contains(&li) { if out.len() >= MAX_IGN_NESTED { over = true; } else { out.push(li); } } };
    for sub in subs.iter() { match sub.ok()? {
        ChainedSequenceContext::Format1(f) => for rs in f.chained_seq_rule_sets().iter() { if let Some(rs) = rs.ok()? { for r in rs.chained_seq_rules().iter() { push(r.ok()?.seq_lookup_records()); } } },
        ChainedSequenceContext::Format2(f) => for rs in f.chained_class_seq_rule_sets().iter() { if let Some(rs) = rs.ok()? { for r in rs.chained_class_seq_rules().iter() { push(r.ok()?.seq_lookup_records()); } } },
        ChainedSequenceContext::Format3(f) => if f.seq_lookup_records().is_empty() && f.input_coverages().len() == 1 && f.backtrack_coverages().len() <= MAX_CTX_BACK && f.lookahead_coverages().len() <= MAX_CTX_LOOK { has_ign = true; } else { push(f.seq_lookup_records()); },
    } }
    Some((has_ign, seq_gt0, over))
}

#[inline]
pub(super) fn audit_gsub_lookups(
    gsub: &Gsub<'_>, active: Vec<u16>, is_mark: &impl Fn(GlyphId) -> bool,
    reachable: &mut [SlotReach], st: &mut AuditState,
) -> Option<Option<GlyphIndex>> {
    audit_gsub_lookups_inner(gsub, active, is_mark, reachable, st)
}

#[inline(never)]
fn audit_gsub_lookups_inner(
    gsub: &Gsub<'_>, active: Vec<u16>, is_mark: &dyn Fn(GlyphId) -> bool,
    reachable: &mut [SlotReach], st: &mut AuditState,
) -> Option<Option<GlyphIndex>> {
    if active.is_empty() { return Some(None); }
    let lookups = gsub.lookup_list().ok()?;

    let mut audit_nested = |records: SeqLookupArray<'_>, st: &mut AuditState| -> Option<()> {
        for rec in records.iter() {
            let Ok(sub_l) = lookups.get(usize::from(rec.lookup_list_index())) else { st.nested_unsafe = true; continue; };
            let sf = sub_l.lookup_flag();
            if sf.contains(LookupFlag::IGNORE_BASE_GLYPHS) || sf.contains(LookupFlag::IGNORE_LIGATURES) { st.any_skip_non_marks = true; continue; }
            match sub_l.subtables().ok()? {
                SubstitutionSubtables::EmptyExtension => {}
                SubstitutionSubtables::Single(_) => st.gsub_nested.push(rec.lookup_list_index()),
                SubstitutionSubtables::Ligature(subs) => {
                    st.gsub_nested.push(rec.lookup_list_index());
                    let seq_idx = usize::from(rec.sequence_index());
                    for sub in subs.iter() { for lset in sub.ok()?.ligature_sets().iter() { for lig in lset.ok()?.ligatures().iter() { bump_u8(&mut st.max_input_tail, seq_idx.saturating_add(lig.ok()?.component_glyph_ids().len())); } } }
                }
                _ => st.nested_unsafe = true,
            }
        }
        Some(())
    };

    let (mut gidx, mut tr, mut nested) = (GlyphIndex::from_sets(reachable, slot_to_byte), IgnoreTrack::default(), Vec::new());
    for &idx in &active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = lookup.lookup_flag().skips_base_or_ligature();
        if skips { st.any_skip_non_marks = true; }
        let track = !tr.poison && !st.nested_unsafe && !st.any_skip_non_marks;
        match lookup.subtables().ok()? {
            SubstitutionSubtables::EmptyExtension => {}
            SubstitutionSubtables::Single(subs) => {
                let mut marked = 0_u128;
                if apply_single_reach(subs, reachable, is_mark, st.eligible, &mut marked, true)? { gidx = GlyphIndex::from_sets(reachable, slot_to_byte); }
                st.eligible &= !marked;
                if track && let Some(fwd) = tr.reach.as_mut() {
                    let mut excl = 0_u128;
                    if apply_single_reach(subs, fwd, is_mark, ALL_AUDITED_MASK, &mut excl, false)? { tr.gidx = None; }
                    tr.ns |= excl; tr.in_excl |= excl;
                }
            }
            SubstitutionSubtables::Multiple(subs) => { for sub in subs.iter() { tr.excl_cov(&sub.ok()?.coverage(), reachable, &gidx, &mut st.eligible); } }
            SubstitutionSubtables::Alternate(subs) => { for sub in subs.iter() { tr.excl_cov(&sub.ok()?.coverage(), reachable, &gidx, &mut st.eligible); } }
            SubstitutionSubtables::Ligature(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?; let (cov, lsets) = (sub.coverage(), sub.ligature_sets());
                    for lset in lsets.iter() { for lig in lset.ok()?.ligatures().iter() { bump_u8(&mut st.max_input_tail, lig.ok()?.component_glyph_ids().len()); } }
                    let cov_m = gidx.covered_mask(&cov, st.eligible);
                    if cov_m == 0 { continue; }
                    if skips { st.eligible &= !cov_m; continue; }
                    for s1 in 0..TOTAL_SLOTS {
                        let b1 = slot_to_byte(s1);
                        if !has_byte(cov_m, b1) || !has_byte(st.eligible, b1) { continue; }
                        for &g1 in &reachable[s1] {
                            if !has_byte(st.eligible, b1) { break; }
                            let Some(ci) = cov.get(g1) else { continue };
                            for lig in lsets.get(usize::from(ci)).ok()?.ligatures().iter() {
                                if !has_byte(st.eligible, b1) { break; }
                                let (components, elig) = (lig.ok()?.component_glyph_ids(), st.eligible);
                                if components.is_empty() { st.eligible &= !(1_u128 << b1); break; }
                                if (2..=MAX_CTX_REST).contains(&components.len()) {
                                    audit_rule_masks(1_u128 << b1, std::iter::empty(), components.iter().map(|gid| Ok(gidx.glyph_mask(gid, elig))), std::iter::empty(), skips, st)?;
                                } else if let Some(c0) = components.first() { let r = gidx.glyph_mask(c0, elig); if r != 0 { record_pair_masks(1_u128 << b1, r, st); } }
                            }
                        }
                    }
                }
                if track { let (r, gi) = tr.gidx_ref(reachable, &gidx); let m = lig_reach_mask(subs, r, gi)?; tr.ns |= m; }
            }
            SubstitutionSubtables::Contextual(subs) => {
                let prev = st.gsub_nested.len();
                for sub in subs.iter() { cold::audit_seq(&sub.ok()?, GlyphSets::Multi(reachable), &gidx, skips, &mut audit_nested, st)?; }
                if track && !st.nested_unsafe && !st.any_skip_non_marks { tr.apply_nested(&lookups, &st.gsub_nested[prev..], reachable, Some(&gidx), is_mark)?; }
            }
            SubstitutionSubtables::ChainContextual(subs) => {
                let empty = lookup.lookup_flag().is_empty();
                let (has_ign, seq_gt0, over) = if track { scan_chain_nested(subs, &mut nested)? } else { (empty, false, false) };
                if has_ign && empty {
                    let (mut back, fwd) = (IgnoreTrack::default(), tr.reach.as_deref().unwrap_or(reachable));
                    let fwd_gi = if tr.reach.is_some() { tr.gidx.as_ref() } else { Some(&gidx) };
                    let grew = track && !over && back.apply_nested(&lookups, &nested, fwd, fwd_gi, is_mark)?;
                    let ok = track && !seq_gt0 && !over && !back.poison && back.ns == 0 && back.in_excl == 0;
                    let mut ign = cold::IgnoreCtx { orig: reachable, fwd, back: if ok { back.reach.as_deref().unwrap_or(fwd) } else { fwd }, in_excl: if ok { tr.in_excl } else { u128::MAX }, excl: tr.ns, raw_ign: &mut tr.raw_ign, bits: 0, seen: false };
                    for sub in subs.iter() { cold::audit_chained(&sub.ok()?, GlyphSets::Multi(reachable), &gidx, skips, Some(&mut ign), &mut audit_nested, st)?; }
                    if ok && ign.seen { st.ignore_neighbor_unsafe |= tr.ns; }
                    if grew { tr.reach = back.reach; tr.gidx = back.gidx; }
                    if track { tr.ns |= back.ns; tr.in_excl |= back.in_excl; tr.poison |= over || back.poison; }
                } else {
                    for sub in subs.iter() { cold::audit_chained(&sub.ok()?, GlyphSets::Multi(reachable), &gidx, skips, None, &mut audit_nested, st)?; }
                    if track && !st.nested_unsafe && !st.any_skip_non_marks { tr.poison |= over; if !tr.poison { tr.apply_nested(&lookups, &nested, reachable, Some(&gidx), is_mark)?; } }
                }
            }
            SubstitutionSubtables::Reverse(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?; let cov = sub.coverage();
                    bump_u8(&mut st.max_back, sub.backtrack_coverages().len());
                    bump_u8(&mut st.max_look, sub.lookahead_coverages().len());
                    if track { let m = tr.gidx_ref(reachable, &gidx).1.covered_mask(&cov, ALL_AUDITED_MASK); tr.ns |= m; tr.in_excl |= m; }
                    let in0 = gidx.covered_mask(&cov, st.eligible);
                    if in0 == 0 { continue; }
                    audit_rule_masks(in0, sub.backtrack_coverages().iter().map(|c| c.map(|cov| gidx.covered_mask(&cov, ALL_AUDITED_MASK))), std::iter::empty(), sub.lookahead_coverages().iter().map(|c| c.map(|cov| gidx.covered_mask(&cov, ALL_AUDITED_MASK))), skips, st)?;
                }
            }
        }
    }
    st.gsub_active = active;
    Some(Some(gidx))
}

#[derive(Clone, Copy)]
pub(super) struct GposVar<'a> {
    pub has_nonzero_coords: bool,
    pub ivs: Option<ItemVariationStore<'a>>,
    pub coords: &'a [F2Dot14],
    pub region_scalars: Option<&'a [f32]>,
}

impl GposVar<'_> {
    #[inline]
    pub(super) fn compute_delta(self, outer: u16, inner: u16) -> Option<f32> {
        let ivs = self.ivs?;
        Some(match self.region_scalars {
            Some(scalars) => ivs.compute_delta_with_scalars(outer, inner, scalars),
            None => ivs.compute_delta(outer, inner, self.coords),
        })
    }
}

fn record_pair(
    s1: usize, s2: usize, val1: ValueRecord, var_x_adv: f32,
    eligible: &mut u128, advances: &mut [f32], pair_first_mask: &mut u128,
) -> bool {
    if val1.x_placement != 0 || val1.y_placement != 0 { return true; }
    let step = f32::from(val1.x_advance) + var_x_adv;
    if !step.is_finite() { return true; }
    if step != 0.0 {
        if s1 >= ASCII_COUNT { return true; }
        if s2 >= ASCII_COUNT { *eligible &= !(1_u128 << slot_to_byte(s2)); }
        else {
            let next = advances[s1 * ASCII_COUNT + s2] + step;
            if !next.is_finite() { return true; }
            advances[s1 * ASCII_COUNT + s2] = next;
            *pair_first_mask |= ASCII_BIT_LUT[usize::from(slot_to_byte(s1))];
        }
    }
    false
}

pub(super) struct ResolvedGpos {
    pub(super) active: Vec<u16>,
    pub(super) has_optional_kern: bool,
    pub(super) has_any_kern: bool,
    pub(super) has_alt_rvrn: bool,
}

/// Returns the mask of audited bytes whose single-glyph `slot_gid` is touched by any active
/// `SinglePos`, `Contextual`, or `ChainContextual` `GPOS` subtable (so a cached probe must
/// re-shape those slots when variation coordinates change).
#[inline]
pub(super) fn probe_gpos_reprobe_mask<const N: usize>(
    gpos: &Gpos<'_>, active: &[u16], slot_gid: &[GlyphId; N], tok: fn(usize) -> u8, all_mask: u128,
) -> Option<u128> {
    cold::probe_gpos_reprobe_mask_inner(gpos, active, slot_gid, tok, all_mask)
}

/// Returns the bitmask of `cmap_gids` slots that could be altered or positioned by any scheduled
/// single-glyph `GSUB` or `GPOS` lookup in `plan` (with empty outer context), or `None` on malformed
/// subtables (caller fails closed by probing all slots).
#[inline]
pub(super) fn single_glyph_probe_mask<const N: usize>(
    plan: &rune_font::ShapePlan, gsub: Option<&Gsub<'_>>, gpos: Option<&Gpos<'_>>,
    cmap_gids: &[GlyphId; N], tok: fn(usize) -> u8, all_mask: u128,
) -> Option<u128> {
    cold::single_glyph_probe_mask_inner(plan, gsub, gpos, cmap_gids, tok, all_mask)
}

pub(super) fn resolve_gpos_active(
    gpos: &Gpos<'_>,
    active_tags: &[Tag],
    has_language: bool,
) -> Option<ResolvedGpos> {
    if gpos.has_feature_variations() { return None; }
    let Some(script) = select_latin(&gpos.script_list().ok()?)? else {
        return Some(ResolvedGpos { active: Vec::new(), has_optional_kern: false, has_any_kern: false, has_alt_rvrn: false });
    };
    let (fl, lookups) = (gpos.feature_list().ok()?, gpos.lookup_list().ok()?);
    let dflt = match select_default_lang_sys(&script)? {
        Some(ls) => {
            let res = lang_sys_lookups(&ls, &fl, active_tags)?;
            if res.has_rvrn_lookups { return None; }
            res
        }
        None => LangSysResult { lookups: Vec::new(), has_optional_kern: false, has_any_kern: false, has_rvrn_lookups: false },
    };
    let is_pair = |idx: u16| -> Option<bool> { Some(matches!(lookups.get(usize::from(idx)).ok()?.subtables().ok()?, PositionSubtables::Pair(_))) };
    let mut active = dflt.lookups.clone();
    let mut has_any_kern = dflt.has_any_kern;
    let mut has_alt_rvrn = false;
    if has_language && script.lang_sys_count() > 0 {
        let mut dflt_pair = Vec::new();
        for &i in &dflt.lookups { if is_pair(i)? { dflt_pair.push(i); } }
        let mut check_alt = |ls: &LangSys<'_>| -> Option<()> {
            let res = lang_sys_lookups(ls, &fl, active_tags)?;
            has_any_kern |= res.has_any_kern;
            has_alt_rvrn |= res.has_rvrn_lookups;
            if res.has_optional_kern != dflt.has_optional_kern { return None; }
            let mut ls_pair = Vec::new();
            for &i in &res.lookups { if is_pair(i)? { ls_pair.push(i); } else { active.push(i); } }
            if ls_pair != dflt_pair { return None; }
            Some(())
        };
        for rec in script.lang_sys_records() { check_alt(&rec.lang_sys().ok()?)?; }
        if let Some(base_dflt) = script.default_lang_sys().ok()? { check_alt(&base_dflt)?; }
        rune_core::sort::small_sort_unstable_by(&mut active, |a, b| a < b);
        active.dedup();
    }
    Some(ResolvedGpos { active, has_optional_kern: dflt.has_optional_kern, has_any_kern, has_alt_rvrn })
}

struct PairEnv<'a, 'b> {
    var: GposVar<'a>,
    slot_gid: &'b [GlyphId; TOTAL_SLOTS],
    gidx: &'b GlyphIndex,
}

struct PairMut<'a> {
    matched: &'a mut [u128],
    eligible: &'a mut u128,
    advances: &'a mut [f32],
    pair_first_mask: &'a mut u128,
    recorder: Option<&'a mut PairRecorder>,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn audit_gpos_lookups(
    gpos: &Gpos<'_>,
    active: Vec<u16>,
    var: GposVar<'_>,
    slot_gid: &[GlyphId; TOTAL_SLOTS],
    base_x_advance: &[i32; ASCII_COUNT],
    st: &mut AuditState,
    mut rec: Option<&mut PairRecorder>,
) -> Option<(u128, u128)> {
    if active.is_empty() { return Some((st.eligible, 0)); }
    let lookups = gpos.lookup_list().ok()?;
    let gidx = GlyphIndex::from_sets(slot_gid.as_chunks::<1>().0, slot_to_byte);
    let pair_env = PairEnv { var, slot_gid, gidx: &gidx };
    let mut by_gid: Option<SlotByGid> = None;
    let (mut var_single_mask, mut pair_first_mask) = (0_u128, 0_u128);
    for &idx in &active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = lookup.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS)
            || lookup.lookup_flag().contains(LookupFlag::IGNORE_LIGATURES);
        if skips { st.any_skip_non_marks = true; }
        match lookup.subtables().ok()? {
            PositionSubtables::Single(subs) if var.has_nonzero_coords => {
                cold::audit_gpos_var_single(subs, var, slot_gid, st.eligible, st.pair_advances.is_some(), &mut var_single_mask)?;
            }
            PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(subs) if !skips => {
                let advs = st.pair_advances.get_or_insert_with(|| {
                    let mut v = Vec::with_capacity(ASCII_COUNT * ASCII_COUNT);
                    for &base in base_x_advance { v.resize(v.len() + ASCII_COUNT, base as f32); }
                    v
                });
                let mut matched = vec![0_u128; TOTAL_SLOTS];
                for sub in subs.iter() {
                    let mut pair_st = PairMut {
                        matched: &mut matched, eligible: &mut st.eligible, advances: advs,
                        pair_first_mask: &mut pair_first_mask, recorder: rec.as_deref_mut(),
                    };
                    match sub.ok()? {
                        PairPos::Format1(f1) => cold::audit_pair_format1(f1, &pair_env, &mut by_gid, &mut pair_st)?,
                        PairPos::Format2(f2) => audit_pair_format2(f2, &pair_env, &mut pair_st)?,
                    }
                }
            }
            PositionSubtables::Contextual(subs) => {
                cold::audit_gpos_contextual(subs, &lookups, slot_gid, &gidx, skips, st)?;
            }
            PositionSubtables::ChainContextual(subs) => {
                cold::audit_gpos_chain_contextual(subs, &lookups, slot_gid, &gidx, skips, st)?;
            }
            other => cold::drop_gpos_covs(other, &gidx, &mut st.eligible)?,
        }
    }
    // Evict paired bytes whose probe-rounded or post-pair SinglePos advance could skew f32 rounding.
    let eligible_after_loop = st.eligible;
    st.eligible &= !(var_single_mask & pair_first_mask);
    st.pair_dirty_rows |= pair_first_mask;
    st.gpos_active = active;
    Some((eligible_after_loop, var_single_mask))
}

#[inline]
pub(super) fn pair_vf_mode(vf1: ValueFormat, vf2: ValueFormat, var: GposVar<'_>) -> (bool, bool) {
    if !vf2.is_empty() { return (true, false); }
    if var.has_nonzero_coords && vf1.intersects(ValueFormat::ANY_DEVICE_OR_VARIDX) {
        const ALLOWED: u16 = ValueFormat::X_ADVANCE.bits() | ValueFormat::X_ADVANCE_DEVICE.bits();
        let ok = var.ivs.is_some() && (vf1.bits() & !ALLOWED) == 0;
        return (!ok, ok);
    }
    (false, false)
}

#[inline]
pub(super) fn resolve_var_x_advance_idx(
    parent: &[u8],
    offset: u16,
    var: GposVar<'_>,
    non_finite: &mut Option<bool>,
) -> Option<(f32, Option<(u16, u16)>)> {
    if offset == 0 { return Some((0.0, None)); }
    match parse_device_table(parent, offset).ok()? {
        None => Some((0.0, None)),
        Some(DeviceOrVariationIndex::VariationIndex { outer, inner }) => {
            let d = var.compute_delta(outer, inner)?;
            if d.is_finite() {
                Some((d, Some((outer, inner))))
            } else {
                *non_finite = Some(true);
                None
            }
        }
        Some(DeviceOrVariationIndex::Device { .. }) => None,
    }
}

#[inline(never)]
fn audit_pair_format2(
    f2: PairPosFormat2<'_>,
    env: &PairEnv<'_, '_>,
    out: &mut PairMut<'_>,
) -> Option<()> {
    let cov = f2.coverage();
    let cov_m = env.gidx.covered_mask(&cov, *out.eligible);
    if cov_m == 0 { return Some(()); }
    let (bad, has_var) = pair_vf_mode(f2.value_format1(), f2.value_format2(), env.var);
    if bad { *out.eligible &= !cov_m; return Some(()); }
    let parent = f2.data();
    let (cd1, cd2) = (f2.class_def1(), f2.class_def2());
    let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
    let mut slot_c2 = [0_u16; TOTAL_SLOTS];
    for (s, &g) in env.slot_gid.iter().enumerate() {
        if has_byte(*out.eligible, slot_to_byte(s)) { slot_c2[s] = cd2.get(g); }
    }
    let mut pair_cache: [Option<(u32, ValueRecord, f32, Option<(u16, u16)>)>; 256] = [None; 256];
    for (s1, &g1) in env.slot_gid.iter().enumerate() {
        let b1 = slot_to_byte(s1);
        if !has_byte(cov_m, b1) || !has_byte(*out.eligible, b1) { continue; }
        let c1 = cd1.get(g1);
        if c1 >= c1_count { return None; }
        let mut row_matched = out.matched[s1];
        let pending = *out.eligible & !row_matched;
        if pending == 0 { continue; }
        for (s2, &c2) in slot_c2.iter().enumerate() {
            let bit2 = ASCII_BIT_LUT[usize::from(slot_to_byte(s2))];
            if (pending & bit2) == 0 { continue; }
            if c2 >= c2_count { return None; }
            let ckey = (u32::from(c1) << 16) | u32::from(c2);
            let ch = (usize::from(c1).wrapping_mul(131) ^ usize::from(c2)) & 255;
            let (val1, vd, vidx) = match pair_cache[ch] {
                Some((k, v, d, vi)) if k == ckey => (v, d, vi),
                _ => {
                    let [val1, _] = f2.values(c1, c2).ok()?;
                    let mut nf = None;
                    let Some((vd, vidx)) = (if has_var { resolve_var_x_advance_idx(parent, val1.x_advance_device, env.var, &mut nf) } else { Some((0.0, None)) }) else {
                        if nf.is_some() && let Some(r) = out.recorder.as_deref_mut() { r.cacheable = false; }
                        *out.eligible &= !(1_u128 << b1); break;
                    };
                    pair_cache[ch] = Some((ckey, val1, vd, vidx));
                    (val1, vd, vidx)
                }
            };
            row_matched |= bit2;
            if record_pair(s1, s2, val1, vd, out.eligible, out.advances, out.pair_first_mask) {
                if val1.x_placement == 0 && val1.y_placement == 0
                    && let Some(r) = out.recorder.as_deref_mut()
                {
                    r.cacheable = false;
                }
                *out.eligible &= !(1_u128 << b1); break;
            }
            if let Some(r) = out.recorder.as_deref_mut() {
                r.record(s1, s2, val1.x_advance, vidx);
            }
        }
        out.matched[s1] = row_matched;
    }
    Some(())
}
