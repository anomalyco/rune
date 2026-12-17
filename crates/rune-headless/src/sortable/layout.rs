//! Pure hit-testing and reorder index math for [`crate::sortable`].

/// Primary reorder axis for a sortable list or strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SortableAxis {
    /// Items stack top-to-bottom (`ArrowUp` / `ArrowDown`).
    #[default]
    Vertical,
    /// Items flow left-to-right (`ArrowLeft` / `ArrowRight`).
    Horizontal,
}

impl SortableAxis {
    #[inline]
    pub(super) fn along(self, pt: [f32; 2]) -> f32 {
        match self {
            Self::Vertical => pt[1],
            Self::Horizontal => pt[0],
        }
    }

    #[inline]
    pub(super) fn cross(self, pt: [f32; 2]) -> f32 {
        match self {
            Self::Vertical => pt[0],
            Self::Horizontal => pt[1],
        }
    }

    #[inline]
    fn rect_span(self, rect: [f32; 4]) -> (f32, f32) {
        match self {
            Self::Vertical => (rect[1], rect[3].max(0.0)),
            Self::Horizontal => (rect[0], rect[2].max(0.0)),
        }
    }
}

/// Caller-supplied layout snapshot of one item participating in a pointer drag.
#[derive(Clone, Debug, PartialEq)]
pub struct SortableItemBounds {
    /// Stable item identifier.
    pub id: String,
    /// Optional group identifier (`None` for a flat, ungrouped list).
    pub group: Option<String>,
    /// 0-based index of this item within its group (before removing dragged items).
    pub index: usize,
    /// Layout rectangle `[x, y, width, height]` in the same coordinate space as the pointer.
    pub rect: [f32; 4],
    /// Whether dropping onto the centre band of this item triggers a nesting `drop_onto` target.
    pub accepts_drop_onto: bool,
}

impl SortableItemBounds {
    /// Creates an item bounds entry in a flat list with `accepts_drop_onto = false`.
    pub fn new(id: impl Into<String>, index: usize, rect: [f32; 4]) -> Self {
        Self { id: id.into(), group: None, index, rect, accepts_drop_onto: false }
    }

    /// Assigns an optional group identifier.
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Enables dropping onto the middle band of this item for hierarchical nesting.
    pub fn accepts_drop_onto(mut self, allow: bool) -> Self {
        self.accepts_drop_onto = allow;
        self
    }
}

/// Caller-supplied layout and state snapshot of one group container participating in grouped
/// pointer drags or cross-group keyboard moves.
#[derive(Clone, Debug, PartialEq)]
pub struct SortableGroupBounds {
    /// Stable group identifier matching [`SortableItemBounds::group`].
    pub id: String,
    /// Human-readable group label used in live-region announcements (falls back to `id` when blank).
    pub label: String,
    /// Optional header rectangle `[x, y, width, height]` (e.g. a collapsed section header).
    pub header_rect: Option<[f32; 4]>,
    /// Optional body rectangle `[x, y, width, height]` (used for empty or padded groups).
    pub body_rect: Option<[f32; 4]>,
    /// Whether the group body is collapsed so drops onto its header append to the group.
    pub collapsed: bool,
    /// Whether items cannot be moved into or out of this group.
    pub locked: bool,
    /// Total number of items currently belonging to this group.
    pub item_count: usize,
}

impl SortableGroupBounds {
    /// Creates an unlocked, expanded group entry with `label` defaulting to `id`.
    pub fn new(id: impl Into<String>, item_count: usize) -> Self {
        let id = id.into();
        let label = id.clone();
        Self {
            id,
            label,
            header_rect: None,
            body_rect: None,
            collapsed: false,
            locked: false,
            item_count,
        }
    }

    /// Sets the human-readable group label used in announcements.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets the group's header hit rectangle `[x, y, width, height]`.
    pub fn header_rect(mut self, rect: [f32; 4]) -> Self {
        self.header_rect = Some(rect);
        self
    }

    /// Sets the group's body hit rectangle `[x, y, width, height]`.
    pub fn body_rect(mut self, rect: [f32; 4]) -> Self {
        self.body_rect = Some(rect);
        self
    }

    /// Marks the group as collapsed (drops land on its header at the end of the group).
    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    /// Locks the group so items cannot be dragged or moved into or out of it.
    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    /// Returns `label` when non-blank, otherwise `id`.
    pub fn display_label(&self) -> &str {
        let trimmed = self.label.trim();
        if trimmed.is_empty() { &self.id } else { trimmed }
    }
}

/// Where an active pointer drag or keyboard lift will land if dropped now.
///
/// When `drop_onto` is `Some(target_id)`, dropping nests the dragged item(s) onto `target_id`.
/// When `on_header` is `true`, dropping targets a group's header (for example, a collapsed or
/// empty section). Otherwise, dropping inserts the dragged item(s) at post-removal `index`
/// inside `group`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SortableTarget {
    /// Target group id (`None` in a flat, ungrouped list).
    pub group: Option<String>,
    /// Post-removal insertion index in `group`.
    pub index: usize,
    /// Target item id when hovering its centre drop-onto nesting band.
    pub drop_onto: Option<String>,
    /// `true` when targeting a group header rather than an item gap.
    #[cfg_attr(feature = "serde", serde(default))]
    pub on_header: bool,
}

impl SortableTarget {
    /// Creates a gap insertion target (`drop_onto = None`, `on_header = false`).
    pub fn gap(group: Option<String>, index: usize) -> Self {
        Self { group, index, drop_onto: None, on_header: false }
    }

    /// Creates a group-header drop target (`drop_onto = None`, `on_header = true`).
    pub fn header(group: impl Into<String>, index: usize) -> Self {
        Self { group: Some(group.into()), index, drop_onto: None, on_header: true }
    }

    /// Creates a centre drop-onto nesting target (`on_header = false`).
    pub fn onto(group: Option<String>, index: usize, target_id: impl Into<String>) -> Self {
        Self { group, index, drop_onto: Some(target_id.into()), on_header: false }
    }
}

#[inline]
pub(super) fn is_group_locked(groups: &[SortableGroupBounds], group: Option<&str>) -> bool {
    group.is_some_and(|gid| groups.iter().any(|g| g.id == gid && g.locked))
}

pub(super) fn any_dragged_in_locked_group(
    items: &[SortableItemBounds],
    groups: &[SortableGroupBounds],
    dragged_ids: &[String],
    anchor_group: Option<&str>,
) -> bool {
    if is_group_locked(groups, anchor_group) {
        return true;
    }
    items.iter().any(|it| {
        dragged_ids.iter().any(|d| d == &it.id) && is_group_locked(groups, it.group.as_deref())
    })
}

#[inline]
fn rect_is_finite(rect: [f32; 4]) -> bool {
    rect.iter().all(|v| v.is_finite())
        && (rect[0] + rect[2].max(0.0)).is_finite()
        && (rect[1] + rect[3].max(0.0)).is_finite()
}

#[inline]
fn rect_contains(rect: [f32; 4], pt: [f32; 2]) -> bool {
    if !rect_is_finite(rect) || !pt[0].is_finite() || !pt[1].is_finite() {
        return false;
    }
    let w = rect[2].max(0.0);
    let h = rect[3].max(0.0);
    w > 0.0
        && h > 0.0
        && pt[0] >= rect[0]
        && pt[0] <= rect[0] + w
        && pt[1] >= rect[1]
        && pt[1] <= rect[1] + h
}

#[inline]
fn rect_distance_sq(rect: [f32; 4], pt: [f32; 2]) -> f32 {
    if !rect_is_finite(rect) || !pt[0].is_finite() || !pt[1].is_finite() {
        return f32::INFINITY;
    }
    let w = rect[2].max(0.0);
    let h = rect[3].max(0.0);
    let dx = if pt[0] < rect[0] {
        rect[0] - pt[0]
    } else if pt[0] > rect[0] + w {
        pt[0] - (rect[0] + w)
    } else {
        0.0
    };
    let dy = if pt[1] < rect[1] {
        rect[1] - pt[1]
    } else if pt[1] > rect[1] + h {
        pt[1] - (rect[1] + h)
    } else {
        0.0
    };
    dx * dx + dy * dy
}

fn resolve_items_in_group(
    all_items: &[SortableItemBounds],
    target_group: &Option<String>,
    dragged_ids: &[String],
    pointer: [f32; 2],
    axis: SortableAxis,
    onto_frac: f32,
    can_drop_onto: Option<&dyn Fn(&str, &str) -> bool>,
) -> SortableTarget {
    let p = axis.along(pointer);
    let edge_frac = (1.0 - onto_frac) * 0.5;
    let is_dragged = |id: &str| dragged_ids.iter().any(|d| d == id);
    let allow_onto = |target_id: &str| match can_drop_onto {
        None => true,
        Some(pred) => !dragged_ids.is_empty() && dragged_ids.iter().all(|d| pred(d, target_id)),
    };
    let post_removal_before = |group: &Option<String>, raw_index: usize| -> usize {
        all_items
            .iter()
            .filter(|it| &it.group == group && !is_dragged(&it.id) && it.index < raw_index)
            .count()
    };

    let mut group_items: Vec<&SortableItemBounds> =
        all_items.iter().filter(|it| &it.group == target_group).collect();
    // `group_items` borrows `all_items` in slice order, so the element address breaks duplicate
    // `index` ties exactly as the stable sort did.
    group_items.sort_unstable_by_key(|it| {
        (
            it.index,
            std::ptr::from_ref::<SortableItemBounds>(*it).addr(),
        )
    });

    let mut remaining_seen = 0usize;
    for it in &group_items {
        let dragged = is_dragged(&it.id);
        if !rect_is_finite(it.rect) {
            if !dragged {
                remaining_seen += 1;
            }
            continue;
        }
        let (start, len) = axis.rect_span(it.rect);
        let end = start + len;

        if !dragged && it.accepts_drop_onto && onto_frac > 0.0 && len > 0.0 && allow_onto(&it.id) {
            let band_lo = start + len * edge_frac;
            let band_hi = end - len * edge_frac;
            if p >= band_lo && p <= band_hi {
                return SortableTarget::onto(
                    target_group.clone(),
                    post_removal_before(&it.group, it.index),
                    it.id.clone(),
                );
            }
        }

        let mid = start + len * 0.5;
        if p < mid {
            return SortableTarget::gap(target_group.clone(), remaining_seen);
        }
        if !dragged {
            remaining_seen += 1;
        }
    }

    SortableTarget::gap(target_group.clone(), remaining_seen)
}

/// Resolves the drop target (`before`/`after` gap, group `on_header`, or centre `drop_onto` band)
/// for `pointer` against `items` and optional `groups` while `dragged_ids` are lifted.
///
/// - When `groups` is empty, matches [`resolve_sortable_target`] while still consulting
///   `can_drop_onto`.
/// - Locked groups (`locked: true`) never accept drops: hovering directly inside a locked group's
///   header, body, or items returns `None`, and off-board fallback clamps only to unlocked groups.
/// - Collapsed groups target their header (`on_header: true`) at the post-removal end index.
/// - When `can_drop_onto` is `Some`, **every** id in `dragged_ids` must satisfy
///   `can_drop_onto(dragged_id, target_id)`; otherwise resolution falls back to the item's midpoint
///   gap.
pub fn resolve_sortable_target_in_groups(
    items: &[SortableItemBounds],
    groups: &[SortableGroupBounds],
    dragged_ids: &[String],
    pointer: [f32; 2],
    axis: SortableAxis,
    drop_onto_fraction: f32,
    can_drop_onto: Option<&dyn Fn(&str, &str) -> bool>,
) -> Option<SortableTarget> {
    if !pointer[0].is_finite() || !pointer[1].is_finite() {
        return None;
    }

    let onto_frac = if drop_onto_fraction.is_finite() {
        drop_onto_fraction.clamp(0.0, 0.8)
    } else {
        0.0
    };

    if groups.is_empty() {
        if items.is_empty() {
            return None;
        }
        let mut best_group: Option<&Option<String>> = None;
        let mut best_cross_dist = f32::INFINITY;
        let p_cross = axis.cross(pointer);

        for it in items {
            if !rect_is_finite(it.rect) {
                continue;
            }
            let (c_start, c_len) = match axis {
                SortableAxis::Vertical => (it.rect[0], it.rect[2].max(0.0)),
                SortableAxis::Horizontal => (it.rect[1], it.rect[3].max(0.0)),
            };
            let c_dist = if p_cross < c_start {
                c_start - p_cross
            } else if p_cross > c_start + c_len {
                p_cross - (c_start + c_len)
            } else {
                0.0
            };
            if c_dist.is_finite() && c_dist < best_cross_dist {
                best_cross_dist = c_dist;
                best_group = Some(&it.group);
            }
        }

        let target_group = best_group?;
        return Some(resolve_items_in_group(
            items,
            target_group,
            dragged_ids,
            pointer,
            axis,
            onto_frac,
            can_drop_onto,
        ));
    }

    if any_dragged_in_locked_group(items, groups, dragged_ids, None) {
        return None;
    }

    let is_dragged = |id: &str| dragged_ids.iter().any(|d| d == id);
    let remaining_for_group = |g: &SortableGroupBounds| -> usize {
        let dragged_in = items
            .iter()
            .filter(|it| it.group.as_deref() == Some(g.id.as_str()) && is_dragged(&it.id))
            .count();
        g.item_count.saturating_sub(dragged_in)
    };
    let resolve_for_group = |g: &SortableGroupBounds, direct_header_hit: bool| -> SortableTarget {
        if g.collapsed {
            return SortableTarget::header(g.id.clone(), remaining_for_group(g));
        }
        if direct_header_hit {
            return SortableTarget::header(g.id.clone(), 0);
        }
        let target_group = Some(g.id.clone());
        let has_items = items.iter().any(|it| it.group.as_deref() == Some(g.id.as_str()));
        if !has_items {
            return SortableTarget::gap(target_group, 0);
        }
        resolve_items_in_group(
            items,
            &target_group,
            dragged_ids,
            pointer,
            axis,
            onto_frac,
            can_drop_onto,
        )
    };

    // 1. Direct hit on an unlocked group header.
    for g in groups {
        if g.locked {
            continue;
        }
        if g.header_rect.is_some_and(|r| rect_contains(r, pointer)) {
            return Some(resolve_for_group(g, true));
        }
    }

    // 2. Direct hit inside an unlocked, expanded group's item or body rect.
    for g in groups {
        if g.locked || g.collapsed {
            continue;
        }
        let in_items = items
            .iter()
            .any(|it| it.group.as_deref() == Some(g.id.as_str()) && rect_contains(it.rect, pointer));
        let in_body = g.body_rect.is_some_and(|r| rect_contains(r, pointer));
        if in_items || in_body {
            return Some(resolve_for_group(g, false));
        }
    }

    // 3. Direct hit inside a locked group blocks dropping instead of snapping elsewhere.
    for g in groups {
        if !g.locked {
            continue;
        }
        let in_header = g.header_rect.is_some_and(|r| rect_contains(r, pointer));
        let in_body = !g.collapsed && g.body_rect.is_some_and(|r| rect_contains(r, pointer));
        let in_items = !g.collapsed
            && items
                .iter()
                .any(|it| it.group.as_deref() == Some(g.id.as_str()) && rect_contains(it.rect, pointer));
        if in_header || in_body || in_items {
            return None;
        }
    }

    // 4. Outside all groups: clamp to the nearest unlocked group by 2D distance.
    let mut best: Option<(f32, &SortableGroupBounds)> = None;
    let mut first_unlocked: Option<&SortableGroupBounds> = None;
    for g in groups {
        if g.locked {
            continue;
        }
        if first_unlocked.is_none() {
            first_unlocked = Some(g);
        }
        let mut min_dist = f32::INFINITY;
        if let Some(hr) = g.header_rect {
            min_dist = min_dist.min(rect_distance_sq(hr, pointer));
        }
        if !g.collapsed {
            if let Some(br) = g.body_rect {
                min_dist = min_dist.min(rect_distance_sq(br, pointer));
            }
            for it in items {
                if it.group.as_deref() == Some(g.id.as_str()) {
                    min_dist = min_dist.min(rect_distance_sq(it.rect, pointer));
                }
            }
        }
        if min_dist.is_finite() && best.is_none_or(|(d, _)| min_dist < d) {
            best = Some((min_dist, g));
        }
    }

    let chosen = best.map(|(_, g)| g).or(first_unlocked)?;
    Some(resolve_for_group(chosen, false))
}

/// Resolves the drop target (`before`/`after` gap or centre `drop_onto` band) for `pointer`
/// against caller-supplied `items` while `dragged_ids` are lifted.
///
/// `drop_onto_fraction` is the fraction of an item's extent reserved for its centre nesting band
/// (`0.0` disables drop-onto; values are clamped to `0.0..=0.8`). Returned `index` values are
/// always **post-removal** indices (counting only non-dragged items in the target group).
pub fn resolve_sortable_target(
    items: &[SortableItemBounds],
    dragged_ids: &[String],
    pointer: [f32; 2],
    axis: SortableAxis,
    drop_onto_fraction: f32,
) -> Option<SortableTarget> {
    resolve_sortable_target_in_groups(
        items,
        &[],
        dragged_ids,
        pointer,
        axis,
        drop_onto_fraction,
        None,
    )
}

/// Steps a keyboard-lifted item across unlocked `groups` by `delta` slots (negative moves
/// backward, positive moves forward, `isize::MIN` jumps to the first slot, `isize::MAX` jumps to
/// the last slot).
///
/// Locked groups are skipped (and returning `None` when `origin_group` itself is locked prevents
/// moving items out of read-only groups). Collapsed non-origin groups expose a single `on_header`
/// append slot; empty unlocked groups expose index `0`.
pub fn step_keyboard_in_groups(
    groups: &[SortableGroupBounds],
    origin_group: Option<&str>,
    current_group: Option<&str>,
    current_index: usize,
    delta: isize,
) -> Option<SortableTarget> {
    if groups.is_empty() || is_group_locked(groups, origin_group) {
        return None;
    }

    let slot_span = |g: &SortableGroupBounds| -> (bool, u128) {
        let is_origin = origin_group == Some(g.id.as_str());
        if g.collapsed && !is_origin {
            (true, 1)
        } else if is_origin {
            (false, g.item_count as u128)
        } else {
            (false, g.item_count as u128 + 1)
        }
    };

    let mut total_slots: u128 = 0;
    let mut current_pos: Option<u128> = None;
    for g in groups {
        if g.locked {
            continue;
        }
        let (is_header, count) = slot_span(g);
        if current_pos.is_none() && current_group == Some(g.id.as_str()) {
            let local = if is_header {
                (current_index == g.item_count).then_some(0)
            } else {
                let idx = current_index as u128;
                (idx < count).then_some(idx)
            };
            if let Some(local) = local {
                current_pos = Some(total_slots.saturating_add(local));
            }
        }
        total_slots = total_slots.saturating_add(count);
    }

    let pos = current_pos?;
    let last_slot = total_slots.checked_sub(1)?;
    let next_pos = if delta == isize::MIN {
        0
    } else if delta == isize::MAX {
        last_slot
    } else if delta < 0 {
        pos.saturating_sub(delta.unsigned_abs() as u128)
    } else {
        pos.saturating_add(delta.unsigned_abs() as u128).min(last_slot)
    };

    let mut cursor: u128 = 0;
    for g in groups {
        if g.locked {
            continue;
        }
        let (is_header, count) = slot_span(g);
        let end = cursor.saturating_add(count);
        if next_pos < end {
            return Some(if is_header {
                SortableTarget::header(g.id.clone(), g.item_count)
            } else {
                SortableTarget::gap(Some(g.id.clone()), (next_pos - cursor) as usize)
            });
        }
        cursor = end;
    }
    None
}

/// Applies a single-item move from `from` to post-removal index `to`.
///
/// Returns `true` when `items` changed. Out-of-bounds `from` or no-op `from == to` returns
/// `false`. `to` is clamped to the valid post-removal range `0..=items.len() - 1`.
pub fn apply_single_move<T>(items: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from >= items.len() {
        return false;
    }
    let dst = to.min(items.len() - 1);
    if from == dst {
        return false;
    }
    if from < dst {
        items[from..=dst].rotate_left(1);
    } else {
        items[dst..=from].rotate_right(1);
    }
    true
}

/// Applies a multi-item reorder: extracts every item whose id is in `moved_ids` (preserving their
/// original relative order in `items`) and splices them starting at clamped post-removal index
/// `to_index`.
///
/// Returns `true` when the order of `items` actually changed.
pub fn apply_multi_move<T, F>(
    items: &mut Vec<T>,
    id_of: F,
    moved_ids: &[String],
    to_index: usize,
) -> bool
where
    F: Fn(&T) -> &str,
{
    if moved_ids.is_empty() || items.len() <= 1 {
        return false;
    }
    let mut first = None;
    let mut prev = 0;
    let mut moved_count = 0;
    let mut contiguous = true;
    for (i, it) in items.iter().enumerate() {
        if moved_ids.iter().any(|m| m == id_of(it)) {
            if first.is_none() {
                first = Some(i);
            } else if i != prev + 1 {
                contiguous = false;
            }
            prev = i;
            moved_count += 1;
        }
    }
    let Some(first) = first else {
        return false;
    };
    let remaining_len = items.len() - moved_count;
    let dst = to_index.min(remaining_len);

    // Check if the moved block is already contiguous at `dst`.
    if contiguous && first == dst {
        return false;
    }

    let mut moved = Vec::with_capacity(moved_count);
    let mut kept = Vec::with_capacity(remaining_len);
    for item in items.drain(..) {
        if moved_ids.iter().any(|m| m == id_of(&item)) {
            moved.push(item);
        } else {
            kept.push(item);
        }
    }
    let mut kept_iter = kept.into_iter();
    items.extend(kept_iter.by_ref().take(dst));
    items.extend(moved);
    items.extend(kept_iter);
    true
}

/// Returns `true` when splicing `moved_ids` (preserving their relative order in `all_ids`) at
/// post-removal `to_index` would leave `all_ids` unchanged.
pub fn is_multi_move_noop(all_ids: &[&str], moved_ids: &[String], to_index: usize) -> bool {
    if moved_ids.is_empty() || all_ids.is_empty() {
        return true;
    }
    let mut first = None;
    let mut prev = 0;
    let mut count = 0;
    let mut contiguous = true;
    for (i, id) in all_ids.iter().enumerate() {
        if moved_ids.iter().any(|m| m == id) {
            if first.is_none() {
                first = Some(i);
            } else if i != prev + 1 {
                contiguous = false;
            }
            prev = i;
            count += 1;
        }
    }
    let Some(first) = first else {
        return true;
    };
    let remaining = all_ids.len() - count;
    let dst = to_index.min(remaining);
    contiguous && first == dst
}