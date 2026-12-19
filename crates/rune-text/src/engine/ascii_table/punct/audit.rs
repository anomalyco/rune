//! OpenType `GSUB` and contextual-rule static audit passes for [`super`].

#![forbid(unsafe_code)]

use std::iter::empty;

use rune_font::audit::{
    ChainedSequenceContext, ClassDef, Coverage, Gsub, LookupFlag, SequenceContext,
    SubstitutionSubtables,
};
use rune_font::{FontError, GlyphId};

use super::super::context::{
    ContextRule, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, push_or_merge_rule,
};
use super::super::{ASCII_COUNT, ASCII_START, PRINTABLE_MASK, TOTAL_SLOTS, has_byte};
use super::{
    ALL_AUDITED_AND_PUNCT_MASK, PRINTABLE_AND_PUNCT_MASK, PUNCT_BIT_BASE, PUNCT_COUNT,
    PUNCT_VIRTUAL_MASK, all_slot_tok, scan_punct_bits,
};

pub(super) const ALL_SLOTS: usize = TOTAL_SLOTS + PUNCT_COUNT;

pub(super) struct PunctAudit {
    pub ascii_eligible: u128,
    pub punct_eligible: u16,
    pub ctx_unsafe: u128,
    pub edge_unsafe: u128,
    pub fallback_next_ascii: [u16; ASCII_COUNT],
    pub fallback_next_punct: [u128; PUNCT_COUNT],
    pub context_rules: Vec<ContextRule>,
}

impl PunctAudit {
    pub(super) fn new(ascii_eligible: u128, punct_eligible: u16) -> Self {
        Self {
            ascii_eligible,
            punct_eligible,
            ctx_unsafe: 0,
            edge_unsafe: 0,
            fallback_next_ascii: [0; ASCII_COUNT],
            fallback_next_punct: [0; PUNCT_COUNT],
            context_rules: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn has_punct(&self, p: usize) -> bool {
        (self.punct_eligible & (1_u16 << p)) != 0
    }

    #[inline]
    pub(super) fn eligible_ap(&self) -> u128 {
        self.ascii_eligible | ((self.punct_eligible as u128) << PUNCT_BIT_BASE)
    }

    #[inline]
    fn drop_punct_mask(&mut self, virtual_mask: u128) {
        self.punct_eligible &= !scan_punct_bits(virtual_mask);
    }

    #[inline]
    pub(super) fn drop_cov(&mut self, sets: &[Vec<GlyphId>], cov: &Coverage<'_>) {
        self.drop_punct_mask(covered_mask(sets, cov, self.eligible_ap()));
    }

    fn record_pair(&mut self, left: u128, right: u128) {
        let elig = self.eligible_ap();
        let (left, right) = (left & elig, right & elig);
        if left == 0 || right == 0 {
            return;
        }
        if (left & !PRINTABLE_AND_PUNCT_MASK) != 0 {
            self.drop_punct_mask(right);
        }
        let right_p = scan_punct_bits(right);
        if right_p != 0 {
            let mut rem_a = left & PRINTABLE_MASK;
            while rem_a != 0 {
                let b = rem_a.trailing_zeros() as usize;
                self.fallback_next_ascii[b - ASCII_START as usize] |= right_p;
                rem_a &= rem_a - 1;
            }
        }
        let mut rem_p = scan_punct_bits(left);
        while rem_p != 0 {
            let p = rem_p.trailing_zeros() as usize;
            self.fallback_next_punct[p] |= right;
            rem_p &= rem_p - 1;
        }
    }
}

#[inline]
pub(super) fn skips_non_marks(flag: LookupFlag) -> bool {
    flag.contains(LookupFlag::IGNORE_BASE_GLYPHS) || flag.contains(LookupFlag::IGNORE_LIGATURES)
}

#[inline]
fn mask_where(sets: &[Vec<GlyphId>], eligible: u128, pred: impl Fn(GlyphId) -> bool) -> u128 {
    let mut mask = 0_u128;
    for (slot, gids) in sets.iter().enumerate() {
        let tok = all_slot_tok(slot);
        if has_byte(eligible, tok) && gids.iter().any(|&g| pred(g)) {
            mask |= 1_u128 << tok;
        }
    }
    mask
}

#[inline]
fn covered_mask(sets: &[Vec<GlyphId>], cov: &Coverage<'_>, elig: u128) -> u128 {
    mask_where(sets, elig, |g| cov.get(g).is_some())
}

#[inline]
fn glyph_mask(sets: &[Vec<GlyphId>], gid: GlyphId, elig: u128) -> u128 {
    mask_where(sets, elig, |g| g == gid)
}

#[inline]
fn class_mask(sets: &[Vec<GlyphId>], cd: &ClassDef<'_>, cls: u16, elig: u128) -> u128 {
    mask_where(sets, elig, |g| cd.get(g) == cls)
}

fn collect_masks<const N: usize>(
    iter: impl Iterator<Item = Result<u128, FontError>>,
) -> Option<Option<([u128; N], usize, u128)>> {
    let (mut arr, mut len, mut union) = ([0_u128; N], 0_usize, 0_u128);
    for m in iter {
        let m = m.ok()?;
        if m == 0 {
            return Some(None);
        }
        union |= m;
        if len < N {
            arr[len] = m;
        }
        len += 1;
    }
    Some(Some((arr, len, union)))
}

fn visit_covered(
    sets: &[Vec<GlyphId>],
    cov: &Coverage<'_>,
    st: &mut PunctAudit,
    mut f: impl FnMut(usize, u8, GlyphId, u16, &mut PunctAudit) -> Option<()>,
) -> Option<()> {
    if covered_mask(sets, cov, st.eligible_ap()) == 0 {
        return Some(());
    }
    for (slot, gids) in sets.iter().enumerate() {
        let tok = all_slot_tok(slot);
        for &g in gids {
            if !has_byte(st.eligible_ap(), tok) {
                break;
            }
            if let Some(ci) = cov.get(g) {
                f(slot, tok, g, ci, st)?;
            }
        }
    }
    Some(())
}

fn audit_punct_rule(
    in0: u128,
    backtrack: impl Iterator<Item = Result<u128, FontError>>,
    rest_inputs: impl Iterator<Item = Result<u128, FontError>>,
    lookahead: impl Iterator<Item = Result<u128, FontError>>,
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    let hits = in0 & st.eligible_ap();
    if hits == 0 {
        return Some(());
    }
    let Some((rest, rest_len, rest_union)) = collect_masks::<MAX_CTX_REST>(rest_inputs)? else {
        return Some(());
    };
    let Some((back, back_len, back_union)) = collect_masks::<MAX_CTX_BACK>(backtrack)? else {
        st.ctx_unsafe |= hits;
        st.edge_unsafe |= hits;
        return Some(());
    };
    let Some((look, look_len, look_union)) = collect_masks::<MAX_CTX_LOOK>(lookahead)? else {
        st.ctx_unsafe |= hits;
        st.edge_unsafe |= hits;
        return Some(());
    };
    let touched_p = (hits | back_union | rest_union | look_union) & PUNCT_VIRTUAL_MASK;
    if touched_p == 0 {
        return Some(());
    }
    let total_pos = 1 + back_len + rest_len + look_len;
    if back_len > 0 || look_len > 0 || (total_pos >= 3 && rest_len > 0) {
        st.edge_unsafe |= hits;
    }
    if skips
        || total_pos == 1
        || back_len > MAX_CTX_BACK
        || rest_len > MAX_CTX_REST
        || look_len > MAX_CTX_LOOK
    {
        st.drop_punct_mask(touched_p);
        return Some(());
    }
    let mut seq = [0_u128; MAX_CTX_BACK + 1 + MAX_CTX_REST + MAX_CTX_LOOK];
    for k in 0..back_len {
        seq[k] = back[back_len - 1 - k];
    }
    seq[back_len] = hits;
    seq[back_len + 1..back_len + 1 + rest_len].copy_from_slice(&rest[..rest_len]);
    seq[back_len + 1 + rest_len..total_pos].copy_from_slice(&look[..look_len]);

    // Project to 2-token pairs whenever every punctuation-bearing slot has a non-space neighbor
    // (keeping multi-dash ligatures out of the rule cap); retain a full `ContextRule` only when
    // punctuation is flanked by spaces (such as Inter's `A — B` case-sensitive rule).
    let needs_rule = total_pos >= 3
        && (0..total_pos).any(|j| {
            (seq[j] & PUNCT_VIRTUAL_MASK) != 0
                && !(j > 0 && !has_byte(seq[j - 1], b' '))
                && !(j + 1 < total_pos && !has_byte(seq[j + 1], b' '))
        });
    if needs_rule {
        if (hits & !PRINTABLE_AND_PUNCT_MASK) != 0 {
            st.drop_punct_mask(touched_p);
            return Some(());
        }
        let rule_in0 = if ((back_union | rest_union | look_union) & PUNCT_VIRTUAL_MASK) == 0 {
            hits & PUNCT_VIRTUAL_MASK
        } else {
            hits
        };
        let rule = ContextRule {
            in0: rule_in0,
            adj_mask: 0,
            back_len: back_len as u8,
            rest_len: rest_len as u8,
            look_len: look_len as u8,
            back,
            rest,
            look,
        };
        if !push_or_merge_rule(&mut st.context_rules, rule) {
            st.drop_punct_mask(touched_p);
        }
        return Some(());
    }
    for j in 0..total_pos {
        let p_here = seq[j] & PUNCT_VIRTUAL_MASK;
        if p_here == 0 {
            continue;
        }
        let left = (j > 0).then_some(seq[j - 1]);
        let right = (j + 1 < total_pos).then_some(seq[j + 1]);
        match (
            left.filter(|&m| !has_byte(m, b' ')),
            right.filter(|&m| !has_byte(m, b' ')),
        ) {
            (Some(lm), Some(rm)) if lm.count_ones() <= rm.count_ones() => {
                st.record_pair(lm, p_here);
            }
            (Some(_), Some(rm)) => st.record_pair(p_here, rm),
            (Some(lm), None) => st.record_pair(lm, p_here),
            (None, Some(rm)) => st.record_pair(p_here, rm),
            (None, None) => {
                if let Some(lm) = left {
                    st.record_pair(lm, p_here);
                } else if let Some(rm) = right {
                    st.record_pair(p_here, rm);
                }
            }
        }
    }
    Some(())
}

pub(super) fn audit_punct_seq(
    ctx: &SequenceContext<'_>,
    sets: &[Vec<GlyphId>],
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let rsets = f1.seq_rule_sets();
            visit_covered(sets, &f1.coverage(), st, |_, tok, _, ci, st| {
                let Some(rs) = rsets.get(usize::from(ci)).ok()? else {
                    return Some(());
                };
                for rule in rs.seq_rules().iter() {
                    let rule = rule.ok()?;
                    if rule.seq_lookup_records().is_empty() {
                        continue;
                    }
                    let elig = st.eligible_ap();
                    audit_punct_rule(
                        1_u128 << tok,
                        empty(),
                        rule.input_sequence()
                            .iter()
                            .map(|gid| Ok(glyph_mask(sets, gid, elig))),
                        empty(),
                        skips,
                        st,
                    )?;
                }
                Some(())
            })
        }
        SequenceContext::Format2(f2) => {
            let (cd, rsets) = (f2.class_def(), f2.class_seq_rule_sets());
            visit_covered(sets, &f2.coverage(), st, |_, tok, g, _, st| {
                let Some(rs) = rsets.get(usize::from(cd.get(g))).ok()? else {
                    return Some(());
                };
                for rule in rs.class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    if rule.seq_lookup_records().is_empty() {
                        continue;
                    }
                    let elig = st.eligible_ap();
                    audit_punct_rule(
                        1_u128 << tok,
                        empty(),
                        rule.input_sequence()
                            .iter()
                            .map(|c| Ok(class_mask(sets, &cd, c, elig))),
                        empty(),
                        skips,
                        st,
                    )?;
                }
                Some(())
            })
        }
        SequenceContext::Format3(f3) => {
            if f3.seq_lookup_records().is_empty() {
                return Some(());
            }
            let mut it = f3.coverages().iter();
            let in0 = covered_mask(sets, &it.next()?.ok()?, st.eligible_ap());
            if in0 == 0 {
                return Some(());
            }
            let elig = st.eligible_ap();
            audit_punct_rule(
                in0,
                empty(),
                it.map(|c| c.map(|cov| covered_mask(sets, &cov, elig))),
                empty(),
                skips,
                st,
            )
        }
    }
}

pub(super) fn audit_punct_chained(
    ctx: &ChainedSequenceContext<'_>,
    sets: &[Vec<GlyphId>],
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let rsets = f1.chained_seq_rule_sets();
            visit_covered(sets, &f1.coverage(), st, |_, tok, _, ci, st| {
                let Some(rs) = rsets.get(usize::from(ci)).ok()? else {
                    return Some(());
                };
                for rule in rs.chained_seq_rules().iter() {
                    let rule = rule.ok()?;
                    if rule.seq_lookup_records().is_empty() {
                        continue;
                    }
                    let elig = st.eligible_ap();
                    audit_punct_rule(
                        1_u128 << tok,
                        rule.backtrack_sequence()
                            .iter()
                            .map(|gid| Ok(glyph_mask(sets, gid, ALL_AUDITED_AND_PUNCT_MASK))),
                        rule.input_sequence()
                            .iter()
                            .map(|gid| Ok(glyph_mask(sets, gid, elig))),
                        rule.lookahead_sequence()
                            .iter()
                            .map(|gid| Ok(glyph_mask(sets, gid, ALL_AUDITED_AND_PUNCT_MASK))),
                        skips,
                        st,
                    )?;
                }
                Some(())
            })
        }
        ChainedSequenceContext::Format2(f2) => {
            let rsets = f2.chained_class_seq_rule_sets();
            let (bcd, icd, lcd) = (
                f2.backtrack_class_def(),
                f2.input_class_def(),
                f2.lookahead_class_def(),
            );
            visit_covered(sets, &f2.coverage(), st, |_, tok, g, _, st| {
                let Some(rs) = rsets.get(usize::from(icd.get(g))).ok()? else {
                    return Some(());
                };
                for rule in rs.chained_class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    if rule.seq_lookup_records().is_empty() {
                        continue;
                    }
                    let elig = st.eligible_ap();
                    audit_punct_rule(
                        1_u128 << tok,
                        rule.backtrack_sequence()
                            .iter()
                            .map(|c| Ok(class_mask(sets, &bcd, c, ALL_AUDITED_AND_PUNCT_MASK))),
                        rule.input_sequence()
                            .iter()
                            .map(|c| Ok(class_mask(sets, &icd, c, elig))),
                        rule.lookahead_sequence()
                            .iter()
                            .map(|c| Ok(class_mask(sets, &lcd, c, ALL_AUDITED_AND_PUNCT_MASK))),
                        skips,
                        st,
                    )?;
                }
                Some(())
            })
        }
        ChainedSequenceContext::Format3(f3) => {
            if f3.seq_lookup_records().is_empty() {
                return Some(());
            }
            let mut it = f3.input_coverages().iter();
            let in0 = covered_mask(sets, &it.next()?.ok()?, st.eligible_ap());
            if in0 == 0 {
                return Some(());
            }
            let elig = st.eligible_ap();
            audit_punct_rule(
                in0,
                f3.backtrack_coverages()
                    .iter()
                    .map(|c| c.map(|cov| covered_mask(sets, &cov, ALL_AUDITED_AND_PUNCT_MASK))),
                it.map(|c| c.map(|cov| covered_mask(sets, &cov, elig))),
                f3.lookahead_coverages()
                    .iter()
                    .map(|c| c.map(|cov| covered_mask(sets, &cov, ALL_AUDITED_AND_PUNCT_MASK))),
                skips,
                st,
            )
        }
    }
}

pub(super) fn audit_gsub_punct(
    gsub: &Gsub<'_>,
    active: &[u16],
    is_mark: &impl Fn(GlyphId) -> bool,
    reach: &mut [Vec<GlyphId>],
    st: &mut PunctAudit,
) -> Option<()> {
    let lookups = gsub.lookup_list().ok()?;
    for &idx in active {
        if st.punct_eligible == 0 {
            return Some(());
        }
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = skips_non_marks(lookup.lookup_flag());
        match lookup.subtables().ok()? {
            SubstitutionSubtables::EmptyExtension => {}
            SubstitutionSubtables::Single(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    for p in 0..PUNCT_COUNT {
                        if !st.has_punct(p) {
                            continue;
                        }
                        let slot = TOTAL_SLOTS + p;
                        for i in 0..reach[slot].len() {
                            if let Some(next) = sub.apply(reach[slot][i]).ok()? {
                                if is_mark(next) {
                                    st.punct_eligible &= !(1_u16 << p);
                                    break;
                                }
                                if !reach[slot].contains(&next) {
                                    reach[slot].push(next);
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Multiple(subs) => {
                for sub in subs.iter() {
                    st.drop_cov(reach, &sub.ok()?.coverage());
                }
            }
            SubstitutionSubtables::Alternate(subs) => {
                for sub in subs.iter() {
                    st.drop_cov(reach, &sub.ok()?.coverage());
                }
            }
            SubstitutionSubtables::Ligature(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let (cov, lsets) = (sub.coverage(), sub.ligature_sets());
                    if skips {
                        st.drop_cov(reach, &cov);
                        continue;
                    }
                    let sets: &[Vec<GlyphId>] = reach;
                    visit_covered(sets, &cov, st, |s1, tok1, _, ci, st| {
                        for lig in lsets.get(usize::from(ci)).ok()?.ligatures().iter() {
                            if !has_byte(st.eligible_ap(), tok1) {
                                break;
                            }
                            let lig = lig.ok()?;
                            let components = lig.component_glyph_ids();
                            if components.is_empty() {
                                if s1 >= TOTAL_SLOTS {
                                    st.punct_eligible &= !(1_u16 << (s1 - TOTAL_SLOTS));
                                }
                                break;
                            }
                            let elig = st.eligible_ap();
                            audit_punct_rule(
                                1_u128 << tok1,
                                empty(),
                                components.iter().map(|gid| Ok(glyph_mask(sets, gid, elig))),
                                empty(),
                                false,
                                st,
                            )?;
                        }
                        Some(())
                    })?;
                }
            }
            SubstitutionSubtables::Contextual(subs) => {
                for sub in subs.iter() {
                    audit_punct_seq(&sub.ok()?, reach, skips, st)?;
                }
            }
            SubstitutionSubtables::ChainContextual(subs) => {
                for sub in subs.iter() {
                    audit_punct_chained(&sub.ok()?, reach, skips, st)?;
                }
            }
            SubstitutionSubtables::Reverse(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let in0 = covered_mask(reach, &sub.coverage(), st.eligible_ap());
                    if in0 != 0 {
                        audit_punct_rule(
                            in0,
                            sub.backtrack_coverages().iter().map(|c| {
                                c.map(|cov| covered_mask(reach, &cov, ALL_AUDITED_AND_PUNCT_MASK))
                            }),
                            empty(),
                            sub.lookahead_coverages().iter().map(|c| {
                                c.map(|cov| covered_mask(reach, &cov, ALL_AUDITED_AND_PUNCT_MASK))
                            }),
                            skips,
                            st,
                        )?;
                    }
                }
            }
        }
    }
    Some(())
}
