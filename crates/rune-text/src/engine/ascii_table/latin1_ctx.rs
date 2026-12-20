//! Bounded single-input (`input_len == 1`), unflagged (`lookup_flag == 0`) contextual `GSUB`
//! neighbour-condition audit and matching for [`super::Latin1Table`].
//!
//! Instead of dropping an entire anchor glyph (such as `[` or `]` in Inter's case-sensitive
//! `calt` lookup) whenever its contextual rule could match somewhere in the eligible ASCII ∪
//! Latin-1 alphabet, the audit records exact per-offset backtrack/lookahead slot bitmasks (up to
//! [`MAX_COND_BACK`], [`MAX_COND_LOOK`], and [`MAX_COND_RULES`]) over each candidate's full
//! reachable glyph set. Any rule that is flagged, multi-input, unconditional (`back_len == 0 &&
//! look_len == 0`), or exceeds a bound fails closed by dropping the anchor from the safe mask.
//!
//! Matching operates strictly on decoded **character** offsets (1 byte for printable ASCII, 2 bytes
//! for precomposed Latin-1 `0xC3 0x80..=0xBF`), never raw UTF-8 byte offsets, and skips scanning
//! entirely when the row contains no conditional anchor or adjacent-slot character.

#![forbid(unsafe_code)]

use rune_font::FontError;
use rune_font::audit::{ChainedSequenceContext, SequenceContext, Subtables};

use super::latin1::{GlyphSets, cov_union_iter};
use super::{ASCII_COUNT, ASCII_START, LATIN1_COUNT, has_byte, latin1_slot};

pub(super) const MAX_COND_BACK: usize = 6;
pub(super) const MAX_COND_LOOK: usize = 6;
pub(super) const MAX_COND_RULES: usize = 64;

/// Combined slot bitmask over printable ASCII (`0x20..=0x7E`, bit = byte) and precomposed Latin-1
/// letters (`U+00C0..=U+00FF \ {×, ÷}`, bit = `cp - 0xC0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SlotMask {
    pub(super) asc: u128,
    pub(super) lat: u64,
}

impl SlotMask {
    #[inline]
    pub(super) const fn is_empty(self) -> bool {
        self.asc == 0 && self.lat == 0
    }

    #[inline]
    pub(super) const fn intersects(self, other: Self) -> bool {
        (self.asc & other.asc) != 0 || (self.lat & other.lat) != 0
    }

    #[inline]
    pub(super) const fn and(self, other: Self) -> Self {
        Self {
            asc: self.asc & other.asc,
            lat: self.lat & other.lat,
        }
    }

    #[inline]
    pub(super) fn or_assign(&mut self, other: Self) {
        self.asc |= other.asc;
        self.lat |= other.lat;
    }

    #[inline]
    const fn matches_char(self, is_lat: bool, code: u8) -> bool {
        if is_lat {
            code < LATIN1_COUNT as u8 && (self.lat & (1_u64 << code)) != 0
        } else {
            code >= ASCII_START && code < 0x7f && has_byte(self.asc, code)
        }
    }
}

/// A single bounded contextual `GSUB` rule anchored at character index `i` (`input_len == 1`).
///
/// - `back[k]` tests character `i - 1 - k` for `k in 0..back_len` (OpenType backtrack order).
/// - `in0` tests character `i`.
/// - `look[k]` tests character `i + 1 + k` for `k in 0..look_len` (OpenType lookahead order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Latin1CondRule {
    in0: SlotMask,
    adj: SlotMask,
    back_len: u8,
    look_len: u8,
    back: [SlotMask; MAX_COND_BACK],
    look: [SlotMask; MAX_COND_LOOK],
}

/// Result of auditing one contextual `GSUB` rule against the currently-safe candidate masks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CondOutcome {
    /// At least one anchor/context slot is empty; the rule cannot fire on the safe set.
    Skip,
    /// Rule was recorded (or merged) as a bounded neighbour condition; keep auditing siblings.
    Recorded,
    /// Rule cannot be guarded conditionally; caller must drop `in0` from the safe set.
    Drop,
}

#[inline]
fn compute_adj(
    back_len: usize,
    look_len: usize,
    back: &[SlotMask; MAX_COND_BACK],
    look: &[SlotMask; MAX_COND_LOOK],
) -> SlotMask {
    let mut adj = SlotMask::default();
    if back_len > 0 {
        adj.or_assign(back[0]);
    }
    if look_len > 0 {
        adj.or_assign(look[0]);
    }
    adj
}

fn push_or_merge(rules: &mut Vec<Latin1CondRule>, rule: Latin1CondRule) -> bool {
    let bl = usize::from(rule.back_len);
    let ll = usize::from(rule.look_len);
    if (bl == 0 && ll == 0) || bl > MAX_COND_BACK || ll > MAX_COND_LOOK {
        return false;
    }
    for existing in rules.iter_mut() {
        if existing.back_len == rule.back_len
            && existing.look_len == rule.look_len
            && existing.back[..bl] == rule.back[..bl]
            && existing.look[..ll] == rule.look[..ll]
        {
            existing.in0.or_assign(rule.in0);
            existing.adj.or_assign(rule.adj);
            return true;
        }
    }
    if rules.len() >= MAX_COND_RULES {
        return false;
    }
    rules.push(rule);
    true
}

/// Audits one contextual/chained-contextual `GSUB` rule (with non-empty `seq_lookup_records`).
///
/// Returns `Some(CondOutcome::Skip)` immediately when `in0` or any visited slot mask is empty, and
/// `None` if a visited element yields `FontError`. Past [`MAX_COND_BACK`] or [`MAX_COND_LOOK`], it
/// keeps scanning remaining non-empty elements rather than dropping early so an unreachable
/// trailing slot still skips (and a malformed trailing entry still fails closed with `None`).
#[inline(never)]
fn audit_cond_rule(
    in0: SlotMask,
    back_it: &mut dyn Iterator<Item = Result<SlotMask, FontError>>,
    rest_it: &mut dyn Iterator<Item = Result<SlotMask, FontError>>,
    look_it: &mut dyn Iterator<Item = Result<SlotMask, FontError>>,
    unflagged: bool,
    rules: &mut Vec<Latin1CondRule>,
) -> Option<CondOutcome> {
    if in0.is_empty() {
        return Some(CondOutcome::Skip);
    }
    let mut back = [SlotMask::default(); MAX_COND_BACK];
    let mut bl = 0_usize;
    let mut overflow = false;
    for res in back_it {
        let m = res.ok()?;
        if m.is_empty() {
            return Some(CondOutcome::Skip);
        }
        if bl < MAX_COND_BACK {
            back[bl] = m;
        } else {
            overflow = true;
        }
        bl += 1;
    }
    let mut has_rest = false;
    for res in rest_it {
        let m = res.ok()?;
        if m.is_empty() {
            return Some(CondOutcome::Skip);
        }
        has_rest = true;
    }
    let mut look = [SlotMask::default(); MAX_COND_LOOK];
    let mut ll = 0_usize;
    for res in look_it {
        let m = res.ok()?;
        if m.is_empty() {
            return Some(CondOutcome::Skip);
        }
        if ll < MAX_COND_LOOK {
            look[ll] = m;
        } else {
            overflow = true;
        }
        ll += 1;
    }
    if !unflagged || has_rest || overflow || (bl == 0 && ll == 0) {
        return Some(CondOutcome::Drop);
    }
    let rule = Latin1CondRule {
        in0,
        adj: compute_adj(bl, ll, &back, &look),
        back_len: bl as u8,
        look_len: ll as u8,
        back,
        look,
    };
    Some(if push_or_merge(rules, rule) {
        CondOutcome::Recorded
    } else {
        CondOutcome::Drop
    })
}

/// Audits `GSUB` type 5 (`SequenceContext`, formats 1–3). Because `SequenceContext` carries no
/// backtrack or lookahead, every reachable rule with non-empty `seq_lookup_records` is either
/// unconditional or multi-input and drops `in0`.
pub(super) fn audit_contextual(
    subs: Subtables<'_, SequenceContext<'_>>,
    unflagged: bool,
    gs: &mut GlyphSets,
    cond_rules: &mut Vec<Latin1CondRule>,
) -> Option<()> {
    for sub in subs.iter() {
        match sub.ok()? {
            SequenceContext::Format1(f1) => {
                let (cov, rsets) = (f1.coverage(), f1.seq_rule_sets());
                for (g, ci) in cov_union_iter(gs, &cov) {
                    let Some(rs) = rsets.get(ci).ok()? else {
                        continue;
                    };
                    let in0 = gs.mask_gid(g);
                    if in0.is_empty() {
                        continue;
                    }
                    for rule in rs.seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        if audit_cond_rule(
                            in0,
                            &mut std::iter::empty(),
                            &mut rule.input_sequence().iter().map(|c| Ok(gs.mask_gid(c))),
                            &mut std::iter::empty(),
                            unflagged,
                            cond_rules,
                        )? == CondOutcome::Drop
                        {
                            gs.drop_mask(in0);
                            break;
                        }
                    }
                }
            }
            SequenceContext::Format2(f2) => {
                let (cov, cd, rsets) = (f2.coverage(), f2.class_def(), f2.class_seq_rule_sets());
                for (ci, rs) in rsets.iter().enumerate() {
                    let Some(rs) = rs.ok()? else {
                        continue;
                    };
                    let in0 = gs.mask_cov_class(&cov, &cd, u16::try_from(ci).ok()?);
                    if in0.is_empty() {
                        continue;
                    }
                    for rule in rs.class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        if audit_cond_rule(
                            in0,
                            &mut std::iter::empty(),
                            &mut rule
                                .input_sequence()
                                .iter()
                                .map(|c| Ok(gs.mask_class(&cd, c))),
                            &mut std::iter::empty(),
                            unflagged,
                            cond_rules,
                        )? == CondOutcome::Drop
                        {
                            gs.drop_mask(in0);
                            break;
                        }
                    }
                }
            }
            SequenceContext::Format3(f3) => {
                if f3.seq_lookup_records().is_empty() {
                    continue;
                }
                let mut it = f3.coverages().iter();
                let in0 = gs.mask_cov(&it.next()?.ok()?);
                if audit_cond_rule(
                    in0,
                    &mut std::iter::empty(),
                    &mut it.map(|c| c.map(|cov| gs.mask_cov(&cov))),
                    &mut std::iter::empty(),
                    unflagged,
                    cond_rules,
                )? == CondOutcome::Drop
                {
                    gs.drop_mask(in0);
                }
            }
        }
    }
    Some(())
}

/// Audits `GSUB` type 6 (`ChainedSequenceContext`, formats 1–3), recording bounded unflagged
/// single-input rules with non-empty backtrack or lookahead and dropping `in0` otherwise.
pub(super) fn audit_chain_contextual(
    subs: Subtables<'_, ChainedSequenceContext<'_>>,
    unflagged: bool,
    gs: &mut GlyphSets,
    cond_rules: &mut Vec<Latin1CondRule>,
) -> Option<()> {
    for sub in subs.iter() {
        match sub.ok()? {
            ChainedSequenceContext::Format1(f1) => {
                let (cov, rsets) = (f1.coverage(), f1.chained_seq_rule_sets());
                for (g, ci) in cov_union_iter(gs, &cov) {
                    let Some(rs) = rsets.get(ci).ok()? else {
                        continue;
                    };
                    let in0 = gs.mask_gid(g);
                    if in0.is_empty() {
                        continue;
                    }
                    for rule in rs.chained_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        if audit_cond_rule(
                            in0,
                            &mut rule.backtrack_sequence().iter().map(|c| Ok(gs.mask_gid(c))),
                            &mut rule.input_sequence().iter().map(|c| Ok(gs.mask_gid(c))),
                            &mut rule.lookahead_sequence().iter().map(|c| Ok(gs.mask_gid(c))),
                            unflagged,
                            cond_rules,
                        )? == CondOutcome::Drop
                        {
                            gs.drop_mask(in0);
                            break;
                        }
                    }
                }
            }
            ChainedSequenceContext::Format2(f2) => {
                let (cov, bcd, icd, lcd, rsets) = (
                    f2.coverage(),
                    f2.backtrack_class_def(),
                    f2.input_class_def(),
                    f2.lookahead_class_def(),
                    f2.chained_class_seq_rule_sets(),
                );
                for (ci, rs) in rsets.iter().enumerate() {
                    let Some(rs) = rs.ok()? else {
                        continue;
                    };
                    let in0 = gs.mask_cov_class(&cov, &icd, u16::try_from(ci).ok()?);
                    if in0.is_empty() {
                        continue;
                    }
                    for rule in rs.chained_class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        if audit_cond_rule(
                            in0,
                            &mut rule
                                .backtrack_sequence()
                                .iter()
                                .map(|c| Ok(gs.mask_class(&bcd, c))),
                            &mut rule
                                .input_sequence()
                                .iter()
                                .map(|c| Ok(gs.mask_class(&icd, c))),
                            &mut rule
                                .lookahead_sequence()
                                .iter()
                                .map(|c| Ok(gs.mask_class(&lcd, c))),
                            unflagged,
                            cond_rules,
                        )? == CondOutcome::Drop
                        {
                            gs.drop_mask(in0);
                            break;
                        }
                    }
                }
            }
            ChainedSequenceContext::Format3(f3) => {
                if f3.seq_lookup_records().is_empty() {
                    continue;
                }
                let mut it = f3.input_coverages().iter();
                let in0 = gs.mask_cov(&it.next()?.ok()?);
                if audit_cond_rule(
                    in0,
                    &mut f3
                        .backtrack_coverages()
                        .iter()
                        .map(|c| c.map(|cov| gs.mask_cov(&cov))),
                    &mut it.map(|c| c.map(|cov| gs.mask_cov(&cov))),
                    &mut f3
                        .lookahead_coverages()
                        .iter()
                        .map(|c| c.map(|cov| gs.mask_cov(&cov))),
                    unflagged,
                    cond_rules,
                )? == CondOutcome::Drop
                {
                    gs.drop_mask(in0);
                }
            }
        }
    }
    Some(())
}

/// Compact indexed set of up to 64 single-input conditional `GSUB` rules for deferred Latin-1 rows.
pub(super) struct Latin1CondRuleSet {
    anchor_mask: SlotMask,
    adj_union_mask: SlotMask,
    asc_slot_rules: [u64; ASCII_COUNT],
    lat_slot_rules: [u64; LATIN1_COUNT],
    rules: Box<[Latin1CondRule]>,
}

impl Latin1CondRuleSet {
    /// Finalizes `raw` against the final `safe` mask (after both `GSUB` and `GPOS` audits),
    /// pruning rules whose anchor or any required neighbour slot became empty.
    pub(super) fn from_audited(raw: Vec<Latin1CondRule>, safe: SlotMask) -> Option<Box<Self>> {
        let mut rules = Vec::with_capacity(raw.len().min(MAX_COND_RULES));
        let mut asc_slot_rules = [0_u64; ASCII_COUNT];
        let mut lat_slot_rules = [0_u64; LATIN1_COUNT];
        let mut anchor_mask = SlotMask::default();
        let mut adj_union_mask = SlotMask::default();

        'next: for mut rule in raw {
            if rules.len() >= MAX_COND_RULES {
                break;
            }
            let bl = usize::from(rule.back_len);
            let ll = usize::from(rule.look_len);
            if (bl == 0 && ll == 0) || bl > MAX_COND_BACK || ll > MAX_COND_LOOK {
                continue;
            }
            rule.in0 = rule.in0.and(safe);
            if rule.in0.is_empty() {
                continue;
            }
            for slot in &mut rule.back[..bl] {
                *slot = slot.and(safe);
                if slot.is_empty() {
                    continue 'next;
                }
            }
            rule.back[bl..].fill(SlotMask::default());
            for slot in &mut rule.look[..ll] {
                *slot = slot.and(safe);
                if slot.is_empty() {
                    continue 'next;
                }
            }
            rule.look[ll..].fill(SlotMask::default());
            rule.adj = compute_adj(bl, ll, &rule.back, &rule.look);

            let bit = 1_u64 << rules.len();
            anchor_mask.or_assign(rule.in0);
            adj_union_mask.or_assign(rule.adj);
            let mut rem_a = rule.in0.asc;
            while rem_a != 0 {
                let b = rem_a.trailing_zeros() as u8;
                if b >= ASCII_START && usize::from(b - ASCII_START) < ASCII_COUNT {
                    asc_slot_rules[usize::from(b - ASCII_START)] |= bit;
                }
                rem_a &= rem_a - 1;
            }
            let mut rem_l = rule.in0.lat;
            while rem_l != 0 {
                let s = rem_l.trailing_zeros() as usize;
                if s < LATIN1_COUNT {
                    lat_slot_rules[s] |= bit;
                }
                rem_l &= rem_l - 1;
            }
            rules.push(rule);
        }

        if rules.is_empty() {
            None
        } else {
            Some(Box::new(Self {
                anchor_mask,
                adj_union_mask,
                asc_slot_rules,
                lat_slot_rules,
                rules: rules.into_boxed_slice(),
            }))
        }
    }

    /// Returns `true` if any recorded rule can match `bytes` (a pre-validated printable ASCII +
    /// precomposed Latin-1 UTF-8 row with presence masks `asc_mask` and `lat_mask`). Fails closed
    /// (`true`) if an unexpected byte sequence is encountered during decoding.
    #[inline]
    pub(super) fn matches_row(&self, bytes: &[u8], asc_mask: u128, lat_mask: u64) -> bool {
        let used = SlotMask {
            asc: asc_mask,
            lat: lat_mask,
        };
        if !used.intersects(self.anchor_mask) || !used.intersects(self.adj_union_mask) {
            return false;
        }
        self.matches_row_slow(bytes, used)
    }

    fn matches_row_slow(&self, bytes: &[u8], used: SlotMask) -> bool {
        let mut active = 0_u64;
        let mut active_in0 = SlotMask::default();
        for (idx, rule) in self.rules.iter().enumerate() {
            if !used.intersects(rule.in0) || !used.intersects(rule.adj) {
                continue;
            }
            let bl = usize::from(rule.back_len);
            let ll = usize::from(rule.look_len);
            if rule.back[..bl].iter().all(|m| used.intersects(*m))
                && rule.look[..ll].iter().all(|m| used.intersects(*m))
            {
                active |= 1_u64 << idx;
                active_in0.or_assign(rule.in0);
            }
        }
        if active == 0 {
            return false;
        }
        let mut pos = 0_usize;
        while pos < bytes.len() {
            let Some((next_pos, is_lat, code)) = decode_next(bytes, pos) else {
                return true;
            };
            if active_in0.matches_char(is_lat, code) {
                let mut cand = active
                    & if is_lat {
                        self.lat_slot_rules[usize::from(code)]
                    } else {
                        self.asc_slot_rules[usize::from(code - ASCII_START)]
                    };
                while cand != 0 {
                    let idx = cand.trailing_zeros() as usize;
                    if rule_matches_at(&self.rules[idx], bytes, pos, next_pos) {
                        return true;
                    }
                    cand &= cand - 1;
                }
            }
            pos = next_pos;
        }
        false
    }
}

#[inline]
fn decode_next(bytes: &[u8], start: usize) -> Option<(usize, bool, u8)> {
    let &b0 = bytes.get(start)?;
    if b0 < 0x80 {
        (ASCII_START..0x7f)
            .contains(&b0)
            .then_some((start + 1, false, b0))
    } else {
        let &b1 = bytes.get(start + 1)?;
        Some((start + 2, true, latin1_slot(b0, b1)? as u8))
    }
}

#[inline]
fn decode_prev(bytes: &[u8], end: usize) -> Option<(usize, bool, u8)> {
    if end == 0 {
        return None;
    }
    let last = *bytes.get(end - 1)?;
    if last < 0x80 {
        (ASCII_START..0x7f)
            .contains(&last)
            .then_some((end - 1, false, last))
    } else if end >= 2 {
        Some((
            end - 2,
            true,
            latin1_slot(*bytes.get(end - 2)?, last)? as u8,
        ))
    } else {
        None
    }
}

fn rule_matches_at(rule: &Latin1CondRule, bytes: &[u8], start: usize, next_start: usize) -> bool {
    let mut bpos = start;
    for &mask in &rule.back[..usize::from(rule.back_len)] {
        if bpos == 0 {
            return false;
        }
        let Some((prev, is_lat, code)) = decode_prev(bytes, bpos) else {
            return true;
        };
        if !mask.matches_char(is_lat, code) {
            return false;
        }
        bpos = prev;
    }
    let mut lpos = next_start;
    for &mask in &rule.look[..usize::from(rule.look_len)] {
        if lpos >= bytes.len() {
            return false;
        }
        let Some((next, is_lat, code)) = decode_next(bytes, lpos) else {
            return true;
        };
        if !mask.matches_char(is_lat, code) {
            return false;
        }
        lpos = next;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asc(b: u8) -> SlotMask {
        SlotMask {
            asc: 1_u128 << b,
            lat: 0,
        }
    }

    fn lat(ch: char) -> SlotMask {
        SlotMask {
            asc: 0,
            lat: 1_u64 << (ch as u32 - 0xC0),
        }
    }

    fn all_of(s: &str) -> SlotMask {
        let mut m = SlotMask::default();
        for ch in s.chars() {
            if ch.is_ascii() {
                m.asc |= 1_u128 << (ch as u8);
            } else {
                m.lat |= 1_u64 << (ch as u32 - 0xC0);
            }
        }
        m
    }

    fn masks_of(s: &str) -> (u128, u64) {
        let m = all_of(s);
        (m.asc, m.lat)
    }

    fn ok_iter(xs: &[SlotMask]) -> impl Iterator<Item = Result<SlotMask, FontError>> + '_ {
        xs.iter().copied().map(Ok)
    }

    #[test]
    fn backtrack_lookahead_order_bounds_and_utf8_latin1_neighbours() {
        let mut raw = Vec::new();
        // `back[0] = ' '` (i-1), `back[1] = 'é'` (i-2), `in0 = '['`, `look[0] = 'D'` (i+1), `look[1] = 'à'` (i+2).
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&[asc(b' '), lat('é')]),
                &mut std::iter::empty(),
                &mut ok_iter(&[asc(b'D'), lat('à')]),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Recorded),
        );
        // Multi-byte Latin-1 immediately preceding `[` and immediately following `]`.
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&[lat('é')]),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Recorded),
        );
        assert_eq!(
            audit_cond_rule(
                asc(b']'),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                &mut ok_iter(&[lat('é')]),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Recorded),
        );
        let safe = all_of(" []éàDda");
        // Isolate the 2-slot backtrack/lookahead rule when testing swapped ` é[` order so the
        // separate adjacent `é[` rule does not match it.
        let order_only = Latin1CondRuleSet::from_audited(raw[..1].to_vec(), safe).expect("order");
        let (oa, ol) = masks_of("é [Dà]");
        assert!(order_only.matches_row("é [Dà]".as_bytes(), oa, ol));
        for swapped in [" é[Dà]", "é [àD]"] {
            let (a, l) = masks_of(swapped);
            assert!(
                !order_only.matches_row(swapped.as_bytes(), a, l),
                "unexpected order match on {swapped:?}"
            );
        }
        let set = Latin1CondRuleSet::from_audited(raw, safe).expect("rules");
        for hit in ["é [Dà]", "é[a]", "[a]é"] {
            let (a, l) = masks_of(hit);
            assert!(
                set.matches_row(hit.as_bytes(), a, l),
                "expected match on {hit:?}"
            );
        }
        for miss in ["éa [Dà]", "é [dà]", "é [Da]", "[", "]", "[a]", "é [D"] {
            let (a, l) = masks_of(miss);
            assert!(
                !set.matches_row(miss.as_bytes(), a, l),
                "unexpected match on {miss:?}"
            );
        }
        // Invalid/truncated UTF-8 must fail closed (`true`).
        let (a, l) = masks_of("[é");
        assert!(set.matches_row(b"\xC3[", a, l));
        assert!(set.matches_row(b"[\xC3", a, l));
    }

    #[test]
    fn fail_closed_on_flagged_multi_input_unconditional_errors_and_overflow() {
        let mut raw = Vec::new();
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&[asc(b'A')]),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                false,
                &mut raw,
            ),
            Some(CondOutcome::Drop),
        );
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&[asc(b'A')]),
                &mut ok_iter(&[asc(b'B')]),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Drop),
        );
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Drop),
        );
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut std::iter::once(Err(FontError::UnexpectedEof)),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            None,
        );
        let seven = [asc(b'A'); MAX_COND_BACK + 1];
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&seven),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Drop),
        );
        let mut seven_unreach = seven;
        seven_unreach[MAX_COND_BACK] = SlotMask::default();
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&seven_unreach),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Skip),
        );
        for b in ASCII_START..(ASCII_START + MAX_COND_RULES as u8) {
            assert_eq!(
                audit_cond_rule(
                    asc(b'['),
                    &mut ok_iter(&[asc(b)]),
                    &mut std::iter::empty(),
                    &mut std::iter::empty(),
                    true,
                    &mut raw,
                ),
                Some(CondOutcome::Recorded),
            );
        }
        // Identical context merges instead of overflowing.
        assert_eq!(
            audit_cond_rule(
                asc(b']'),
                &mut ok_iter(&[asc(ASCII_START)]),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Recorded),
        );
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&[asc(ASCII_START + MAX_COND_RULES as u8)]),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut raw,
            ),
            Some(CondOutcome::Drop),
        );
        // Finalization prunes rules whose anchor or required neighbour became absent from `safe`.
        assert!(Latin1CondRuleSet::from_audited(raw, asc(b'A')).is_none());
        let mut one = Vec::new();
        assert_eq!(
            audit_cond_rule(
                asc(b'['),
                &mut ok_iter(&[asc(b'A')]),
                &mut std::iter::empty(),
                &mut std::iter::empty(),
                true,
                &mut one,
            ),
            Some(CondOutcome::Recorded),
        );
        assert!(Latin1CondRuleSet::from_audited(one, asc(b'[')).is_none());
    }
}
