//! Fail-closed OpenType `GSUB` / `GPOS` / legacy `kern` static auditor over `skrifa::raw`.

#![forbid(unsafe_code)]

use skrifa::raw::tables::gpos::{self, PairPos, PositionSubtables, Value, ValueContext, ValueFormat};
use skrifa::raw::tables::gsub::{self, SingleSubst, SubstitutionSubtables};
use skrifa::raw::tables::kern::SubtableKind;
use skrifa::raw::tables::layout::{
    ChainedSequenceContext, ClassDef, CoverageTable, FeatureList, LangSys, LookupFlag, Script,
    ScriptList, SequenceContext, SequenceLookupRecord,
};
use skrifa::raw::{FontRef, ReadError, TableProvider as _};
use skrifa::{GlyphId, GlyphId16, Tag};

use super::context::{
    ContextRule, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, compute_adj_mask, push_or_merge_rule,
};
use super::{ALL_AUDITED_MASK, ASCII_COUNT, PRINTABLE_MASK, TOTAL_SLOTS, has_byte, slot_to_byte};

pub(super) struct AuditState {
    pub eligible: u128,
    pub ctx_unsafe: u128,
    pub edge_unsafe: u128,
    pub fallback_next_mask: [u128; ASCII_COUNT],
    pub context_rules: Vec<ContextRule>,
    pub pair_deltas: Option<Vec<i32>>,
    pub any_skip_non_marks: bool,
    pub nested_unsafe: bool,
    pub max_back: u8,
    pub max_look: u8,
    pub max_input_tail: u8,
}

impl AuditState {
    pub fn new() -> Self {
        Self {
            eligible: 0, ctx_unsafe: 0, edge_unsafe: 0, fallback_next_mask: [0; ASCII_COUNT],
            context_rules: Vec::new(), pair_deltas: None, any_skip_non_marks: false,
            nested_unsafe: false, max_back: 0, max_look: 0, max_input_tail: 0,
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
    if font.table_data(Tag::new(b"kern")).is_some() {
        for sub in font.kern().ok()?.subtables() {
            let sub = sub.ok()?;
            if sub.is_state_machine() || sub.is_cross_stream() || sub.is_variable() { return None; }
            if sub.is_horizontal() {
                if !matches!(sub.kind(), Ok(SubtableKind::Format0(_))) { return None; }
                has_horiz = true;
            }
        }
    }
    Some(has_horiz)
}

pub(super) fn audit_legacy_kern_pairs(font: &FontRef<'_>, slot_gid: &[GlyphId16; TOTAL_SLOTS], st: &mut AuditState) -> Option<()> {
    for sub in font.kern().ok()?.subtables() {
        let sub = sub.ok()?;
        if !sub.is_horizontal() { continue; }
        let SubtableKind::Format0(f0) = sub.kind().ok()? else { return None };
        for (s1, &g1) in slot_gid.iter().enumerate() {
            let b1 = slot_to_byte(s1);
            if !has_byte(st.eligible, b1) { continue; }
            for (s2, &g2) in slot_gid.iter().enumerate() {
                let b2 = slot_to_byte(s2);
                if has_byte(st.eligible, b2) && f0.kerning(GlyphId::from(g1), GlyphId::from(g2)).is_some_and(|d| d != 0) {
                    if s2 >= ASCII_COUNT { st.eligible &= !(1_u128 << b2); }
                    else if s1 >= ASCII_COUNT { st.eligible &= !(1_u128 << b1); }
                    else { st.fallback_next_mask[s1] |= 1_u128 << b2; }
                }
            }
        }
    }
    Some(())
}

pub(super) fn active_feature_tags(user_features: &[harfrust::Feature]) -> Vec<Tag> {
    let mut tags: Vec<Tag> = [
        b"abvm", b"blwm", b"calt", b"ccmp", b"clig", b"curs", b"dist", b"kern", b"liga", b"locl",
        b"ltra", b"ltrm", b"mark", b"mkmk", b"rand", b"rclt", b"rlig", b"rvrn", b"trak", b"Harf",
        b"HARF", b"Buzz", b"BUZZ",
    ].into_iter().map(Tag::new).collect();
    for feat in user_features {
        if feat.value != 0 {
            if !tags.contains(&feat.tag) { tags.push(feat.tag); }
        } else {
            tags.retain(|&t| t != feat.tag);
        }
    }
    tags
}

struct LangSysResult { lookups: Vec<u16>, has_optional_kern: bool, has_any_kern: bool, has_rvrn_lookups: bool }

fn select_latin<'a>(sl: &ScriptList<'a>) -> Option<Option<Script<'a>>> {
    let Some(sel) = sl.select(&[Tag::new(b"latn")]) else { return Some(None) };
    let rec = sl.script_records().get(usize::from(sel.index))?;
    Some(Some(rec.script(sl.offset_data()).ok()?))
}

fn select_default_lang_sys<'a>(script: &Script<'a>) -> Option<Option<LangSys<'a>>> {
    if let Some(idx) = script.lang_sys_index_for_tag(Tag::new(b"dflt")) {
        let rec = script.lang_sys_records().get(usize::from(idx))?;
        return Some(Some(rec.lang_sys(script.offset_data()).ok()?));
    }
    match script.default_lang_sys() { Some(res) => Some(Some(res.ok()?)), None => Some(None) }
}

fn lang_sys_lookups(lang_sys: &LangSys<'_>, fl: &FeatureList<'_>, active_tags: &[Tag]) -> Option<LangSysResult> {
    let (fl_data, records) = (fl.offset_data(), fl.feature_records());
    let mut lookups = Vec::new();
    let (mut has_optional_kern, mut has_any_kern, mut has_rvrn_lookups) = (false, false, false);
    let (kern_tag, rvrn_tag, trak_tag) = (Tag::new(b"kern"), Tag::new(b"rvrn"), Tag::new(b"trak"));
    let mut add = |fi: u16, req: bool| -> Option<()> {
        let rec = records.get(usize::from(fi))?;
        let tag = rec.feature_tag();
        if !req && !active_tags.contains(&tag) { return Some(()); }
        if tag == kern_tag { has_any_kern = true; if !req { has_optional_kern = true; } }
        let indices = rec.feature(fl_data).ok()?.lookup_list_indices();
        if (tag == rvrn_tag || tag == trak_tag) && !indices.is_empty() { has_rvrn_lookups = true; }
        lookups.extend(indices.iter().map(|i| i.get()));
        Some(())
    };
    if lang_sys.required_feature_index() != 0xFFFF { add(lang_sys.required_feature_index(), true)?; }
    for fi in lang_sys.feature_indices() { add(fi.get(), false)?; }
    rune_core::sort::small_sort_unstable_by(&mut lookups, |a, b| a < b);
    lookups.dedup();
    Some(LangSysResult { lookups, has_optional_kern, has_any_kern, has_rvrn_lookups })
}

fn mask_where(sets: &[Vec<GlyphId16>], eligible: u128, pred: impl Fn(GlyphId16) -> bool) -> u128 {
    let mut mask = 0_u128;
    for (slot, gids) in sets.iter().enumerate() {
        let b = slot_to_byte(slot);
        if has_byte(eligible, b) && gids.iter().any(|&g| pred(g)) { mask |= 1_u128 << b; }
    }
    mask
}

#[inline] fn covered_mask(sets: &[Vec<GlyphId16>], cov: &CoverageTable<'_>, elig: u128) -> u128 { mask_where(sets, elig, |g| cov.get(g).is_some()) }
#[inline] fn glyph_mask(sets: &[Vec<GlyphId16>], gid: GlyphId16, elig: u128) -> u128 { mask_where(sets, elig, |g| g == gid) }
#[inline] fn class_mask(sets: &[Vec<GlyphId16>], cd: &ClassDef<'_>, cls: u16, elig: u128) -> u128 { mask_where(sets, elig, |g| cd.get(g) == cls) }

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

pub(super) fn audit_rule_masks(
    in0: u128,
    backtrack: impl Iterator<Item = Result<u128, ReadError>>,
    rest_inputs: impl Iterator<Item = Result<u128, ReadError>>,
    lookahead: impl Iterator<Item = Result<u128, ReadError>>,
    skips: bool,
    st: &mut AuditState,
) -> Option<()> {
    let hits = in0 & st.eligible;
    if hits == 0 { return Some(()); }
    let (mut rest, mut rest_len) = ([0_u128; MAX_CTX_REST], 0_usize);
    for m in rest_inputs {
        let m = m.ok()?;
        if m == 0 { return Some(()); }
        if rest_len < MAX_CTX_REST { rest[rest_len] = m; }
        rest_len += 1;
    }
    let (mut back, mut back_len) = ([0_u128; MAX_CTX_BACK], 0_usize);
    for m in backtrack {
        let m = m.ok()?;
        if m == 0 { st.ctx_unsafe |= hits; return Some(()); }
        if back_len < MAX_CTX_BACK { back[back_len] = m; }
        back_len += 1;
    }
    let (mut look, mut look_len) = ([0_u128; MAX_CTX_LOOK], 0_usize);
    for m in lookahead {
        let m = m.ok()?;
        if m == 0 { st.ctx_unsafe |= hits; return Some(()); }
        if look_len < MAX_CTX_LOOK { look[look_len] = m; }
        look_len += 1;
    }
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
    if total_pos == 2 {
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
            back_len: bl, rest_len: rl, look_len: ll, back, rest, look,
        };
        if push_or_merge_rule(&mut st.context_rules, rule) { return Some(()); }
    }
    record_rule_pair_fallback(print_hits, first_back, first_rest, first_look, st);
    Some(())
}

fn audit_seq(
    ctx: &SequenceContext<'_>,
    sets: &[Vec<GlyphId16>],
    skips: bool,
    audit_nested: &mut impl FnMut(&[SequenceLookupRecord], &mut AuditState) -> Option<()>,
    st: &mut AuditState,
) -> Option<()> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let rsets = f1.seq_rule_sets();
            for rs in rsets.iter().flatten() {
                for rule in rs.ok()?.seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 { return Some(()); }
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                for &g in gids {
                    if !has_byte(st.eligible, b) { break; }
                    let Some(rs) = cov.get(g).and_then(|ci| rsets.get(usize::from(ci))) else { continue };
                    for rule in rs.ok()?.seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(1_u128 << b, std::iter::empty(), rule.input_sequence().iter().map(|gid| Ok(glyph_mask(sets, gid.get(), elig))), std::iter::empty(), skips, st)?;
                    }
                }
            }
        }
        SequenceContext::Format2(f2) => {
            let rsets = f2.class_seq_rule_sets();
            for rs in rsets.iter().flatten() {
                for rule in rs.ok()?.class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 { return Some(()); }
            let cd = f2.class_def().ok()?;
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                for &g in gids {
                    if !has_byte(st.eligible, b) { break; }
                    if cov.get(g).is_none() { continue; }
                    let Some(rs) = rsets.get(usize::from(cd.get(g))) else { continue };
                    for rule in rs.ok()?.class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(1_u128 << b, std::iter::empty(), rule.input_sequence().iter().map(|c| Ok(class_mask(sets, &cd, c.get(), elig))), std::iter::empty(), skips, st)?;
                    }
                }
            }
        }
        SequenceContext::Format3(f3) => {
            bump_u8(&mut st.max_input_tail, f3.coverages().len().saturating_sub(1));
            audit_nested(f3.seq_lookup_records(), st)?;
            if f3.seq_lookup_records().is_empty() { return Some(()); }
            let mut it = f3.coverages().iter();
            let in0 = covered_mask(sets, &it.next()?.ok()?, st.eligible);
            if in0 == 0 { return Some(()); }
            let elig = st.eligible;
            audit_rule_masks(in0, std::iter::empty(), it.map(|c| c.map(|cov| covered_mask(sets, &cov, elig))), std::iter::empty(), skips, st)?;
        }
    }
    Some(())
}

fn audit_chained(
    ctx: &ChainedSequenceContext<'_>,
    sets: &[Vec<GlyphId16>],
    skips: bool,
    audit_nested: &mut impl FnMut(&[SequenceLookupRecord], &mut AuditState) -> Option<()>,
    st: &mut AuditState,
) -> Option<()> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let rsets = f1.chained_seq_rule_sets();
            for rs in rsets.iter().flatten() {
                for rule in rs.ok()?.chained_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 { return Some(()); }
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                for &g in gids {
                    if !has_byte(st.eligible, b) { break; }
                    let Some(rs) = cov.get(g).and_then(|ci| rsets.get(usize::from(ci))) else { continue };
                    for rule in rs.ok()?.chained_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(
                            1_u128 << b,
                            rule.backtrack_sequence().iter().map(|gid| Ok(glyph_mask(sets, gid.get(), ALL_AUDITED_MASK))),
                            rule.input_sequence().iter().map(|gid| Ok(glyph_mask(sets, gid.get(), elig))),
                            rule.lookahead_sequence().iter().map(|gid| Ok(glyph_mask(sets, gid.get(), ALL_AUDITED_MASK))),
                            skips, st,
                        )?;
                    }
                }
            }
        }
        ChainedSequenceContext::Format2(f2) => {
            let rsets = f2.chained_class_seq_rule_sets();
            for rs in rsets.iter().flatten() {
                for rule in rs.ok()?.chained_class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 { return Some(()); }
            let (bcd, icd, lcd) = (f2.backtrack_class_def().ok()?, f2.input_class_def().ok()?, f2.lookahead_class_def().ok()?);
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                for &g in gids {
                    if !has_byte(st.eligible, b) { break; }
                    if cov.get(g).is_none() { continue; }
                    let Some(rs) = rsets.get(usize::from(icd.get(g))) else { continue };
                    for rule in rs.ok()?.chained_class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(
                            1_u128 << b,
                            rule.backtrack_sequence().iter().map(|c| Ok(class_mask(sets, &bcd, c.get(), ALL_AUDITED_MASK))),
                            rule.input_sequence().iter().map(|c| Ok(class_mask(sets, &icd, c.get(), elig))),
                            rule.lookahead_sequence().iter().map(|c| Ok(class_mask(sets, &lcd, c.get(), ALL_AUDITED_MASK))),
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
            if f3.seq_lookup_records().is_empty() { return Some(()); }
            let mut it = f3.input_coverages().iter();
            let in0 = covered_mask(sets, &it.next()?.ok()?, st.eligible);
            if in0 == 0 { return Some(()); }
            let elig = st.eligible;
            audit_rule_masks(
                in0,
                f3.backtrack_coverages().iter().map(|c| c.map(|cov| covered_mask(sets, &cov, ALL_AUDITED_MASK))),
                it.map(|c| c.map(|cov| covered_mask(sets, &cov, elig))),
                f3.lookahead_coverages().iter().map(|c| c.map(|cov| covered_mask(sets, &cov, ALL_AUDITED_MASK))),
                skips, st,
            )?;
        }
    }
    Some(())
}

pub(super) fn audit_gsub(
    gsub: &gsub::Gsub<'_>,
    active_tags: &[Tag],
    has_language: bool,
    has_nonzero_coords: bool,
    is_mark: &impl Fn(GlyphId16) -> bool,
    reachable: &mut [Vec<GlyphId16>],
    st: &mut AuditState,
) -> Option<()> {
    if has_nonzero_coords && gsub.feature_variations().is_some() { return None; }
    let Some(script) = select_latin(&gsub.script_list().ok()?)? else { return Some(()) };
    let (fl, ll) = (gsub.feature_list().ok()?, gsub.lookup_list().ok()?);
    let mut active = Vec::new();
    let mut add_ls = |ls: &LangSys<'_>| -> Option<()> {
        let res = lang_sys_lookups(ls, &fl, active_tags)?;
        if res.has_rvrn_lookups { return None; }
        active.extend(res.lookups);
        Some(())
    };
    if let Some(dflt) = select_default_lang_sys(&script)? { add_ls(&dflt)?; }
    if has_language {
        let s_data = script.offset_data();
        for rec in script.lang_sys_records() { add_ls(&rec.lang_sys(s_data).ok()?)?; }
        if let Some(dflt) = script.default_lang_sys() { add_ls(&dflt.ok()?)?; }
    }
    rune_core::sort::small_sort_unstable_by(&mut active, |a, b| a < b);
    active.dedup();

    let lookups = ll.lookups();
    let mut audit_nested = |records: &[SequenceLookupRecord], st: &mut AuditState| -> Option<()> {
        for rec in records {
            let Ok(sub_l) = lookups.get(usize::from(rec.lookup_list_index())) else { st.nested_unsafe = true; continue; };
            let sf = sub_l.lookup_flag();
            if sf.contains(LookupFlag::IGNORE_BASE_GLYPHS) || sf.contains(LookupFlag::IGNORE_LIGATURES) { st.any_skip_non_marks = true; continue; }
            match sub_l.subtables().ok()? {
                SubstitutionSubtables::EmptyExtension | SubstitutionSubtables::Single(_) => {}
                SubstitutionSubtables::Ligature(subs) => {
                    let seq_idx = usize::from(rec.sequence_index());
                    for sub in subs.iter() {
                        for lset in sub.ok()?.ligature_sets().iter() {
                            for lig in lset.ok()?.ligatures().iter() { bump_u8(&mut st.max_input_tail, seq_idx.saturating_add(lig.ok()?.component_glyph_ids().len())); }
                        }
                    }
                }
                _ => st.nested_unsafe = true,
            }
        }
        Some(())
    };

    for idx in active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = lookup.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS) || lookup.lookup_flag().contains(LookupFlag::IGNORE_LIGATURES);
        if skips { st.any_skip_non_marks = true; }
        match lookup.subtables().ok()? {
            SubstitutionSubtables::EmptyExtension => {}
            SubstitutionSubtables::Single(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    for slot in 0..TOTAL_SLOTS {
                        let b = slot_to_byte(slot);
                        if !has_byte(st.eligible, b) { continue; }
                        for i in 0..reachable[slot].len() {
                            let g = reachable[slot][i];
                            let next = match &sub {
                                SingleSubst::Format1(f1) => f1.coverage().ok()?.get(g).map(|_| GlyphId16::new(g.to_u16().wrapping_add_signed(f1.delta_glyph_id()))),
                                SingleSubst::Format2(f2) => f2.coverage().ok()?.get(g).and_then(|ci| f2.substitute_glyph_ids().get(usize::from(ci)).map(|x| x.get())),
                            };
                            if let Some(next) = next {
                                if is_mark(next) { st.eligible &= !(1_u128 << b); break; }
                                if !reachable[slot].contains(&next) { reachable[slot].push(next); }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Multiple(subs) => { for sub in subs.iter() { st.eligible &= !covered_mask(reachable, &sub.ok()?.coverage().ok()?, st.eligible); } }
            SubstitutionSubtables::Alternate(subs) => { for sub in subs.iter() { st.eligible &= !covered_mask(reachable, &sub.ok()?.coverage().ok()?, st.eligible); } }
            SubstitutionSubtables::Ligature(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let lsets = sub.ligature_sets();
                    for lset in lsets.iter() {
                        for lig in lset.ok()?.ligatures().iter() { bump_u8(&mut st.max_input_tail, lig.ok()?.component_glyph_ids().len()); }
                    }
                    let cov = sub.coverage().ok()?;
                    if skips { st.eligible &= !covered_mask(reachable, &cov, st.eligible); continue; }
                    for s1 in 0..TOTAL_SLOTS {
                        let b1 = slot_to_byte(s1);
                        if !has_byte(st.eligible, b1) { continue; }
                        for &g1 in &reachable[s1] {
                            let Some(ci) = cov.get(g1) else { continue };
                            for lig in lsets.get(usize::from(ci)).ok()?.ligatures().iter() {
                                let lig = lig.ok()?;
                                let Some(c0) = lig.component_glyph_ids().first() else { st.eligible &= !(1_u128 << b1); continue; };
                                let right = mask_where(reachable, st.eligible, |g| g == c0.get());
                                if right != 0 { record_pair_masks(1_u128 << b1, right, st); }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Contextual(subs) => { for sub in subs.iter() { audit_seq(&sub.ok()?, reachable, skips, &mut audit_nested, st)?; } }
            SubstitutionSubtables::ChainContextual(subs) => { for sub in subs.iter() { audit_chained(&sub.ok()?, reachable, skips, &mut audit_nested, st)?; } }
            SubstitutionSubtables::Reverse(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    bump_u8(&mut st.max_back, sub.backtrack_coverages().len());
                    bump_u8(&mut st.max_look, sub.lookahead_coverages().len());
                    let in0 = covered_mask(reachable, &sub.coverage().ok()?, st.eligible);
                    if in0 == 0 { continue; }
                    audit_rule_masks(
                        in0,
                        sub.backtrack_coverages().iter().map(|c| c.map(|cov| covered_mask(reachable, &cov, ALL_AUDITED_MASK))),
                        std::iter::empty(),
                        sub.lookahead_coverages().iter().map(|c| c.map(|cov| covered_mask(reachable, &cov, ALL_AUDITED_MASK))),
                        skips, st,
                    )?;
                }
            }
        }
    }
    Some(())
}

fn record_pair(s1: usize, s2: usize, val1: Value, eligible: &mut u128, deltas: &mut [i32]) -> bool {
    if val1.x_placement != 0 || val1.y_placement != 0 { return true; }
    if val1.x_advance != 0 {
        if s1 >= ASCII_COUNT { return true; }
        if s2 >= ASCII_COUNT { *eligible &= !(1_u128 << slot_to_byte(s2)); }
        else { deltas[s1 * ASCII_COUNT + s2] += i32::from(val1.x_advance); }
    }
    false
}

pub(super) fn audit_gpos(
    gpos: &gpos::Gpos<'_>,
    active_tags: &[Tag],
    has_language: bool,
    has_nonzero_coords: bool,
    slot_gid: &[GlyphId16; TOTAL_SLOTS],
    st: &mut AuditState,
) -> Option<(bool, bool)> {
    if has_nonzero_coords && gpos.feature_variations().is_some() { return None; }
    let Some(script) = select_latin(&gpos.script_list().ok()?)? else { return Some((false, false)) };
    let (fl, ll) = (gpos.feature_list().ok()?, gpos.lookup_list().ok()?);
    let dflt = match select_default_lang_sys(&script)? {
        Some(ls) => {
            let res = lang_sys_lookups(&ls, &fl, active_tags)?;
            if res.has_rvrn_lookups { return None; }
            res
        }
        None => LangSysResult { lookups: Vec::new(), has_optional_kern: false, has_any_kern: false, has_rvrn_lookups: false },
    };
    let lookups = ll.lookups();
    let is_pair = |idx: u16| -> Option<bool> { Some(matches!(lookups.get(usize::from(idx)).ok()?.subtables().ok()?, PositionSubtables::Pair(_))) };
    let mut active = dflt.lookups.clone();
    let mut has_any_kern = dflt.has_any_kern;
    if has_language && !script.lang_sys_records().is_empty() {
        let mut dflt_pair = Vec::new();
        for &i in &dflt.lookups { if is_pair(i)? { dflt_pair.push(i); } }
        let mut check_alt = |ls: &LangSys<'_>| -> Option<()> {
            let res = lang_sys_lookups(ls, &fl, active_tags)?;
            has_any_kern |= res.has_any_kern;
            if res.has_optional_kern != dflt.has_optional_kern { return None; }
            let mut ls_pair = Vec::new();
            for &i in &res.lookups { if is_pair(i)? { ls_pair.push(i); } else { active.push(i); } }
            if ls_pair != dflt_pair { return None; }
            Some(())
        };
        let s_data = script.offset_data();
        for rec in script.lang_sys_records() { check_alt(&rec.lang_sys(s_data).ok()?)?; }
        if let Some(base_dflt) = script.default_lang_sys() { check_alt(&base_dflt.ok()?)?; }
        rune_core::sort::small_sort_unstable_by(&mut active, |a, b| a < b);
        active.dedup();
    }

    let sets: Vec<Vec<GlyphId16>> = slot_gid.iter().map(|&g| vec![g]).collect();
    let empty_ctx = ValueContext::default();
    let mut audit_nested = |records: &[SequenceLookupRecord], st: &mut AuditState| -> Option<()> {
        for rec in records {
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

    for idx in active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = lookup.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS) || lookup.lookup_flag().contains(LookupFlag::IGNORE_LIGATURES);
        if skips { st.any_skip_non_marks = true; }
        match lookup.subtables().ok()? {
            PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(subs) => {
                if skips {
                    for sub in subs.iter() {
                        let cov = match sub.ok()? { PairPos::Format1(f1) => f1.coverage().ok()?, PairPos::Format2(f2) => f2.coverage().ok()? };
                        st.eligible &= !covered_mask(&sets, &cov, st.eligible);
                    }
                    continue;
                }
                let deltas = st.pair_deltas.get_or_insert_with(|| vec![0_i32; ASCII_COUNT * ASCII_COUNT]);
                let mut matched = vec![0_u128; TOTAL_SLOTS];
                for sub in subs.iter() { audit_pair_subtable(sub.ok()?, has_nonzero_coords, slot_gid, &empty_ctx, &mut matched, &mut st.eligible, deltas)?; }
            }
            PositionSubtables::Cursive(subs) => { for sub in subs.iter() { st.eligible &= !covered_mask(&sets, &sub.ok()?.coverage().ok()?, st.eligible); } }
            PositionSubtables::MarkToBase(subs) => { for sub in subs.iter() { st.eligible &= !covered_mask(&sets, &sub.ok()?.mark_coverage().ok()?, st.eligible); } }
            PositionSubtables::MarkToLig(subs) => { for sub in subs.iter() { st.eligible &= !covered_mask(&sets, &sub.ok()?.mark_coverage().ok()?, st.eligible); } }
            PositionSubtables::MarkToMark(subs) => { for sub in subs.iter() { st.eligible &= !covered_mask(&sets, &sub.ok()?.mark1_coverage().ok()?, st.eligible); } }
            PositionSubtables::Contextual(subs) => { for sub in subs.iter() { audit_seq(&sub.ok()?, &sets, skips, &mut audit_nested, st)?; } }
            PositionSubtables::ChainContextual(subs) => { for sub in subs.iter() { audit_chained(&sub.ok()?, &sets, skips, &mut audit_nested, st)?; } }
        }
    }
    Some((dflt.has_optional_kern, has_any_kern))
}

fn audit_pair_subtable(
    sub: PairPos<'_>,
    has_nonzero_coords: bool,
    slot_gid: &[GlyphId16; TOTAL_SLOTS],
    empty_ctx: &ValueContext<'_>,
    matched: &mut [u128],
    eligible: &mut u128,
    deltas: &mut [i32],
) -> Option<()> {
    match sub {
        PairPos::Format1(f1) => {
            let cov = f1.coverage().ok()?;
            let bad = !f1.value_format2().is_empty() || (has_nonzero_coords && f1.value_format1().intersects(ValueFormat::ANY_DEVICE_OR_VARIDX));
            let (psets, data) = (f1.pair_sets(), f1.offset_data());
            for (s1, &g1) in slot_gid.iter().enumerate() {
                let b1 = slot_to_byte(s1);
                let Some(ci) = has_byte(*eligible, b1).then(|| cov.get(g1)).flatten() else { continue };
                if bad { *eligible &= !(1_u128 << b1); continue; }
                for rec in psets.get(usize::from(ci)).ok()?.pair_value_records().iter() {
                    let rec = rec.ok()?;
                    let g2 = rec.second_glyph();
                    let mut drop_b1 = false;
                    for (s2, &sg2) in slot_gid.iter().enumerate() {
                        let b2 = slot_to_byte(s2);
                        if sg2 != g2 || !has_byte(*eligible, b2) || has_byte(matched[s1], b2) { continue; }
                        matched[s1] |= 1_u128 << b2;
                        let val1 = rec.value_record1().value(data, empty_ctx).ok()?;
                        if record_pair(s1, s2, val1, eligible, deltas) { drop_b1 = true; break; }
                    }
                    if drop_b1 { *eligible &= !(1_u128 << b1); break; }
                }
            }
        }
        PairPos::Format2(f2) => {
            let cov = f2.coverage().ok()?;
            let bad = !f2.value_format2().is_empty() || (has_nonzero_coords && f2.value_format1().intersects(ValueFormat::ANY_DEVICE_OR_VARIDX));
            let (cd1, cd2) = (f2.class_def1().ok()?, f2.class_def2().ok()?);
            let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
            let mut slot_c2 = [0_u16; TOTAL_SLOTS];
            for (s, &g) in slot_gid.iter().enumerate() { slot_c2[s] = cd2.get(g); }
            for (s1, &g1) in slot_gid.iter().enumerate() {
                let b1 = slot_to_byte(s1);
                if !has_byte(*eligible, b1) || cov.get(g1).is_none() { continue; }
                if bad { *eligible &= !(1_u128 << b1); continue; }
                let c1 = cd1.get(g1);
                if c1 >= c1_count { return None; }
                for (s2, &c2) in slot_c2.iter().enumerate() {
                    let b2 = slot_to_byte(s2);
                    if !has_byte(*eligible, b2) || has_byte(matched[s1], b2) { continue; }
                    matched[s1] |= 1_u128 << b2;
                    if c2 >= c2_count { return None; }
                    let [val1, _] = f2.values(c1, c2, empty_ctx).ok()?;
                    if record_pair(s1, s2, val1, eligible, deltas) { *eligible &= !(1_u128 << b1); break; }
                }
            }
        }
    }
    Some(())
}