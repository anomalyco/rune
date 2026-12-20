//! Bounded multi-byte OpenType contextual rule matching for [`super::AsciiShapeTable`].
//!
//! Preserves audited `GSUB` / `GPOS` contextual rules of length `>= 3` (such as Inter's
//! case-sensitive space-padded punctuation rules) instead of collapsing them into overly
//! broad 2-byte pairs in `fallback_next_mask`. Rules exceeding [`MAX_CTX_BACK`],
//! [`MAX_CTX_REST`], [`MAX_CTX_LOOK`], or [`MAX_CONTEXT_RULES`] fail closed to the 2-byte
//! pair projection in [`super::audit`].

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_font::audit::{Gpos, PositionSubtables};

use super::index::SlotReach;
use super::{
    ASCII_COUNT, ASCII_END, ASCII_START, AsciiShapeTable, PRINTABLE_MASK, has_byte, punct,
    scan_plain_ascii, slot_to_byte,
};

pub(super) const MAX_CTX_BACK: usize = 6;
pub(super) const MAX_CTX_REST: usize = 4;
pub(super) const MAX_CTX_LOOK: usize = 6;
pub(super) const MAX_CONTEXT_RULES: usize = 64;
pub(super) const MAX_IGNORE_RULES: usize = 32;

/// A single bounded contextual rule anchored at `bytes[i]`.
///
/// Slot layout relative to anchor `i`:
/// - `back[k]` tests `bytes[i - 1 - k]` for `k in 0..back_len` (OpenType backtrack order).
/// - `in0` tests `bytes[i]`.
/// - `rest[k]` tests `bytes[i + 1 + k]` for `k in 0..rest_len`.
/// - `look[k]` tests `bytes[i + 1 + rest_len + k]` for `k in 0..look_len`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ContextRule {
    pub in0: u128,
    pub adj_mask: u128,
    pub back_len: u8,
    pub rest_len: u8,
    pub look_len: u8,
    /// Bitmask into `ContextRuleSet::ignores` of preceding `ignore sub` rules in the same lookup.
    pub ignore_mask: u32,
    pub back: [u128; MAX_CTX_BACK],
    pub rest: [u128; MAX_CTX_REST],
    pub look: [u128; MAX_CTX_LOOK],
}

/// Normalizes ASCII tab (`\t`) to space (` `) so callers passing raw tab bytes against
/// space-mapped presence masks cannot slip past contextual rules.
#[inline]
pub(super) const fn normalize_byte(byte: u8) -> u8 {
    if byte == b'\t' { b' ' } else { byte }
}

/// Tests `raw` against a 128-bit audited-ASCII mask (`0x20..=0x7E`, `\r`, `\n`), normalizing
/// `\t` to `' '` and rejecting non-ASCII bytes (`>= 0x80`) without shift overflow.
#[inline]
const fn matches_slot(mask: u128, raw: u8) -> bool {
    let b = normalize_byte(raw);
    (matches!(b, ASCII_START..=ASCII_END) || b == b'\r' || b == b'\n') && has_byte(mask, b)
}

/// Tests `raw` strictly against printable ASCII (`0x20..=0x7E`) without normalizing `\t` to `' '`.
#[inline]
pub(super) const fn matches_exact_printable(mask: u128, raw: u8) -> bool {
    raw >= ASCII_START && raw <= ASCII_END && has_byte(mask, raw)
}

/// Computes the union of immediate-neighbour slot masks (`bytes[i - 1]` and `bytes[i + 1]`).
#[inline]
pub(super) const fn compute_adj_mask(
    back_len: u8,
    rest_len: u8,
    look_len: u8,
    back: &[u128; MAX_CTX_BACK],
    rest: &[u128; MAX_CTX_REST],
    look: &[u128; MAX_CTX_LOOK],
) -> u128 {
    let mut adj = 0_u128;
    if back_len > 0 {
        adj |= back[0];
    }
    if rest_len > 0 {
        adj |= rest[0];
    } else if look_len > 0 {
        adj |= look[0];
    }
    adj
}

/// Inserts `rule` into `rules`, coalescing rules with identical context slices by ORing `in0`.
///
/// Returns `false` if any slot length exceeds its bound or `rules` is full at
/// [`MAX_CONTEXT_RULES`] with no matching entry (caller must fail closed to 2-byte pairs).
pub(super) fn push_or_merge_rule(rules: &mut Vec<ContextRule>, mut rule: ContextRule) -> bool {
    let bl = usize::from(rule.back_len);
    let rl = usize::from(rule.rest_len);
    let ll = usize::from(rule.look_len);
    if bl > MAX_CTX_BACK || rl > MAX_CTX_REST || ll > MAX_CTX_LOOK {
        return false;
    }
    rule.adj_mask = compute_adj_mask(
        rule.back_len,
        rule.rest_len,
        rule.look_len,
        &rule.back,
        &rule.rest,
        &rule.look,
    );
    for existing in rules.iter_mut() {
        if existing.ignore_mask == rule.ignore_mask
            && existing.back_len == rule.back_len
            && existing.rest_len == rule.rest_len
            && existing.look_len == rule.look_len
            && existing.back[..bl] == rule.back[..bl]
            && existing.rest[..rl] == rule.rest[..rl]
            && existing.look[..ll] == rule.look[..ll]
        {
            existing.in0 |= rule.in0;
            existing.adj_mask |= rule.adj_mask;
            return true;
        }
    }
    if rules.len() >= MAX_CONTEXT_RULES {
        return false;
    }
    rules.push(rule);
    true
}

/// Inserts a single-input `ignore sub` rule by exact equality, returning its mask bit or `None`
/// (fail closed) when out of bounds, empty, or at [`MAX_IGNORE_RULES`].
pub(super) fn push_ignore_rule(
    ignores: &mut Vec<ContextRule>,
    mut rule: ContextRule,
) -> Option<u32> {
    let bl = usize::from(rule.back_len);
    let ll = usize::from(rule.look_len);
    if rule.rest_len != 0 || bl > MAX_CTX_BACK || ll > MAX_CTX_LOOK || rule.in0 == 0 {
        return None;
    }
    rule.adj_mask = 0;
    rule.ignore_mask = 0;
    rule.back[bl..].fill(0);
    rule.rest.fill(0);
    rule.look[ll..].fill(0);
    for (idx, existing) in ignores.iter().enumerate() {
        if existing.in0 == rule.in0
            && existing.back_len == rule.back_len
            && existing.look_len == rule.look_len
            && existing.back[..bl] == rule.back[..bl]
            && existing.look[..ll] == rule.look[..ll]
        {
            return Some(1_u32 << idx);
        }
    }
    if ignores.len() >= MAX_IGNORE_RULES {
        return None;
    }
    let bit = 1_u32 << ignores.len();
    ignores.push(rule);
    Some(bit)
}

/// Compact indexed set of up to 64 audited contextual rules for fast per-run rejection.
#[derive(Debug)]
pub(crate) struct ContextRuleSet {
    pub(crate) anchor_mask: u128,
    pub(crate) adj_union_mask: u128,
    slot_rules: [u64; ASCII_COUNT],
    rules: Box<[ContextRule]>,
    ignores: Box<[ContextRule]>,
}

impl ContextRuleSet {
    /// Finalizes audited rules against the final `eligible` mask, dropping unreachable rules and
    /// compacting any referenced exact-ASCII `ignore sub` guards (clearing bits of dropped ones).
    ///
    /// Returns `None` when no rule remains active.
    pub(super) fn from_audited(
        raw: Vec<ContextRule>,
        raw_ignores: Vec<ContextRule>,
        eligible: u128,
    ) -> Option<Box<Self>> {
        let printable_eligible = eligible & PRINTABLE_MASK;
        let mut rules = Vec::with_capacity(raw.len().min(MAX_CONTEXT_RULES));
        let mut slot_rules = [0_u64; ASCII_COUNT];
        let mut anchor_mask = 0_u128;
        let mut adj_union_mask = 0_u128;
        let mut referenced_ignores = 0_u32;

        'next_rule: for mut rule in raw {
            if rules.len() >= MAX_CONTEXT_RULES {
                break;
            }
            let bl = usize::from(rule.back_len);
            let rl = usize::from(rule.rest_len);
            let ll = usize::from(rule.look_len);
            if bl > MAX_CTX_BACK || rl > MAX_CTX_REST || ll > MAX_CTX_LOOK {
                continue;
            }
            rule.in0 &= printable_eligible;
            if rule.in0 == 0 {
                continue;
            }
            for slot in &mut rule.back[..bl] {
                *slot &= eligible;
                if *slot == 0 {
                    continue 'next_rule;
                }
            }
            rule.back[bl..].fill(0);
            for slot in &mut rule.rest[..rl] {
                *slot &= eligible;
                if *slot == 0 {
                    continue 'next_rule;
                }
            }
            rule.rest[rl..].fill(0);
            for slot in &mut rule.look[..ll] {
                *slot &= eligible;
                if *slot == 0 {
                    continue 'next_rule;
                }
            }
            rule.look[ll..].fill(0);
            rule.adj_mask = compute_adj_mask(
                rule.back_len,
                rule.rest_len,
                rule.look_len,
                &rule.back,
                &rule.rest,
                &rule.look,
            );
            let bit = 1_u64 << rules.len();
            anchor_mask |= rule.in0;
            adj_union_mask |= rule.adj_mask;
            let mut rem = rule.in0;
            while rem != 0 {
                let b = rem.trailing_zeros() as u8;
                slot_rules[usize::from(b - ASCII_START)] |= bit;
                rem &= rem - 1;
            }
            referenced_ignores |= rule.ignore_mask;
            rules.push(rule);
        }

        if rules.is_empty() {
            return None;
        }

        let mut ignores = Vec::new();
        if referenced_ignores != 0 {
            let mut bit_map = [0_u32; MAX_IGNORE_RULES];
            'next_ign: for (old_idx, mut ign) in
                raw_ignores.into_iter().take(MAX_IGNORE_RULES).enumerate()
            {
                if (referenced_ignores & (1_u32 << old_idx)) == 0 {
                    continue;
                }
                let bl = usize::from(ign.back_len);
                let ll = usize::from(ign.look_len);
                if bl > MAX_CTX_BACK || ign.rest_len != 0 || ll > MAX_CTX_LOOK {
                    continue;
                }
                ign.in0 &= printable_eligible;
                if ign.in0 == 0 {
                    continue;
                }
                for slot in &mut ign.back[..bl] {
                    *slot &= printable_eligible;
                    if *slot == 0 {
                        continue 'next_ign;
                    }
                }
                ign.back[bl..].fill(0);
                ign.rest.fill(0);
                for slot in &mut ign.look[..ll] {
                    *slot &= printable_eligible;
                    if *slot == 0 {
                        continue 'next_ign;
                    }
                }
                ign.look[ll..].fill(0);
                ign.adj_mask = 0;
                ign.ignore_mask = 0;
                bit_map[old_idx] = 1_u32 << ignores.len();
                ignores.push(ign);
            }
            for rule in &mut rules {
                let mut rem = rule.ignore_mask;
                let mut mapped = 0_u32;
                while rem != 0 {
                    let bit = rem.trailing_zeros() as usize;
                    mapped |= bit_map[bit];
                    rem &= rem - 1;
                }
                rule.ignore_mask = mapped;
            }
        }

        Some(Box::new(Self {
            anchor_mask,
            adj_union_mask,
            slot_rules,
            rules: rules.into_boxed_slice(),
            ignores: ignores.into_boxed_slice(),
        }))
    }

    /// Returns `(active_rule_bits, active_in0_mask)` for a run with byte-presence `used_mask`.
    #[inline]
    pub(super) fn active_for(&self, used_mask: u128) -> (u64, u128) {
        self.active_for_anchored(used_mask, used_mask)
    }

    /// Like [`Self::active_for`], requiring candidate anchors (`rule.in0`) in `anchor_mask` while
    /// permitting backtrack, remaining-input, and lookahead slots anywhere in `ctx_mask`.
    #[inline]
    pub(super) fn active_for_anchored(&self, anchor_mask: u128, ctx_mask: u128) -> (u64, u128) {
        let anchor = if has_byte(anchor_mask, b'\t') {
            anchor_mask | (1_u128 << b' ')
        } else {
            anchor_mask
        };
        if (anchor & self.anchor_mask) == 0 {
            return (0, 0);
        }
        let used = if has_byte(ctx_mask, b'\t') {
            ctx_mask | (1_u128 << b' ')
        } else {
            ctx_mask
        };
        if (used & self.adj_union_mask) == 0 {
            return (0, 0);
        }
        self.active_for_slow(anchor, used)
    }

    fn active_for_slow(&self, anchor: u128, used: u128) -> (u64, u128) {
        let mut active = 0_u64;
        let mut active_in0 = 0_u128;
        for (idx, rule) in self.rules.iter().enumerate() {
            if (anchor & rule.in0) == 0 || (used & rule.adj_mask) == 0 {
                continue;
            }
            let bl = usize::from(rule.back_len);
            let rl = usize::from(rule.rest_len);
            let ll = usize::from(rule.look_len);
            if rule.back[..bl].iter().all(|&m| (used & m) != 0)
                && rule.rest[..rl].iter().all(|&m| (used & m) != 0)
                && rule.look[..ll].iter().all(|&m| (used & m) != 0)
            {
                active |= 1_u64 << idx;
                active_in0 |= rule.in0;
            }
        }
        (active, active_in0)
    }

    #[inline]
    fn ignores_at(
        &self,
        bytes: &[u8],
        i: usize,
        mut mask: u32,
        ignore_bounds: Range<usize>,
    ) -> bool {
        let Some(&raw) = bytes.get(i) else {
            return false;
        };
        if raw < ASCII_START || raw > ASCII_END {
            return false;
        }
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            let ign = &self.ignores[idx];
            if has_byte(ign.in0, raw)
                && rule_matches_exact_at(ign, bytes, i, ignore_bounds.clone())
            {
                return true;
            }
            mask &= mask - 1;
        }
        false
    }

    /// Returns `true` if any non-ignored rule in `cand` matches `bytes` anchored at `i`.
    #[cfg(test)]
    #[inline]
    pub(super) fn matches_any_at(&self, bytes: &[u8], i: usize, cand: u64) -> bool {
        self.matches_any_in_bounds(bytes, i, cand, 0..bytes.len())
    }

    /// Like [`Self::matches_any_at`], refusing `ignore sub` suppression that reaches outside
    /// `ignore_bounds` (so outer raw-`cmap` context fails closed instead of suppressing a rule).
    #[inline]
    pub(super) fn matches_any_in_bounds(
        &self,
        bytes: &[u8],
        i: usize,
        cand: u64,
        ignore_bounds: Range<usize>,
    ) -> bool {
        let Some(&raw) = bytes.get(i) else {
            return false;
        };
        let b = normalize_byte(raw);
        if b < ASCII_START || b > ASCII_END {
            return false;
        }
        let mut mask = cand & self.slot_rules[usize::from(b - ASCII_START)];
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            let rule = &self.rules[idx];
            if rule_matches_at(rule, bytes, i)
                && (rule.ignore_mask == 0
                    || !self.ignores_at(bytes, i, rule.ignore_mask, ignore_bounds.clone()))
            {
                return true;
            }
            mask &= mask - 1;
        }
        false
    }

    /// Returns the longest non-ignored matching rule's `(1 + rest_len).max(2)` at `i`, or `0`.
    #[cfg(test)]
    #[inline]
    pub(super) fn max_match_input_len_at(&self, bytes: &[u8], i: usize, cand: u64) -> usize {
        self.max_match_input_len_in_bounds(bytes, i, cand, 0..bytes.len())
    }

    /// Like [`Self::max_match_input_len_at`], restricting `ignore sub` suppression strictly to
    /// `ignore_bounds`.
    #[inline]
    pub(super) fn max_match_input_len_in_bounds(
        &self,
        bytes: &[u8],
        i: usize,
        cand: u64,
        ignore_bounds: Range<usize>,
    ) -> usize {
        let Some(&raw) = bytes.get(i) else {
            return 0;
        };
        let b = normalize_byte(raw);
        if b < ASCII_START || b > ASCII_END {
            return 0;
        }
        let mut mask = cand & self.slot_rules[usize::from(b - ASCII_START)];
        let mut best = 0_usize;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            let rule = &self.rules[idx];
            if rule_matches_at(rule, bytes, i)
                && (rule.ignore_mask == 0
                    || !self.ignores_at(bytes, i, rule.ignore_mask, ignore_bounds.clone()))
            {
                best = best.max((1 + usize::from(rule.rest_len)).max(2));
            }
            mask &= mask - 1;
        }
        best
    }

    /// Total heap bytes owned by this boxed rule set (struct plus rule and ignore slices).
    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.rules)
            + std::mem::size_of_val(&*self.ignores)
    }

    #[inline] pub(super) fn rules(&self) -> &[ContextRule] { &self.rules }
    #[inline] pub(super) fn ignores(&self) -> &[ContextRule] { &self.ignores }
    #[inline] pub(super) fn slot_rules_for(&self, byte: u8) -> u64 { self.slot_rules[usize::from(byte - ASCII_START)] }

    #[cfg(test)]
    pub(super) fn rule_count(&self) -> usize {
        self.rules.len()
    }

    #[cfg(test)]
    pub(super) fn ignore_count(&self) -> usize {
        self.ignores.len()
    }
}

#[inline]
pub(super) fn rule_matches_exact_at(
    rule: &ContextRule,
    bytes: &[u8],
    i: usize,
    ignore_bounds: Range<usize>,
) -> bool {
    let bl = usize::from(rule.back_len);
    let ll = usize::from(rule.look_len);
    if i < ignore_bounds.start
        || i >= ignore_bounds.end
        || ignore_bounds.end > bytes.len()
        || i - ignore_bounds.start < bl
        || ignore_bounds.end - i < 1 + ll
    {
        return false;
    }
    for k in 0..bl {
        if !matches_exact_printable(rule.back[k], bytes[i - 1 - k]) {
            return false;
        }
    }
    for k in 0..ll {
        if !matches_exact_printable(rule.look[k], bytes[i + 1 + k]) {
            return false;
        }
    }
    true
}

#[inline]
pub(super) fn rule_matches_at(rule: &ContextRule, bytes: &[u8], i: usize) -> bool {
    let bl = usize::from(rule.back_len);
    let rl = usize::from(rule.rest_len);
    let ll = usize::from(rule.look_len);
    let after = 1 + rl + ll;
    if i < bl || bytes.len().saturating_sub(i) < after {
        return false;
    }
    if rl > 0 && !matches_slot(rule.rest[0], bytes[i + 1]) {
        return false;
    }
    if bl > 0 && !matches_slot(rule.back[0], bytes[i - 1]) {
        return false;
    }
    if ll > 0 && !matches_slot(rule.look[0], bytes[i + 1 + rl]) {
        return false;
    }
    for k in 1..rl {
        if !matches_slot(rule.rest[k], bytes[i + 1 + k]) {
            return false;
        }
    }
    for k in 1..bl {
        if !matches_slot(rule.back[k], bytes[i - 1 - k]) {
            return false;
        }
    }
    for k in 1..ll {
        if !matches_slot(rule.look[k], bytes[i + 1 + rl + k]) {
            return false;
        }
    }
    true
}

/// Returns `true` when `(b0, b1)` is recorded as a 2-byte fallback pair on `table`.
#[inline]
pub(super) fn pair_triggers_fallback(table: &AsciiShapeTable, b0: u8, b1: u8) -> bool {
    b0 >= ASCII_START
        && b0 <= ASCII_END
        && b1 < 128
        && has_byte(table.fallback_next_mask[usize::from(b0 - ASCII_START)], b1)
}

/// Returns `true` when any active `GPOS` lookup is contextual or chaining-contextual (or fails
/// to parse), meaning outer context requires raw-`cmap` glyph identity.
pub(super) fn gpos_has_contextual(gpos: Option<&Gpos<'_>>, gpos_active: &[u16]) -> bool {
    if gpos_active.is_empty() {
        return false;
    }
    gpos.is_some_and(|g| {
        let Ok(lookups) = g.lookup_list() else {
            return true;
        };
        gpos_active.iter().any(|&i| {
            lookups.get(usize::from(i)).ok().and_then(|l| l.subtables().ok()).is_none_or(|s| {
                matches!(
                    s,
                    PositionSubtables::Contextual(_) | PositionSubtables::ChainContextual(_)
                )
            })
        })
    })
}

/// Returns the subset of `eligible` safe to inspect in outer `rune-font` pre/post context.
///
/// `rune-font` maps pre/post context via raw `cmap` without `SingleSubst`. `GSUB` auditing covers
/// every glyph in `reachable` (including `cmap`), whereas `audit_gpos_lookups` indexes only
/// post-`GSUB` `slot_gid`, so when any active `GPOS` lookup is contextual or chaining-contextual
/// any slot whose `SingleSubst` set differs from its raw `cmap` glyph is excluded fail-closed.
pub(super) fn outer_ctx_eligible_mask(
    eligible: u128,
    gpos: Option<&Gpos<'_>>,
    gpos_active: &[u16],
    reachable: &[SlotReach],
) -> u128 {
    if !gpos_has_contextual(gpos, gpos_active) {
        return eligible;
    }
    let mut mask = eligible;
    for (slot, set) in reachable.iter().enumerate() {
        if set.len() != 1 {
            mask &= !(1_u128 << slot_to_byte(slot));
        }
    }
    mask
}

/// Verified plain-ASCII outer-context slice surrounding a sub-run inside a larger buffer.
pub(super) struct ContextWindow<'a> {
    pub bytes: &'a [u8],
    pub local_start: usize,
    pub local_end: usize,
    pub ctx_mask: u128,
}

impl AsciiShapeTable {
    /// Returns the up-to-[`rune_font::MAX_CONTEXT_CODEPOINTS`] padded plain-ASCII slice around
    /// `run_range` when every inspected pre/post byte is plain ASCII in `outer_ctx_eligible_mask`.
    #[inline]
    pub(super) fn outer_context_window<'a>(
        &self,
        full_bytes: &'a [u8],
        run_range: Range<usize>,
        used_mask: u128,
    ) -> Option<ContextWindow<'a>> {
        let pad = rune_font::MAX_CONTEXT_CODEPOINTS;
        let ctx_start = run_range.start.saturating_sub(pad);
        let ctx_end = run_range.end.saturating_add(pad).min(full_bytes.len());
        let pre_mask = scan_plain_ascii(&full_bytes[ctx_start..run_range.start])?;
        let post_mask = scan_plain_ascii(&full_bytes[run_range.end..ctx_end])?;
        if ((pre_mask | post_mask) & !self.outer_ctx_eligible_mask) != 0 {
            return None;
        }
        Some(ContextWindow {
            bytes: &full_bytes[ctx_start..ctx_end],
            local_start: run_range.start - ctx_start,
            local_end: run_range.end - ctx_start,
            ctx_mask: used_mask | pre_mask | post_mask,
        })
    }

    /// Returns whether `bytes` can be shaped bit-for-bit identically to `rune-font` directly.
    #[inline]
    pub fn can_shape(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        whole_text: bool,
    ) -> bool {
        let mut allowed = self.eligible_mask;
        if !text_is_plain_ascii {
            allowed &= !self.non_ascii_context_unsafe_mask;
        }
        if !whole_text {
            allowed &= !self.edge_context_unsafe_mask;
        }
        if (used_mask & !allowed) != 0 {
            return false;
        }
        self.can_shape_inner(bytes, 0..bytes.len(), used_mask)
    }

    /// Like [`Self::can_shape`], inspecting up to [`rune_font::MAX_CONTEXT_CODEPOINTS`] bytes of
    /// surrounding `full_bytes` context on each side of `run_range` so sub-runs touching
    /// `edge_context_unsafe_mask` stay on the fast path whenever their actual outer context does
    /// not trigger any 2-byte fallback pair or contextual rule (and refusing `ignore sub`
    /// suppression that crosses `run_range` boundaries).
    #[inline]
    pub fn can_shape_in_context(
        &self,
        full_bytes: &[u8],
        run_range: Range<usize>,
        used_mask: u128,
        text_is_plain_ascii: bool,
    ) -> bool {
        let Some(run_bytes) = full_bytes.get(run_range.clone()) else {
            return false;
        };
        let whole_text = run_range.start == 0 && run_range.end == full_bytes.len();
        let needs_non_ascii =
            !text_is_plain_ascii && (used_mask & self.non_ascii_context_unsafe_mask) != 0;
        if whole_text || (!needs_non_ascii && (used_mask & self.edge_context_unsafe_mask) == 0) {
            return self.can_shape(run_bytes, used_mask, text_is_plain_ascii, whole_text);
        }
        if (used_mask & !self.eligible_mask) != 0 {
            return false;
        }
        if run_bytes.is_empty() {
            return true;
        }
        let Some(win) = self.outer_context_window(full_bytes, run_range, used_mask) else {
            return false;
        };
        self.can_shape_inner(win.bytes, win.local_start..win.local_end, win.ctx_mask)
    }

    #[inline]
    fn can_shape_inner(&self, ctx_bytes: &[u8], local: Range<usize>, ctx_mask: u128) -> bool {
        if (ctx_mask & self.fallback_first_mask) == 0
            || (ctx_mask & self.fallback_second_mask) == 0
        {
            return true;
        }
        if (ctx_mask & self.pair_first_mask) != 0 && (ctx_mask & self.pair_second_mask) != 0 {
            let pair_start = local.start.saturating_sub(1);
            let pair_end = local.end.min(ctx_bytes.len().saturating_sub(1));
            for i in pair_start..pair_end {
                if pair_triggers_fallback(self, ctx_bytes[i], ctx_bytes[i + 1]) {
                    return false;
                }
            }
        }
        if let Some(ctx) = self.context_rules.as_deref() {
            let (active, active_in0) = ctx.active_for(ctx_mask);
            if active != 0 {
                for i in local.clone() {
                    let b = normalize_byte(ctx_bytes[i]);
                    if b >= ASCII_START
                        && b <= ASCII_END
                        && has_byte(active_in0, b)
                        && ctx.matches_any_in_bounds(ctx_bytes, i, active, local.clone())
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Dispatches to [`Self::can_shape`] for pure ASCII or the extended punctuation check when
    /// `used_mask` carries any virtual punctuation bit (`0x10..=0x1D`).
    #[cfg(test)]
    #[inline]
    pub(crate) fn can_shape_or_punct(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        text_is_ascii_or_ui_punct: bool,
        whole_text: bool,
    ) -> bool {
        if (used_mask & punct::PUNCT_VIRTUAL_MASK) == 0 {
            self.can_shape(bytes, used_mask, text_is_plain_ascii, whole_text)
        } else {
            self.punct.get().and_then(Option::as_deref).is_some_and(|p| {
                punct::can_shape_with_punct(
                    self,
                    p,
                    bytes,
                    used_mask,
                    text_is_ascii_or_ui_punct,
                    whole_text,
                )
            })
        }
    }

    /// Dispatches to [`Self::can_shape`] / [`Self::can_shape_in_context`] for pure ASCII or the
    /// extended punctuation check when `used_mask` carries any virtual punctuation bit
    /// (`0x10..=0x1D`), falling back to the punctuation outer-context window for pure-ASCII
    /// sub-runs once `self.punct` is initialized.
    #[inline]
    pub(crate) fn can_shape_or_punct_in_context(
        &self,
        full_bytes: &[u8],
        run_range: Range<usize>,
        used_mask: u128,
        text_is_plain_ascii: bool,
        _text_is_ascii_or_ui_punct: bool,
        whole_text: bool,
    ) -> bool {
        let Some(run_bytes) = full_bytes.get(run_range.clone()) else {
            return false;
        };
        if (used_mask & punct::PUNCT_VIRTUAL_MASK) == 0 {
            if whole_text {
                self.can_shape(run_bytes, used_mask, text_is_plain_ascii, true)
            } else {
                let adj_non_ascii = !text_is_plain_ascii
                    && !run_bytes.is_empty()
                    && (used_mask
                        & (self.edge_context_unsafe_mask | self.non_ascii_context_unsafe_mask))
                        != 0
                    && ((run_range.start > 0 && full_bytes[run_range.start - 1] >= 0x80)
                        || (run_range.end < full_bytes.len() && full_bytes[run_range.end] >= 0x80));
                if !adj_non_ascii
                    && self.can_shape_in_context(
                        full_bytes,
                        run_range.clone(),
                        used_mask,
                        text_is_plain_ascii,
                    )
                {
                    true
                } else {
                    self.punct.get().and_then(Option::as_deref).is_some_and(|p| {
                        punct::can_shape_with_punct_in_context(
                            self, p, full_bytes, run_range, used_mask,
                        )
                    })
                }
            }
        } else {
            self.punct.get().and_then(Option::as_deref).is_some_and(|p| {
                punct::can_shape_with_punct_in_context(self, p, full_bytes, run_range, used_mask)
            })
        }
    }
}
