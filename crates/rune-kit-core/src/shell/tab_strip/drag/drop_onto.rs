//! Drop-onto-tab 25% / 50% / 25% band resolution, cross-axis gating, release revalidation, and
//! hover dwell state shared by in-strip drags and incoming cross-strip drags
//! (`TabDragState::set_incoming`).

use std::ops::Range;
use std::time::Duration;

use rune::{Anim, AnimExt};

use super::super::{TabDropOnto, TabGroupReorder, TabGroupTearOut, TabReorder, TabTearOut};
use super::super::auto_scroll::{self, DropOntoSnapshot};
use super::{GroupReorderRelease, GroupTearOutRelease, TabDragState};

/// Leading and trailing edge-band fraction for drop-onto-enabled tabs (`0.25` leading / `0.50`
/// middle / `0.25` trailing), matching `SortableList`.
const DROP_ONTO_EDGE_FRACTION: f32 = 0.25;

/// Default hover dwell before hovering a tab's middle band latches as a drop-onto target.
pub(in super::super) const DEFAULT_DROP_ONTO_DWELL: Duration = Duration::from_millis(300);

/// Accent tint alpha painted on a latched drop-onto target tab, matching `SortableList`.
pub(in super::super) const DROP_TARGET_FILL_ALPHA: f32 = 0.14;

/// Focus-ring border width painted on a latched drop-onto target tab, matching `SortableList`.
pub(in super::super) const DROP_TARGET_BORDER_WIDTH: f32 = 1.5;

/// Opacity applied to the raised dragged tab while latched onto a drop-onto target so the
/// underlying target tab's accent tint and `border_focus` ring stay clearly readable.
pub(in super::super) const DROP_ONTO_DRAGGED_OPACITY: f32 = 0.72;

/// Subtle tuck scale applied to the raised dragged tab while latched onto a drop-onto target so
/// an equal-width target tab's `border_focus` ring remains exposed around its perimeter.
pub(in super::super) const DROP_ONTO_DRAGGED_SCALE: f32 = 0.94;

/// Floating-point tolerance (seconds) matching `PressRepeat`'s due check so a dwell scheduled via
/// `Tx::drag_repeat_after` latches on the exact repeat frame without an extra microsecond tick.
const DWELL_EPS_SECS: f64 = 1e-6;

/// Drop-onto dwell state for an active in-strip single-tab reorder drag.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum DropOntoDwell {
    #[default]
    None,
    /// Hovering eligible tab `target`'s middle 50% band since runtime clock `since` (seconds).
    Pending { target: usize, since: f64 },
    /// Dwell elapsed: tab `target` (`target_id`) is latched as the drop-onto target.
    Latched { target: usize, target_id: String },
}

impl DropOntoDwell {
    /// Returns the latched drop-onto target index, if dwell has completed.
    #[inline]
    pub(super) fn latched(&self) -> Option<usize> {
        match self {
            Self::Latched { target, .. } => Some(*target),
            Self::None | Self::Pending { .. } => None,
        }
    }
}

/// Drop-onto dwell state for an incoming cross-strip drag (`TabDragState::set_incoming`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum IncomingDwell {
    #[default]
    Idle,
    /// Waiting for delayed completion `token` on the strip's dwell sentinel for tab `index`.
    Armed { index: usize, token: u64 },
    /// Dwell elapsed (or `Duration::ZERO`): tab `index` is latched as `incoming_target()`.
    Latched { index: usize },
}

/// Outcome of advancing the incoming drop-onto dwell state for one strip build.
pub(in super::super) struct IncomingStep {
    /// `true` when an incoming target is latched (so no incoming gap should open).
    pub latched: bool,
    /// Animation spec for the strip's hidden incoming-dwell sentinel binding.
    pub dwell_anim: Anim,
}

/// Whether window `point` lies within the strip scroll viewport `vp`'s cross-axis bounds.
pub(in super::super) fn cross_axis_contains(vp: [f32; 4], point: [f32; 2], vertical: bool) -> bool {
    let cross_a = usize::from(!vertical);
    let start = vp[cross_a];
    let len = vp[2 + cross_a];
    len > 0.0 && point[cross_a].is_finite() && point[cross_a] >= start && point[cross_a] <= start + len
}

/// Resolves whether pointer position `grab_along + along` (relative to dragged tab `from` inside
/// partition `lo..hi`) falls inside the middle 50% band (`[0.25, 0.75)`) of an eligible other tab.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_in_strip_drop_onto(
    pitches: &[f32],
    drop_onto: &[bool],
    from: usize,
    lo: usize,
    hi: usize,
    gap: f32,
    grab_along: f32,
    along: f32,
) -> Option<usize> {
    if drop_onto.is_empty() || !grab_along.is_finite() || !along.is_finite() {
        return None;
    }
    let len_p = pitches.len();
    let start_i = lo.min(len_p);
    let end_i = hi.min(len_p);
    let from_clamped = from.clamp(start_i, end_i);
    let from_start: f32 = pitches[start_i..from_clamped].iter().copied().sum();
    let pointer_pos = from_start + grab_along + along;
    let mut cursor = 0.0;
    for (j, &pitch) in pitches.iter().enumerate().take(end_i).skip(start_i) {
        if pitch <= 0.0 {
            continue;
        }
        let tab_len = (pitch - gap).max(0.0);
        if j != from && tab_len > 0.0 && drop_onto.get(j).copied().unwrap_or(false) {
            let mid_start = cursor + tab_len * DROP_ONTO_EDGE_FRACTION;
            let mid_end = cursor + tab_len * (1.0 - DROP_ONTO_EDGE_FRACTION);
            if pointer_pos >= mid_start && pointer_pos < mid_end {
                return Some(j);
            }
        }
        cursor += pitch;
    }
    None
}

/// Advances in-strip drop-onto dwell for `candidate` at runtime clock `now` (seconds), returning
/// the next dwell state and optional remaining wait to schedule via `Tx::drag_repeat_after`.
pub(super) fn step_in_strip_dwell(
    prev: &DropOntoDwell,
    candidate: Option<(usize, String)>,
    dwell: Duration,
    now: f64,
) -> (DropOntoDwell, Option<Duration>) {
    let Some((target, target_id)) = candidate else {
        return (DropOntoDwell::None, None);
    };
    if dwell.is_zero() {
        return (DropOntoDwell::Latched { target, target_id }, None);
    }
    match prev {
        DropOntoDwell::Latched { target: cur, target_id: cur_id } if *cur == target && *cur_id == target_id => {
            (DropOntoDwell::Latched { target, target_id }, None)
        }
        DropOntoDwell::Pending { target: cur, since } if *cur == target => {
            let dwell_secs = dwell.as_secs_f64();
            let elapsed = (now - *since).max(0.0);
            if elapsed + DWELL_EPS_SECS >= dwell_secs {
                (DropOntoDwell::Latched { target, target_id }, None)
            } else {
                let rem = Duration::try_from_secs_f64((dwell_secs - elapsed).max(0.0)).unwrap_or(dwell);
                (DropOntoDwell::Pending { target, since: *since }, Some(rem))
            }
        }
        _ => (DropOntoDwell::Pending { target, since: now }, Some(dwell)),
    }
}

/// Revalidates a drop-onto release against the latest published strip snapshot so mid-drag tab
/// mutations can never deliver a self-drop, stale-index drop, ineligible-target drop, or
/// cross-partition drop.
pub(in super::super) fn validate_drop_onto(
    snap: &DropOntoSnapshot,
    source_id: &str,
    target_id: &str,
) -> Option<TabDropOnto> {
    if source_id == target_id {
        return None;
    }
    let index = snap.ids.iter().position(|id| id == source_id)?;
    let target_index = snap.ids.iter().position(|id| id == target_id)?;
    if index == target_index {
        return None;
    }
    if snap.hidden.get(index).copied().unwrap_or(true)
        || snap.hidden.get(target_index).copied().unwrap_or(true)
        || !snap.allow.get(target_index).copied().unwrap_or(false)
    {
        return None;
    }
    if snap.pinned.get(index) != snap.pinned.get(target_index) {
        return None;
    }
    let (lo, hi) = snap.partitions.get(index).copied()?;
    let (t_lo, t_hi) = snap.partitions.get(target_index).copied()?;
    if lo != t_lo || hi != t_hi || !(lo..hi).contains(&target_index) {
        return None;
    }
    Some(TabDropOnto {
        id: source_id.to_owned(),
        index,
        target_id: target_id.to_owned(),
        target_index,
    })
}

/// Partitions `pinned_count..count` into top-level draggable units (groups and ungrouped tabs),
/// returning `(unit_ranges, unit_is_group, group_unit)`.
pub(in super::super) fn unpinned_units(
    count: usize,
    pinned_count: usize,
    group_ranges: &[Range<usize>],
) -> (Vec<Range<usize>>, Vec<bool>, Vec<usize>) {
    let pinned = pinned_count.min(count);
    let mut ranges = Vec::new();
    let mut is_group = Vec::new();
    let mut group_unit = vec![0; group_ranges.len()];
    let mut next_group = 0usize;
    let mut i = pinned;
    while i <= count {
        while next_group < group_ranges.len() && group_ranges[next_group].start <= i {
            let r = &group_ranges[next_group];
            let start = r.start.clamp(pinned, count);
            let end = r.end.clamp(start, count);
            group_unit[next_group] = ranges.len();
            ranges.push(start..end);
            is_group.push(true);
            i = i.max(end);
            next_group += 1;
        }
        if i >= count {
            break;
        }
        ranges.push(i..(i + 1));
        is_group.push(false);
        i += 1;
    }
    (ranges, is_group, group_unit)
}

/// Returns the half-open unit partition `(lo_unit, hi_unit)` containing `u_idx`, bounded by live
/// `TabBreak` barriers (`broken[b]` marks a break before tab `b`), matching `PreparedGroups::layout`.
pub(in super::super) fn unit_partition_from_breaks(unit_ranges: &[Range<usize>], u_idx: usize, broken: &[bool]) -> (usize, usize) {
    let is_barrier = |u: usize| {
        let b = unit_ranges[u].start;
        unit_ranges[u - 1].start < b && broken.get(b).copied().unwrap_or(false)
    };
    let lo = (1..=u_idx).rfind(|&u| is_barrier(u)).unwrap_or(0);
    let hi = ((u_idx + 1)..unit_ranges.len()).find(|&u| is_barrier(u)).unwrap_or(unit_ranges.len());
    (lo, hi)
}

/// Returns the half-open unit partition `(lo_unit, hi_unit)` containing `live_unit` (group
/// `live_gi`) whose ungrouped tabs lie within `slot_partition` and groups within `group_partition`.
pub(super) fn unit_partition_from_bounds(
    unit_ranges: &[Range<usize>],
    unit_is_group: &[bool],
    live_unit: usize,
    live_gi: usize,
    slot_partition: (usize, usize),
    group_partition: (usize, usize),
) -> (usize, usize) {
    let (lo_slot, hi_slot) = slot_partition;
    let (lo_group, hi_group) = group_partition;
    let mut lo = live_unit;
    let mut gi = live_gi;
    while lo > 0 {
        let prev = lo - 1;
        let ok = if unit_is_group[prev] {
            if gi == 0 {
                false
            } else {
                gi -= 1;
                gi >= lo_group && gi < hi_group
            }
        } else {
            let r = &unit_ranges[prev];
            r.start >= lo_slot && r.end <= hi_slot
        };
        if !ok {
            break;
        }
        lo = prev;
    }
    let mut hi = live_unit + 1;
    let mut gi = live_gi;
    while hi < unit_ranges.len() {
        let ok = if unit_is_group[hi] {
            gi += 1;
            gi >= lo_group && gi < hi_group
        } else {
            let r = &unit_ranges[hi];
            r.start >= lo_slot && r.end <= hi_slot
        };
        if !ok {
            break;
        }
        hi += 1;
    }
    (lo, hi)
}

/// Revalidates a single-tab reorder release against the latest published strip snapshot.
pub(in super::super) fn validate_tab_reorder(snap: &DropOntoSnapshot, id: &str, to: usize) -> Option<TabReorder> {
    let live_from = snap.ids.iter().position(|tid| tid == id)?;
    if snap.hidden.get(live_from).copied().unwrap_or(true) {
        return None;
    }
    let (lo, hi) = snap.partitions.get(live_from).copied()?;
    if hi <= lo || !(lo..hi).contains(&live_from) || !(lo..hi).contains(&to) || to >= snap.ids.len() {
        return None;
    }
    if to == live_from
        || snap.hidden.get(to).copied().unwrap_or(true)
        || snap.pinned.get(to) != snap.pinned.get(live_from)
        || snap.partitions.get(to).copied() != Some((lo, hi))
    {
        return None;
    }
    Some(TabReorder { id: id.to_owned(), from: live_from, to })
}

/// Revalidates a single-tab tear-out release against the latest published strip snapshot.
pub(in super::super) fn validate_tab_tear_out(
    snap: &DropOntoSnapshot,
    id: &str,
    offset: [f32; 2],
    window_point: Option<[f32; 2]>,
    screen_point: Option<(i32, i32)>,
) -> Option<TabTearOut> {
    let index = snap.ids.iter().position(|tid| tid == id)?;
    if snap.hidden.get(index).copied().unwrap_or(true) {
        return None;
    }
    if !snap.tear_lone && snap.ids.len() <= 1 {
        return None;
    }
    if !(offset[0].is_finite() && offset[1].is_finite()) {
        return None;
    }
    Some(TabTearOut { id: id.to_owned(), index, offset, window_point, screen_point })
}

/// Revalidates a tab-group reorder release against the latest published strip snapshot so mid-drag
/// mutations cannot emit out-of-range indices, no-op moves, destinations splitting another group,
/// or destinations crossing pinned tabs or a live `TabBreak` barrier.
pub(in super::super) fn validate_group_reorder(
    snap: &DropOntoSnapshot,
    r: GroupReorderRelease,
) -> Option<TabGroupReorder> {
    let live_from_group = snap.groups.iter().position(|g| g.id == r.id)?;
    let group = &snap.groups[live_from_group];
    let live_range = group.range.clone();
    let count = snap.ids.len();
    let pinned = snap.pinned_count.min(count);
    let (lo_slot, hi_slot) = group.slot_partition;
    let (lo_group, hi_group) = group.group_partition;
    if live_range.start > live_range.end
        || lo_slot < pinned
        || live_range.start < lo_slot
        || live_range.end > hi_slot
        || hi_slot > count
        || lo_group > live_from_group
        || live_from_group >= hi_group
        || hi_group > snap.groups.len()
    {
        return None;
    }
    let len = live_range.len();
    let max_to = hi_slot - len;
    if r.to < lo_slot || r.to > max_to {
        return None;
    }
    let mut min_group = 0usize;
    let mut max_group = 0usize;
    for (gi, other) in snap.groups.iter().enumerate() {
        if gi == live_from_group {
            continue;
        }
        let gr = &other.range;
        if gr.start < pinned || gr.start > gr.end || gr.end > count {
            return None;
        }
        if gr.start < live_range.end && live_range.start < gr.end {
            return None;
        }
        let s = if gr.start >= live_range.end { gr.start - len } else { gr.start };
        let e = if gr.end >= live_range.end { gr.end - len } else { gr.end };
        if r.to > s && r.to < e {
            return None;
        }
        if e < r.to || (s < e && e == r.to) {
            min_group += 1;
        }
        if e <= r.to {
            max_group += 1;
        }
    }
    let live_to_group = r.to_group.clamp(min_group, max_group);
    if live_to_group < lo_group || live_to_group >= hi_group {
        return None;
    }
    if r.to == live_range.start && live_to_group == live_from_group {
        return None;
    }
    Some(TabGroupReorder {
        id: r.id,
        from: live_range,
        to: r.to,
        from_group: live_from_group,
        to_group: live_to_group,
        tab_ids: group.tab_ids.clone(),
    })
}

/// Revalidates a tab-group tear-out release against the latest published strip snapshot.
pub(in super::super) fn validate_group_tear_out(
    snap: &DropOntoSnapshot,
    t: GroupTearOutRelease,
    window_point: Option<[f32; 2]>,
    screen_point: Option<(i32, i32)>,
) -> Option<TabGroupTearOut> {
    let live_gi = snap.groups.iter().position(|g| g.id == t.id)?;
    let group = &snap.groups[live_gi];
    let live_range = group.range.clone();
    let count = snap.ids.len();
    let pinned = snap.pinned_count.min(count);
    if live_range.start < pinned || live_range.start > live_range.end || live_range.end > count {
        return None;
    }
    if !(t.offset[0].is_finite() && t.offset[1].is_finite()) {
        return None;
    }
    let ranges: Vec<Range<usize>> = snap.groups.iter().map(|g| g.range.clone()).collect();
    let (unit_ranges, _, _) = unpinned_units(count, pinned, &ranges);
    if !snap.tear_lone && pinned + unit_ranges.len() <= 1 {
        return None;
    }
    Some(TabGroupTearOut {
        id: t.id,
        range: live_range,
        tab_ids: group.tab_ids.clone(),
        offset: t.offset,
        window_point,
        screen_point,
    })
}

/// Geometrically resolves which visible tab's middle 50% band (`[0.25, 0.75)`) contains incoming
/// window `point` (requiring `point` to lie within the strip's cross-axis bounds), without
/// checking per-tab eligibility yet. Used so lazy `> BAND_PAST` strips only inspect the single
/// hovered tab's `TabItem::allow_drop_onto` override.
pub(in super::super) fn resolve_incoming_band_index(
    pitches: &[f32],
    room: &[f32],
    gap: f32,
    point: [f32; 2],
    auto: &auto_scroll::View,
    vertical: bool,
    rtl_x: bool,
) -> Option<usize> {
    let vp = auto_scroll::rect(auto);
    if !cross_axis_contains(vp, point, vertical) {
        return None;
    }
    let along = auto_scroll::along_at_point(auto, point, vertical, rtl_x);
    if !along.is_finite() {
        return None;
    }
    let mut start = 0.0;
    for (i, &pitch) in pitches.iter().enumerate() {
        start += room.get(i).copied().unwrap_or(0.0);
        if pitch <= 0.0 {
            continue;
        }
        let tab_len = (pitch - gap).max(0.0);
        if tab_len > 0.0 {
            let mid_start = start + tab_len * DROP_ONTO_EDGE_FRACTION;
            let mid_end = start + tab_len * (1.0 - DROP_ONTO_EDGE_FRACTION);
            if along >= mid_start && along < mid_end {
                return Some(i);
            }
        }
        start += pitch;
    }
    None
}

/// Resolves whether an incoming drag at window `point` falls inside the middle 50% band
/// (`[0.25, 0.75)`) of a visible, drop-onto-eligible tab using resting (`N`-tab) pitches.
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn resolve_incoming_drop_onto(
    pitches: &[f32],
    room: &[f32],
    gap: f32,
    drop_onto: &[bool],
    point: [f32; 2],
    auto: &auto_scroll::View,
    vertical: bool,
    rtl_x: bool,
) -> Option<usize> {
    if drop_onto.is_empty() {
        return None;
    }
    resolve_incoming_band_index(pitches, room, gap, point, auto, vertical, rtl_x)
        .filter(|&i| drop_onto.get(i).copied().unwrap_or(false))
}

fn dwell_sentinel_anim(dwell: Duration, token: u64) -> Anim {
    let secs = dwell.as_secs_f32().max(1e-6);
    Anim::INSTANT.delay(secs).merge().completion(token)
}

/// Advances incoming drop-onto dwell state for `candidate` and configures the strip's dwell
/// sentinel binding.
pub(in super::super) fn step_incoming_dwell(
    drag: &mut TabDragState,
    candidate: Option<usize>,
    dwell: Duration,
    auto: &auto_scroll::View,
) -> IncomingStep {
    let Some(index) = candidate else {
        drag.set_incoming_dwell(IncomingDwell::Idle);
        auto_scroll::cancel_dwell(auto);
        return IncomingStep { latched: false, dwell_anim: Anim::INSTANT };
    };
    if dwell.is_zero() {
        drag.latch_incoming_target(index);
        auto_scroll::cancel_dwell(auto);
        return IncomingStep { latched: true, dwell_anim: Anim::INSTANT };
    }
    match drag.incoming_dwell() {
        IncomingDwell::Latched { index: cur } if cur == index => {
            drag.latch_incoming_target(index);
            auto_scroll::cancel_dwell(auto);
            IncomingStep { latched: true, dwell_anim: Anim::INSTANT }
        }
        IncomingDwell::Armed { index: cur, token } if cur == index => {
            IncomingStep { latched: false, dwell_anim: dwell_sentinel_anim(dwell, token) }
        }
        _ => {
            let token = auto_scroll::next_dwell_token(auto);
            drag.set_incoming_dwell(IncomingDwell::Armed { index, token });
            auto_scroll::start_dwell(auto);
            IncomingStep { latched: false, dwell_anim: dwell_sentinel_anim(dwell, token) }
        }
    }
}
