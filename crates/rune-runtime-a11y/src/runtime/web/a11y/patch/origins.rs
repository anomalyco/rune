//! Per-scroller content-origin rebasing for [`super::PatchState`].
//!
//! When scroll anchoring absorbs a prepend or above-viewport resize of `Δ`, both the scroller's
//! raw scroll offset and its staying direct children move by `+Δ` in unscrolled content space.
//! Storing `base: [f64; 2]` per scroller lets `PatchState` subtract `base` from the already
//! tenth-rounded `f64` values of `sc` and `round1(child - parent)` so `json_f32_1(r) - json_f32_1(sc)`
//! matches the unshifted snapshot identically whenever `|rebased| <= MAX_REBASED_COORD`, with zero
//! DOM writes on staying rows and zero wire schema or `bridge.js` changes.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::super::round1;
use super::super::tree::cache::{CachedItem, ReusedItemSpan};
use super::{SentEntry, clean_zero};
use crate::runtime::HashMap;

const MAX_SCROLL_ORIGIN: f64 = 1_000_000.0;
/// `f32` half-ULP stays strictly below `0.05` up to `2^20` (`1_048_576`), so capping rebased
/// coordinates at `524_288` keeps `json_f32_1(round1_f64(x) as f32) == round1_f64(x)` exact.
const MAX_REBASED_COORD: f64 = 524_288.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollOrigin {
    pub(super) base: [f64; 2],
    pub(super) raw_scroll: [f64; 2],
    pub(super) raw_rect: [f32; 2],
}

#[inline]
fn round1_f64(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

#[inline]
fn quantize_pair_f64([x, y]: [f64; 2]) -> [f64; 2] {
    [round1_f64(x), round1_f64(y)]
}

#[inline]
fn pair_finite_f64([x, y]: [f64; 2]) -> bool {
    x.is_finite() && y.is_finite()
}

#[inline]
fn raw_rel_tenth(val: f32, parent: f32) -> f64 {
    round1_f64(f64::from(clean_zero(round1(val - parent))))
}

#[inline]
fn base_valid(b: [f64; 2], next_sc: [f64; 2]) -> bool {
    pair_finite_f64(b)
        && b[0].abs() <= MAX_SCROLL_ORIGIN
        && b[1].abs() <= MAX_SCROLL_ORIGIN
        && (next_sc[0] - b[0]).abs() <= MAX_REBASED_COORD
        && (next_sc[1] - b[1]).abs() <= MAX_REBASED_COORD
}

#[inline]
pub(super) fn coord_pair_in_range(
    child_rect: [f32; 4],
    parent_rect: [f32; 2],
    base: [f64; 2],
) -> bool {
    let rx = raw_rel_tenth(child_rect[0], parent_rect[0]);
    let ry = raw_rel_tenth(child_rect[1], parent_rect[1]);
    rx.is_finite()
        && ry.is_finite()
        && (rx - base[0]).abs() <= MAX_REBASED_COORD
        && (ry - base[1]).abs() <= MAX_REBASED_COORD
}

#[inline]
pub(super) fn shifted_coord(val: f32, parent: f32, base: f64) -> f32 {
    let raw = clean_zero(round1(val - parent));
    if base == 0.0 {
        raw
    } else {
        clean_zero(round1_f64(round1_f64(f64::from(raw)) - base) as f32)
    }
}

#[inline]
fn relative_xy(child_rect: [f32; 4], parent_rect: [f32; 2], base: [f64; 2]) -> [f32; 2] {
    [
        shifted_coord(child_rect[0], parent_rect[0], base[0]),
        shifted_coord(child_rect[1], parent_rect[1], base[1]),
    ]
}

#[inline]
pub(super) fn base_of(origins: &HashMap<String, ScrollOrigin>, key: &str) -> [f64; 2] {
    if origins.is_empty() {
        [0.0, 0.0]
    } else {
        origins.get(key).map_or([0.0, 0.0], |o| o.base)
    }
}

#[inline]
pub(super) fn effective_origin_f64(
    origins: &HashMap<String, ScrollOrigin>,
    parent_key: &str,
    parent_rect: [f32; 2],
) -> [f64; 2] {
    let b = base_of(origins, parent_key);
    [f64::from(parent_rect[0]) + b[0], f64::from(parent_rect[1]) + b[1]]
}

#[inline]
pub(super) fn shift_scroll(scroll: Option<[f32; 2]>, base: [f64; 2]) -> Option<[f32; 2]> {
    scroll.map(|[x, y]| {
        if base == [0.0, 0.0] {
            [clean_zero(x), clean_zero(y)]
        } else {
            [
                clean_zero(round1_f64(round1_f64(f64::from(x)) - base[0]) as f32),
                clean_zero(round1_f64(round1_f64(f64::from(y)) - base[1]) as f32),
            ]
        }
    })
}

#[inline]
pub(super) fn prune_scroll_origins(
    scroll_origins: &mut HashMap<String, ScrollOrigin>,
    sent: &HashMap<String, SentEntry>,
) {
    if !scroll_origins.is_empty() {
        scroll_origins.retain(|k, _| sent.get(k).is_some_and(|e| e.item.scroll().is_some()));
    }
}

/// Iterates only non-reused (gap) direct children of `parent` inside `items`, skipping `spans`
/// via binary search so ordinary scrolling inspects zero reused rows (`O(1)`).
pub(super) struct CachedGapDirectChildren<'a> {
    items: &'a [CachedItem],
    spans: &'a [ReusedItemSpan],
    parent: usize,
    cur: usize,
    end: usize,
    span_idx: usize,
}

#[inline]
pub(super) fn cached_gap_direct_children<'a>(
    items: &'a [CachedItem],
    spans: &'a [ReusedItemSpan],
    parent: usize,
) -> CachedGapDirectChildren<'a> {
    let lo = parent.saturating_add(1);
    let end = parent
        .saturating_add((items[parent].skip_len as usize).max(1))
        .min(items.len());
    let span_idx = spans.partition_point(|sp| sp.new_start.saturating_add(sp.len) <= lo);
    CachedGapDirectChildren {
        items,
        spans,
        parent,
        cur: lo,
        end,
        span_idx,
    }
}

impl<'a> Iterator for CachedGapDirectChildren<'a> {
    type Item = (&'a str, [f32; 4]);

    fn next(&mut self) -> Option<Self::Item> {
        while self.cur < self.end {
            if let Some(sp) = self.spans.get(self.span_idx) {
                let sp_end = sp.new_start.saturating_add(sp.len);
                if self.cur >= sp.new_start && self.cur < sp_end {
                    self.cur = sp_end;
                    self.span_idx += 1;
                    continue;
                }
            }
            let i = self.cur;
            let ci = &self.items[i];
            let step = if ci.has_lifted { 1 } else { (ci.skip_len as usize).max(1) };
            let next_i = i.saturating_add(step);
            self.cur = next_i;
            while self
                .spans
                .get(self.span_idx)
                .is_some_and(|sp| sp.new_start.saturating_add(sp.len) <= next_i)
            {
                self.span_idx += 1;
            }
            if ci.parent == Some(self.parent) {
                return Some((&ci.key, ci.item.rect));
            }
        }
        None
    }
}

/// Validates direct children of a reused span against an active `scroll_origins` entry. Returns
/// `true` if the origin was removed because a child exceeded [`MAX_REBASED_COORD`].
pub(super) fn validate_reused_span(
    items: &[CachedItem],
    sp: &ReusedItemSpan,
    p_idx: usize,
    scroll_origins: &mut HashMap<String, ScrollOrigin>,
) -> bool {
    let pk: &str = &items[p_idx].key;
    let Some(o) = scroll_origins.get(pk).copied() else {
        return false;
    };
    if o.base == [0.0, 0.0] {
        return false;
    }
    let prect = [items[p_idx].item.rect[0], items[p_idx].item.rect[1]];
    for ni in sp.new_start..sp.new_start + sp.len {
        if items[ni].parent == Some(p_idx) && !coord_pair_in_range(items[ni].item.rect, prect, o.base)
        {
            scroll_origins.remove(pk);
            return true;
        }
    }
    false
}

struct ScrollerInput<'a> {
    key: &'a str,
    parent_rect: [f32; 2],
    next_sc: Option<[f32; 2]>,
}

/// Updates `scroll_origins[key]` for a single scroller with zero heap allocations on non-rebasing
/// calls. Returns `true` iff its emitted `base` changed (including reset when any inspected child
/// or scroll offset leaves the exact `f32` tenth-rounding range, or when `item.scroll` clears).
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_scroller<'a, I, F>(
    key: &str,
    parent_rect: [f32; 2],
    next_sc: Option<[f32; 2]>,
    sent: &HashMap<String, SentEntry>,
    scroll_origins: &mut HashMap<String, ScrollOrigin>,
    mut direct_children: I,
    reused_same_fn: F,
    #[cfg(any(test, feature = "test-helpers"))] probed: &mut usize,
) -> bool
where
    I: Iterator<Item = (&'a str, [f32; 4])>,
    F: FnOnce() -> usize,
{
    let mut reused_same_fn = Some(reused_same_fn);
    let mut reused_same = || reused_same_fn.take().map_or(0, |f| f());
    evaluate_scroller_inner(
        ScrollerInput { key, parent_rect, next_sc },
        sent,
        scroll_origins,
        &mut direct_children,
        &mut reused_same,
        #[cfg(any(test, feature = "test-helpers"))]
        probed,
    )
}

#[inline(never)]
fn evaluate_scroller_inner(
    input: ScrollerInput<'_>,
    sent: &HashMap<String, SentEntry>,
    scroll_origins: &mut HashMap<String, ScrollOrigin>,
    direct_children: &mut dyn Iterator<Item = (&str, [f32; 4])>,
    reused_same_fn: &mut dyn FnMut() -> usize,
    #[cfg(any(test, feature = "test-helpers"))] probed: &mut usize,
) -> bool {
    let ScrollerInput { key, parent_rect, next_sc } = input;
    let Some(next_sc_f32) = next_sc else {
        return scroll_origins.remove(key).is_some_and(|o| o.base != [0.0, 0.0]);
    };
    let next_sc = quantize_pair_f64([
        f64::from(clean_zero(next_sc_f32[0])),
        f64::from(clean_zero(next_sc_f32[1])),
    ]);
    if !pair_finite_f64(next_sc) {
        return scroll_origins.remove(key).is_some_and(|o| o.base != [0.0, 0.0]);
    }
    let Some(prev_sent_sc) = sent.get(key).and_then(|e| e.item.scroll()) else {
        return scroll_origins.remove(key).is_some_and(|o| o.base != [0.0, 0.0]);
    };
    let prev_entry = scroll_origins.get(key).copied();
    let old_base = prev_entry.map_or([0.0, 0.0], |o| o.base);
    let prev_raw_sc = prev_entry.map_or(
        quantize_pair_f64([f64::from(prev_sent_sc[0]), f64::from(prev_sent_sc[1])]),
        |o| o.raw_scroll,
    );
    let delta = quantize_pair_f64([next_sc[0] - prev_raw_sc[0], next_sc[1] - prev_raw_sc[1]]);
    if delta == [0.0, 0.0] {
        if old_base != [0.0, 0.0] {
            let mut ok = base_valid(old_base, next_sc);
            if ok {
                for (_, crect) in direct_children {
                    #[cfg(any(test, feature = "test-helpers"))]
                    {
                        *probed += 1;
                    }
                    if !coord_pair_in_range(crect, parent_rect, old_base) {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                scroll_origins.remove(key);
                return true;
            }
            if let Some(o) = scroll_origins.get_mut(key) {
                o.raw_scroll = next_sc;
                o.raw_rect = parent_rect;
            }
        }
        return false;
    }

    let cand1 = quantize_pair_f64([old_base[0] + delta[0], old_base[1] + delta[1]]);
    let cand1_valid = cand1 != old_base && base_valid(cand1, next_sc);
    let mut cand2: Option<[f64; 2]> = None;
    let mut keep_same = 0usize;
    let mut keep_c1 = 0usize;
    let mut keep_c2 = 0usize;
    let mut any_non_finite = false;
    let (mut min_rx, mut max_rx) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_ry, mut max_ry) = (f64::INFINITY, f64::NEG_INFINITY);

    for (ckey, crect) in direct_children {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            *probed += 1;
        }
        let rx = raw_rel_tenth(crect[0], parent_rect[0]);
        let ry = raw_rel_tenth(crect[1], parent_rect[1]);
        if rx.is_finite() && ry.is_finite() {
            min_rx = min_rx.min(rx);
            max_rx = max_rx.max(rx);
            min_ry = min_ry.min(ry);
            max_ry = max_ry.max(ry);
        } else {
            any_non_finite = true;
        }
        let Some(prev_c) = sent.get(ckey) else {
            continue;
        };
        if prev_c.parent_key.as_ref() != key {
            continue;
        }
        let prev_xy = prev_c.item.rect_xy();
        if relative_xy(crect, parent_rect, old_base) == prev_xy {
            keep_same += 1;
        } else if cand1_valid && relative_xy(crect, parent_rect, cand1) == prev_xy {
            keep_c1 += 1;
        } else if let Some(b2) = cand2 {
            if relative_xy(crect, parent_rect, b2) == prev_xy {
                keep_c2 += 1;
            }
        } else {
            let dr = quantize_pair_f64([
                rx - old_base[0] - round1_f64(f64::from(prev_xy[0])),
                ry - old_base[1] - round1_f64(f64::from(prev_xy[1])),
            ]);
            let b2 = quantize_pair_f64([old_base[0] + dr[0], old_base[1] + dr[1]]);
            if dr != [0.0, 0.0] && b2 != old_base && b2 != cand1 && base_valid(b2, next_sc) {
                cand2 = Some(b2);
                if relative_xy(crect, parent_rect, b2) == prev_xy {
                    keep_c2 = 1;
                }
            }
        }
    }

    let children_fit = |b: [f64; 2]| {
        !any_non_finite
            && (min_rx > max_rx
                || ((min_rx - b[0]).abs() <= MAX_REBASED_COORD
                    && (max_rx - b[0]).abs() <= MAX_REBASED_COORD
                    && (min_ry - b[1]).abs() <= MAX_REBASED_COORD
                    && (max_ry - b[1]).abs() <= MAX_REBASED_COORD))
    };
    let c1_count = if cand1_valid && children_fit(cand1) { keep_c1 } else { 0 };
    let c2_count = if cand2.is_some_and(children_fit) { keep_c2 } else { 0 };
    let (best_count, best_base) = match cand2 {
        Some(b2) if c2_count > c1_count => (c2_count, Some(b2)),
        _ if c1_count > 0 => (c1_count, Some(cand1)),
        _ => (0, None),
    };
    if best_count >= 2 && best_count > keep_same {
        keep_same = keep_same.saturating_add(reused_same_fn());
        if best_count > keep_same && let Some(new_base) = best_base {
            if new_base == [0.0, 0.0] {
                scroll_origins.remove(key);
            } else {
                scroll_origins.insert(
                    key.to_owned(),
                    ScrollOrigin {
                        base: new_base,
                        raw_scroll: next_sc,
                        raw_rect: parent_rect,
                    },
                );
            }
            return true;
        }
    }

    if old_base != [0.0, 0.0] && (!base_valid(old_base, next_sc) || !children_fit(old_base)) {
        scroll_origins.remove(key);
        return true;
    }
    if let Some(o) = scroll_origins.get_mut(key) {
        o.raw_scroll = next_sc;
        o.raw_rect = parent_rect;
    }
    false
}