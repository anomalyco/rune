//! Punctuation-aware tokenization, 5-scalar outer-context checking, hidden-ignorable visible
//! pairing, and first-glyph `GPOS` filtering for [`super::UiPunctTable`].

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_font::GlyphId;
use rune_font::audit::{
    ChainedSequenceContext, Coverage, Gpos, PositionSubtables, SequenceContext,
};

use super::super::context::{
    ContextRule, ContextRuleSet, MAX_CONTEXT_RULES, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST,
    compute_adj_mask,
};
use super::super::{ALL_AUDITED_MASK, ASCII_COUNT, ASCII_END, ASCII_START, AsciiShapeTable, has_byte};
use super::{
    PRINTABLE_AND_PUNCT_MASK, PUNCT_COUNT, PUNCT_VIRTUAL_MASK, UiPunctTable, decode_punct_at,
    punct_tok, tok_to_punct,
};

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) struct PunctContextRuleSet {
    anchor_mask: u128,
    adj_union_mask: u128,
    rules: Box<[ContextRule]>,
}

impl PunctContextRuleSet {
    pub(super) fn from_audited(raw: Vec<ContextRule>, eligible_ap: u128) -> Option<Box<Self>> {
        let printable_ap = eligible_ap & PRINTABLE_AND_PUNCT_MASK;
        let mut rules = Vec::with_capacity(raw.len().min(MAX_CONTEXT_RULES));
        let (mut anchor_mask, mut adj_union_mask) = (0_u128, 0_u128);
        'next_rule: for mut rule in raw {
            if rules.len() >= MAX_CONTEXT_RULES {
                break;
            }
            let (bl, rl, ll) = (
                usize::from(rule.back_len),
                usize::from(rule.rest_len),
                usize::from(rule.look_len),
            );
            rule.in0 &= printable_ap;
            if bl > MAX_CTX_BACK || rl > MAX_CTX_REST || ll > MAX_CTX_LOOK || rule.in0 == 0 {
                continue;
            }
            for (slice, used) in [
                (&mut rule.back[..], bl),
                (&mut rule.rest[..], rl),
                (&mut rule.look[..], ll),
            ] {
                for slot in &mut slice[..used] {
                    *slot &= eligible_ap;
                    if *slot == 0 {
                        continue 'next_rule;
                    }
                }
                slice[used..].fill(0);
            }
            rule.adj_mask = compute_adj_mask(
                rule.back_len,
                rule.rest_len,
                rule.look_len,
                &rule.back,
                &rule.rest,
                &rule.look,
            );
            anchor_mask |= rule.in0;
            adj_union_mask |= rule.adj_mask;
            rules.push(rule);
        }
        (!rules.is_empty()).then(|| {
            Box::new(Self {
                anchor_mask,
                adj_union_mask,
                rules: rules.into_boxed_slice(),
            })
        })
    }

    #[inline]
    fn active_for_anchored(&self, anchor_mask: u128, ctx_mask: u128) -> (u64, u128) {
        if (anchor_mask & self.anchor_mask) == 0 || (ctx_mask & self.adj_union_mask) == 0 {
            return (0, 0);
        }
        let (mut active, mut active_in0) = (0_u64, 0_u128);
        for (idx, rule) in self.rules.iter().enumerate() {
            if (anchor_mask & rule.in0) == 0 || (ctx_mask & rule.adj_mask) == 0 {
                continue;
            }
            let (bl, rl, ll) = (
                usize::from(rule.back_len),
                usize::from(rule.rest_len),
                usize::from(rule.look_len),
            );
            if rule.back[..bl].iter().all(|&m| (ctx_mask & m) != 0)
                && rule.rest[..rl].iter().all(|&m| (ctx_mask & m) != 0)
                && rule.look[..ll].iter().all(|&m| (ctx_mask & m) != 0)
            {
                active |= 1_u64 << idx;
                active_in0 |= rule.in0;
            }
        }
        (active, active_in0)
    }

    #[inline]
    fn matches_any_at(&self, toks: &[u8], i: usize, mut cand: u64) -> bool {
        let Some(&anchor) = toks.get(i) else {
            return false;
        };
        while cand != 0 {
            let rule = &self.rules[cand.trailing_zeros() as usize];
            if has_byte(rule.in0, anchor) && rule_matches_toks(rule, toks, i) {
                return true;
            }
            cand &= cand - 1;
        }
        false
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(&*self.rules)
    }
}

#[inline]
fn rule_matches_toks(rule: &ContextRule, toks: &[u8], i: usize) -> bool {
    let (bl, rl, ll) = (
        usize::from(rule.back_len),
        usize::from(rule.rest_len),
        usize::from(rule.look_len),
    );
    if i < bl || toks.len().saturating_sub(i) < 1 + rl + ll {
        return false;
    }
    (0..rl).all(|k| has_byte(rule.rest[k], toks[i + 1 + k]))
        && (0..bl).all(|k| has_byte(rule.back[k], toks[i - 1 - k]))
        && (0..ll).all(|k| has_byte(rule.look[k], toks[i + 1 + rl + k]))
}

pub(super) const SMALL_WIN_CAP: usize = 32;
const STACK_TOKEN_CAP: usize = 256;
const MAX_CTX: usize = rune_font::MAX_CONTEXT_CODEPOINTS;
const STACK_WIN_CAP: usize = STACK_TOKEN_CAP + 2 * MAX_CTX;

pub(super) type ActiveAsciiCtx<'a> = Option<(&'a ContextRuleSet, u64, u128)>;
type ActivePunctCtx<'a> = Option<(&'a PunctContextRuleSet, u64, u128)>;

#[cold]
fn tokenize_into(bytes: &[u8], dst: &mut [u8]) -> Option<usize> {
    let (mut i, mut out) = (0_usize, 0_usize);
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            dst[out] = b;
            i += 1;
        } else {
            let (slot, len) = decode_punct_at(bytes, i)?;
            dst[out] = punct_tok(slot);
            i += len;
        }
        out += 1;
    }
    Some(out)
}

#[inline]
const fn decode_one_ctx(bytes: &[u8], i: usize) -> Option<(u8, usize)> {
    if i >= bytes.len() {
        return None;
    }
    let b = bytes[i];
    if b < 0x80 {
        if matches!(b, ASCII_START..=ASCII_END | b'\r' | b'\n') {
            Some((b, 1))
        } else {
            None
        }
    } else if let Some((slot, len)) = decode_punct_at(bytes, i) {
        Some((punct_tok(slot), len))
    } else {
        None
    }
}

#[inline]
fn collect_pre_context(
    full_bytes: &[u8],
    start: usize,
    outer_elig: u128,
    dst: &mut [u8; MAX_CTX],
) -> Option<(usize, u128)> {
    if start > full_bytes.len() || (start < full_bytes.len() && (full_bytes[start] & 0xC0) == 0x80)
    {
        return None;
    }
    let mut rev = [0_u8; MAX_CTX];
    let (mut count, mut pos, mut mask) = (0_usize, start, 0_u128);
    while pos > 0 && count < MAX_CTX {
        let mut prev = pos - 1;
        while prev > 0 && (full_bytes[prev] & 0xC0) == 0x80 {
            prev -= 1;
        }
        if (full_bytes[prev] & 0xC0) == 0x80 {
            return None;
        }
        let (tok, len) = decode_one_ctx(full_bytes, prev)?;
        if prev + len != pos || !has_byte(outer_elig, tok) {
            return None;
        }
        rev[count] = tok;
        mask |= 1_u128 << tok;
        count += 1;
        pos = prev;
    }
    for k in 0..count {
        dst[k] = rev[count - 1 - k];
    }
    Some((count, mask))
}

#[inline]
fn collect_post_context(
    full_bytes: &[u8],
    end: usize,
    outer_elig: u128,
    dst: &mut [u8; MAX_CTX],
) -> Option<(usize, u128)> {
    if end > full_bytes.len() || (end < full_bytes.len() && (full_bytes[end] & 0xC0) == 0x80) {
        return None;
    }
    let (mut count, mut pos, mut mask) = (0_usize, end, 0_u128);
    while pos < full_bytes.len() && count < MAX_CTX {
        let (tok, len) = decode_one_ctx(full_bytes, pos)?;
        if !has_byte(outer_elig, tok) {
            return None;
        }
        dst[count] = tok;
        mask |= 1_u128 << tok;
        count += 1;
        pos += len;
    }
    Some((count, mask))
}

#[inline]
pub(super) fn pair_falls_back_ascii(table: &AsciiShapeTable, t0: u8, t1: u8) -> bool {
    let idx = t0.wrapping_sub(ASCII_START);
    usize::from(idx) < ASCII_COUNT
        && has_byte(table.pair_first_mask, t0)
        && tok_to_punct(t1).is_none()
        && has_byte(table.fallback_next_mask[usize::from(idx)], t1)
}

impl UiPunctTable {
    /// Exact check for whether `ctx_mask` contains any `(first, second)` punctuation fallback pair,
    /// avoiding cross-product false positives when `U+202F`/`U+200B` sit in both pair masks.
    #[inline]
    pub(super) fn has_any_pair_in(&self, ctx_mask: u128) -> bool {
        let mut pbits = super::scan_punct_bits(ctx_mask);
        while pbits != 0 {
            if (self.pair_adj_punct[pbits.trailing_zeros() as usize] & ctx_mask) != 0 { return true; }
            pbits &= pbits - 1;
        }
        false
    }
}

#[inline]
pub(super) fn pair_falls_back_punct(punct: &UiPunctTable, t0: u8, t1: u8) -> bool {
    if t0 >= ASCII_START {
        tok_to_punct(t1)
            .is_some_and(|p1| (punct.fallback_next_ascii[usize::from(t0 - ASCII_START)] & (1_u16 << p1)) != 0)
    } else {
        tok_to_punct(t0).is_some_and(|p0| has_byte(punct.fallback_next_punct[p0], t1))
    }
}

#[inline]
pub(super) fn pair_falls_back(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    t0: u8,
    t1: u8,
    has_ascii_pair: bool,
    has_punct_pair: bool,
) -> bool {
    (has_punct_pair && pair_falls_back_punct(punct, t0, t1))
        || (has_ascii_pair && pair_falls_back_ascii(table, t0, t1))
}

#[allow(clippy::too_many_arguments)]
fn window_matches(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    toks: &[u8],
    local: Range<usize>,
    ignore_bounds: Range<usize>,
    has_ascii_pair: bool,
    has_punct_pair: bool,
    ascii_ctx: ActiveAsciiCtx<'_>,
    punct_ctx: ActivePunctCtx<'_>,
    local_has_punct: bool,
) -> bool {
    let last = toks.len().saturating_sub(1);
    if has_ascii_pair && !local.is_empty() {
        let pair_start = local.start.saturating_sub(1);
        let pair_end = local.end.min(last);
        for i in pair_start..pair_end {
            if pair_falls_back_ascii(table, toks[i], toks[i + 1]) {
                return true;
            }
        }
    }
    if has_punct_pair {
        // Scan outer context so 2-token projections from `total_pos >= 3` rules inside `pre` or
        // `post` cannot slip past `local.start - 1`, skipping pure-ASCII interiors of `local`.
        if local_has_punct {
            for i in 0..last {
                if pair_falls_back_punct(punct, toks[i], toks[i + 1]) {
                    return true;
                }
            }
        } else {
            let pre_end = local.start.min(last);
            for i in 0..pre_end {
                if pair_falls_back_punct(punct, toks[i], toks[i + 1]) {
                    return true;
                }
            }
            let post_start = local.end.saturating_sub(1).max(pre_end);
            for i in post_start..last {
                if pair_falls_back_punct(punct, toks[i], toks[i + 1]) {
                    return true;
                }
            }
        }
    }
    if let Some(ac) = ascii_ctx
        && super::ascii_ctx_hit(ac, toks, local.clone(), ignore_bounds)
    {
        return true;
    }
    if let Some((ctx, active, in0)) = punct_ctx {
        for i in local {
            if has_byte(in0, toks[i]) && ctx.matches_any_at(toks, i, active) {
                return true;
            }
        }
    }
    false
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn matches_visible_gpos_ctx(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    toks: &[u8],
    local: Range<usize>,
    hidden_mask: u128,
    has_ascii_pair: bool,
    has_punct_pair: bool,
    ascii_ctx: ActiveAsciiCtx<'_>,
    punct_ctx: ActivePunctCtx<'_>,
    vis_has_punct: bool,
) -> bool {
    let (mut small, mut stack, mut heap);
    let vis: &mut [u8] = if toks.len() <= SMALL_WIN_CAP {
        small = [0_u8; SMALL_WIN_CAP];
        &mut small[..toks.len()]
    } else if toks.len() <= STACK_WIN_CAP {
        stack = [0_u8; STACK_WIN_CAP];
        &mut stack[..toks.len()]
    } else {
        heap = vec![0_u8; toks.len()];
        &mut heap[..]
    };
    vis[..local.start].copy_from_slice(&toks[..local.start]);
    let mut vis_end = local.start;
    for &t in &toks[local.clone()] {
        if !has_byte(hidden_mask, t) {
            vis[vis_end] = t;
            vis_end += 1;
        }
    }
    if vis_end == local.start {
        return false;
    }
    let tail = &toks[local.end..];
    vis[vis_end..vis_end + tail.len()].copy_from_slice(tail);
    let total = vis_end + tail.len();
    window_matches(
        table,
        punct,
        &vis[..total],
        local.start..vis_end,
        0..0,
        has_ascii_pair,
        has_punct_pair,
        ascii_ctx,
        punct_ctx,
        vis_has_punct,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn check_punct_run(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    pre: &[u8],
    run_bytes: &[u8],
    post: &[u8],
    used_mask: u128,
    pre_mask: u128,
    post_mask: u128,
) -> bool {
    check_punct_run_impl::<true>(
        table, punct, pre, run_bytes, post, used_mask, pre_mask, post_mask,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn check_punct_run_parity(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    pre: &[u8],
    run_bytes: &[u8],
    post: &[u8],
    used_mask: u128,
    pre_mask: u128,
    post_mask: u128,
) -> (bool, bool) {
    (
        check_punct_run_impl::<true>(
            table, punct, pre, run_bytes, post, used_mask, pre_mask, post_mask,
        ),
        check_punct_run_impl::<false>(
            table, punct, pre, run_bytes, post, used_mask, pre_mask, post_mask,
        ),
    )
}

#[allow(clippy::too_many_arguments)]
fn check_punct_run_impl<const ZERO_COPY: bool>(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    pre: &[u8],
    run_bytes: &[u8],
    post: &[u8],
    used_mask: u128,
    pre_mask: u128,
    post_mask: u128,
) -> bool {
    let ctx_mask = used_mask | pre_mask | post_mask;
    let local_ascii = used_mask & ALL_AUDITED_MASK;
    let pre_edge = pre.last().map_or(0_u128, |&b| 1_u128 << b);
    let post_edge = post.first().map_or(0_u128, |&b| 1_u128 << b);
    let has_ascii_pair = local_ascii != 0
        && ((local_ascii | pre_edge) & table.pair_first_mask) != 0
        && ((local_ascii | post_edge) & table.pair_second_mask) != 0;
    let has_punct_pair = (ctx_mask & punct.pair_first_mask) != 0
        && (ctx_mask & punct.pair_second_mask) != 0
        && (!ZERO_COPY || punct.has_any_pair_in(ctx_mask));
    let ascii_ctx = table.context_rules.as_deref().and_then(|ctx| {
        let (active, in0) = ctx.active_for_anchored(local_ascii, ctx_mask & ALL_AUDITED_MASK);
        (active != 0).then_some((ctx, active, in0))
    });
    let punct_ctx = punct.context_rules.as_deref().and_then(|ctx| {
        let (active, in0) = ctx.active_for_anchored(used_mask, ctx_mask);
        (active != 0).then_some((ctx, active, in0))
    });
    if !has_ascii_pair && !has_punct_pair && ascii_ctx.is_none() && punct_ctx.is_none() {
        return true;
    }
    let pure_ascii_run = (used_mask & PUNCT_VIRTUAL_MASK) == 0;
    if ZERO_COPY && pure_ascii_run {
        debug_assert!(run_bytes.is_ascii());
        if punct_ctx.is_none() {
            if has_punct_pair {
                if ((pre_mask & PUNCT_VIRTUAL_MASK) != 0
                    && pre.windows(2).any(|w| pair_falls_back_punct(punct, w[0], w[1])))
                    || ((post_mask & PUNCT_VIRTUAL_MASK) != 0
                        && post.windows(2).any(|w| pair_falls_back_punct(punct, w[0], w[1])))
                {
                    return false;
                }
                if let (Some(&first), Some(&last)) = (run_bytes.first(), run_bytes.last()) {
                    if pre.last().is_some_and(|&p| pair_falls_back_punct(punct, p, first))
                        || post.first().is_some_and(|&q| pair_falls_back_punct(punct, last, q))
                    {
                        return false;
                    }
                } else if let (Some(&p), Some(&q)) = (pre.last(), post.first())
                    && pair_falls_back_punct(punct, p, q)
                {
                    return false;
                }
            }
            if has_ascii_pair
                && let (Some(&first), Some(&last)) = (run_bytes.first(), run_bytes.last())
                && (pre.last().is_some_and(|&p| pair_falls_back_ascii(table, p, first))
                    || run_bytes.windows(2).any(|w| pair_falls_back_ascii(table, w[0], w[1]))
                    || post.first().is_some_and(|&q| pair_falls_back_ascii(table, last, q)))
            {
                return false;
            }
            if let Some(ac) = ascii_ctx
                && !run_bytes.is_empty()
                && super::ascii_sub_ctx_hit(ac, pre, run_bytes, post, true, true)
            {
                return false;
            }
            return true;
        }
        if pre.is_empty() && post.is_empty() {
            return !window_matches(table, punct, run_bytes, 0..run_bytes.len(), 0..run_bytes.len(), has_ascii_pair, false, ascii_ctx, punct_ctx, false);
        }
    }
    let hidden_mask = punct.hidden_ignorable_u128();
    if ZERO_COPY && punct_ctx.is_none() && (!punct.has_contextual_gpos || (used_mask & hidden_mask) == 0) {
        return super::check_punct_run_zero_copy(
            table, punct, pre, run_bytes, post, used_mask, pre_mask, post_mask, hidden_mask,
            has_ascii_pair, has_punct_pair, ascii_ctx,
        );
    }
    check_punct_run_slow(
        table, punct, pre, run_bytes, post, used_mask, hidden_mask, pure_ascii_run,
        has_ascii_pair, has_punct_pair, ascii_ctx, punct_ctx,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn check_punct_run_slow(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    pre: &[u8],
    run_bytes: &[u8],
    post: &[u8],
    used_mask: u128,
    hidden_mask: u128,
    pure_ascii_run: bool,
    has_ascii_pair: bool,
    has_punct_pair: bool,
    ascii_ctx: ActiveAsciiCtx<'_>,
    punct_ctx: ActivePunctCtx<'_>,
) -> bool {
    let total_cap = pre.len() + run_bytes.len() + post.len();
    let (mut small, mut stack, mut heap);
    let dst: &mut [u8] = if total_cap <= SMALL_WIN_CAP {
        small = [0_u8; SMALL_WIN_CAP];
        &mut small[..total_cap]
    } else if total_cap <= STACK_WIN_CAP {
        stack = [0_u8; STACK_WIN_CAP];
        &mut stack[..total_cap]
    } else {
        heap = vec![0_u8; total_cap];
        &mut heap[..]
    };
    dst[..pre.len()].copy_from_slice(pre);
    let run_len = if pure_ascii_run {
        dst[pre.len()..pre.len() + run_bytes.len()].copy_from_slice(run_bytes);
        run_bytes.len()
    } else {
        let Some(run_len) =
            tokenize_into(run_bytes, &mut dst[pre.len()..pre.len() + run_bytes.len()])
        else {
            return false;
        };
        run_len
    };
    let local_end = pre.len() + run_len;
    dst[local_end..local_end + post.len()].copy_from_slice(post);
    let toks = &dst[..local_end + post.len()];
    let local = pre.len()..local_end;
    if window_matches(
        table,
        punct,
        toks,
        local.clone(),
        local.clone(),
        has_ascii_pair,
        has_punct_pair,
        ascii_ctx,
        punct_ctx,
        !pure_ascii_run,
    ) {
        return false;
    }
    let visible_mask = used_mask & !hidden_mask;
    if (used_mask & hidden_mask) != 0 && visible_mask != 0 {
        // `GPOS` `PairPos` and legacy `kern` skip `hidden_ignorable` as the second glyph inside
        // the run without reading `OuterContext`.
        if has_ascii_pair || has_punct_pair {
            let mut prev_vis: Option<u8> = None;
            let mut saw_hidden = false;
            for &t in &toks[local.clone()] {
                if has_byte(hidden_mask, t) {
                    saw_hidden = true;
                    continue;
                }
                if saw_hidden
                    && let Some(prev) = prev_vis
                    && pair_falls_back(table, punct, prev, t, has_ascii_pair, has_punct_pair)
                {
                    return false;
                }
                prev_vis = Some(t);
                saw_hidden = false;
            }
        }
        if punct.has_contextual_gpos
            && matches_visible_gpos_ctx(
                table,
                punct,
                toks,
                local,
                hidden_mask,
                has_ascii_pair,
                has_punct_pair,
                ascii_ctx,
                punct_ctx,
                (visible_mask & PUNCT_VIRTUAL_MASK) != 0,
            )
        {
            return false;
        }
    }
    true
}

/// Returns whether a UTF-8 slice containing plain ASCII plus admitted punctuation scalars can be
/// shaped bit-for-bit identically to `rune-font` directly.
#[cfg(test)]
pub(in super::super) fn can_shape_with_punct(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    bytes: &[u8],
    used_mask: u128,
    text_is_ascii_or_ui_punct: bool,
    whole_text: bool,
) -> bool {
    let mut allowed = table.eligible_mask | punct.eligible_u128();
    if !whole_text || !text_is_ascii_or_ui_punct {
        allowed &= !(table.non_ascii_context_unsafe_mask | punct.ctx_unsafe_mask);
    }
    if !whole_text {
        allowed &= !(table.edge_context_unsafe_mask | punct.edge_unsafe_mask);
    }
    if (used_mask & !allowed) != 0 {
        return false;
    }
    check_punct_run(table, punct, &[], bytes, &[], used_mask, 0, 0)
}

/// Like [`can_shape_with_punct`], inspecting up to [`rune_font::MAX_CONTEXT_CODEPOINTS`] UTF-8
/// scalars on each side of `run_range` when `run_range` touches context-unsafe scalars.
pub(in super::super) fn can_shape_with_punct_in_context(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    full_bytes: &[u8],
    run_range: Range<usize>,
    used_mask: u128,
) -> bool {
    let Some(run_bytes) = full_bytes.get(run_range.clone()) else {
        return false;
    };
    if (used_mask & !(table.eligible_mask | punct.eligible_u128())) != 0 {
        return false;
    }
    if run_bytes.is_empty() || (run_range.start == 0 && run_range.end == full_bytes.len()) {
        return check_punct_run(table, punct, &[], run_bytes, &[], used_mask, 0, 0);
    }
    // Never mask out `non_ascii_context_unsafe_mask` / `ctx_unsafe_mask` on sub-runs even when
    // the full text is ASCII+UI-punct: if all visible punct slots were dropped before or mid-GPOS,
    // later contextual GPOS lookups referencing a dropped UI-punct scalar are only recorded in
    // `table.non_ascii_context_unsafe_mask` and must still inspect the 5-scalar outer window.
    let unsafe_mask = table.edge_context_unsafe_mask
        | punct.edge_unsafe_mask
        | table.non_ascii_context_unsafe_mask
        | punct.ctx_unsafe_mask;
    if (used_mask & unsafe_mask) == 0 {
        return check_punct_run(table, punct, &[], run_bytes, &[], used_mask, 0, 0);
    }
    let outer_elig = table.outer_ctx_eligible_mask | punct.outer_ctx_eligible_u128();
    let (mut pre_buf, mut post_buf) = ([0_u8; MAX_CTX], [0_u8; MAX_CTX]);
    let Some((pre_len, pre_mask)) =
        collect_pre_context(full_bytes, run_range.start, outer_elig, &mut pre_buf)
    else {
        return false;
    };
    let Some((post_len, post_mask)) =
        collect_post_context(full_bytes, run_range.end, outer_elig, &mut post_buf)
    else {
        return false;
    };
    check_punct_run(
        table,
        punct,
        &pre_buf[..pre_len],
        run_bytes,
        &post_buf[..post_len],
        used_mask,
        pre_mask,
        post_mask,
    )
}

/// Clears any bit in `hidden` whose raw `cmap` glyph is covered as a primary/first input glyph by
/// an active `GPOS` lookup (since `rune-font`'s `should_skip_slot` skips `hidden_ignorable` only
/// for subsequent glyphs, not the anchor slot).
pub(super) fn drop_covered_hidden_ignorables(
    gpos: &Gpos<'_>,
    active: &[u16],
    cmap_gids: &[GlyphId; PUNCT_COUNT],
    mut hidden: u16,
) -> Option<u16> {
    if hidden == 0 || active.is_empty() {
        return Some(hidden);
    }
    let lookups = gpos.lookup_list().ok()?;
    let drop_cov = |hidden: &mut u16, cov: &Coverage<'_>| {
        let mut rem = *hidden;
        while rem != 0 {
            let p = rem.trailing_zeros() as usize;
            if cov.get(cmap_gids[p]).is_some() {
                *hidden &= !(1_u16 << p);
            }
            rem &= rem - 1;
        }
    };
    for &idx in active {
        if hidden == 0 {
            break;
        }
        let lookup = lookups.get(usize::from(idx)).ok()?;
        match lookup.subtables().ok()? {
            PositionSubtables::EmptyExtension => {}
            PositionSubtables::Single(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let mut rem = hidden;
                    while rem != 0 {
                        let p = rem.trailing_zeros() as usize;
                        if sub.get(cmap_gids[p]).ok()?.is_some() {
                            hidden &= !(1_u16 << p);
                        }
                        rem &= rem - 1;
                    }
                }
            }
            PositionSubtables::Pair(subs) => {
                for sub in subs.iter() {
                    drop_cov(&mut hidden, &sub.ok()?.coverage());
                }
            }
            PositionSubtables::Cursive(subs) => {
                for sub in subs.iter() {
                    drop_cov(&mut hidden, &sub.ok()?.coverage());
                }
            }
            PositionSubtables::MarkToBase(subs) => {
                for sub in subs.iter() {
                    drop_cov(&mut hidden, &sub.ok()?.mark_coverage());
                }
            }
            PositionSubtables::MarkToLig(subs) => {
                for sub in subs.iter() {
                    drop_cov(&mut hidden, &sub.ok()?.mark_coverage());
                }
            }
            PositionSubtables::MarkToMark(subs) => {
                for sub in subs.iter() {
                    drop_cov(&mut hidden, &sub.ok()?.mark1_coverage());
                }
            }
            PositionSubtables::Contextual(subs) => {
                for sub in subs.iter() {
                    let cov = match sub.ok()? {
                        SequenceContext::Format1(f) => f.coverage(),
                        SequenceContext::Format2(f) => f.coverage(),
                        SequenceContext::Format3(f) => {
                            let Some(c) = f.coverages().iter().next() else {
                                continue;
                            };
                            c.ok()?
                        }
                    };
                    drop_cov(&mut hidden, &cov);
                }
            }
            PositionSubtables::ChainContextual(subs) => {
                for sub in subs.iter() {
                    let cov = match sub.ok()? {
                        ChainedSequenceContext::Format1(f) => f.coverage(),
                        ChainedSequenceContext::Format2(f) => f.coverage(),
                        ChainedSequenceContext::Format3(f) => {
                            let Some(c) = f.input_coverages().iter().next() else {
                                continue;
                            };
                            c.ok()?
                        }
                    };
                    drop_cov(&mut hidden, &cov);
                }
            }
        }
    }
    Some(hidden)
}
