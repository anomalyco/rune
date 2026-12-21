//! OpenType `GSUB` and contextual-rule static audit passes for [`super`].

#![forbid(unsafe_code)]

use std::iter::empty;

use rune_font::audit::{
    ChainedSequenceContext, Coverage, Gsub, LookupFlag, SequenceContext, SubstitutionSubtables,
};
use rune_font::{FontError, GlyphId};

use super::super::index::{ClassMasks, GlyphIndex, SlotReach};
use super::super::context::{
    ContextRule, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, push_or_merge_rule,
};
use super::super::{ASCII_COUNT, ASCII_START, PRINTABLE_MASK, TOTAL_SLOTS, has_byte};
use super::{
    ALL_AUDITED_AND_PUNCT_MASK, PRINTABLE_AND_PUNCT_MASK, PUNCT_BIT_BASE, PUNCT_COUNT,
    PUNCT_VIRTUAL_MASK, all_slot_tok, is_format_ignorable_punct, scan_punct_bits,
};

pub(super) const ALL_SLOTS: usize = TOTAL_SLOTS + PUNCT_COUNT;

pub(super) struct PunctAudit {
    pub ascii_eligible: u128,
    pub punct_eligible: u16,
    pub multi_reach_mask: u16,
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
            multi_reach_mask: 0,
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

    pub(super) fn merge_gpos(&mut self, other: Self) {
        self.punct_eligible = other.punct_eligible;
        self.ctx_unsafe |= other.ctx_unsafe;
        self.edge_unsafe |= other.edge_unsafe;
        for (dst, &src) in self.fallback_next_ascii.iter_mut().zip(&other.fallback_next_ascii) {
            *dst |= src;
        }
        for (dst, &src) in self.fallback_next_punct.iter_mut().zip(&other.fallback_next_punct) {
            *dst |= src;
        }
        for rule in other.context_rules {
            let pushed = push_or_merge_rule(&mut self.context_rules, rule);
            debug_assert!(pushed, "pre-checked MAX_CONTEXT_RULES capacity");
        }
    }

    #[inline]
    fn drop_punct_mask(&mut self, virtual_mask: u128) {
        self.punct_eligible &= !scan_punct_bits(virtual_mask);
    }

    #[inline]
    pub(super) fn drop_cov(&mut self, idx: &GlyphIndex, cov: &Coverage<'_>) {
        let pmask = u128::from(self.punct_eligible) << PUNCT_BIT_BASE;
        self.drop_punct_mask(idx.covered_mask(cov, pmask));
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



fn collect_masks(
    iter: &mut dyn Iterator<Item = Result<u128, FontError>>,
    dst: &mut [u128],
) -> Option<Option<(usize, u128)>> {
    let (mut len, mut union) = (0_usize, 0_u128);
    for m in iter {
        let m = m.ok()?;
        if m == 0 {
            return Some(None);
        }
        union |= m;
        if len < dst.len() {
            dst[len] = m;
        }
        len += 1;
    }
    Some(Some((len, union)))
}

fn visit_covered<'a>(
    sets_len: usize,
    set_at: &dyn Fn(usize) -> &'a [GlyphId],
    idx: &GlyphIndex,
    cov: &Coverage<'_>,
    st: &mut PunctAudit,
    f: &mut dyn FnMut(usize, u8, GlyphId, u16, &mut PunctAudit) -> Option<()>,
) -> Option<()> {
    let cov_m = idx.covered_mask(cov, st.eligible_ap());
    if cov_m == 0 {
        return Some(());
    }
    for slot in 0..sets_len {
        let tok = all_slot_tok(slot);
        if !has_byte(cov_m, tok) {
            continue;
        }
        for &g in set_at(slot) {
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

#[inline(never)]
fn audit_punct_rule(
    in0: u128,
    backtrack: &mut dyn Iterator<Item = Result<u128, FontError>>,
    rest_inputs: &mut dyn Iterator<Item = Result<u128, FontError>>,
    lookahead: &mut dyn Iterator<Item = Result<u128, FontError>>,
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    let hits = in0 & st.eligible_ap();
    if hits == 0 {
        return Some(());
    }
    let (mut rest, mut back, mut look) = (
        [0_u128; MAX_CTX_REST],
        [0_u128; MAX_CTX_BACK],
        [0_u128; MAX_CTX_LOOK],
    );
    let Some((rest_len, rest_union)) = collect_masks(rest_inputs, &mut rest)? else {
        return Some(());
    };
    let Some((back_len, back_union)) = collect_masks(backtrack, &mut back)? else {
        st.ctx_unsafe |= hits;
        st.edge_unsafe |= hits;
        return Some(());
    };
    let Some((look_len, look_union)) = collect_masks(lookahead, &mut look)? else {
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
            ignore_mask: 0,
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
        let left = (j > 0).then(|| seq[j - 1]);
        let right = (j + 1 < total_pos).then(|| seq[j + 1]);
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

#[inline]
pub(super) fn audit_punct_seq<S: AsRef<[GlyphId]>>(
    ctx: &SequenceContext<'_>,
    sets: &[S],
    idx: &GlyphIndex,
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    audit_punct_seq_inner(ctx, sets.len(), &|slot| sets[slot].as_ref(), idx, skips, st)
}

#[inline(never)]
fn audit_punct_seq_inner<'a>(
    ctx: &SequenceContext<'_>,
    sets_len: usize,
    set_at: &dyn Fn(usize) -> &'a [GlyphId],
    idx: &GlyphIndex,
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let rsets = f1.seq_rule_sets();
            visit_covered(sets_len, set_at, idx, &f1.coverage(), st, &mut |_, tok, _, ci, st: &mut PunctAudit| {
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
                        &mut empty(),
                        &mut rule
                            .input_sequence()
                            .iter()
                            .map(|gid| Ok(idx.glyph_mask(gid, elig))),
                        &mut empty(),
                        skips,
                        st,
                    )?;
                }
                Some(())
            })
        }
        SequenceContext::Format2(f2) => {
            let cov = f2.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible_ap());
            if cov_m == 0 {
                return Some(());
            }
            let (cd, rsets) = (f2.class_def(), f2.class_seq_rule_sets());
            let cm = ClassMasks::build(idx, &cd, st.eligible_ap());
            for slot in 0..sets_len {
                let tok = all_slot_tok(slot);
                if !has_byte(cov_m, tok) {
                    continue;
                }
                let slice = set_at(slot);
                for &g in slice {
                    if !has_byte(st.eligible_ap(), tok) {
                        break;
                    }
                    if slice.len() > 1 && cov.get(g).is_none() {
                        continue;
                    }
                    let Some(rs) = rsets.get(usize::from(cd.get(g))).ok()? else {
                        continue;
                    };
                    for rule in rs.class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        let elig = st.eligible_ap();
                        audit_punct_rule(
                            1_u128 << tok,
                            &mut empty(),
                            &mut rule.input_sequence().iter().map(|c| Ok(cm.mask(c, elig))),
                            &mut empty(),
                            skips,
                            st,
                        )?;
                    }
                }
            }
            Some(())
        }
        SequenceContext::Format3(f3) => {
            if f3.seq_lookup_records().is_empty() {
                return Some(());
            }
            let mut it = f3.coverages().iter();
            let in0 = idx.covered_mask(&it.next()?.ok()?, st.eligible_ap());
            if in0 == 0 {
                return Some(());
            }
            let elig = st.eligible_ap();
            audit_punct_rule(
                in0,
                &mut empty(),
                &mut it.map(|c| c.map(|cov| idx.covered_mask(&cov, elig))),
                &mut empty(),
                skips,
                st,
            )
        }
    }
}

#[inline]
pub(super) fn audit_punct_chained<S: AsRef<[GlyphId]>>(
    ctx: &ChainedSequenceContext<'_>,
    sets: &[S],
    idx: &GlyphIndex,
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    audit_punct_chained_inner(ctx, sets.len(), &|slot| sets[slot].as_ref(), idx, skips, st)
}

#[inline(never)]
fn audit_punct_chained_inner<'a>(
    ctx: &ChainedSequenceContext<'_>,
    sets_len: usize,
    set_at: &dyn Fn(usize) -> &'a [GlyphId],
    idx: &GlyphIndex,
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let rsets = f1.chained_seq_rule_sets();
            visit_covered(sets_len, set_at, idx, &f1.coverage(), st, &mut |_, tok, _, ci, st: &mut PunctAudit| {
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
                        &mut rule
                            .backtrack_sequence()
                            .iter()
                            .map(|gid| Ok(idx.glyph_mask(gid, ALL_AUDITED_AND_PUNCT_MASK))),
                        &mut rule
                            .input_sequence()
                            .iter()
                            .map(|gid| Ok(idx.glyph_mask(gid, elig))),
                        &mut rule
                            .lookahead_sequence()
                            .iter()
                            .map(|gid| Ok(idx.glyph_mask(gid, ALL_AUDITED_AND_PUNCT_MASK))),
                        skips,
                        st,
                    )?;
                }
                Some(())
            })
        }
        ChainedSequenceContext::Format2(f2) => {
            let cov = f2.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible_ap());
            if cov_m == 0 {
                return Some(());
            }
            let rsets = f2.chained_class_seq_rule_sets();
            let (bcd, icd, lcd) = (
                f2.backtrack_class_def(),
                f2.input_class_def(),
                f2.lookahead_class_def(),
            );
            let bcm = ClassMasks::build(idx, &bcd, ALL_AUDITED_AND_PUNCT_MASK);
            let icm = ClassMasks::build(idx, &icd, st.eligible_ap());
            let lcm = ClassMasks::build(idx, &lcd, ALL_AUDITED_AND_PUNCT_MASK);
            for slot in 0..sets_len {
                let tok = all_slot_tok(slot);
                if !has_byte(cov_m, tok) {
                    continue;
                }
                let slice = set_at(slot);
                for &g in slice {
                    if !has_byte(st.eligible_ap(), tok) {
                        break;
                    }
                    if slice.len() > 1 && cov.get(g).is_none() {
                        continue;
                    }
                    let Some(rs) = rsets.get(usize::from(icd.get(g))).ok()? else {
                        continue;
                    };
                    for rule in rs.chained_class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        let elig = st.eligible_ap();
                        audit_punct_rule(
                            1_u128 << tok,
                            &mut rule.backtrack_sequence().iter().map(|c| Ok(bcm.mask(c, ALL_AUDITED_AND_PUNCT_MASK))),
                            &mut rule.input_sequence().iter().map(|c| Ok(icm.mask(c, elig))),
                            &mut rule.lookahead_sequence().iter().map(|c| Ok(lcm.mask(c, ALL_AUDITED_AND_PUNCT_MASK))),
                            skips,
                            st,
                        )?;
                    }
                }
            }
            Some(())
        }
        ChainedSequenceContext::Format3(f3) => {
            if f3.seq_lookup_records().is_empty() {
                return Some(());
            }
            let mut it = f3.input_coverages().iter();
            let in0 = idx.covered_mask(&it.next()?.ok()?, st.eligible_ap());
            if in0 == 0 {
                return Some(());
            }
            let elig = st.eligible_ap();
            audit_punct_rule(
                in0,
                &mut f3
                    .backtrack_coverages()
                    .iter()
                    .map(|c| c.map(|cov| idx.covered_mask(&cov, ALL_AUDITED_AND_PUNCT_MASK))),
                &mut it.map(|c| c.map(|cov| idx.covered_mask(&cov, elig))),
                &mut f3
                    .lookahead_coverages()
                    .iter()
                    .map(|c| c.map(|cov| idx.covered_mask(&cov, ALL_AUDITED_AND_PUNCT_MASK))),
                skips,
                st,
            )
        }
    }
}

#[inline]
pub(super) fn audit_gsub_punct(
    gsub: &Gsub<'_>,
    active: &[u16],
    is_mark: &impl Fn(GlyphId) -> bool,
    reach: &mut [SlotReach],
    st: &mut PunctAudit,
) -> Option<()> {
    audit_gsub_punct_inner(gsub, active, is_mark, reach, st)
}

#[inline(never)]
fn audit_gsub_punct_inner(
    gsub: &Gsub<'_>,
    active: &[u16],
    is_mark: &dyn Fn(GlyphId) -> bool,
    reach: &mut [SlotReach],
    st: &mut PunctAudit,
) -> Option<()> {
    let lookups = gsub.lookup_list().ok()?;
    let mut gidx = GlyphIndex::from_sets(reach, all_slot_tok);
    for &idx in active {
        if st.punct_eligible == 0 {
            return Some(());
        }
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = skips_non_marks(lookup.lookup_flag());
        match lookup.subtables().ok()? {
            SubstitutionSubtables::EmptyExtension => {}
            SubstitutionSubtables::Single(subs) => {
                let mut grew = false;
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    for p in 0..PUNCT_COUNT {
                        if !st.has_punct(p) {
                            continue;
                        }
                        let slot = TOTAL_SLOTS + p;
                        for i in 0..reach[slot].len() {
                            if let Some(next) = sub.apply(reach[slot][i]).ok()? {
                                if is_format_ignorable_punct(p) || is_mark(next) {
                                    st.punct_eligible &= !(1_u16 << p);
                                    break;
                                }
                                if !reach[slot].contains(&next) {
                                    reach[slot].push(next);
                                    st.multi_reach_mask |= 1_u16 << p;
                                    grew = true;
                                }
                            }
                        }
                    }
                }
                if grew {
                    gidx = GlyphIndex::from_sets(reach, all_slot_tok);
                }
            }
            SubstitutionSubtables::Multiple(subs) => {
                for sub in subs.iter() {
                    st.drop_cov(&gidx, &sub.ok()?.coverage());
                }
            }
            SubstitutionSubtables::Alternate(subs) => {
                for sub in subs.iter() {
                    st.drop_cov(&gidx, &sub.ok()?.coverage());
                }
            }
            SubstitutionSubtables::Ligature(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let (cov, lsets) = (sub.coverage(), sub.ligature_sets());
                    if skips {
                        st.drop_cov(&gidx, &cov);
                        continue;
                    }
                    let sets: &[SlotReach] = reach;
                    visit_covered(sets.len(), &|s| sets[s].as_slice(), &gidx, &cov, st, &mut |s1, tok1, _, ci, st: &mut PunctAudit| {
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
                                &mut empty(),
                                &mut components.iter().map(|gid| Ok(gidx.glyph_mask(gid, elig))),
                                &mut empty(),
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
                    audit_punct_seq(&sub.ok()?, reach, &gidx, skips, st)?;
                }
            }
            SubstitutionSubtables::ChainContextual(subs) => {
                for sub in subs.iter() {
                    audit_punct_chained(&sub.ok()?, reach, &gidx, skips, st)?;
                }
            }
            SubstitutionSubtables::Reverse(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let in0 = gidx.covered_mask(&sub.coverage(), st.eligible_ap());
                    if in0 != 0 {
                        audit_punct_rule(
                            in0,
                            &mut sub.backtrack_coverages().iter().map(|c| {
                                c.map(|cov| gidx.covered_mask(&cov, ALL_AUDITED_AND_PUNCT_MASK))
                            }),
                            &mut empty(),
                            &mut sub.lookahead_coverages().iter().map(|c| {
                                c.map(|cov| gidx.covered_mask(&cov, ALL_AUDITED_AND_PUNCT_MASK))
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
