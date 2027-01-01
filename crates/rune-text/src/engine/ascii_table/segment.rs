//! Contextual/ligature dirty-span planner ([`SegmentPlan`]) for mixed plain-ASCII runs.

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_font::audit::{
    ChainedSequenceContext, Coverage, Gpos, Gsub, PairPos, PositionSubtables, SeqLookupArray,
    SequenceContext, SubstitutionSubtables,
};
use rune_font::FontError;

use super::context::{
    ContextRule, ContextRuleSet, MAX_CONTEXT_RULES, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST,
    MAX_IGNORE_RULES, matches_exact_printable, normalize_byte, pair_triggers_fallback,
    rule_matches_at, rule_matches_exact_at,
};
use super::index::{ClassMasks, GlyphIndex, SlotReach};
use super::{
    ALL_AUDITED_MASK, ASCII_END, ASCII_START, AsciiShapeTable, PRINTABLE_MASK, has_byte,
    scan_plain_ascii, slot_to_byte,
};

pub(crate) const INLINE_DIRTY_SPANS: usize = 8;
pub(crate) const MAX_DIRTY_SPANS: usize = 512;
pub(crate) const MAX_CLOSED_SPAN_LEN: usize = 16;
const MAX_RAW_DIRTY_SPANS: usize = 8_192;
const BYTES_PER_DIRTY_SPAN_BUDGET: usize = 64;
/// Minimum clean bytes for a single-span plan (keeps shaping at one call on fewer bytes while
/// unlocking cross-line and incremental edit reuse).
pub(super) const MIN_SINGLE_SEGMENT_CLEAN_BYTES: usize = 8;
/// Minimum clean bytes for multi-span plans (avoids splitting one shaping call into many just to
/// skip a handful of bytes on variable runs).
pub(super) const MIN_SEGMENT_CLEAN_BYTES: usize = 16;

/// Non-overlapping padded dirty spans inside a plain-ASCII run requiring `harfrust` shaping.
pub struct SegmentPlan {
    inline: [(u32, u32); INLINE_DIRTY_SPANS],
    overflow: Vec<(u32, u32)>,
    len: usize,
    dirty_bytes: usize,
    closed_mask: u64,
}

impl SegmentPlan {
    #[inline]
    pub fn dirty_spans(&self) -> &[(u32, u32)] {
        if self.overflow.is_empty() { &self.inline[..self.len] } else { &self.overflow }
    }

    #[inline]
    pub const fn dirty_bytes(&self) -> usize {
        self.dirty_bytes
    }

    #[inline]
    pub(crate) const fn is_closed(&self, idx: usize) -> bool {
        idx < 64 && (self.closed_mask & (1_u64 << idx)) != 0
    }

    #[inline]
    pub(crate) const fn closed_mask_from(&self, start: usize) -> u64 {
        if start < 64 { self.closed_mask >> start } else { 0 }
    }
}

impl AsciiShapeTable {
    /// Plans padded dirty spans for a plain-ASCII run that missed whole-run [`Self::can_shape`]
    /// solely due to contextual/ligature triggers in `fallback_next_mask` or `context_rules`.
    pub fn plan_segments(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        whole_text: bool,
    ) -> Option<SegmentPlan> {
        self.plan_segments_with(bytes, used_mask, text_is_plain_ascii, whole_text, false)
    }

    fn plan_segments_with(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        whole_text: bool,
        allow_closed: bool,
    ) -> Option<SegmentPlan> {
        let n = bytes.len();
        if self.segment_pad == 0
            || n < MIN_SINGLE_SEGMENT_CLEAN_BYTES + 2
            || u32::try_from(n).is_err()
        {
            return None;
        }
        let mut allowed = self.eligible_mask;
        if !text_is_plain_ascii { allowed &= !self.non_ascii_context_unsafe_mask; }
        if !whole_text { allowed &= !self.edge_context_unsafe_mask; }
        if (used_mask & !allowed) != 0 { return None; }
        self.plan_segments_inner(bytes, 0..n, used_mask, whole_text, whole_text, (false, false), allow_closed)
    }

    /// Like [`Self::plan_segments`], inspecting up to [`rune_font::MAX_CONTEXT_CODEPOINTS`] bytes
    /// of surrounding `full_bytes` context on each side of `run_range` so sub-runs touching
    /// `edge_context_unsafe_mask` or `non_ascii_context_unsafe_mask` can still isolate sparse
    /// dirty triggers—and any end adjacent to unverified (e.g. emoji or non-ASCII) outer context—
    /// while shaping the interior through the ASCII table.
    pub fn plan_segments_in_context(
        &self,
        full_bytes: &[u8],
        run_range: Range<usize>,
        used_mask: u128,
        text_is_plain_ascii: bool,
    ) -> Option<SegmentPlan> {
        let run_bytes = full_bytes.get(run_range.clone())?;
        let whole_text = run_range.start == 0 && run_range.end == full_bytes.len();
        let needs_non_ascii =
            !text_is_plain_ascii && (used_mask & self.non_ascii_context_unsafe_mask) != 0;
        if whole_text || (!needs_non_ascii && (used_mask & self.edge_context_unsafe_mask) == 0) {
            return self.plan_segments_with(run_bytes, used_mask, text_is_plain_ascii, whole_text, true);
        }
        let n = run_bytes.len();
        if self.segment_pad == 0
            || n < MIN_SINGLE_SEGMENT_CLEAN_BYTES + 2
            || u32::try_from(n).is_err()
            || (used_mask & !self.eligible_mask) != 0
        {
            return None;
        }
        let (at_start, at_end) = (run_range.start == 0, run_range.end == full_bytes.len());
        let ctx_pad = rune_font::MAX_CONTEXT_CODEPOINTS;
        let raw_start = run_range.start.saturating_sub(ctx_pad);
        let raw_end = run_range.end.saturating_add(ctx_pad).min(full_bytes.len());
        let pre_mask = scan_plain_ascii(&full_bytes[raw_start..run_range.start])
            .filter(|&m| (m & !self.outer_ctx_eligible_mask) == 0);
        let post_mask = scan_plain_ascii(&full_bytes[run_range.end..raw_end])
            .filter(|&m| (m & !self.outer_ctx_eligible_mask) == 0);
        let (ctx_start, dirty_left) = if pre_mask.is_some() { (raw_start, false) } else { (run_range.start, true) };
        let (ctx_end, dirty_right) = if post_mask.is_some() { (raw_end, false) } else { (run_range.end, true) };
        let ctx_mask = used_mask | pre_mask.unwrap_or(0) | post_mask.unwrap_or(0);
        self.plan_segments_inner(
            &full_bytes[ctx_start..ctx_end],
            (run_range.start - ctx_start)..(run_range.end - ctx_start),
            ctx_mask, at_start, at_end, (dirty_left, dirty_right), true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_segments_inner(
        &self,
        ctx_bytes: &[u8],
        local: Range<usize>,
        ctx_mask: u128,
        at_text_start: bool,
        at_text_end: bool,
        (dirty_left, dirty_right): (bool, bool),
        allow_closed: bool,
    ) -> Option<SegmentPlan> {
        let (local_start, local_end) = (local.start, local.end);
        let n = local_end - local_start;
        let pad = usize::from(self.segment_pad);
        // Rules seeing unverified outer context reach at most `pad` bytes in (`pad >= max_back +
        // max_look + max_input_tail`); a second `pad` leaves an untouched `segment_guard` cushion.
        let edge_len = pad.saturating_mul(2);
        if dirty_left || dirty_right {
            let min_edge = (usize::from(dirty_left) + usize::from(dirty_right)) * edge_len;
            let min_clean = if dirty_left && dirty_right { MIN_SEGMENT_CLEAN_BYTES } else { MIN_SINGLE_SEGMENT_CLEAN_BYTES };
            if n < min_edge.saturating_add(min_clean) { return None; }
        }
        let has_fb = (ctx_mask & self.fallback_first_mask) != 0 && (ctx_mask & self.fallback_second_mask) != 0;
        let check_pairs = has_fb && (ctx_mask & self.pair_first_mask) != 0 && (ctx_mask & self.pair_second_mask) != 0;
        let ctx_rules = self.context_rules.as_deref();
        let (active_ctx, active_in0) = if has_fb { ctx_rules.map_or((0, 0), |ctx| ctx.active_for(ctx_mask)) } else { (0, 0) };
        let scan_interior = check_pairs || active_ctx != 0;
        if !scan_interior && !dirty_left && !dirty_right { return None; }

        let raw_max_spans = (n / BYTES_PER_DIRTY_SPAN_BUDGET).clamp(INLINE_DIRTY_SPANS, MAX_RAW_DIRTY_SPANS);
        let mut inline = [(0_u32, 0_u32); INLINE_DIRTY_SPANS];
        let mut overflow: Vec<(u32, u32)> = Vec::new();
        let (mut len, mut dirty_bytes, mut closed_mask) = (0_usize, 0_usize, 0_u64);
        if dirty_left {
            inline[0] = (0, edge_len as u32);
            len = 1;
            dirty_bytes = edge_len;
        }
        let right_start = if dirty_right { n - edge_len } else { n };
        let mut i = if scan_interior { 0_usize } else { n };
        let can_close = allow_closed
            && raw_max_spans <= MAX_DIRTY_SPANS
            && self.closed_anchor_unsafe_mask != u128::MAX;

        while i < n {
            let ci = local_start + i;
            let b0 = ctx_bytes[ci];
            let pair_len = if check_pairs
                && ((i == 0
                    && local_start > 0
                    && pair_triggers_fallback(self, ctx_bytes[local_start - 1], b0))
                    || (ci + 1 < ctx_bytes.len()
                        && pair_triggers_fallback(self, b0, ctx_bytes[ci + 1])))
            {
                2
            } else {
                0
            };
            let mut ctx_len = 0_usize;
            if active_ctx != 0
                && let Some(ctx) = ctx_rules
            {
                let nb = normalize_byte(b0);
                if nb >= ASCII_START && nb <= ASCII_END && has_byte(active_in0, nb) {
                    ctx_len = ctx.max_match_input_len_in_bounds(
                        ctx_bytes,
                        ci,
                        active_ctx,
                        local_start..local_end,
                    );
                }
            }
            let match_len = pair_len.max(ctx_len);
            if match_len > 0 {
                let last_end = (len > 0).then(|| {
                    (if overflow.is_empty() { inline[len - 1].1 } else { overflow[len - 1].1 }) as usize
                });
                let closed = if pair_len == 0
                    && can_close
                    && len < 64
                    && (!dirty_right || i + 1 + pad < right_start)
                    && let Some(ctx) = ctx_rules
                {
                    self.try_closed_span(
                        ctx, ctx_bytes, local_start..local_end, i, active_ctx,
                        at_text_start, at_text_end, last_end,
                    )
                } else {
                    None
                };
                let (start, end) = closed.unwrap_or_else(|| {
                    (i.saturating_sub(pad), i.saturating_add(match_len).saturating_add(pad).min(n))
                });
                let (s32, e32) = (start as u32, end as u32);
                if len > 0 {
                    let last = if overflow.is_empty() { &mut inline[len - 1] } else { &mut overflow[len - 1] };
                    if start <= last.1 as usize {
                        if len - 1 < 64 { closed_mask &= !(1_u64 << (len - 1)); }
                        if end > last.1 as usize {
                            dirty_bytes += end - last.1 as usize;
                            last.1 = e32;
                            if len > INLINE_DIRTY_SPANS && dirty_bytes > n / 2 { return None; }
                        }
                        i += 1;
                        continue;
                    }
                }
                if len == raw_max_spans {
                    return None;
                }
                let next_dirty_bytes = dirty_bytes + (end - start);
                if len >= INLINE_DIRTY_SPANS && next_dirty_bytes > n / 2 {
                    return None;
                }
                if closed.is_some() {
                    closed_mask |= 1_u64 << len;
                }
                if len < INLINE_DIRTY_SPANS {
                    inline[len] = (s32, e32);
                } else {
                    if overflow.is_empty() {
                        overflow.reserve(INLINE_DIRTY_SPANS * 2);
                        overflow.extend_from_slice(&inline);
                    }
                    overflow.push((s32, e32));
                }
                len += 1;
                dirty_bytes = next_dirty_bytes;
            }
            i += 1;
        }
        if dirty_right {
            let mut merged_start = right_start;
            while len > 0 {
                let last = if overflow.is_empty() { inline[len - 1] } else { overflow[len - 1] };
                if (last.1 as usize) < merged_start { break; }
                merged_start = merged_start.min(last.0 as usize);
                dirty_bytes -= (last.1 - last.0) as usize;
                len -= 1;
                if len < 64 { closed_mask &= !(1_u64 << len); }
                if !overflow.is_empty() { overflow.pop(); }
            }
            if len == raw_max_spans { return None; }
            let span = (merged_start as u32, n as u32);
            if overflow.is_empty() && len < INLINE_DIRTY_SPANS {
                inline[len] = span;
            } else {
                if overflow.is_empty() {
                    overflow.reserve(INLINE_DIRTY_SPANS * 2);
                    overflow.extend_from_slice(&inline);
                }
                overflow.push(span);
            }
            len += 1;
            dirty_bytes += n - merged_start;
        }
        if len == 0 { return None; }
        if len > MAX_DIRTY_SPANS {
            dirty_bytes = coalesce_dirty_spans(&mut overflow, n)?;
            len = overflow.len();
        } else {
            let min_clean = if len == 1 {
                MIN_SINGLE_SEGMENT_CLEAN_BYTES
            } else {
                MIN_SEGMENT_CLEAN_BYTES
            };
            if n.saturating_sub(dirty_bytes) < min_clean
                || (len > INLINE_DIRTY_SPANS && dirty_bytes > n / 2)
            {
                return None;
            }
        }
        Some(SegmentPlan { inline, overflow, len, dirty_bytes, closed_mask })
    }

    #[allow(clippy::too_many_arguments)]
    fn try_closed_span(
        &self,
        ctx: &ContextRuleSet,
        ctx_bytes: &[u8],
        local: Range<usize>,
        i: usize,
        active_ctx: u64,
        at_text_start: bool,
        at_text_end: bool,
        last_end: Option<usize>,
    ) -> Option<(usize, usize)> {
        let pad = usize::from(self.segment_pad);
        let n = local.end - local.start;
        if (!at_text_start && i < pad) || (!at_text_end && i + 1 + pad > n) {
            return None;
        }
        if last_end.is_some_and(|le| i.saturating_sub(pad) <= le) {
            return None;
        }
        let ci = local.start + i;
        let b = ctx_bytes[ci];
        if !(ASCII_START..=ASCII_END).contains(&b) || has_byte(self.closed_anchor_unsafe_mask, b) {
            return None;
        }
        let (need_back, need_look) =
            closed_span_around(ctx, ctx_bytes, ci, local.clone(), active_ctx)?;
        if need_back > pad
            || need_look > pad
            || need_back + 1 + need_look > MAX_CLOSED_SPAN_LEN
        {
            return None;
        }
        let win_lo = ci.saturating_sub(pad);
        let win_hi_ctx = (ci + 1 + pad).min(ctx_bytes.len());
        let neighbor_bad = self.closed_neighbor_unsafe_mask;
        for (p, &nb) in ctx_bytes.iter().enumerate().take(win_hi_ctx).skip(win_lo) {
            if p != ci && (!(ASCII_START..=ASCII_END).contains(&nb) || has_byte(neighbor_bad, nb)) {
                return None;
            }
        }
        let win_hi_trig = (ci + 1 + need_look + pad + 1).min(local.end);
        if win_hi_trig > win_hi_ctx {
            for &nb in &ctx_bytes[win_hi_ctx..win_hi_trig] {
                if nb >= 128 || has_byte(neighbor_bad, nb) {
                    return None;
                }
            }
        }
        Some((i - need_back, i + 1 + need_look))
    }
}

fn extend_mismatch(
    rule: &ContextRule,
    bytes: &[u8],
    ci: usize,
    avail_b: usize,
    avail_f: usize,
    need_back: &mut usize,
    need_look: &mut usize,
) -> bool {
    let bl = usize::from(rule.back_len).min(avail_b);
    let mut bf = None;
    for k in 0..bl {
        if !matches_exact_printable(rule.back[k], bytes[ci - 1 - k]) {
            bf = Some(k + 1);
            break;
        }
    }
    let (rl, ll) = (usize::from(rule.rest_len), usize::from(rule.look_len));
    let fl = (rl + ll).min(avail_f);
    let mut ff = None;
    for j in 0..fl {
        let m = if j < rl { rule.rest[j] } else { rule.look[j - rl] };
        if !matches_exact_printable(m, bytes[ci + 1 + j]) {
            ff = Some(j + 1);
            break;
        }
    }
    match (bf, ff) {
        (Some(b), Some(f)) => {
            if b.saturating_sub(*need_back) <= f.saturating_sub(*need_look) {
                *need_back = (*need_back).max(b);
            } else {
                *need_look = (*need_look).max(f);
            }
            true
        }
        (Some(b), None) => {
            *need_back = (*need_back).max(b);
            true
        }
        (None, Some(f)) => {
            *need_look = (*need_look).max(f);
            true
        }
        (None, None) => false,
    }
}

/// Computes the exact minimal `(need_back, need_look)` (`>= 1` each) around `ci` inside `run` so
/// every active rule anchored at `bytes[ci]` (and every `ignore sub` guard on matching rules)
/// resolves identically when `run[ci - need_back..ci + 1 + need_look]` is shaped in isolation.
/// Returns `None` if any matching rule spans `> 1` input glyph or any rule runs out of `run`.
fn closed_span_around(
    ctx: &ContextRuleSet,
    bytes: &[u8],
    ci: usize,
    run: Range<usize>,
    cand: u64,
) -> Option<(usize, usize)> {
    let raw = *bytes.get(ci)?;
    if !(ASCII_START..=ASCII_END).contains(&raw)
        || ci < run.start
        || ci >= run.end
        || run.end > bytes.len()
    {
        return None;
    }
    let (avail_b, avail_f) = (ci - run.start, run.end - ci - 1);
    let (mut need_back, mut need_look) = (1_usize, 1_usize);
    let (mut matched_ignores, mut non_matched) = (0_u32, 0_u64);
    let mut mask = cand & ctx.slot_rules_for(raw);
    let rules = ctx.rules();
    while mask != 0 {
        let idx = mask.trailing_zeros() as usize;
        let rule = &rules[idx];
        if rule_matches_at(rule, bytes, ci) {
            let bl = usize::from(rule.back_len);
            let ll = usize::from(rule.look_len);
            if rule.rest_len != 0 || bl > avail_b || ll > avail_f {
                return None;
            }
            need_back = need_back.max(bl);
            need_look = need_look.max(ll);
            matched_ignores |= rule.ignore_mask;
        } else {
            non_matched |= 1_u64 << idx;
        }
        mask &= mask - 1;
    }
    let ignores = ctx.ignores();
    let mut non_matched_ign = 0_u32;
    while matched_ignores != 0 {
        let idx = matched_ignores.trailing_zeros() as usize;
        let ign = &ignores[idx];
        if has_byte(ign.in0, raw) {
            if rule_matches_exact_at(ign, bytes, ci, run.clone()) {
                need_back = need_back.max(usize::from(ign.back_len));
                need_look = need_look.max(usize::from(ign.look_len));
            } else {
                non_matched_ign |= 1_u32 << idx;
            }
        }
        matched_ignores &= matched_ignores - 1;
    }
    while non_matched != 0 {
        let r = &rules[non_matched.trailing_zeros() as usize];
        if !extend_mismatch(r, bytes, ci, avail_b, avail_f, &mut need_back, &mut need_look) {
            return None;
        }
        non_matched &= non_matched - 1;
    }
    while non_matched_ign != 0 {
        let r = &ignores[non_matched_ign.trailing_zeros() as usize];
        if !extend_mismatch(r, bytes, ci, avail_b, avail_f, &mut need_back, &mut need_look) {
            return None;
        }
        non_matched_ign &= non_matched_ign - 1;
    }
    (need_back <= avail_b && need_look <= avail_f).then_some((need_back, need_look))
}

#[cold]
#[inline(never)]
fn coalesce_dirty_spans(spans: &mut Vec<(u32, u32)>, n: usize) -> Option<usize> {
    const KEEP_GAPS: usize = MAX_DIRTY_SPANS - 1;
    let len = spans.len();
    fn sift_down(heap: &mut [u64], mut pos: usize) {
        let hlen = heap.len();
        loop {
            let left = pos * 2 + 1;
            if left >= hlen { break; }
            let right = left + 1;
            let smallest = if right < hlen && heap[right] < heap[left] { right } else { left };
            if heap[pos] <= heap[smallest] { break; }
            heap.swap(pos, smallest);
            pos = smallest;
        }
    }
    let mut heap = [0_u64; KEEP_GAPS];
    for (i, slot) in heap.iter_mut().enumerate() {
        *slot = (u64::from(spans[i + 1].0 - spans[i].1) << 32) | (i as u64);
    }
    for i in (0..KEEP_GAPS / 2).rev() { sift_down(&mut heap, i); }
    for i in KEEP_GAPS..(len - 1) {
        let key = (u64::from(spans[i + 1].0 - spans[i].1) << 32) | (i as u64);
        if key > heap[0] { heap[0] = key; sift_down(&mut heap, 0); }
    }
    let kept_clean: usize = heap.iter().map(|&k| (k >> 32) as usize).sum();
    let merged_dirty = (spans[len - 1].1 - spans[0].0) as usize - kept_clean;
    if merged_dirty > n / 2 || n.saturating_sub(merged_dirty) < MIN_SEGMENT_CLEAN_BYTES {
        return None;
    }
    for k in &mut heap { *k &= u64::from(u32::MAX); }
    rune_core::sort::sort_u64(&mut heap);
    let (mut w, mut cur_start) = (0_usize, spans[0].0);
    for k in heap {
        let split_after = k as usize;
        spans[w] = (cur_start, spans[split_after].1);
        w += 1;
        cur_start = spans[split_after + 1].0;
    }
    spans[w] = (cur_start, spans[len - 1].1);
    spans.truncate(MAX_DIRTY_SPANS);
    Some(merged_dirty)
}

fn cov_exact(cov: &Coverage<'_>, gidx: &GlyphIndex, reachable: &[SlotReach], elig: u128) -> bool {
    let m = gidx.covered_mask(cov, elig);
    if m == 0 || (m & !PRINTABLE_MASK) != 0 { return false; }
    let mut rem = m;
    while rem != 0 {
        let b = rem.trailing_zeros() as u8;
        let slice = &reachable[usize::from(b - ASCII_START)];
        if slice.is_empty() || !slice.iter().all(|&g| cov.contains(g)) { return false; }
        rem &= rem - 1;
    }
    true
}

fn all_covs_exact<'a>(it: impl Iterator<Item = Result<Coverage<'a>, FontError>>, gidx: &GlyphIndex, reachable: &[SlotReach], elig: u128) -> Option<bool> {
    for c in it { if !cov_exact(&c.ok()?, gidx, reachable, elig) { return Some(false); } }
    Some(true)
}

fn all_covs_nonempty<'a>(it: impl Iterator<Item = Result<Coverage<'a>, FontError>>, gidx: &GlyphIndex, elig: u128) -> Option<bool> {
    for c in it { if gidx.covered_mask(&c.ok()?, elig) == 0 { return Some(false); } }
    Some(true)
}

fn has_nested_multi_gsub(lookups: &rune_font::audit::GsubLookupList<'_>, records: SeqLookupArray<'_>) -> bool {
    records.iter().any(|rec| {
        lookups.get(usize::from(rec.lookup_list_index())).ok().and_then(|l| l.subtables().ok())
            .is_none_or(|s| !matches!(s, SubstitutionSubtables::EmptyExtension | SubstitutionSubtables::Single(_)))
    })
}

/// Borrowed audit inputs for [`closed_span_unsafe_masks`].
pub(super) struct ClosedSpanInput<'a> {
    pub(super) gsub_active: &'a [u16],
    pub(super) gpos_active: &'a [u16],
    pub(super) reachable: &'a [SlotReach],
    pub(super) gidx: Option<&'a GlyphIndex>,
    pub(super) eligible: u128,
    pub(super) raw_rule_count: usize,
    pub(super) raw_ignore_count: usize,
}

/// Computes `(anchor_unsafe, neighbor_unsafe)` fail-closed masks for minimal-context closed spans,
/// excluding overflowed rules, unrecorded `ignore sub` guards, non-empty lookup flags, nested
/// multi-glyph substitutions, lookups preceding another multi-glyph `GSUB` lookup, and any table
/// with active contextual `GPOS` or saturated rule/ignore tables.
pub(super) fn closed_span_unsafe_masks(
    gsub: Option<&Gsub<'_>>, gpos: Option<&Gpos<'_>>, inp: &ClosedSpanInput<'_>,
) -> (u128, u128) {
    closed_span_unsafe_masks_inner(gsub, gpos, inp).unwrap_or((u128::MAX, u128::MAX))
}

fn gpos_has_ctx_or_pair_vf2(gpos: Option<&Gpos<'_>>, gpos_active: &[u16]) -> bool {
    if gpos_active.is_empty() { return false; }
    gpos.is_some_and(|g| {
        let Ok(lookups) = g.lookup_list() else { return true; };
        gpos_active.iter().any(|&i| {
            let Ok(lk) = lookups.get(usize::from(i)) else { return true; };
            match lk.subtables() {
                Ok(PositionSubtables::Contextual(_) | PositionSubtables::ChainContextual(_)) => true,
                Ok(PositionSubtables::Pair(subs)) => subs.iter().any(|s| match s {
                    Ok(PairPos::Format1(f1)) => !f1.value_format2().is_empty(),
                    Ok(PairPos::Format2(f2)) => !f2.value_format2().is_empty(),
                    Err(_) => true,
                }),
                Ok(_) => false,
                Err(_) => true,
            }
        })
    })
}

fn closed_span_unsafe_masks_inner(
    gsub: Option<&Gsub<'_>>, gpos: Option<&Gpos<'_>>, inp: &ClosedSpanInput<'_>,
) -> Option<(u128, u128)> {
    let ClosedSpanInput { gsub_active, gpos_active, reachable, gidx, eligible, raw_rule_count, raw_ignore_count } = *inp;
    if raw_rule_count == 0 || raw_rule_count >= MAX_CONTEXT_RULES || raw_ignore_count >= MAX_IGNORE_RULES
        || gpos_has_ctx_or_pair_vf2(gpos, gpos_active)
    {
        return None;
    }
    let Some(gr) = gsub else { return Some((0, 0)); };
    let lookups = gr.lookup_list().ok()?;
    let mut last_multi = None;
    for &idx in gsub_active {
        let s = lookups.get(usize::from(idx)).ok()?.subtables().ok()?;
        if matches!(s, SubstitutionSubtables::Ligature(_) | SubstitutionSubtables::Contextual(_) | SubstitutionSubtables::ChainContextual(_) | SubstitutionSubtables::Reverse(_)) {
            last_multi = Some(idx);
        }
    }
    let Some(last_multi) = last_multi else { return Some((0, 0)); };
    let owned_gidx;
    let gidx = if let Some(g) = gidx { g } else { owned_gidx = GlyphIndex::from_sets(reachable, slot_to_byte); &owned_gidx };
    let (mut anchor_unsafe, mut neighbor_unsafe, mut any_ctx) = (0_u128, 0_u128, false);
    for &idx in gsub_active {
        let lk = lookups.get(usize::from(idx)).ok()?;
        let (empty_flag, before_last) = (lk.lookup_flag().is_empty(), idx < last_multi);
        let (mut lk_non_ascii, mut lk_has_ctx) = (0_u128, false);
        match lk.subtables().ok()? {
            SubstitutionSubtables::EmptyExtension | SubstitutionSubtables::Single(_) | SubstitutionSubtables::Multiple(_) | SubstitutionSubtables::Alternate(_) => {}
            SubstitutionSubtables::Ligature(subs) if any_ctx => for sub in subs.iter() {
                let m = gidx.covered_mask(&sub.ok()?.coverage(), eligible);
                anchor_unsafe |= m; neighbor_unsafe |= m;
            },
            SubstitutionSubtables::Ligature(_) => {}
            SubstitutionSubtables::Contextual(subs) => for sub in subs.iter() {
                match sub.ok()? {
                    SequenceContext::Format1(f) => {
                        let m = gidx.covered_mask(&f.coverage(), eligible);
                        if m != 0 || any_ctx {
                            for rs in f.seq_rule_sets().iter() {
                                let Some(rs) = rs.ok()? else { continue };
                                for r in rs.seq_rules().iter() {
                                    let r = r.ok()?;
                                    if r.seq_lookup_records().is_empty() && !r.input_sequence().is_empty() { return None; }
                                }
                            }
                        }
                        if m != 0 { anchor_unsafe |= m; neighbor_unsafe |= m; lk_has_ctx = true; }
                    }
                    SequenceContext::Format2(f) => {
                        let m = gidx.covered_mask(&f.coverage(), eligible);
                        if m != 0 || any_ctx {
                            for rs in f.class_seq_rule_sets().iter() {
                                let Some(rs) = rs.ok()? else { continue };
                                for r in rs.class_seq_rules().iter() {
                                    let r = r.ok()?;
                                    if r.seq_lookup_records().is_empty() && !r.input_sequence().is_empty() { return None; }
                                }
                            }
                        }
                        if m != 0 { anchor_unsafe |= m; neighbor_unsafe |= m; lk_has_ctx = true; }
                    }
                    SequenceContext::Format3(f3) => {
                        let mut it = f3.coverages().iter();
                        let in0 = gidx.covered_mask(&it.next()?.ok()?, eligible);
                        if f3.seq_lookup_records().is_empty() {
                            if f3.coverages().len() >= 2 {
                                let mut all_in = in0;
                                for c in it { all_in |= gidx.covered_mask(&c.ok()?, eligible); }
                                if all_in != 0 { anchor_unsafe |= all_in; neighbor_unsafe |= all_in; }
                            } else { anchor_unsafe |= in0; }
                            continue;
                        }
                        if in0 == 0 { continue; }
                        if !all_covs_nonempty(it, gidx, eligible)? { lk_non_ascii |= in0; continue; }
                        lk_has_ctx = true;
                        if !empty_flag || before_last || f3.coverages().len() - 1 > MAX_CTX_REST || has_nested_multi_gsub(&lookups, f3.seq_lookup_records()) {
                            anchor_unsafe |= in0; neighbor_unsafe |= in0;
                        }
                    }
                }
            },
            SubstitutionSubtables::ChainContextual(subs) => {
                let mut dropped_ign = 0_u128;
                for sub in subs.iter() {
                    match sub.ok()? {
                        ChainedSequenceContext::Format1(f) => {
                            let m = gidx.covered_mask(&f.coverage(), eligible);
                            if m != 0 || any_ctx {
                                for rs in f.chained_seq_rule_sets().iter() {
                                    let Some(rs) = rs.ok()? else { continue };
                                    for r in rs.chained_seq_rules().iter() {
                                        let r = r.ok()?;
                                        if r.seq_lookup_records().is_empty() && !r.input_sequence().is_empty() { return None; }
                                    }
                                }
                            }
                            if m != 0 { anchor_unsafe |= m; neighbor_unsafe |= m; dropped_ign |= m; lk_has_ctx = true; }
                        }
                        ChainedSequenceContext::Format2(f2) => {
                            let cov_m = gidx.covered_mask(&f2.coverage(), eligible);
                            if cov_m == 0 { continue; }
                            let bcm = ClassMasks::build(gidx, &f2.backtrack_class_def(), ALL_AUDITED_MASK);
                            let icm = ClassMasks::build(gidx, &f2.input_class_def(), eligible);
                            let lcm = ClassMasks::build(gidx, &f2.lookahead_class_def(), ALL_AUDITED_MASK);
                            for (cls, rs) in f2.chained_class_seq_rule_sets().iter().enumerate() {
                                let cm0 = cov_m & icm.mask(cls as u16, eligible);
                                if cm0 == 0 { continue; }
                                let Some(rs) = rs.ok()? else { continue };
                                for rule in rs.chained_class_seq_rules().iter() {
                                    let rule = rule.ok()?;
                                    if rule.seq_lookup_records().is_empty() {
                                        if !rule.input_sequence().is_empty() {
                                            let mut all_in = cm0;
                                            for c in rule.input_sequence().iter() { all_in |= icm.mask(c, eligible); }
                                            dropped_ign |= all_in; anchor_unsafe |= all_in; neighbor_unsafe |= all_in;
                                        } else { dropped_ign |= cm0; }
                                        continue;
                                    }
                                    let ok = rule.backtrack_sequence().iter().all(|c| bcm.mask(c, ALL_AUDITED_MASK) != 0)
                                        && rule.input_sequence().iter().all(|c| icm.mask(c, eligible) != 0)
                                        && rule.lookahead_sequence().iter().all(|c| lcm.mask(c, ALL_AUDITED_MASK) != 0);
                                    if !ok { lk_non_ascii |= cm0; continue; }
                                    lk_has_ctx = true; anchor_unsafe |= cm0; neighbor_unsafe |= cm0;
                                }
                            }
                        }
                        ChainedSequenceContext::Format3(f3) => {
                            let (backs, ins, looks) = (f3.backtrack_coverages(), f3.input_coverages(), f3.lookahead_coverages());
                            let mut it = ins.iter();
                            let in0_cov = it.next()?.ok()?;
                            let in0 = gidx.covered_mask(&in0_cov, eligible);
                            if f3.seq_lookup_records().is_empty() {
                                if ins.len() >= 2 {
                                    let mut all_in = in0;
                                    for c in it { all_in |= gidx.covered_mask(&c.ok()?, eligible); }
                                    if all_in != 0 { dropped_ign |= all_in; anchor_unsafe |= all_in; neighbor_unsafe |= all_in; }
                                } else if in0 != 0 && !(empty_flag && backs.len() <= MAX_CTX_BACK && looks.len() <= MAX_CTX_LOOK && cov_exact(&in0_cov, gidx, reachable, eligible) && all_covs_exact(backs.iter(), gidx, reachable, eligible)? && all_covs_exact(looks.iter(), gidx, reachable, eligible)?) {
                                    dropped_ign |= in0;
                                }
                                continue;
                            }
                            if in0 == 0 { continue; }
                            anchor_unsafe |= in0 & dropped_ign;
                            let all_ascii = all_covs_nonempty(it, gidx, eligible)? && all_covs_nonempty(backs.iter(), gidx, ALL_AUDITED_MASK)? && all_covs_nonempty(looks.iter(), gidx, ALL_AUDITED_MASK)?;
                            if !all_ascii { lk_non_ascii |= in0; continue; }
                            lk_has_ctx = true;
                            if !empty_flag || before_last || backs.len() > MAX_CTX_BACK || ins.len() - 1 > MAX_CTX_REST || looks.len() > MAX_CTX_LOOK || has_nested_multi_gsub(&lookups, f3.seq_lookup_records()) {
                                anchor_unsafe |= in0; neighbor_unsafe |= in0;
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Reverse(subs) => for sub in subs.iter() {
                let m = gidx.covered_mask(&sub.ok()?.coverage(), eligible);
                if m != 0 { anchor_unsafe |= m; neighbor_unsafe |= m; lk_has_ctx = true; }
            },
        }
        if any_ctx || lk_has_ctx { neighbor_unsafe |= lk_non_ascii; }
        any_ctx |= lk_has_ctx;
    }
    Some((anchor_unsafe, neighbor_unsafe))
}
