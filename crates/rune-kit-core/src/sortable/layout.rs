//! Plain-data layout snapshot, mixed-height pointer hit-testing, and keyboard slot stepping for
//! [`SortableState`](super::SortableState).

use std::collections::HashSet;

use super::machine::{SortableReveal, SortableTarget};
use super::measure::{DropOntoCsr, DropOntoFlags};
use super::types::SortableHitPolicy;

/// A keyboard reorder step direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyboardStep {
    /// Move one slot up (toward the start of the list, crossing into the previous group at index 0).
    Up,
    /// Move one slot down (toward the end of the list, crossing into the next group past the end).
    Down,
    /// Jump to the very first valid slot in the list.
    Start,
    /// Jump to the very last valid slot in the list.
    End,
}

/// Measured geometry and metadata for one sortable item.
#[derive(Clone, Debug, PartialEq)]
pub struct SortableItemLayout {
    pub id: String,
    pub label: String,
    /// `[x, y, w, h]` in window points, as last drawn.
    pub rect: [f32; 4],
}

/// Measured geometry and items for one group (or the single ungrouped list when `id` is `None`).
#[derive(Clone, Debug, PartialEq)]
pub struct SortableGroupLayout {
    pub id: Option<String>,
    pub label: String,
    /// Group header rect `[x, y, w, h]` in window points, if a header is rendered.
    pub header_rect: Option<[f32; 4]>,
    /// Group body/items container rect `[x, y, w, h]` in window points (also covers empty drop zones).
    pub body_rect: Option<[f32; 4]>,
    /// When `true`, items are hidden and dropping onto the group targets its header (appending).
    pub collapsed: bool,
    pub items: Vec<SortableItemLayout>,
}

/// Snapshot of a sortable list's groups, measured item rects, and enclosing scroll viewport.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SortableLayout {
    pub groups: Vec<SortableGroupLayout>,
    /// Enclosing scroll viewport rect `[x, y, w, h]` in window points, if scrollable.
    pub viewport_rect: Option<[f32; 4]>,
    /// Current vertical scroll offset in points.
    pub scroll_offset: f32,
    /// Maximum vertical scroll offset in points.
    pub max_scroll: f32,
}

impl SortableLayout {
    /// Finds a group by optional id.
    pub fn group(&self, id: Option<&str>) -> Option<&SortableGroupLayout> {
        self.groups.iter().find(|g| g.id.as_deref() == id)
    }

    /// Finds an item's current `(group_id, index)` by `item_id`.
    pub fn find_item(&self, item_id: &str) -> Option<(Option<&str>, usize)> {
        for group in &self.groups {
            if let Some(idx) = group.items.iter().position(|it| it.id == item_id) {
                return Some((group.id.as_deref(), idx));
            }
        }
        None
    }

    /// Effective visible horizontal `[left, right]` span of the list container in window points.
    ///
    /// Combines measured group/item horizontal bounds with [`Self::viewport_rect`] (intersecting
    /// them when both are present) so container-bounds horizontal cancel checks work accurately
    /// for standalone lists, narrow lists inside wider viewports, and horizontally scrolled lists.
    /// Returns an empty/disjoint span (`right <= left`) when both are present without overlapping.
    pub fn horizontal_bounds(&self) -> Option<[f32; 2]> {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut include = |r: [f32; 4]| {
            if let Some([l, r_edge]) = rect_x_bounds(r) {
                min_x = min_x.min(l);
                max_x = max_x.max(r_edge);
            }
        };
        for g in &self.groups {
            if let Some(hr) = g.header_rect {
                include(hr);
            }
            if let Some(br) = g.body_rect {
                include(br);
            }
            if !g.collapsed {
                for it in &g.items {
                    include(it.rect);
                }
            }
        }
        let list_x = (min_x.is_finite() && max_x.is_finite() && max_x > min_x).then_some([min_x, max_x]);
        let vp_x = self.viewport_rect.and_then(rect_x_bounds);
        intersect_x_bounds(list_x, vp_x)
    }
}

pub(crate) fn rect_x_bounds(r: [f32; 4]) -> Option<[f32; 2]> {
    (r[0].is_finite() && r[2].is_finite() && r[2] > 0.0).then_some([r[0], r[0] + r[2]])
}

pub(crate) fn intersect_x_bounds(list_x: Option<[f32; 2]>, viewport_x: Option<[f32; 2]>) -> Option<[f32; 2]> {
    match (list_x, viewport_x) {
        (Some([l0, l1]), Some([v0, v1])) => {
            let left = l0.max(v0);
            let right = l1.min(v1);
            // When list and viewport do not overlap horizontally (`right <= left`), preserve the
            // empty/disjoint span rather than falling back to the full viewport or `None`.
            Some([left, right])
        }
        (Some(l), None) => Some(l),
        (None, Some(v)) => Some(v),
        (None, None) => None,
    }
}

/// Converts a pre-removal visual insertion `gap` (`0..=group_len`) into the post-removal
/// destination index (`Vec::remove(from_index)` followed by `Vec::insert(to_index, item)`).
pub(crate) fn gap_to_destination_index(
    from_group: Option<&str>,
    from_index: usize,
    to_group: Option<&str>,
    gap: usize,
    group_len: usize,
) -> usize {
    let clamped_gap = gap.min(group_len);
    if from_group == to_group {
        if group_len == 0 {
            return 0;
        }
        if clamped_gap > from_index {
            (clamped_gap - 1).min(group_len - 1)
        } else {
            clamped_gap.min(group_len - 1)
        }
    } else {
        clamped_gap
    }
}

/// Converts a post-removal destination `index` into the pre-removal visual insertion `gap`
/// (`0..=group_len`) for rendering the drop indicator line.
pub(crate) fn destination_index_to_gap(
    from_group: Option<&str>,
    from_index: usize,
    to_group: Option<&str>,
    index: usize,
    group_len: usize,
) -> usize {
    if from_group == to_group {
        if index > from_index {
            (index + 1).min(group_len)
        } else {
            index.min(group_len)
        }
    } else {
        index.min(group_len)
    }
}

pub(crate) fn rect_has_height(r: [f32; 4]) -> bool {
    r[1].is_finite() && r[3].is_finite() && r[3] > 0.0
}

pub(crate) fn rect_contains_y(r: [f32; 4], y: f32) -> bool {
    rect_has_height(r) && y >= r[1] && y <= r[1] + r[3]
}

#[inline]
fn extend_span_y(top: &mut f32, bottom: &mut f32, r: [f32; 4]) {
    if rect_has_height(r) {
        *top = (*top).min(r[1]);
        *bottom = (*bottom).max(r[1] + r[3]);
    }
}

/// Direction from which a dragged item approaches a target item along the vertical axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HitApproach {
    /// Dragged item started above this target: the approached edge is the target's top edge.
    FromAbove,
    /// Dragged item started below this target: the approached edge is the target's bottom edge.
    FromBelow,
    /// Dragged item itself or unknown source group: uses the midpoint rule.
    Midpoint,
}

/// Returns whether `pointer_y` places the insertion gap *after* an item with vertical bounds
/// `[top, top + height]` under `policy` and `approach`.
#[inline]
pub(crate) fn pointer_past_item_threshold(
    top: f32,
    height: f32,
    pointer_y: f32,
    policy: SortableHitPolicy,
    approach: HitApproach,
) -> bool {
    let half = height * 0.5;
    match (policy.sanitize(), approach) {
        (SortableHitPolicy::Midpoint, _) | (_, HitApproach::Midpoint) => pointer_y >= top + half,
        (SortableHitPolicy::EdgeBand(band), HitApproach::FromAbove) => {
            let clamped = band.min(half);
            pointer_y >= top + clamped
        }
        (SortableHitPolicy::EdgeBand(band), HitApproach::FromBelow) => {
            let clamped = band.min(half);
            pointer_y > (top + height) - clamped
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupApproach {
    SameGroup { from_index: usize },
    FromAbove,
    FromBelow,
    Unknown,
}

impl GroupApproach {
    #[inline]
    fn for_item(self, idx: usize) -> HitApproach {
        match self {
            Self::SameGroup { from_index } => match idx.cmp(&from_index) {
                std::cmp::Ordering::Greater => HitApproach::FromAbove,
                std::cmp::Ordering::Less => HitApproach::FromBelow,
                std::cmp::Ordering::Equal => HitApproach::Midpoint,
            },
            Self::FromAbove => HitApproach::FromAbove,
            Self::FromBelow => HitApproach::FromBelow,
            Self::Unknown => HitApproach::Midpoint,
        }
    }
}

fn group_approach(
    layout: &SortableLayout,
    group_idx: usize,
    from_group: Option<&str>,
    from_index: usize,
) -> GroupApproach {
    let g = &layout.groups[group_idx];
    if g.id.as_deref() == from_group {
        return GroupApproach::SameGroup { from_index };
    }
    match layout.groups.iter().position(|grp| grp.id.as_deref() == from_group) {
        Some(src_idx) if group_idx > src_idx => GroupApproach::FromAbove,
        Some(src_idx) if group_idx < src_idx => GroupApproach::FromBelow,
        _ => GroupApproach::Unknown,
    }
}

struct DropOntoContext<'a> {
    flags: DropOntoFlags<'a>,
    primary_id: &'a str,
    drag_set: DragIdSet<'a>,
}

impl DropOntoContext<'_> {
    #[inline]
    fn applies_to(&self, group_idx: usize, item_idx: usize, item_id: &str) -> bool {
        self.flags.group(group_idx).get(item_idx).copied().unwrap_or(false)
            && item_id != self.primary_id
            && !self.drag_set.contains(item_id)
    }
}

fn gap_from_policy(
    items: &[SortableItemLayout],
    group_idx: usize,
    pointer_y: f32,
    policy: SortableHitPolicy,
    approach: GroupApproach,
    drop_onto: Option<&DropOntoContext<'_>>,
) -> usize {
    let mut first_measured = false;
    let mut gap = 0;
    for (idx, it) in items.iter().enumerate() {
        if rect_has_height(it.rect) {
            if !first_measured {
                first_measured = true;
                gap = idx;
            }
            // Items with active `allow_drop_onto` preserve their full 25% (before) / 50% (onto) /
            // 25% (after) split by keeping midpoint thresholds instead of applying `EdgeBand`.
            let item_policy = if drop_onto.is_some_and(|ctx| ctx.applies_to(group_idx, idx, &it.id)) {
                SortableHitPolicy::Midpoint
            } else {
                policy
            };
            if pointer_past_item_threshold(it.rect[1], it.rect[3], pointer_y, item_policy, approach.for_item(idx)) {
                gap = idx + 1;
            }
        }
    }
    gap
}

fn target_in_group(
    layout: &SortableLayout,
    group_idx: usize,
    from_group: Option<&str>,
    from_index: usize,
    pointer_y: f32,
    policy: SortableHitPolicy,
    drop_onto: Option<&DropOntoContext<'_>>,
) -> SortableTarget {
    let g = &layout.groups[group_idx];
    if g.collapsed {
        if g.id.as_deref() == from_group {
            return SortableTarget {
                group: g.id.clone(),
                index: from_index.min(g.items.len().saturating_sub(1)),
                gap: from_index.min(g.items.len()),
                on_header: false,
            };
        }
        return SortableTarget {
            group: g.id.clone(),
            index: g.items.len(),
            gap: g.items.len(),
            on_header: true,
        };
    }

    if g.items.is_empty() {
        return SortableTarget { group: g.id.clone(), index: 0, gap: 0, on_header: false };
    }

    let approach = group_approach(layout, group_idx, from_group, from_index);
    let gap = gap_from_policy(&g.items, group_idx, pointer_y, policy, approach, drop_onto);
    let index = gap_to_destination_index(from_group, from_index, g.id.as_deref(), gap, g.items.len());
    SortableTarget { group: g.id.clone(), index, gap, on_header: false }
}

/// Resolves the active drop target from measured mixed-height item/header/body rects at `pointer_y`
/// using [`SortableHitPolicy::Midpoint`].
pub fn resolve_pointer_target(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    pointer_y: f32,
) -> Option<SortableTarget> {
    resolve_pointer_target_with_policy(layout, from_group, from_index, pointer_y, SortableHitPolicy::Midpoint)
}

#[inline]
fn group_allowed(allowed_groups: Option<&[bool]>, group_idx: usize) -> bool {
    allowed_groups.is_none_or(|mask| mask.get(group_idx).copied().unwrap_or(false))
}

/// Resolves the active drop target from measured mixed-height item/header/body rects at `pointer_y`
/// under `policy`.
pub fn resolve_pointer_target_with_policy(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    pointer_y: f32,
    policy: SortableHitPolicy,
) -> Option<SortableTarget> {
    let sweep = sweep_allowed_groups(layout, pointer_y, None, None);
    target_from_sweep(layout, sweep, from_group, from_index, pointer_y, policy, None)
}

#[derive(Clone, Copy)]
enum GroupSweep {
    Header(usize),
    OntoItem(usize, usize),
    Group(usize),
    None,
}

fn header_target(g: &SortableGroupLayout, from_group: Option<&str>) -> SortableTarget {
    if g.id.as_deref() != from_group || g.collapsed {
        SortableTarget { group: g.id.clone(), index: g.items.len(), gap: g.items.len(), on_header: true }
    } else {
        SortableTarget { group: g.id.clone(), index: 0, gap: 0, on_header: false }
    }
}

/// Single-pass sweep over allowed groups preserving exact precedence:
/// 1. First allowed group header containing `pointer_y` (returns immediately).
/// 2. First enabled, non-collapsed item whose middle band contains `pointer_y` when `drop_onto` is
///    active (a self/dragged-item hit suppresses later `OntoItem` candidates).
/// 3. First allowed, non-collapsed group whose body or item bounds contain `pointer_y`.
/// 4. Nearest allowed group by vertical distance to its span (ties keep the earlier group).
/// 5. First allowed group when no allowed group has a finite vertical span.
fn sweep_allowed_groups(
    layout: &SortableLayout,
    pointer_y: f32,
    drop_onto: Option<&DropOntoContext<'_>>,
    allowed_groups: Option<&[bool]>,
) -> GroupSweep {
    if layout.groups.is_empty() || !pointer_y.is_finite() {
        return GroupSweep::None;
    }
    let mut onto_hit: Option<Option<(usize, usize)>> = None;
    let mut body_hit: Option<usize> = None;
    let mut best: Option<(f32, usize)> = None;
    let mut first_allowed: Option<usize> = None;
    for (g_idx, g) in layout.groups.iter().enumerate() {
        if !group_allowed(allowed_groups, g_idx) { continue; }
        if g.header_rect.is_some_and(|hr| rect_contains_y(hr, pointer_y)) {
            return GroupSweep::Header(g_idx);
        }
        let mut onto = drop_onto
            .filter(|_| !g.collapsed && onto_hit.is_none())
            .map(|ctx| (ctx, ctx.flags.group(g_idx)))
            .filter(|(_, flags)| !flags.is_empty());
        if body_hit.is_none() {
            first_allowed.get_or_insert(g_idx);
            if !g.collapsed && g.body_rect.is_some_and(|r| rect_contains_y(r, pointer_y)) {
                body_hit = Some(g_idx);
            }
        }
        if body_hit.is_some() && onto.is_none() { continue; }
        let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
        if body_hit.is_none() {
            if let Some(hr) = g.header_rect { extend_span_y(&mut top, &mut bottom, hr); }
            if let Some(br) = g.body_rect { extend_span_y(&mut top, &mut bottom, br); }
        }
        if !g.collapsed {
            for (i_idx, it) in g.items.iter().enumerate() {
                if !rect_has_height(it.rect) { continue; }
                let (y, h) = (it.rect[1], it.rect[3]);
                if let Some((ctx, flags)) = onto && flags.get(i_idx).copied().unwrap_or(false)
                    && pointer_y >= y + h * DROP_ONTO_EDGE_FRACTION
                    && pointer_y < y + h * (1.0 - DROP_ONTO_EDGE_FRACTION)
                {
                    let is_dragged = it.id == ctx.primary_id || ctx.drag_set.contains(&it.id);
                    onto_hit = Some((!is_dragged).then_some((g_idx, i_idx)));
                    onto = None;
                }
                if body_hit.is_none() {
                    if pointer_y >= y && pointer_y <= y + h {
                        body_hit = Some(g_idx);
                    } else {
                        top = top.min(y);
                        bottom = bottom.max(y + h);
                    }
                }
                if body_hit.is_some() && onto.is_none() { break; }
            }
        }
        if body_hit.is_none() && top.is_finite() && bottom.is_finite() && bottom >= top {
            let dist = if pointer_y < top { top - pointer_y } else if pointer_y > bottom { pointer_y - bottom } else { 0.0 };
            if best.is_none_or(|(best_dist, _)| dist < best_dist) { best = Some((dist, g_idx)); }
        }
    }
    if let Some(Some((g_idx, i_idx))) = onto_hit { return GroupSweep::OntoItem(g_idx, i_idx); }
    body_hit.or_else(|| best.map(|(_, i)| i)).or(first_allowed).map_or(GroupSweep::None, GroupSweep::Group)
}

fn target_from_sweep(
    layout: &SortableLayout,
    sweep: GroupSweep,
    from_group: Option<&str>,
    from_index: usize,
    pointer_y: f32,
    policy: SortableHitPolicy,
    drop_onto: Option<&DropOntoContext<'_>>,
) -> Option<SortableTarget> {
    match sweep {
        GroupSweep::Header(g_idx) => Some(header_target(&layout.groups[g_idx], from_group)),
        GroupSweep::Group(g_idx) => {
            Some(target_in_group(layout, g_idx, from_group, from_index, pointer_y, policy, drop_onto))
        }
        GroupSweep::OntoItem(..) | GroupSweep::None => None,
    }
}

/// Resolved keyboard slot: `(group_idx, index, on_header)`.
type Slot = (usize, usize, bool);

#[derive(Clone, Copy)]
struct StepScope<'a> { layout: &'a SortableLayout, from_group: Option<&'a str>, allowed: Option<&'a [bool]> }

impl StepScope<'_> {
    /// Returns `(first, last, on_header)` for `i`'s contiguous slots, or `None` when disallowed/empty.
    #[inline]
    fn range(self, i: usize) -> Option<(usize, usize, bool)> {
        if !group_allowed(self.allowed, i) { return None; }
        let g = &self.layout.groups[i];
        let len = g.items.len();
        if g.id.as_deref() == self.from_group { return len.checked_sub(1).map(|last| (0, last, false)); }
        Some(if g.collapsed { (len, len, true) } else { (0, len, false) })
    }
    fn first_in(self, mut groups: std::ops::Range<usize>) -> Option<Slot> {
        groups.find_map(|i| self.range(i).map(|(first, _, hdr)| (i, first, hdr)))
    }
    fn last_in(self, groups: std::ops::Range<usize>) -> Option<Slot> {
        groups.rev().find_map(|i| self.range(i).map(|(_, last, hdr)| (i, last, hdr)))
    }
    fn step_match(self, i: usize, r: (usize, usize, bool), idx: usize, step: KeyboardStep) -> Slot {
        match step {
            KeyboardStep::Up if idx > r.0 => (i, idx - 1, r.2),
            KeyboardStep::Up => self.last_in(0..i).unwrap_or((i, idx, r.2)),
            KeyboardStep::Down if idx < r.1 => (i, idx + 1, r.2),
            KeyboardStep::Down => self.first_in((i + 1)..self.layout.groups.len()).unwrap_or((i, idx, r.2)),
            KeyboardStep::Start | KeyboardStep::End => unreachable!(),
        }
    }
    fn resolve(self, cur_group: Option<&str>, cur_idx: usize, cur_hdr: bool, step: KeyboardStep) -> Option<Slot> {
        let len = self.layout.groups.len();
        if step == KeyboardStep::Start { return self.first_in(0..len); }
        if step == KeyboardStep::End { return self.last_in(0..len); }
        let (mut first_idx, mut fallback) = (None, None);
        for (i, g) in self.layout.groups.iter().enumerate() {
            if g.id.as_deref() != cur_group { continue; }
            first_idx.get_or_insert(i);
            let Some(r) = self.range(i) else { continue; };
            if cur_idx >= r.0 && cur_idx <= r.1 {
                if r.2 == cur_hdr { return Some(self.step_match(i, r, cur_idx, step)); }
                fallback.get_or_insert((i, r));
            }
        }
        if let Some((i, r)) = fallback { return Some(self.step_match(i, r, cur_idx, step)); }
        let gi = first_idx?;
        let (groups, cur_key, down) = (&self.layout.groups, (gi, cur_idx, cur_hdr), step == KeyboardStep::Down);
        let order = |i: usize| if i <= gi { i } else { groups[..i].iter().position(|g| g.id == groups[i].id).unwrap_or(i) };
        let pick = |i: usize| {
            let (first, last, hdr) = self.range(i)?;
            let idx = if down { first } else { last };
            let key = (order(i), idx, hdr);
            if (down && key > cur_key) || (!down && key < cur_key) { Some((i, idx, hdr)) } else { None }
        };
        if down { (gi..len).find_map(pick) } else { (0..len).rev().find_map(pick) }
    }
}

/// Steps a keyboard target by `step` across the ordered list of valid slots (crossing group
/// boundaries, including into empty and collapsed groups).
pub fn step_keyboard_target(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    current: &SortableTarget,
    step: KeyboardStep,
) -> Option<SortableTarget> {
    step_keyboard_target_allowed(layout, from_group, from_index, current, step, None)
}

pub(crate) fn step_keyboard_target_allowed(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    current: &SortableTarget,
    step: KeyboardStep,
    allowed_groups: Option<&[bool]>,
) -> Option<SortableTarget> {
    let scope = StepScope { layout, from_group, allowed: allowed_groups };
    let (i, index, on_header) = scope.resolve(current.group.as_deref(), current.index, current.on_header, step)?;
    let g = &layout.groups[i];
    let gap = destination_index_to_gap(from_group, from_index, g.id.as_deref(), index, g.items.len());
    Some(SortableTarget { group: g.id.clone(), index, gap, on_header })
}

/// Returns whether an item at `(from_group, from_index)` has a valid move in `step`'s direction.
pub(crate) fn can_step_from(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    step: KeyboardStep,
    allowed_groups: Option<&[bool]>,
) -> bool {
    StepScope { layout, from_group, allowed: allowed_groups }
        .resolve(from_group, from_index, false, step)
        .is_some_and(|(i, index, _)| layout.groups[i].id.as_deref() != from_group || index != from_index)
}

/// Finds the measured `[x, y, w, h]` rect of `item_id` (preferring `(group, index)` when valid).
pub(crate) fn find_item_rect(
    layout: &SortableLayout,
    group: Option<&str>,
    index: usize,
    item_id: &str,
) -> Option<[f32; 4]> {
    if let Some(g) = layout.group(group)
        && let Some(it) = g.items.get(index)
        && it.id == item_id
        && it.rect[3] > 0.0
    {
        return Some(it.rect);
    }
    for g in &layout.groups {
        if let Some(it) = g.items.iter().find(|it| it.id == item_id && it.rect[3] > 0.0) {
            return Some(it.rect);
        }
    }
    None
}

pub(crate) enum DragIdSet<'a> {
    Slice(&'a [String]),
    Set(HashSet<&'a str>),
}

impl<'a> DragIdSet<'a> {
    pub(crate) fn new(ids: &'a [String]) -> Self {
        if ids.len() > 16 {
            Self::Set(ids.iter().map(String::as_str).collect())
        } else {
            Self::Slice(ids)
        }
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        match self {
            Self::Slice(s) => s.iter().any(|d| d == id),
            Self::Set(set) => set.contains(id),
        }
    }
}

/// Converts a pre-removal visual insertion `gap` in `to_group` into the post-group-removal
/// destination index once every id in `dragged_ids` is removed from its source group.
pub(crate) fn multi_gap_to_destination_index(
    layout: &SortableLayout,
    to_group: Option<&str>,
    gap: usize,
    dragged_ids: &[String],
) -> usize {
    let Some(g) = layout.group(to_group) else {
        return gap;
    };
    let clamped = gap.min(g.items.len());
    let set = DragIdSet::new(dragged_ids);
    g.items[..clamped].iter().filter(|it| !set.contains(&it.id)).count()
}

/// Returns `true` when removing all `dragged_ids` and splicing them (in order) into `to_group`
/// at post-group-removal `to_index` preserves the exact existing order across every group.
pub(crate) fn is_multi_move_noop(
    layout: &SortableLayout,
    to_group: Option<&str>,
    to_index: usize,
    dragged_ids: &[String],
) -> bool {
    if dragged_ids.is_empty() {
        return true;
    }
    let Some(g) = layout.group(to_group) else {
        return false;
    };
    let Some(end) = to_index.checked_add(dragged_ids.len()) else {
        return false;
    };
    let Some(slice) = g.items.get(to_index..end) else {
        return false;
    };
    if !slice.iter().zip(dragged_ids.iter()).all(|(it, id)| it.id == *id) {
        return false;
    }
    let set = DragIdSet::new(dragged_ids);
    let total_matches: usize = layout
        .groups
        .iter()
        .flat_map(|grp| grp.items.iter())
        .filter(|it| set.contains(&it.id))
        .count();
    total_matches == dragged_ids.len()
}

/// Top and bottom edge-band fraction for drop-onto-enabled items (`0.25` top / `0.50` middle /
/// `0.25` bottom).
pub(crate) const DROP_ONTO_EDGE_FRACTION: f32 = 0.25;

/// Outcome of resolving a pointer's vertical position during a pointer drag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedDragTarget {
    /// Drop into an insertion gap or onto a group header.
    Gap { target: Option<SortableTarget>, noop: bool },
    /// Drop directly onto the middle band of an enabled, non-dragged item.
    OntoItem { target_id: String, target_group: Option<String> },
}

/// Resolves whether a pointer drag targets the middle band of an enabled item or falls back to
/// gap / group-header reordering under `policy`.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_drag_target_with_drop_onto(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    primary_id: &str,
    dragged_ids: &[String],
    drop_onto: &[Vec<bool>],
    pointer_y: f32,
    policy: SortableHitPolicy,
) -> ResolvedDragTarget {
    let csr = DropOntoCsr::from_nested(drop_onto);
    resolve_drag_target_with_drop_onto_allowed(
        layout, from_group, from_index, primary_id, dragged_ids, csr.as_flags(), pointer_y, policy, None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_drag_target_with_drop_onto_allowed(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    primary_id: &str,
    dragged_ids: &[String],
    drop_onto: DropOntoFlags<'_>,
    pointer_y: f32,
    policy: SortableHitPolicy,
    allowed_groups: Option<&[bool]>,
) -> ResolvedDragTarget {
    if layout.groups.is_empty() || !pointer_y.is_finite() {
        return ResolvedDragTarget::Gap { target: None, noop: true };
    }
    // Avoid targeting off-screen clipped rows while dragging above or below a scroll viewport.
    let in_viewport =
        layout.viewport_rect.filter(|&vr| rect_has_height(vr)).is_none_or(|vr| rect_contains_y(vr, pointer_y));
    let drop_onto_ctx = (in_viewport && !drop_onto.is_empty())
        .then(|| DropOntoContext { flags: drop_onto, primary_id, drag_set: DragIdSet::new(dragged_ids) });
    let sweep = sweep_allowed_groups(layout, pointer_y, drop_onto_ctx.as_ref(), allowed_groups);
    if let GroupSweep::OntoItem(g_idx, i_idx) = sweep {
        let g = &layout.groups[g_idx];
        return ResolvedDragTarget::OntoItem { target_id: g.items[i_idx].id.clone(), target_group: g.id.clone() };
    }
    let target = target_from_sweep(layout, sweep, from_group, from_index, pointer_y, policy, drop_onto_ctx.as_ref());
    let (target, noop) = finalize_drag_target(layout, from_group, from_index, dragged_ids, target);
    ResolvedDragTarget::Gap { target, noop }
}

/// Resolves the pointer target and whether dropping there is a no-op for single- or multi-item
/// pointer drags under `policy` and optional `allowed_groups`.
pub(crate) fn resolve_drag_target_allowed(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    dragged_ids: &[String],
    pointer_y: f32,
    policy: SortableHitPolicy,
    allowed_groups: Option<&[bool]>,
) -> (Option<SortableTarget>, bool) {
    let sweep = sweep_allowed_groups(layout, pointer_y, None, allowed_groups);
    let target = target_from_sweep(layout, sweep, from_group, from_index, pointer_y, policy, None);
    finalize_drag_target(layout, from_group, from_index, dragged_ids, target)
}

fn finalize_drag_target(
    layout: &SortableLayout,
    from_group: Option<&str>,
    from_index: usize,
    dragged_ids: &[String],
    target: Option<SortableTarget>,
) -> (Option<SortableTarget>, bool) {
    let Some(mut target) = target else { return (None, true); };
    if dragged_ids.len() <= 1 {
        let noop = target.group.as_deref() == from_group && target.index == from_index;
        return (Some(target), noop);
    }
    target.index = multi_gap_to_destination_index(layout, target.group.as_deref(), target.gap, dragged_ids);
    let noop = is_multi_move_noop(layout, target.group.as_deref(), target.index, dragged_ids);
    (Some(target), noop)
}

/// Picks the element or group to reveal when stepping to `target` with the keyboard.
pub(crate) fn reveal_for_target(target: &SortableTarget, layout: &SortableLayout) -> Option<SortableReveal> {
    let g = layout.group(target.group.as_deref())?;
    if !g.collapsed && !g.items.is_empty() {
        let idx = target.gap.min(g.items.len() - 1);
        return Some(SortableReveal::Item(g.items[idx].id.clone()));
    }
    g.id.as_ref().map(|id| SortableReveal::Group(id.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_group(id: Option<&str>, collapsed: bool, count: usize) -> SortableGroupLayout {
        let items = (0..count)
            .map(|i| SortableItemLayout { id: format!("i{i}"), label: String::new(), rect: [0.0; 4] })
            .collect();
        SortableGroupLayout {
            id: id.map(str::to_owned),
            label: String::new(),
            header_rect: None,
            body_rect: None,
            collapsed,
            items,
        }
    }

    fn ref_step(
        layout: &SortableLayout,
        from_group: Option<&str>,
        from_index: usize,
        current: &SortableTarget,
        step: KeyboardStep,
        allowed: Option<&[bool]>,
    ) -> Option<SortableTarget> {
        let mut slots = Vec::new();
        for (gi, g) in layout.groups.iter().enumerate() {
            if !group_allowed(allowed, gi) { continue; }
            let is_source = g.id.as_deref() == from_group;
            if g.collapsed && !is_source {
                let len = g.items.len();
                slots.push(SortableTarget { group: g.id.clone(), index: len, gap: len, on_header: true });
                continue;
            }
            if is_source && g.items.is_empty() { continue; }
            let max_index = if is_source { g.items.len() - 1 } else { g.items.len() };
            for index in 0..=max_index {
                let gap = destination_index_to_gap(from_group, from_index, g.id.as_deref(), index, g.items.len());
                slots.push(SortableTarget { group: g.id.clone(), index, gap, on_header: false });
            }
        }
        if slots.is_empty() { return None; }
        match step {
            KeyboardStep::Start => return slots.into_iter().next(),
            KeyboardStep::End => return slots.into_iter().next_back(),
            KeyboardStep::Up | KeyboardStep::Down => {}
        }
        if let Some(pos) = slots
            .iter()
            .position(|s| s.group == current.group && s.index == current.index && s.on_header == current.on_header)
            .or_else(|| slots.iter().position(|s| s.group == current.group && s.index == current.index))
        {
            let next = match step {
                KeyboardStep::Up => pos.saturating_sub(1),
                KeyboardStep::Down => (pos + 1).min(slots.len() - 1),
                KeyboardStep::Start | KeyboardStep::End => unreachable!(),
            };
            return slots.into_iter().nth(next);
        }
        let key = |t: &SortableTarget| {
            layout.groups.iter().position(|g| g.id == t.group).map(|gi| (gi, t.index, t.on_header))
        };
        let cur_key = key(current)?;
        match step {
            KeyboardStep::Down => slots.into_iter().find(|s| key(s).is_some_and(|k| k > cur_key)),
            KeyboardStep::Up => slots.into_iter().rfind(|s| key(s).is_some_and(|k| k < cur_key)),
            KeyboardStep::Start | KeyboardStep::End => unreachable!(),
        }
    }

    fn next_u64(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        *seed ^ (*seed >> 32)
    }

    fn assert_parity(layout: &SortableLayout, fg: Option<&str>, fi: usize, allowed: Option<&[bool]>, cur: &SortableTarget) {
        for step in [KeyboardStep::Up, KeyboardStep::Down, KeyboardStep::Start, KeyboardStep::End] {
            let want = ref_step(layout, fg, fi, cur, step, allowed);
            assert_eq!(step_keyboard_target_allowed(layout, fg, fi, cur, step, allowed), want);
            if allowed.is_none() {
                assert_eq!(step_keyboard_target(layout, fg, fi, cur, step), want);
            }
            let src_cur = SortableTarget { group: fg.map(str::to_owned), index: fi, gap: fi, on_header: false };
            let want_can = ref_step(layout, fg, fi, &src_cur, step, allowed)
                .is_some_and(|n| n.group.as_deref() != fg || n.index != fi);
            assert_eq!(can_step_from(layout, fg, fi, step, allowed), want_can);
        }
    }

    #[test]
    fn direct_keyboard_stepping_matches_materialized_slots() {
        let empty = SortableLayout::default();
        let probe = SortableTarget { group: None, index: 0, gap: 0, on_header: false };
        assert_parity(&empty, None, 0, None, &probe);

        let all_ids = [None, Some("a"), Some("b"), Some("c"), Some("missing")];
        let mut seed = 0x517c_c1b7_2722_0a95_u64;
        for _ in 0..256 {
            let ng = (next_u64(&mut seed) % 5) as usize;
            let groups = (0..ng)
                .map(|i| {
                    let collapsed = (next_u64(&mut seed) & 1) == 1;
                    let count = (next_u64(&mut seed) % 4) as usize;
                    mk_group(all_ids[i], collapsed, count)
                })
                .collect();
            let layout = SortableLayout { groups, ..SortableLayout::default() };
            let mask: Option<Vec<bool>> = if (next_u64(&mut seed) & 3) == 0 {
                None
            } else {
                let mlen = (next_u64(&mut seed) % ((ng + 2) as u64)) as usize;
                Some((0..mlen).map(|_| (next_u64(&mut seed) & 1) == 1).collect())
            };
            let allowed = mask.as_deref();
            for _ in 0..16 {
                let fg = all_ids[(next_u64(&mut seed) % 5) as usize];
                let fi = match next_u64(&mut seed) % 5 {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 => 5,
                    _ => usize::MAX,
                };
                let cg = all_ids[(next_u64(&mut seed) % 5) as usize];
                let ci = match next_u64(&mut seed) % 6 {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 => 3,
                    4 => 6,
                    _ => usize::MAX,
                };
                let cur = SortableTarget {
                    group: cg.map(str::to_owned),
                    index: ci,
                    gap: 0,
                    on_header: (next_u64(&mut seed) & 1) == 1,
                };
                assert_parity(&layout, fg, fi, allowed, &cur);
            }
        }
    }

    #[test]
    fn duplicate_group_ids_match_first_occurrence_order() {
        let cur_b = SortableTarget { group: Some("b".into()), index: 0, gap: 0, on_header: false };
        let aba = SortableLayout {
            groups: vec![mk_group(Some("a"), false, 1), mk_group(Some("b"), false, 1), mk_group(Some("a"), false, 1)],
            ..SortableLayout::default()
        };
        assert_eq!(step_keyboard_target_allowed(&aba, Some("b"), 0, &cur_b, KeyboardStep::Down, Some(&[true, false, true])), None);
        assert!(!can_step_from(&aba, Some("b"), 0, KeyboardStep::Down, Some(&[true, false, true])));

        let aba2 = SortableLayout {
            groups: vec![mk_group(Some("a"), false, 1), mk_group(Some("b"), false, 1), mk_group(Some("a"), false, 2)],
            ..SortableLayout::default()
        };
        let up = step_keyboard_target_allowed(&aba2, Some("b"), 0, &cur_b, KeyboardStep::Up, Some(&[true, false, true])).unwrap();
        assert_eq!((up.group.as_deref(), up.index, up.gap, up.on_header), (Some("a"), 2, 2, false));

        let patterns: [&[Option<&str>]; 3] = [&[Some("a"), Some("b"), Some("a")], &[Some("a"), Some("a")], &[None, Some("a"), None]];
        let mut seed = 0x1117_9abc_def0_1234_u64;
        for ids in patterns {
            let ng = ids.len();
            for _ in 0..48 {
                let groups = ids
                    .iter()
                    .map(|&id| mk_group(id, (next_u64(&mut seed) & 1) == 1, (next_u64(&mut seed) % 4) as usize))
                    .collect();
                let layout = SortableLayout { groups, ..SortableLayout::default() };
                let mask: Option<Vec<bool>> = if (next_u64(&mut seed) & 3) == 0 {
                    None
                } else {
                    let mlen = (next_u64(&mut seed) % ((ng + 2) as u64)) as usize;
                    Some((0..mlen).map(|_| (next_u64(&mut seed) & 1) == 1).collect())
                };
                for fg in [None, Some("a"), Some("b"), Some("missing")] {
                    let fi = [0, 1, 2, 5, usize::MAX][(next_u64(&mut seed) % 5) as usize];
                    for cg in [None, Some("a"), Some("b"), Some("missing")] {
                        let cur = SortableTarget {
                            group: cg.map(str::to_owned),
                            index: [0, 1, 2, 4, usize::MAX][(next_u64(&mut seed) % 5) as usize],
                            gap: 0,
                            on_header: (next_u64(&mut seed) & 1) == 1,
                        };
                        assert_parity(&layout, fg, fi, mask.as_deref(), &cur);
                    }
                }
            }
        }
    }
}
