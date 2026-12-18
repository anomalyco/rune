//! Headless tab strip primitives: tab selection, close-next-active calculation, variable-width
//! reorder index math, pin/group partition constraints, and WAI-ARIA `tablist`/`tab` wiring
//! building on [`crate::Tabs`].

mod builder;
mod drag;

#[cfg(test)]
#[path = "tab_strip/parity_tests.rs"]
mod parity_tests;
#[cfg(test)]
#[path = "tab_strip/tests.rs"]
mod strip_tests;

pub use builder::{
    TabClosePlacement, TabDropOntoHandler, TabReorderHandler, TabStrip, TabStripItem,
    TabStripItemMeta, TabStripItemState, TabTearMoveHandler, TabTearOutHandler, aria_tab_close,
};
pub use drag::{
    TAB_DRAG_SLOP, TabDragCommit, TabDragOptions, TabDragOutcome, TabDragPhase, TabDragState,
    TabDropOnto, TabTearMove, TabTearOut, TearOutSpec, tab_partition_for_groups,
    tab_strip_drag_auto_scroll,
};

use std::ops::Range;

use rune::{El, Orientation};

use crate::Tabs;

/// Creates a headless [`Tabs`] builder configured for `orientation` so simple custom tab strips
/// can reuse full roving keyboard navigation and WAI-ARIA `tablist`/`tab`/`tabpanel` wiring.
pub fn tabs_builder(key: impl Into<String>, orientation: Orientation) -> Tabs {
    Tabs::new(key).orientation(orientation)
}

/// Resolves which tab index should be selected given `requested` across `count` tabs, falling
/// back to the first enabled tab when `requested` is out of bounds, `None`, or disabled.
pub fn select_tab_index(
    count: usize,
    requested: Option<usize>,
    is_disabled: impl Fn(usize) -> bool,
) -> Option<usize> {
    requested
        .filter(|&i| i < count && !is_disabled(i))
        .or_else(|| (0..count).find(|&i| !is_disabled(i)))
}

/// Computes the active tab index in the *post-removal* slice after closing the tab at `closed`
/// in a strip of length `len`.
///
/// - Closing an inactive tab keeps the same tab active (shifting its index down by `1` when it
///   followed `closed`).
/// - Closing the active tab activates the neighbour that slides into `closed` (the former next
///   tab), or the former previous tab (`closed - 1`) when closing the last tab.
/// - Returns `None` when the last remaining tab is closed or no tab was active.
pub fn next_active_after_close(len: usize, closed: usize, active: Option<usize>) -> Option<usize> {
    if closed >= len {
        return active.filter(|&a| a < len);
    }
    let remaining = len - 1;
    if remaining == 0 {
        return None;
    }
    let a = active?;
    if a >= len {
        return None;
    }
    if a < closed {
        Some(a)
    } else if a > closed {
        Some(a - 1)
    } else if closed < remaining {
        Some(closed)
    } else {
        Some(remaining - 1)
    }
}

/// Like [`next_active_after_close`], skipping disabled tabs when choosing a replacement for the
/// closed active tab (prefers the nearest enabled tab to the right, then to the left).
///
/// `is_disabled` is queried with *pre-removal* indices in `0..len`.
pub fn next_enabled_after_close(
    len: usize,
    closed: usize,
    active: Option<usize>,
    is_disabled: impl Fn(usize) -> bool,
) -> Option<usize> {
    if closed >= len {
        return active.filter(|&a| a < len && !is_disabled(a));
    }
    if len <= 1 {
        return None;
    }
    let a = active?;
    if a >= len {
        return None;
    }
    if a != closed {
        return Some(if a > closed { a - 1 } else { a });
    }
    if let Some(right) = ((closed + 1)..len).find(|&i| !is_disabled(i)) {
        return Some(right - 1);
    }
    (0..closed).rfind(|&i| !is_disabled(i))
}

/// ID-based wrapper over [`next_active_after_close`]: returns the tab ID that should become
/// active after removing `closed_id` from `ids`.
pub fn next_active_after_close_id<'a>(
    ids: &[&'a str],
    closed_id: &str,
    active_id: Option<&'a str>,
) -> Option<&'a str> {
    let closed = ids.iter().position(|&id| id == closed_id)?;
    let active = active_id.and_then(|aid| ids.iter().position(|&id| id == aid));
    let next = next_active_after_close(ids.len(), closed, active)?;
    let pre_index = if next >= closed { next + 1 } else { next };
    ids.get(pre_index).copied()
}

/// Computes the valid single-tab reorder partition `lo..hi` for tab `index` across `count` tabs,
/// confining pinned tabs to `0..pinned`, unpinned tabs to `pinned..count`, and stopping at any
/// `true` entry in `barriers` (breaks or group start/end boundaries, length `>= count + 1`).
pub fn partition_bounds(
    index: usize,
    count: usize,
    pinned: usize,
    is_pinned: bool,
    barriers: &[bool],
) -> Range<usize> {
    let pinned = pinned.min(count);
    let (base_lo, base_hi) = if is_pinned { (0, pinned) } else { (pinned, count) };
    if base_lo >= base_hi {
        return base_lo..base_lo;
    }
    let i = index.clamp(base_lo, base_hi.saturating_sub(1));
    let next = i + 1;
    let lo = (base_lo..next.min(barriers.len())).rfind(|&j| barriers[j]).unwrap_or(base_lo);
    let hi = (next..base_hi.min(barriers.len())).find(|&j| barriers[j]).unwrap_or(base_hi);
    lo..hi
}

/// Normalizes tab-group ranges in place: clamps each to `pinned..count`, sorts by `(start, end)`,
/// and enforces strictly non-overlapping ranges while keeping groups ordered.
pub fn normalize_group_ranges(ranges: &mut [Range<usize>], pinned: usize, count: usize) {
    let pinned = pinned.min(count);
    for r in ranges.iter_mut() {
        let start = r.start.clamp(pinned, count);
        let end = r.end.clamp(start, count);
        *r = start..end;
    }
    // Ranges equal under `(start, end)` are identical values, so an unstable sort is exact.
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    let mut cursor = pinned;
    for r in ranges.iter_mut() {
        let start = r.start.max(cursor);
        let end = r.end.max(start);
        *r = start..end;
        cursor = end;
    }
}

fn sanitize_pitch(pitch: f32) -> f32 {
    if pitch.is_finite() && pitch > 0.0 { pitch } else { 0.0 }
}

/// Clamped travel bounds `(min_delta, max_delta)` for dragging item `index` within `lo..hi`
/// across variable-span items `pitches`.
pub fn lane_delta_bounds(pitches: &[f32], index: usize, lo: usize, hi: usize) -> (f32, f32) {
    let len = pitches.len();
    let left_end = index.min(len);
    let left_start = lo.min(left_end);
    let left_sum: f32 = pitches[left_start..left_end].iter().copied().map(sanitize_pitch).sum();
    let min_delta = if left_sum == 0.0 { 0.0 } else { -left_sum };

    let right_end = hi.min(len);
    let right_start = index.saturating_add(1).min(right_end);
    let max_delta: f32 = pitches[right_start..right_end].iter().copied().map(sanitize_pitch).sum();
    (min_delta, max_delta)
}

/// Whether pointer travel `along` remains over a lane `[min_delta, max_delta]` within `margin`
/// (clamped to at least `1.0` point), used to decide when a torn-out tab or group reattaches.
pub fn is_over_lane(along: f32, min_delta: f32, max_delta: f32, margin: f32) -> bool {
    let margin = margin.max(1.0);
    (min_delta - margin..=max_delta + margin).contains(&along)
}

/// Resolves pointer travel `along` for item `index` moving inside `lo..hi` into
/// `(target_index, clamped_delta)` using each neighbour's midpoint. Zero-span items are skipped.
pub fn resolve_reorder_slot(
    pitches: &[f32],
    index: usize,
    lo: usize,
    hi: usize,
    along: f32,
) -> (usize, f32) {
    if along.is_nan() {
        return (index, 0.0);
    }
    let (min_d, max_d) = lane_delta_bounds(pitches, index, lo, hi);
    let delta = along.clamp(min_d.min(0.0), max_d.max(0.0));
    let mut to = index;
    let len = pitches.len();
    if delta > 0.0 {
        let end = hi.min(len);
        let mut acc = 0.0;
        for (j, &raw_span) in
            pitches.iter().enumerate().take(end).skip(index.saturating_add(1).min(end))
        {
            let span = sanitize_pitch(raw_span);
            if span == 0.0 {
                continue;
            }
            if delta >= acc + span * 0.5 {
                acc += span;
                to = j;
            } else {
                break;
            }
        }
    } else if delta < 0.0 {
        let end = index.min(len);
        let start = lo.min(end);
        let mut acc = 0.0;
        for j in (start..end).rev() {
            let span = sanitize_pitch(pitches[j]);
            if span == 0.0 {
                continue;
            }
            if delta <= -(acc + span * 0.5) {
                acc += span;
                to = j;
            } else {
                break;
            }
        }
    }
    (to, delta)
}

/// Resolves whether pointer position `grab_along + along` (relative to dragged tab `from` inside
/// partition `lo..hi`) falls inside the middle 50% band (`[0.25, 0.75)`) of an eligible other tab.
#[allow(clippy::too_many_arguments)]
pub fn resolve_drop_onto_slot(
    pitches: &[f32],
    drop_onto: &[bool],
    from: usize,
    lo: usize,
    hi: usize,
    grab_along: f32,
    along: f32,
) -> Option<usize> {
    if drop_onto.is_empty() || !grab_along.is_finite() || !along.is_finite() {
        return None;
    }
    let len = pitches.len();
    let start_i = lo.min(len);
    let end_i = hi.min(len);
    if start_i >= end_i {
        return None;
    }
    let from_clamped = from.clamp(start_i, end_i);
    let from_start: f32 = pitches[start_i..from_clamped]
        .iter()
        .copied()
        .map(sanitize_pitch)
        .sum();
    let pointer_pos = from_start + grab_along + along;
    let mut cursor = 0.0;
    for (j, &raw_pitch) in pitches.iter().enumerate().take(end_i).skip(start_i) {
        let span = sanitize_pitch(raw_pitch);
        if span == 0.0 {
            continue;
        }
        if j != from && drop_onto.get(j).copied().unwrap_or(false) {
            let mid_start = cursor + span * 0.25;
            let mid_end = cursor + span * 0.75;
            if pointer_pos >= mid_start && pointer_pos < mid_end {
                return Some(j);
            }
        }
        cursor += span;
    }
    None
}

/// Maps a group's destination unit index `to_unit` to `(to_tab, to_group)`:
/// - `to_tab`: insertion start index in the tab list after draining `range`
/// - `to_group`: index among the strip's groups after removing `group_index`
pub fn group_reorder_destination(
    unit_index: usize,
    to_unit: usize,
    group_index: usize,
    range: &Range<usize>,
    unit_ranges: &[Range<usize>],
    unit_is_group: &[bool],
) -> (usize, usize) {
    let len = unit_ranges.len().min(unit_is_group.len());
    if to_unit == unit_index || unit_index >= len || to_unit >= len {
        return (range.start, group_index);
    }
    if to_unit > unit_index {
        let passed_groups = unit_is_group[(unit_index + 1)..=to_unit]
            .iter()
            .filter(|&&g| g)
            .count();
        let to_tab = unit_ranges[to_unit].end.saturating_sub(range.len());
        (to_tab, group_index.saturating_add(passed_groups))
    } else {
        let passed_groups = unit_is_group[to_unit..unit_index]
            .iter()
            .filter(|&&g| g)
            .count();
        let to_tab = unit_ranges[to_unit].start;
        (to_tab, group_index.saturating_sub(passed_groups))
    }
}

/// Applies a single-tab reorder from `from` to `to` in `items`. Returns `true` when modified.
pub fn apply_tab_reorder<T>(items: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from == to || from >= items.len() || to >= items.len() {
        return false;
    }
    if from < to {
        items[from..=to].rotate_left(1);
    } else {
        items[to..=from].rotate_right(1);
    }
    true
}

/// Applies a contiguous group reorder (draining `from` and splicing at post-drain index `to`).
/// Returns `true` when modified.
pub fn apply_group_reorder<T>(items: &mut Vec<T>, from: Range<usize>, to: usize) -> bool {
    if from.is_empty() || from.end > items.len() {
        return false;
    }
    let remaining = items.len() - from.len();
    let dest = to.min(remaining);
    if dest == from.start {
        return false;
    }
    let len = from.len();
    if dest < from.start {
        items[dest..from.end].rotate_right(len);
    } else {
        items[from.start..dest + len].rotate_left(len);
    }
    true
}

/// Resolves the drop slot for a tab dragged in from another strip at scroll-adjusted coordinate
/// `along` across variable-length tabs `pitches` and preceding break/header gaps `room_before`,
/// always landing at or after `pinned`.
pub fn landing_slot_along(
    pitches: &[f32],
    room_before: &[f32],
    pinned: usize,
    along: f32,
) -> usize {
    let mut start = 0.0;
    for (i, &pitch) in pitches.iter().enumerate() {
        start += room_before.get(i).copied().unwrap_or(0.0);
        if pitch == 0.0 {
            continue;
        }
        if i >= pinned && along < start + pitch * 0.5 {
            return i;
        }
        start += pitch;
    }
    pitches.len()
}

/// Equal-share width for `unpinned` horizontal tabs alongside `pinned` pinned tabs of
/// `pinned_width` sharing `available` points with `gap` between adjacent tabs.
///
/// When `min_width > max_width` or `max_width` is `NaN`, `min_width` wins; a `NaN` `min_width`
/// leaves the lower bound open while still capping at `max_width`.
pub fn shrink_tab_width(
    available: f32,
    unpinned: usize,
    pinned: usize,
    pinned_width: f32,
    min_width: f32,
    max_width: f32,
    gap: f32,
) -> f32 {
    let hi = max_width.max(min_width);
    if unpinned == 0 {
        return hi;
    }
    let gaps = unpinned.saturating_add(pinned).saturating_sub(1) as f32 * gap;
    ((available - pinned as f32 * pinned_width - gaps) / unpinned as f32)
        .max(min_width)
        .min(hi)
}

/// Clamps a raw intrinsic tab width against `(min_w, max_w)` safely without panicking on inverted
/// or `NaN` bounds (`min_w` wins when `min_w > max_w` or `max_w` is `NaN`).
pub fn clamp_tab_width(raw: f32, min_w: f32, max_w: f32) -> f32 {
    let base = if raw.is_finite() { raw.max(0.0) } else { 0.0 };
    let hi = max_w.max(min_w);
    base.max(min_w).min(hi)
}

/// Decorates `el` as a WAI-ARIA `tablist` container with `focus_group()`, `label`, and optional
/// explicit `aria-orientation`.
pub fn aria_tab_list(el: El, label: impl Into<String>, orientation: Option<Orientation>) -> El {
    let mut e = el.role("tablist").label(label).focus_group();
    if let Some(o) = orientation {
        e = e.orientation(o);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `tab` item at 0-based `index` of `count` tabs.
///
/// Call after attaching press/drag handlers when those handlers would otherwise infer `role="button"`.
pub fn aria_tab(el: El, index: usize, count: usize, selected: bool, focusable: bool) -> El {
    el.position_in_set(index + 1, count)
        .focusable(focusable)
        .focus_selected(selected)
        .role("tab")
}

#[cfg(test)]
mod tests {
    use rune::{Cx, El, Env, Orientation, Runtime, row, text};

    use super::*;

    fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    #[test]
    fn close_next_active_handles_middle_last_only_and_inactive_tabs() {
        assert_eq!(next_active_after_close(1, 0, Some(0)), None);
        assert_eq!(next_active_after_close(3, 0, Some(0)), Some(0));
        assert_eq!(next_active_after_close(3, 1, Some(1)), Some(1));
        assert_eq!(next_active_after_close(3, 2, Some(2)), Some(1));
        assert_eq!(next_active_after_close(3, 0, Some(2)), Some(1));
        assert_eq!(next_active_after_close(3, 2, Some(0)), Some(0));
        assert_eq!(next_active_after_close(3, 1, None), None);

        let ids = ["a", "b", "c", "d"];
        assert_eq!(next_active_after_close_id(&ids, "b", Some("b")), Some("c"));
        assert_eq!(next_active_after_close_id(&ids, "d", Some("d")), Some("c"));
        assert_eq!(next_active_after_close_id(&ids, "a", Some("c")), Some("c"));
        assert_eq!(next_active_after_close_id(&["only"], "only", Some("only")), None);
    }

    #[test]
    fn next_enabled_after_close_skips_disabled_neighbours() {
        // Tabs: [0: ok, 1: active-closed, 2: disabled, 3: ok]
        assert_eq!(next_enabled_after_close(4, 1, Some(1), |i| i == 2), Some(2));
        // Tabs: [0: ok, 1: active-closed, 2: disabled] -> falls back left to 0.
        assert_eq!(next_enabled_after_close(3, 1, Some(1), |i| i == 2), Some(0));
        // All remaining disabled -> None.
        assert_eq!(next_enabled_after_close(2, 0, Some(0), |i| i == 1), None);
    }

    #[test]
    fn partition_bounds_and_group_normalization_respect_pins_and_barriers() {
        // 6 tabs: 2 pinned (0..2), group at 3..5.
        let mut barriers = vec![false; 7];
        barriers[3] = true;
        barriers[5] = true;
        assert_eq!(partition_bounds(0, 6, 2, true, &barriers), 0..2);
        assert_eq!(partition_bounds(2, 6, 2, false, &barriers), 2..3);
        assert_eq!(partition_bounds(4, 6, 2, false, &barriers), 3..5);
        assert_eq!(partition_bounds(5, 6, 2, false, &barriers), 5..6);

        let mut ranges = vec![4..7, 0..5, Range { start: 10, end: 2 }];
        normalize_group_ranges(&mut ranges, 2, 6);
        assert_eq!(ranges, vec![2..5, 5..6, 6..6]);
    }

    #[test]
    fn reorder_slot_resolution_and_slice_mutation() {
        let pitches = [80.0, 120.0, 60.0];
        assert_eq!(lane_delta_bounds(&pitches, 1, 0, 3), (-80.0, 60.0));
        assert_eq!(resolve_reorder_slot(&pitches, 0, 0, 3, 59.0), (0, 59.0));
        assert_eq!(resolve_reorder_slot(&pitches, 0, 0, 3, 60.0), (1, 60.0));
        assert_eq!(resolve_reorder_slot(&pitches, 0, 0, 3, 150.0), (2, 150.0));
        assert_eq!(resolve_reorder_slot(&pitches, 2, 0, 3, -59.0), (2, -59.0));
        assert_eq!(resolve_reorder_slot(&pitches, 2, 0, 3, -60.0), (1, -60.0));

        let mut items = vec!["a", "b", "c", "d"];
        assert!(apply_tab_reorder(&mut items, 0, 2));
        assert_eq!(items, vec!["b", "c", "a", "d"]);
        assert!(apply_group_reorder(&mut items, 1..3, 0));
        assert_eq!(items, vec!["c", "a", "b", "d"]);
    }

    #[test]
    fn landing_slot_and_shrink_width_handle_pins_and_bounds() {
        let pitches = [36.0, 100.0, 100.0];
        let room = [0.0, 10.0, 0.0];
        // Even pointer at 0 lands at pinned boundary (1).
        assert_eq!(landing_slot_along(&pitches, &room, 1, 0.0), 1);
        assert_eq!(landing_slot_along(&pitches, &room, 1, 95.0), 1);
        assert_eq!(landing_slot_along(&pitches, &room, 1, 96.0), 2);
        assert_eq!(landing_slot_along(&pitches, &room, 1, 300.0), 3);

        assert_eq!(shrink_tab_width(250.0, 2, 1, 36.0, 28.0, 224.0, 6.0), 101.0);
        assert_eq!(clamp_tab_width(500.0, 40.0, 200.0), 200.0);
        assert_eq!(clamp_tab_width(10.0, 80.0, 40.0), 80.0);
    }

    #[test]
    fn aria_helpers_wire_tablist_and_tabs() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            let t0 = aria_tab(row().key("t0").label("One").size(50.0, 24.0).child(text("One")), 0, 2, true, true);
            let t1 = aria_tab(row().key("t1").label("Two").size(50.0, 24.0).child(text("Two")), 1, 2, false, true);
            aria_tab_list(row().key("strip"), "Open files", Some(Orientation::Horizontal))
                .child(t0)
                .child(t1)
        }

        let mut rt = Runtime::new((), view, (200.0, 60.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let list = find_a11y(&tree, "strip").expect("tablist");
        assert_eq!(list["role"], "tab-list");
        assert_eq!(list["orientation"], "horizontal");
        let t0 = find_a11y(&tree, "t0").expect("tab 0");
        assert_eq!(t0["role"], "tab");
        assert_eq!(t0["position"], 1);
    }
}