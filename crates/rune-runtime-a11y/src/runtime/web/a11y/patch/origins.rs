//! Per-scroller content-origin rebasing for [`super::PatchState`].
//!
//! When scroll anchoring absorbs a prepend or above-viewport resize of `Δ`, both the scroller's
//! raw scroll offset and its staying direct children move by `+Δ` in unscrolled content space.
//! Storing `base` per scroller lets `PatchState` emit `sc = raw_scroll - base` and direct children
//! at `r[0..2] = raw_rect[0..2] - (scroller_rect[0..2] + base)`, keeping screen-space coordinates
//! `py + (cy - py - base) - (sy - base) == cy - sy` unchanged through `bridge.js`'s existing
//! `translate3d(-sc[0], -sc[1], 0)` wrapper with zero DOM writes on staying rows and zero wire
//! schema or `bridge.js` changes.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::super::round1;
use super::super::tree::cache::CachedItem;
use super::{OrderEntry, SentEntry, clean_zero};
use crate::runtime::{HashMap, HashSet};

const MAX_SCROLL_ORIGIN: f32 = 1_000_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollOrigin {
    pub(super) base: [f32; 2],
    pub(super) raw_scroll: [f32; 2],
}

#[inline]
fn quantize_pair([x, y]: [f32; 2]) -> [f32; 2] {
    [clean_zero(round1(x)), clean_zero(round1(y))]
}

#[inline]
fn pair_finite([x, y]: [f32; 2]) -> bool {
    x.is_finite() && y.is_finite()
}

#[inline]
fn base_valid(b: [f32; 2]) -> bool {
    pair_finite(b) && b[0].abs() <= MAX_SCROLL_ORIGIN && b[1].abs() <= MAX_SCROLL_ORIGIN
}

#[inline]
fn relative_xy(child_rect: [f32; 4], parent_rect: [f32; 2], base: [f32; 2]) -> [f32; 2] {
    quantize_pair([
        child_rect[0] - (parent_rect[0] + base[0]),
        child_rect[1] - (parent_rect[1] + base[1]),
    ])
}

#[inline]
pub(super) fn base_of(origins: &HashMap<String, ScrollOrigin>, key: &str) -> [f32; 2] {
    if origins.is_empty() {
        [0.0, 0.0]
    } else {
        origins.get(key).map_or([0.0, 0.0], |o| o.base)
    }
}

#[inline]
pub(super) fn effective_origin(
    origins: &HashMap<String, ScrollOrigin>,
    parent_key: &str,
    parent_rect: [f32; 2],
) -> [f32; 2] {
    let b = base_of(origins, parent_key);
    if b == [0.0, 0.0] {
        parent_rect
    } else {
        [parent_rect[0] + b[0], parent_rect[1] + b[1]]
    }
}

#[inline]
pub(super) fn shift_scroll(scroll: Option<[f32; 2]>, base: [f32; 2]) -> Option<[f32; 2]> {
    scroll.map(|[x, y]| {
        if base == [0.0, 0.0] {
            [clean_zero(x), clean_zero(y)]
        } else {
            quantize_pair([x - base[0], y - base[1]])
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

pub(super) struct CachedDirectChildren<'a> {
    items: &'a [CachedItem],
    parent: usize,
    cur: usize,
    end: usize,
}

#[inline]
pub(super) fn cached_direct_children(items: &[CachedItem], parent: usize) -> CachedDirectChildren<'_> {
    let end = parent
        .saturating_add((items[parent].skip_len as usize).max(1))
        .min(items.len());
    CachedDirectChildren {
        items,
        parent,
        cur: parent.saturating_add(1),
        end,
    }
}

impl<'a> Iterator for CachedDirectChildren<'a> {
    type Item = (&'a str, [f32; 4]);

    fn next(&mut self) -> Option<Self::Item> {
        while self.cur < self.end {
            let i = self.cur;
            let ci = &self.items[i];
            self.cur = i.saturating_add((ci.skip_len as usize).max(1));
            if ci.parent == Some(self.parent) {
                return Some((&ci.key, ci.item.rect));
            }
        }
        None
    }
}

/// Updates `scroll_origins[key]` for a single scroller and returns `true` iff its emitted `base`
/// changed (including when a tracked scroller stopped being an `app_scroll` container).
pub(super) fn evaluate_scroller<'a, I>(
    key: &str,
    parent_rect: [f32; 2],
    next_sc: Option<[f32; 2]>,
    sent: &HashMap<String, SentEntry>,
    orders: &HashMap<String, OrderEntry>,
    scroll_origins: &mut HashMap<String, ScrollOrigin>,
    direct_children: I,
) -> bool
where
    I: Iterator<Item = (&'a str, [f32; 4])>,
{
    let Some(next_sc) = next_sc else {
        return scroll_origins.remove(key).is_some_and(|o| o.base != [0.0, 0.0]);
    };
    if !pair_finite(next_sc) {
        return false;
    }
    let next_sc = [clean_zero(next_sc[0]), clean_zero(next_sc[1])];
    let Some(prev_sent_sc) = sent.get(key).and_then(|e| e.item.scroll()) else {
        return scroll_origins.remove(key).is_some_and(|o| o.base != [0.0, 0.0]);
    };
    let prev_entry = scroll_origins.get(key).copied();
    let old_base = prev_entry.map_or([0.0, 0.0], |o| o.base);
    let prev_raw_sc = prev_entry.map_or(prev_sent_sc, |o| o.raw_scroll);
    let delta = quantize_pair([next_sc[0] - prev_raw_sc[0], next_sc[1] - prev_raw_sc[1]]);
    if delta == [0.0, 0.0] {
        if let Some(o) = scroll_origins.get_mut(key) {
            o.raw_scroll = next_sc;
        }
        return false;
    }

    let prev_children = orders.get(key).map_or(&[][..], |o| o.children.as_slice());
    if prev_children.len() < 2 {
        if let Some(o) = scroll_origins.get_mut(key) {
            o.raw_scroll = next_sc;
        }
        return false;
    }
    let prev_set: HashSet<&str> = prev_children.iter().map(String::as_str).collect();

    let cand1 = quantize_pair([old_base[0] + delta[0], old_base[1] + delta[1]]);
    let cand1_ok = cand1 != old_base && base_valid(cand1);
    let mut cand2: Option<[f32; 2]> = None;
    let mut keep_same = 0usize;
    let mut keep_c1 = 0usize;
    let mut keep_c2 = 0usize;

    for (ckey, crect) in direct_children {
        if !prev_set.contains(ckey) {
            continue;
        }
        let Some(prev_c) = sent.get(ckey) else {
            continue;
        };
        let prev_xy = prev_c.item.rect_xy();
        if relative_xy(crect, parent_rect, old_base) == prev_xy {
            keep_same += 1;
        } else if cand1_ok && relative_xy(crect, parent_rect, cand1) == prev_xy {
            keep_c1 += 1;
        } else if let Some(b2) = cand2 {
            if relative_xy(crect, parent_rect, b2) == prev_xy {
                keep_c2 += 1;
            }
        } else {
            // Also test the first mismatched child's shift so simultaneous scroll + prepend
            // (where `delta_sc != delta_row`) still rebases to the shared child shift.
            let dr = quantize_pair([
                crect[0] - (parent_rect[0] + old_base[0] + prev_xy[0]),
                crect[1] - (parent_rect[1] + old_base[1] + prev_xy[1]),
            ]);
            let b2 = quantize_pair([old_base[0] + dr[0], old_base[1] + dr[1]]);
            if dr != [0.0, 0.0] && b2 != old_base && (!cand1_ok || b2 != cand1) && base_valid(b2) {
                cand2 = Some(b2);
                keep_c2 = 1;
            }
        }
    }

    let (best_count, best_base) = match cand2 {
        Some(b2) if keep_c2 > keep_c1 => (keep_c2, Some(b2)),
        _ if cand1_ok => (keep_c1, Some(cand1)),
        _ => (0, None),
    };
    if best_count >= 2 && best_count > keep_same && let Some(new_base) = best_base {
        if new_base == [0.0, 0.0] {
            scroll_origins.remove(key);
        } else {
            scroll_origins.insert(
                key.to_owned(),
                ScrollOrigin {
                    base: new_base,
                    raw_scroll: next_sc,
                },
            );
        }
        return true;
    }

    if let Some(o) = scroll_origins.get_mut(key) {
        o.raw_scroll = next_sc;
    }
    false
}