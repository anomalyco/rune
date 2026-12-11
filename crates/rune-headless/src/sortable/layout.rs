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

/// Where an active pointer drag or keyboard lift will land if dropped now.
///
/// When `drop_onto` is `Some(target_id)`, dropping nests the dragged item(s) onto `target_id`.
/// Otherwise, dropping inserts the dragged item(s) at post-removal `index` inside `group`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SortableTarget {
    /// Target group id (`None` in a flat, ungrouped list).
    pub group: Option<String>,
    /// Post-removal insertion index in `group`.
    pub index: usize,
    /// Target item id when hovering its centre drop-onto nesting band.
    pub drop_onto: Option<String>,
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
    if items.is_empty() {
        return None;
    }

    let p = axis.along(pointer);
    let onto_frac = if drop_onto_fraction.is_finite() {
        drop_onto_fraction.clamp(0.0, 0.8)
    } else {
        0.0
    };
    let edge_frac = (1.0 - onto_frac) * 0.5;

    let is_dragged = |id: &str| dragged_ids.iter().any(|d| d == id);

    // Count non-dragged items positioned earlier in the same group.
    let post_removal_before = |group: &Option<String>, raw_index: usize| -> usize {
        items
            .iter()
            .filter(|it| &it.group == group && !is_dragged(&it.id) && it.index < raw_index)
            .count()
    };

    // First check if pointer falls directly inside any non-dragged item's span.
    let mut best_group: Option<&Option<String>> = None;
    let mut best_cross_dist = f32::INFINITY;
    let p_cross = axis.cross(pointer);

    for it in items {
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
        if c_dist < best_cross_dist {
            best_cross_dist = c_dist;
            best_group = Some(&it.group);
        }
    }

    let target_group = best_group?;
    let mut group_items: Vec<&SortableItemBounds> =
        items.iter().filter(|it| &it.group == target_group).collect();
    // `group_items` borrows `items` in slice order, so the element address breaks duplicate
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
        let (start, len) = axis.rect_span(it.rect);
        let end = start + len;

        if !dragged && it.accepts_drop_onto && onto_frac > 0.0 && len > 0.0 {
            let band_lo = start + len * edge_frac;
            let band_hi = end - len * edge_frac;
            if p >= band_lo && p <= band_hi {
                return Some(SortableTarget {
                    group: target_group.clone(),
                    index: post_removal_before(&it.group, it.index),
                    drop_onto: Some(it.id.clone()),
                });
            }
        }

        let mid = start + len * 0.5;
        if p < mid {
            return Some(SortableTarget {
                group: target_group.clone(),
                index: remaining_seen,
                drop_onto: None,
            });
        }
        if !dragged {
            remaining_seen += 1;
        }
    }

    Some(SortableTarget { group: target_group.clone(), index: remaining_seen, drop_onto: None })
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