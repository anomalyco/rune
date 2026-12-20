//! Fail-closed OpenType `GSUB` / `GPOS` / legacy `kern` static auditor over `rune_font::audit`.

#![forbid(unsafe_code)]

use rune_font::audit::{
    ChainedSequenceContext, ChainedSequenceContextFormat3, Coverage, DeviceOrVariationIndex,
    FeatureList, Gpos, Gsub, GsubLookupList, KernSubtableKind, LangSys, LigatureSubst, LookupFlag,
    PairPos, PositionSubtables, Script, ScriptList, SeqLookupArray, SequenceContext, SingleSubst,
    SubstitutionSubtables, Subtables, ValueFormat, ValueRecord, parse_device_table,
};
use rune_font::{F2Dot14, Feature, FontError, FontRef, GlyphId, ItemVariationStore, Tag, tags};

use super::context::{
    ContextRule, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, compute_adj_mask, push_ignore_rule,
    push_or_merge_rule,
};
use super::face_cache::PairRecorder;
use super::index::{ClassMasks, GlyphIndex, SlotByGid, SlotReach};
use super::{ALL_AUDITED_MASK, ASCII_COUNT, PRINTABLE_MASK, TOTAL_SLOTS, has_byte, slot_to_byte};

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
            context_rules: Vec::new(), ignore_rules: Vec::new(), pair_advances: None,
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

pub(super) fn check_legacy_kern(font: &FontRef<'_>) -> Option<bool> {
    let mut has_horiz = false;
    if let Some(kern) = font.kern().ok()? {
        for sub in kern.subtables() {
            let sub = sub.ok()?;
            if sub.is_state_machine() || sub.is_cross_stream() || sub.is_variable() { return None; }
            if sub.is_horizontal() {
                if !matches!(sub.kind(), Ok(KernSubtableKind::Format0(_))) { return None; }
                has_horiz = true;
            }
        }
    }
    Some(has_horiz)
}

pub(super) fn audit_legacy_kern_pairs(font: &FontRef<'_>, slot_gid: &[GlyphId; TOTAL_SLOTS], st: &mut AuditState) -> Option<()> {
    let kern = font.kern().ok()??;
    for sub in kern.subtables() {
        let sub = sub.ok()?;
        if !sub.is_horizontal() { continue; }
        let KernSubtableKind::Format0(f0) = sub.kind().ok()? else { return None };
        for (s1, &g1) in slot_gid.iter().enumerate() {
            let b1 = slot_to_byte(s1);
            if !has_byte(st.eligible, b1) { continue; }
            for (s2, &g2) in slot_gid.iter().enumerate() {
                let b2 = slot_to_byte(s2);
                if has_byte(st.eligible, b2) && f0.kerning(g1, g2).is_some_and(|d| d != 0) {
                    if s2 >= ASCII_COUNT { st.eligible &= !(1_u128 << b2); }
                    else if s1 >= ASCII_COUNT { st.eligible &= !(1_u128 << b1); }
                    else { st.fallback_next_mask[s1] |= 1_u128 << b2; }
                }
            }
        }
    }
    Some(())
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

fn audit_seq(
    ctx: &SequenceContext<'_>, sets: GlyphSets<'_>, idx: &GlyphIndex, skips: bool,
    audit_nested: &mut dyn FnMut(SeqLookupArray<'_>, &mut AuditState) -> Option<()>, st: &mut AuditState,
) -> Option<()> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let rsets = f1.seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                for &g in sets.get(slot) {
                    if !has_byte(st.eligible, b) { break; }
                    let Some(ci) = cov.get(g) else { continue };
                    let Some(rs) = rsets.get(usize::from(ci)).ok()? else { continue };
                    for rule in rs.seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(1_u128 << b, std::iter::empty(), rule.input_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, elig))), std::iter::empty(), skips, st)?;
                    }
                }
            }
        }
        SequenceContext::Format2(f2) => {
            let rsets = f2.class_seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            let cd = f2.class_def();
            let cm = ClassMasks::build(idx, &cd, st.eligible);
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                let slice = sets.get(slot);
                for &g in slice {
                    if !has_byte(st.eligible, b) { break; }
                    if slice.len() > 1 && cov.get(g).is_none() { continue; }
                    let Some(rs) = rsets.get(usize::from(cd.get(g))).ok()? else { continue };
                    for rule in rs.class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(1_u128 << b, std::iter::empty(), rule.input_sequence().iter().map(|c| Ok(cm.mask(c, elig))), std::iter::empty(), skips, st)?;
                    }
                }
            }
        }
        SequenceContext::Format3(f3) => {
            bump_u8(&mut st.max_input_tail, f3.coverages().len().saturating_sub(1));
            audit_nested(f3.seq_lookup_records(), st)?;
            if f3.seq_lookup_records().is_empty() { return Some(()); }
            let mut it = f3.coverages().iter();
            let in0 = idx.covered_mask(&it.next()?.ok()?, st.eligible);
            if in0 == 0 { return Some(()); }
            let elig = st.eligible;
            audit_rule_masks(in0, std::iter::empty(), it.map(|c| c.map(|cov| idx.covered_mask(&cov, elig))), std::iter::empty(), skips, st)?;
        }
    }
    Some(())
}

/// Forward/backtrack reachability for `ignore sub` recording within one `ChainContextual` lookup.
struct IgnoreCtx<'a> { orig: &'a [SlotReach], fwd: &'a [SlotReach], back: &'a [SlotReach], in_excl: u128, excl: u128, raw_ign: &'a mut Vec<ContextRule>, bits: u32, seen: bool }
fn exact_printable_mask(cov: &Coverage<'_>, sets: &[SlotReach], elig: u128) -> u128 {
    if cov.is_empty() || elig == 0 { return 0; }
    let mut mask = 0_u128;
    for (slot, slice) in sets.iter().enumerate().take(ASCII_COUNT) {
        let b = slot_to_byte(slot);
        if has_byte(elig, b) && !slice.is_empty() && slice.iter().all(|&g| cov.contains(g)) { mask |= 1_u128 << b; }
    }
    mask
}
fn fill_exact_masks<'a>(dst: &mut [u128], raw_dst: &mut [u128], covs: impl Iterator<Item = Result<Coverage<'a>, FontError>>, ign: &IgnoreCtx<'_>, is_back: bool, base: u128, dropped: &mut u128) -> Option<bool> {
    let (sets, elig, mut ok) = (if is_back { ign.back } else { ign.fwd }, base & !ign.excl, true);
    for ((d, rd), c) in dst.iter_mut().zip(raw_dst.iter_mut()).zip(covs) {
        let cov = c.ok()?; *rd = exact_printable_mask(&cov, ign.orig, base); if *rd == 0 { return None; }
        *d = exact_printable_mask(&cov, sets, elig); *dropped |= *rd & !*d; ok &= *d != 0;
    }
    Some(ok)
}
fn record_chained_ignore(f3: &ChainedSequenceContextFormat3<'_>, ign: &mut IgnoreCtx<'_>, st: &mut AuditState) {
    let (backs, inputs, looks) = (f3.backtrack_coverages(), f3.input_coverages(), f3.lookahead_coverages());
    if inputs.len() != 1 || backs.len() > MAX_CTX_BACK || looks.len() > MAX_CTX_LOOK { return; }
    let (base, Some(Ok(in_cov))) = (st.eligible & PRINTABLE_MASK, inputs.iter().next()) else { return };
    let raw_in = exact_printable_mask(&in_cov, ign.orig, base); if raw_in == 0 { return; }
    let (mut back, mut look, mut raw_b, mut raw_l, mut drop_nb) = ([0_u128; MAX_CTX_BACK], [0_u128; MAX_CTX_LOOK], [0_u128; MAX_CTX_BACK], [0_u128; MAX_CTX_LOOK], 0_u128);
    let (Some(b_ok), Some(l_ok)) = (fill_exact_masks(&mut back, &mut raw_b, backs.iter(), ign, true, base, &mut drop_nb), fill_exact_masks(&mut look, &mut raw_l, looks.iter(), ign, false, base, &mut drop_nb)) else { return };
    let raw_rule = ContextRule { in0: raw_in, adj_mask: 0, back_len: backs.len() as u8, rest_len: 0, look_len: looks.len() as u8, ignore_mask: 0, back: raw_b, rest: [0; MAX_CTX_REST], look: raw_l };
    let (raw_ok, in0) = (push_ignore_rule(ign.raw_ign, raw_rule).is_some(), exact_printable_mask(&in_cov, ign.fwd, base & !ign.in_excl));
    ign.seen |= raw_ok;
    if !raw_ok || in0 == 0 { st.ignore_anchor_unsafe |= raw_in; return; }
    st.ignore_anchor_unsafe |= raw_in & !in0; st.ignore_neighbor_unsafe |= drop_nb;
    if b_ok && l_ok && let Some(bit) = push_ignore_rule(&mut st.ignore_rules, ContextRule { in0, back, look, ..raw_rule }) { ign.bits |= bit; }
}

fn audit_chained(
    ctx: &ChainedSequenceContext<'_>, sets: GlyphSets<'_>, idx: &GlyphIndex, skips: bool,
    ignore: Option<&mut IgnoreCtx<'_>>,
    audit_nested: &mut dyn FnMut(SeqLookupArray<'_>, &mut AuditState) -> Option<()>, st: &mut AuditState,
) -> Option<()> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let rsets = f1.chained_seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.chained_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                for &g in sets.get(slot) {
                    if !has_byte(st.eligible, b) { break; }
                    let Some(ci) = cov.get(g) else { continue };
                    let Some(rs) = rsets.get(usize::from(ci)).ok()? else { continue };
                    for rule in rs.chained_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(
                            1_u128 << b,
                            rule.backtrack_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, ALL_AUDITED_MASK))),
                            rule.input_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, elig))),
                            rule.lookahead_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, ALL_AUDITED_MASK))),
                            skips, st,
                        )?;
                    }
                }
            }
        }
        ChainedSequenceContext::Format2(f2) => {
            let rsets = f2.chained_class_seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.chained_class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            let (bcd, icd, lcd) = (f2.backtrack_class_def(), f2.input_class_def(), f2.lookahead_class_def());
            let bcm = ClassMasks::build(idx, &bcd, ALL_AUDITED_MASK);
            let icm = ClassMasks::build(idx, &icd, st.eligible);
            let lcm = ClassMasks::build(idx, &lcd, ALL_AUDITED_MASK);
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                let slice = sets.get(slot);
                for &g in slice {
                    if !has_byte(st.eligible, b) { break; }
                    if slice.len() > 1 && cov.get(g).is_none() { continue; }
                    let Some(rs) = rsets.get(usize::from(icd.get(g))).ok()? else { continue };
                    for rule in rs.chained_class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(
                            1_u128 << b,
                            rule.backtrack_sequence().iter().map(|c| Ok(bcm.mask(c, ALL_AUDITED_MASK))),
                            rule.input_sequence().iter().map(|c| Ok(icm.mask(c, elig))),
                            rule.lookahead_sequence().iter().map(|c| Ok(lcm.mask(c, ALL_AUDITED_MASK))),
                            skips, st,
                        )?;
                    }
                }
            }
        }
        ChainedSequenceContext::Format3(f3) => {
            bump_u8(&mut st.max_back, f3.backtrack_coverages().len());
            bump_u8(&mut st.max_input_tail, f3.input_coverages().len().saturating_sub(1));
            bump_u8(&mut st.max_look, f3.lookahead_coverages().len());
            audit_nested(f3.seq_lookup_records(), st)?;
            if f3.seq_lookup_records().is_empty() {
                if let Some(ign) = ignore { record_chained_ignore(f3, ign, st); }
                return Some(());
            }
            let mut it = f3.input_coverages().iter();
            let in0 = idx.covered_mask(&it.next()?.ok()?, st.eligible);
            if in0 == 0 { return Some(()); }
            let elig = st.eligible;
            audit_rule_masks_inner(in0, &mut f3.backtrack_coverages().iter().map(|c| c.map(|cov| idx.covered_mask(&cov, ALL_AUDITED_MASK))), &mut it.map(|c| c.map(|cov| idx.covered_mask(&cov, elig))), &mut f3.lookahead_coverages().iter().map(|c| c.map(|cov| idx.covered_mask(&cov, ALL_AUDITED_MASK))), skips, ignore.and_then(|ign| ign.seen.then_some(ign.bits)), st)?;
        }
    }
    Some(())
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
                for sub in subs.iter() { audit_seq(&sub.ok()?, GlyphSets::Multi(reachable), &gidx, skips, &mut audit_nested, st)?; }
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
                    let mut ign = IgnoreCtx { orig: reachable, fwd, back: if ok { back.reach.as_deref().unwrap_or(fwd) } else { fwd }, in_excl: if ok { tr.in_excl } else { u128::MAX }, excl: tr.ns, raw_ign: &mut tr.raw_ign, bits: 0, seen: false };
                    for sub in subs.iter() { audit_chained(&sub.ok()?, GlyphSets::Multi(reachable), &gidx, skips, Some(&mut ign), &mut audit_nested, st)?; }
                    if ok && ign.seen { st.ignore_neighbor_unsafe |= tr.ns; }
                    if grew { tr.reach = back.reach; tr.gidx = back.gidx; }
                    if track { tr.ns |= back.ns; tr.in_excl |= back.in_excl; tr.poison |= over || back.poison; }
                } else {
                    for sub in subs.iter() { audit_chained(&sub.ok()?, GlyphSets::Multi(reachable), &gidx, skips, None, &mut audit_nested, st)?; }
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
pub(super) struct GposVar<'a> { pub has_nonzero_coords: bool, pub ivs: Option<ItemVariationStore<'a>>, pub coords: &'a [F2Dot14] }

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
            *pair_first_mask |= 1_u128 << slot_to_byte(s1);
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

/// Single-glyph `GSUB` initial operation budget (`input_len * 1024 + MAX_LOOKUP_OPS` at
/// `input_len == 1`, matching `rune_font::ot::shape::ShapePlan::shape_slots`).
const SINGLE_GLYPH_GSUB_BUDGET: u32 = 1024 + 65_536;
const MAX_GSUB_NESTING_DEPTH: usize = 64;
const MAX_GSUB_BUDGET_MEMO: usize = 1024;

fn ctx_nested_ops(
    lookups: &rune_font::audit::GsubLookupList<'_>,
    records: SeqLookupArray<'_>,
    depth: usize,
    memo: &mut Vec<(u16, u32)>,
) -> Option<u32> {
    let mut total = 0_u32;
    for rec in records.iter() {
        total = total.checked_add(1)?;
        let cost = gsub_lookup_max_ops(lookups, rec.lookup_list_index(), depth + 1, memo)?;
        total = total.checked_add(cost)?;
        if total >= SINGLE_GLYPH_GSUB_BUDGET {
            return None;
        }
    }
    Some(total)
}

/// Conservative upper bound on `GSUB` budget operations consumed by lookup `idx` on a 1-glyph
/// buffer with empty `OuterContext`. Returns `None` if a `Multiple` substitution could expand the
/// buffer past 1 glyph, recursion hits `MAX_GSUB_NESTING_DEPTH`, a subtable is malformed, or the
/// bound reaches `SINGLE_GLYPH_GSUB_BUDGET`.
fn gsub_lookup_max_ops(
    lookups: &rune_font::audit::GsubLookupList<'_>,
    idx: u16,
    depth: usize,
    memo: &mut Vec<(u16, u32)>,
) -> Option<u32> {
    if depth >= MAX_GSUB_NESTING_DEPTH {
        return None;
    }
    // Safe across depths: a shallower call's bound is an upper bound at any deeper depth (which
    // can only stop earlier at `MAX_GSUB_NESTING_DEPTH`), and `None` results are never cached.
    if let Some(&(_, cached)) = memo.iter().find(|&&(k, _)| k == idx) {
        return Some(cached);
    }
    let lookup = lookups.get(usize::from(idx)).ok()?;
    let mut total = 0_u32;
    match lookup.subtables().ok()? {
        // Conservative: an `EmptyExtension` lookup can carry multiple empty subtable entries.
        SubstitutionSubtables::EmptyExtension => return None,
        SubstitutionSubtables::Single(subs) => {
            total = u32::try_from(subs.iter().count()).ok()?;
        }
        SubstitutionSubtables::Alternate(subs) => {
            total = u32::try_from(subs.iter().count()).ok()?;
        }
        SubstitutionSubtables::Reverse(subs) => {
            total = u32::try_from(subs.iter().count()).ok()?;
        }
        SubstitutionSubtables::Multiple(_) => return None,
        SubstitutionSubtables::Ligature(subs) => {
            for sub in subs.iter() {
                let mut max_ligs = 0_u32;
                for lset in sub.ok()?.ligature_sets().iter() {
                    max_ligs = max_ligs.max(u32::try_from(lset.ok()?.ligatures().len()).ok()?);
                }
                total = total.checked_add(1)?.checked_add(max_ligs)?;
                if total >= SINGLE_GLYPH_GSUB_BUDGET {
                    return None;
                }
            }
        }
        SubstitutionSubtables::Contextual(subs) => {
            for sub in subs.iter() {
                total = total.checked_add(1)?;
                let mut sub_max = 0_u32;
                match sub.ok()? {
                    SequenceContext::Format1(f1) => {
                        for rs in f1.seq_rule_sets().iter() {
                            let Some(rs) = rs.ok()? else { continue };
                            let mut set_cost = 0_u32;
                            for rule in rs.seq_rules().iter() {
                                let rule = rule.ok()?;
                                set_cost = set_cost.checked_add(1)?;
                                if rule.input_sequence().is_empty() {
                                    let nested = ctx_nested_ops(lookups, rule.seq_lookup_records(), depth, memo)?;
                                    set_cost = set_cost.checked_add(nested)?;
                                }
                                if set_cost >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
                            }
                            sub_max = sub_max.max(set_cost);
                        }
                    }
                    SequenceContext::Format2(f2) => {
                        for rs in f2.class_seq_rule_sets().iter() {
                            let Some(rs) = rs.ok()? else { continue };
                            let mut set_cost = 0_u32;
                            for rule in rs.class_seq_rules().iter() {
                                let rule = rule.ok()?;
                                set_cost = set_cost.checked_add(1)?;
                                if rule.input_sequence().is_empty() {
                                    let nested = ctx_nested_ops(lookups, rule.seq_lookup_records(), depth, memo)?;
                                    set_cost = set_cost.checked_add(nested)?;
                                }
                                if set_cost >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
                            }
                            sub_max = sub_max.max(set_cost);
                        }
                    }
                    SequenceContext::Format3(f3) => {
                        sub_max = 1;
                        if f3.coverages().len() <= 1 {
                            sub_max = sub_max.checked_add(ctx_nested_ops(lookups, f3.seq_lookup_records(), depth, memo)?)?;
                        }
                    }
                }
                total = total.checked_add(sub_max)?;
                if total >= SINGLE_GLYPH_GSUB_BUDGET {
                    return None;
                }
            }
        }
        SubstitutionSubtables::ChainContextual(subs) => {
            for sub in subs.iter() {
                total = total.checked_add(1)?;
                let mut sub_max = 0_u32;
                match sub.ok()? {
                    ChainedSequenceContext::Format1(f1) => {
                        for rs in f1.chained_seq_rule_sets().iter() {
                            let Some(rs) = rs.ok()? else { continue };
                            let mut set_cost = 0_u32;
                            for rule in rs.chained_seq_rules().iter() {
                                let rule = rule.ok()?;
                                set_cost = set_cost.checked_add(1)?;
                                if rule.backtrack_sequence().is_empty()
                                    && rule.input_sequence().is_empty()
                                    && rule.lookahead_sequence().is_empty()
                                {
                                    let nested = ctx_nested_ops(lookups, rule.seq_lookup_records(), depth, memo)?;
                                    set_cost = set_cost.checked_add(nested)?;
                                }
                                if set_cost >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
                            }
                            sub_max = sub_max.max(set_cost);
                        }
                    }
                    ChainedSequenceContext::Format2(f2) => {
                        for rs in f2.chained_class_seq_rule_sets().iter() {
                            let Some(rs) = rs.ok()? else { continue };
                            let mut set_cost = 0_u32;
                            for rule in rs.chained_class_seq_rules().iter() {
                                let rule = rule.ok()?;
                                set_cost = set_cost.checked_add(1)?;
                                if rule.backtrack_sequence().is_empty()
                                    && rule.input_sequence().is_empty()
                                    && rule.lookahead_sequence().is_empty()
                                {
                                    let nested = ctx_nested_ops(lookups, rule.seq_lookup_records(), depth, memo)?;
                                    set_cost = set_cost.checked_add(nested)?;
                                }
                                if set_cost >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
                            }
                            sub_max = sub_max.max(set_cost);
                        }
                    }
                    ChainedSequenceContext::Format3(f3) => {
                        sub_max = 1;
                        if f3.backtrack_coverages().is_empty()
                            && f3.input_coverages().len() <= 1
                            && f3.lookahead_coverages().is_empty()
                        {
                            sub_max = sub_max.checked_add(ctx_nested_ops(lookups, f3.seq_lookup_records(), depth, memo)?)?;
                        }
                    }
                }
                total = total.checked_add(sub_max)?;
                if total >= SINGLE_GLYPH_GSUB_BUDGET {
                    return None;
                }
            }
        }
    }
    if memo.len() >= MAX_GSUB_BUDGET_MEMO {
        return None;
    }
    memo.push((idx, total));
    Some(total)
}

/// Encodes `plan`'s exact resolved `GSUB` and `GPOS` lookup schedules into `out` for probe-cache
/// lookup, returning `Some(has_single_gpos)`. `GSUB` `Ligature` lookups (which cannot match on a
/// 1-glyph buffer because `apply_ligature` requires `comp_count >= 2`) are omitted only when the
/// conservative worst-case 1-glyph `GSUB` budget stays strictly below `SINGLE_GLYPH_GSUB_BUDGET`
/// (and no `Multiple` or `EmptyExtension` lookup is present). Multi-glyph `GPOS` entries are
/// omitted only when the plan schedules zero `Single`/`Contextual`/`ChainContextual` `GPOS` lookups
/// (so skipping them cannot affect any subsequent `GPOS` lookup's budget).
pub(super) fn collect_plan_probe_key(
    plan: &rune_font::ShapePlan,
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    out: &mut Vec<u64>,
) -> Option<bool> {
    out.clear();
    let gs_lookups = match gsub {
        Some(gs) => Some(gs.lookup_list().ok()?),
        None => None,
    };
    let mut gsub_budget_safe = true;
    if let Some(lookups) = gs_lookups.as_ref() {
        let mut memo = Vec::new();
        let mut total = 0_u32;
        for (idx, _, _, _, _) in plan.gsub_plan_entries() {
            let Some(cost) = gsub_lookup_max_ops(lookups, idx, 0, &mut memo) else {
                gsub_budget_safe = false;
                break;
            };
            match total.checked_add(cost) {
                Some(next) if next < SINGLE_GLYPH_GSUB_BUDGET => total = next,
                _ => {
                    gsub_budget_safe = false;
                    break;
                }
            }
        }
    }
    out.push(u64::from(plan.has_rphf()));
    let gsub_count_pos = out.len();
    out.push(0);
    let mut kept_gsub = 0_u64;
    for (idx, value, mask, feat_mask, flags) in plan.gsub_plan_entries() {
        if gsub_budget_safe && let Some(lookups) = gs_lookups.as_ref() {
            let lk = lookups.get(usize::from(idx)).ok()?;
            if matches!(lk.subtables().ok()?, SubstitutionSubtables::Ligature(_)) {
                continue;
            }
        }
        out.push(u64::from(idx) | (u64::from(flags) << 16) | (u64::from(value) << 32));
        out.push(u64::from(mask));
        out.push(feat_mask);
        kept_gsub += 1;
    }
    out[gsub_count_pos] = kept_gsub;

    let gp_lookups = match gpos {
        Some(gp) => Some(gp.lookup_list().ok()?),
        None => None,
    };
    let mut has_single_gpos = false;
    if let Some(lookups) = gp_lookups.as_ref() {
        for (idx, _, _, _, _) in plan.gpos_plan_entries() {
            let lk = lookups.get(usize::from(idx)).ok()?;
            if matches!(
                lk.subtables().ok()?,
                PositionSubtables::Single(_)
                    | PositionSubtables::Contextual(_)
                    | PositionSubtables::ChainContextual(_)
            ) {
                has_single_gpos = true;
                break;
            }
        }
    }
    let gpos_count_pos = out.len();
    out.push(0);
    if has_single_gpos {
        let mut kept_gpos = 0_u64;
        for (idx, value, mask, feat_mask, flags) in plan.gpos_plan_entries() {
            out.push(u64::from(idx) | (u64::from(flags) << 16) | (u64::from(value) << 32));
            out.push(u64::from(mask));
            out.push(feat_mask);
            kept_gpos += 1;
        }
        out[gpos_count_pos] = kept_gpos;
    }
    Some(has_single_gpos)
}

/// Returns the mask of audited bytes whose single-glyph `slot_gid` is touched by any active
/// `SinglePos`, `Contextual`, or `ChainContextual` `GPOS` subtable (so a cached probe must
/// re-shape those slots when variation coordinates change).
#[inline]
pub(super) fn probe_gpos_reprobe_mask<const N: usize>(
    gpos: &Gpos<'_>, active: &[u16], slot_gid: &[GlyphId; N], tok: fn(usize) -> u8, all_mask: u128,
) -> Option<u128> {
    probe_gpos_reprobe_mask_inner(gpos, active, slot_gid, tok, all_mask)
}

#[inline(never)]
fn probe_gpos_reprobe_mask_inner(
    gpos: &Gpos<'_>, active: &[u16], slot_gid: &[GlyphId], tok: fn(usize) -> u8, all_mask: u128,
) -> Option<u128> {
    if active.is_empty() { return Some(0); }
    let lookups = gpos.lookup_list().ok()?;
    let gidx = GlyphIndex::from_sets(slot_gid.as_chunks::<1>().0, tok);
    let mut mask = 0_u128;
    for &idx in active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        match lookup.subtables().ok()? {
            PositionSubtables::Single(subs) => for sub in subs.iter() {
                let sub = sub.ok()?;
                for (s, &g) in slot_gid.iter().enumerate() {
                    if sub.get(g).ok()?.is_some() { mask |= 1_u128 << tok(s); }
                }
            },
            PositionSubtables::Contextual(subs) => for sub in subs.iter() {
                let cov = match sub.ok()? {
                    SequenceContext::Format1(f) => f.coverage(),
                    SequenceContext::Format2(f) => f.coverage(),
                    SequenceContext::Format3(f) => { let Some(c) = f.coverages().iter().next() else { continue }; c.ok()? }
                };
                mask |= gidx.covered_mask(&cov, all_mask);
            },
            PositionSubtables::ChainContextual(subs) => for sub in subs.iter() {
                let cov = match sub.ok()? {
                    ChainedSequenceContext::Format1(f) => f.coverage(),
                    ChainedSequenceContext::Format2(f) => f.coverage(),
                    ChainedSequenceContext::Format3(f) => { let Some(c) = f.input_coverages().iter().next() else { continue }; c.ok()? }
                };
                mask |= gidx.covered_mask(&cov, all_mask);
            },
            _ => {}
        }
    }
    Some(mask)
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
    let mut by_gid: Option<SlotByGid> = None;
    let mut audit_nested = |records: SeqLookupArray<'_>, st: &mut AuditState| -> Option<()> {
        for rec in records.iter() {
            let Ok(sub_l) = lookups.get(usize::from(rec.lookup_list_index())) else { st.nested_unsafe = true; continue; };
            if sub_l.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS) || sub_l.lookup_flag().contains(LookupFlag::IGNORE_LIGATURES) { st.any_skip_non_marks = true; continue; }
            match sub_l.subtables().ok()? {
                PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
                PositionSubtables::Pair(_) => {
                    let reach = usize::from(rec.sequence_index()).saturating_add(1);
                    bump_u8(&mut st.max_look, reach);
                    bump_u8(&mut st.max_input_tail, reach);
                }
                _ => st.nested_unsafe = true,
            }
        }
        Some(())
    };

    let (mut var_single_mask, mut pair_first_mask) = (0_u128, 0_u128);
    for &idx in &active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = lookup.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS) || lookup.lookup_flag().contains(LookupFlag::IGNORE_LIGATURES);
        if skips { st.any_skip_non_marks = true; }
        match lookup.subtables().ok()? {
            PositionSubtables::Single(subs) if var.has_nonzero_coords => {
                let check_adv = var.ivs.is_some() && st.pair_advances.is_some();
                let need = if check_adv { ValueFormat::X_ADVANCE.bits() | ValueFormat::X_ADVANCE_DEVICE.bits() } else { ValueFormat::X_ADVANCE_DEVICE.bits() };
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    if (sub.value_format().bits() & need) == 0 { continue; }
                    for (s, &g) in slot_gid.iter().enumerate() {
                        let b = slot_to_byte(s);
                        if has_byte(st.eligible, b) && sub.get(g).ok()?.is_some_and(|v| v.x_advance_device != 0 || (check_adv && v.x_advance != 0)) { var_single_mask |= 1_u128 << b; }
                    }
                }
            }
            PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(subs) => {
                if skips {
                    for sub in subs.iter() {
                        let cov = sub.ok()?.coverage();
                        st.eligible &= !gidx.covered_mask(&cov, st.eligible);
                    }
                    continue;
                }
                let advs = st.pair_advances.get_or_insert_with(|| {
                    let mut v = Vec::with_capacity(ASCII_COUNT * ASCII_COUNT);
                    for &base in base_x_advance { v.resize(v.len() + ASCII_COUNT, base as f32); }
                    v
                });
                let mut matched = vec![0_u128; TOTAL_SLOTS];
                for sub in subs.iter() { audit_pair_subtable(sub.ok()?, var, slot_gid, &gidx, &mut by_gid, &mut matched, &mut st.eligible, advs, &mut pair_first_mask, rec.as_deref_mut())?; }
            }
            PositionSubtables::Cursive(subs) => { for sub in subs.iter() { st.eligible &= !gidx.covered_mask(&sub.ok()?.coverage(), st.eligible); } }
            PositionSubtables::MarkToBase(subs) => { for sub in subs.iter() { st.eligible &= !gidx.covered_mask(&sub.ok()?.mark_coverage(), st.eligible); } }
            PositionSubtables::MarkToLig(subs) => { for sub in subs.iter() { st.eligible &= !gidx.covered_mask(&sub.ok()?.mark_coverage(), st.eligible); } }
            PositionSubtables::MarkToMark(subs) => { for sub in subs.iter() { st.eligible &= !gidx.covered_mask(&sub.ok()?.mark1_coverage(), st.eligible); } }
            PositionSubtables::Contextual(subs) => { for sub in subs.iter() { audit_seq(&sub.ok()?, GlyphSets::Single(slot_gid), &gidx, skips, &mut audit_nested, st)?; } }
            PositionSubtables::ChainContextual(subs) => { for sub in subs.iter() { audit_chained(&sub.ok()?, GlyphSets::Single(slot_gid), &gidx, skips, None, &mut audit_nested, st)?; } }
        }
    }
    // Evict paired bytes whose probe-rounded or post-pair SinglePos advance could skew f32 rounding.
    let eligible_after_loop = st.eligible;
    st.eligible &= !(var_single_mask & pair_first_mask);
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
            let d = var.ivs?.compute_delta(outer, inner, var.coords);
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

#[allow(clippy::too_many_arguments)]
fn audit_pair_subtable(
    sub: PairPos<'_>, var: GposVar<'_>, slot_gid: &[GlyphId; TOTAL_SLOTS],
    gidx: &GlyphIndex, by_gid: &mut Option<SlotByGid>,
    matched: &mut [u128], eligible: &mut u128, advances: &mut [f32], pair_first_mask: &mut u128,
    mut recorder: Option<&mut PairRecorder>,
) -> Option<()> {
    match sub {
        PairPos::Format1(f1) => {
            let cov = f1.coverage();
            let cov_m = gidx.covered_mask(&cov, *eligible);
            if cov_m == 0 { return Some(()); }
            let (bad, has_var) = pair_vf_mode(f1.value_format1(), f1.value_format2(), var);
            if bad { *eligible &= !cov_m; return Some(()); }
            let lookup: &SlotByGid = by_gid.get_or_insert_with(|| SlotByGid::from_slice(slot_gid));
            for (s1, &g1) in slot_gid.iter().enumerate() {
                let b1 = slot_to_byte(s1);
                if !has_byte(cov_m, b1) || !has_byte(*eligible, b1) { continue; }
                let Some(ci) = cov.get(g1) else { continue };
                let pair_set = f1.pair_set(usize::from(ci)).ok()?;
                let parent = pair_set.data();
                for rec in pair_set.iter() {
                    let hits = lookup.slots(rec.second_glyph);
                    if hits.is_empty() { continue; }
                    let (mut drop_b1, mut var_x_adv) = (false, (!has_var).then_some((0.0_f32, None)));
                    for &(_, s2_u8) in hits {
                        let s2 = usize::from(s2_u8);
                        let b2 = slot_to_byte(s2);
                        if !has_byte(*eligible, b2) || has_byte(matched[s1], b2) { continue; }
                        let mut nf = None;
                        let (vd, vidx) = if let Some(v) = var_x_adv { v }
                        else if let Some(v) = resolve_var_x_advance_idx(parent, rec.value1.x_advance_device, var, &mut nf) { var_x_adv = Some(v); v }
                        else {
                            if nf.is_some() && let Some(r) = recorder.as_deref_mut() { r.cacheable = false; }
                            drop_b1 = true; break;
                        };
                        matched[s1] |= 1_u128 << b2;
                        if record_pair(s1, s2, rec.value1, vd, eligible, advances, pair_first_mask) {
                            if rec.value1.x_placement == 0 && rec.value1.y_placement == 0
                                && let Some(r) = recorder.as_deref_mut()
                            {
                                r.cacheable = false;
                            }
                            drop_b1 = true; break;
                        }
                        if let Some(r) = recorder.as_deref_mut() {
                            r.record(s1, s2, rec.value1.x_advance, vidx);
                        }
                    }
                    if drop_b1 { *eligible &= !(1_u128 << b1); break; }
                }
            }
        }
        PairPos::Format2(f2) => {
            let cov = f2.coverage();
            let cov_m = gidx.covered_mask(&cov, *eligible);
            if cov_m == 0 { return Some(()); }
            let (bad, has_var) = pair_vf_mode(f2.value_format1(), f2.value_format2(), var);
            if bad { *eligible &= !cov_m; return Some(()); }
            let parent = f2.data();
            let (cd1, cd2) = (f2.class_def1(), f2.class_def2());
            let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
            let mut slot_c2 = [0_u16; TOTAL_SLOTS];
            for (s, &g) in slot_gid.iter().enumerate() {
                if has_byte(*eligible, slot_to_byte(s)) { slot_c2[s] = cd2.get(g); }
            }
            let mut pair_cache: [Option<(u32, ValueRecord, f32, Option<(u16, u16)>)>; 256] = [None; 256];
            for (s1, &g1) in slot_gid.iter().enumerate() {
                let b1 = slot_to_byte(s1);
                if !has_byte(cov_m, b1) || !has_byte(*eligible, b1) { continue; }
                let c1 = cd1.get(g1);
                if c1 >= c1_count { return None; }
                for (s2, &c2) in slot_c2.iter().enumerate() {
                    let b2 = slot_to_byte(s2);
                    if !has_byte(*eligible, b2) || has_byte(matched[s1], b2) { continue; }
                    if c2 >= c2_count { return None; }
                    let ckey = (u32::from(c1) << 16) | u32::from(c2);
                    let ch = (usize::from(c1).wrapping_mul(131) ^ usize::from(c2)) & 255;
                    let (val1, vd, vidx) = match pair_cache[ch] {
                        Some((k, v, d, vi)) if k == ckey => (v, d, vi),
                        _ => {
                            let [val1, _] = f2.values(c1, c2).ok()?;
                            let mut nf = None;
                            let Some((vd, vidx)) = (if has_var { resolve_var_x_advance_idx(parent, val1.x_advance_device, var, &mut nf) } else { Some((0.0, None)) }) else {
                                if nf.is_some() && let Some(r) = recorder.as_deref_mut() { r.cacheable = false; }
                                *eligible &= !(1_u128 << b1); break;
                            };
                            pair_cache[ch] = Some((ckey, val1, vd, vidx));
                            (val1, vd, vidx)
                        }
                    };
                    matched[s1] |= 1_u128 << b2;
                    if record_pair(s1, s2, val1, vd, eligible, advances, pair_first_mask) {
                        if val1.x_placement == 0 && val1.y_placement == 0
                            && let Some(r) = recorder.as_deref_mut()
                        {
                            r.cacheable = false;
                        }
                        *eligible &= !(1_u128 << b1); break;
                    }
                    if let Some(r) = recorder.as_deref_mut() {
                        r.record(s1, s2, val1.x_advance, vidx);
                    }
                }
            }
        }
    }
    Some(())
}

/// Collects sorted, deduplicated unconditional (`feat_mask == 0`) lookup indices.
/// Callers guarantee global-only features matching the plan and a 1-glyph buffer with empty outer
/// context, so `RangedPlan::apply_masks` leaves `GlyphInfo::feat_mask == 0` (ranged and automatic
/// `U+2044` `numr`/`dnom`/`frac` lookups cannot fire on a single glyph).
fn plan_lookup_indices(iter: impl Iterator<Item = (u16, u32, u32, u64, u16)>) -> Vec<u16> {
    let mut out: Vec<u16> = iter.filter(|e| e.3 == 0).map(|e| e.0).collect();
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
    out.dedup();
    out
}

fn seq_ctx_single_mask(ctx: &SequenceContext<'_>, gidx: &GlyphIndex, all: u128) -> Option<u128> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let cov = gidx.covered_mask(&f1.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f1.seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                for r in rs.seq_rules().iter() {
                    let r = r.ok()?;
                    if r.input_sequence().is_empty() && !r.seq_lookup_records().is_empty() { return Some(cov); }
                }
            }
            Some(0)
        }
        SequenceContext::Format2(f2) => {
            let cov = gidx.covered_mask(&f2.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f2.class_seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                for r in rs.class_seq_rules().iter() {
                    let r = r.ok()?;
                    if r.input_sequence().is_empty() && !r.seq_lookup_records().is_empty() { return Some(cov); }
                }
            }
            Some(0)
        }
        SequenceContext::Format3(f3) => {
            let covs = f3.coverages();
            if covs.is_empty() { return None; }
            if covs.len() > 1 || f3.seq_lookup_records().is_empty() { return Some(0); }
            Some(gidx.covered_mask(&covs.iter().next()?.ok()?, all))
        }
    }
}

fn chain_ctx_single_mask(ctx: &ChainedSequenceContext<'_>, gidx: &GlyphIndex, all: u128) -> Option<u128> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let cov = gidx.covered_mask(&f1.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f1.chained_seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                for r in rs.chained_seq_rules().iter() {
                    let r = r.ok()?;
                    if r.backtrack_sequence().is_empty() && r.input_sequence().is_empty() && r.lookahead_sequence().is_empty() && !r.seq_lookup_records().is_empty() { return Some(cov); }
                }
            }
            Some(0)
        }
        ChainedSequenceContext::Format2(f2) => {
            let cov = gidx.covered_mask(&f2.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f2.chained_class_seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                for r in rs.chained_class_seq_rules().iter() {
                    let r = r.ok()?;
                    if r.backtrack_sequence().is_empty() && r.input_sequence().is_empty() && r.lookahead_sequence().is_empty() && !r.seq_lookup_records().is_empty() { return Some(cov); }
                }
            }
            Some(0)
        }
        ChainedSequenceContext::Format3(f3) => {
            let ins = f3.input_coverages();
            if ins.is_empty() { return None; }
            if !f3.backtrack_coverages().is_empty() || ins.len() > 1 || !f3.lookahead_coverages().is_empty() || f3.seq_lookup_records().is_empty() { return Some(0); }
            Some(gidx.covered_mask(&ins.iter().next()?.ok()?, all))
        }
    }
}

/// Returns the bitmask of `cmap_gids` slots that could be altered or positioned by any scheduled
/// single-glyph `GSUB` or `GPOS` lookup in `plan` (with empty outer context), or `None` on malformed
/// subtables (caller fails closed by probing all slots).
pub(super) fn single_glyph_probe_mask<const N: usize>(
    plan: &rune_font::ShapePlan, gsub: Option<&Gsub<'_>>, gpos: Option<&Gpos<'_>>,
    cmap_gids: &[GlyphId; N], tok: fn(usize) -> u8, all_mask: u128,
) -> Option<u128> {
    let gs_ids = if gsub.is_some() { plan_lookup_indices(plan.gsub_plan_entries()) } else { Vec::new() };
    let gp_ids = if gpos.is_some() { plan_lookup_indices(plan.gpos_plan_entries()) } else { Vec::new() };
    if gs_ids.is_empty() && gp_ids.is_empty() { return Some(0); }
    let gidx = GlyphIndex::from_sets(cmap_gids.as_chunks::<1>().0, tok);
    let mut mask = 0_u128;
    if let Some(gr) = gsub && !gs_ids.is_empty() {
        let lookups = gr.lookup_list().ok()?;
        for idx in gs_ids {
            match lookups.get(usize::from(idx)).ok()?.subtables().ok()? {
                SubstitutionSubtables::EmptyExtension | SubstitutionSubtables::Ligature(_) => {}
                SubstitutionSubtables::Single(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                SubstitutionSubtables::Multiple(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                SubstitutionSubtables::Alternate(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                SubstitutionSubtables::Contextual(s) => for sub in s.iter() { mask |= seq_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                SubstitutionSubtables::ChainContextual(s) => for sub in s.iter() { mask |= chain_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                SubstitutionSubtables::Reverse(s) => for sub in s.iter() {
                    let sub = sub.ok()?;
                    if sub.backtrack_coverages().is_empty() && sub.lookahead_coverages().is_empty() { mask |= gidx.covered_mask(&sub.coverage(), all_mask); }
                },
            }
            if mask == all_mask { return Some(all_mask); }
        }
    }
    if let Some(gp) = gpos && !gp_ids.is_empty() {
        let lookups = gp.lookup_list().ok()?;
        for idx in gp_ids {
            match lookups.get(usize::from(idx)).ok()?.subtables().ok()? {
                PositionSubtables::Single(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                PositionSubtables::Contextual(s) => for sub in s.iter() { mask |= seq_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                PositionSubtables::ChainContextual(s) => for sub in s.iter() { mask |= chain_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                PositionSubtables::EmptyExtension | PositionSubtables::Pair(_) | PositionSubtables::Cursive(_)
                | PositionSubtables::MarkToBase(_) | PositionSubtables::MarkToLig(_) | PositionSubtables::MarkToMark(_) => {}
            }
            if mask == all_mask { return Some(all_mask); }
        }
    }
    Some(mask)
}
