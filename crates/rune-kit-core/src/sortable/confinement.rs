//! Static and dynamic group-confinement helpers for [`SortableList`](super::SortableList).
//!
//! Combines list-wide [`SortableList::cross_group`](super::SortableList::cross_group), per-group
//! [`SortableGroup::locked`](super::SortableGroup::locked), and live
//! [`SortableList::can_move`](super::SortableList::can_move) predicates into a per-group
//! `Option<Vec<bool>>` mask (`None` meaning every group is allowed) and filters multi-item
//! selections so locked-out peer groups are never pulled into a drag.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;
use std::rc::Rc;

use rune::StateRef;

use super::items::SortableGroup;
use super::layout::{KeyboardStep, SortableLayout, can_step_from};

/// Read-only view of application state supplied to [`CanMoveFn`], either as a live [`StateRef`]
/// inside an event or virtual-row callback or as a direct `&dyn Any` reference during
/// [`SortableList::build_for`](super::SortableList::build_for).
#[derive(Clone, Copy)]
pub(crate) enum StateView<'a> {
    Erased(StateRef<'a>),
    Direct(&'a dyn Any),
}

impl<'a> StateView<'a> {
    #[inline]
    pub(crate) fn get<S: 'static>(self) -> Option<&'a S> {
        match self {
            Self::Erased(state) => Some(state.downcast::<S>()),
            Self::Direct(state) => state.downcast_ref::<S>(),
        }
    }
}

/// Static group-confinement context for a candidate move.
#[derive(Clone, Copy)]
pub(crate) struct Confinement<'a> {
    pub from_group: Option<&'a str>,
    pub cross_group: bool,
    pub group_locked: &'a [bool],
}

/// Live predicate deciding whether `dragged_ids` may land in `to_group` (`None` in flat lists).
pub(crate) type CanMoveFn = Rc<dyn Fn(StateView<'_>, &[String], Option<&str>) -> bool>;

/// Per-item `(can_move_up, can_move_down)` AccessKit action flags keyed by `(group_id, item_id)`.
pub(crate) type ActionMask = HashMap<(Option<String>, String), (bool, bool), BuildHasherDefault<rune_motion::Fx>>;

/// Returns whether an item originating in `src_idx` may statically move into `dst_idx` under
/// `cross_group` and per-group `group_locked` flags.
#[inline]
pub(crate) fn is_group_statically_allowed(
    src_idx: usize,
    dst_idx: usize,
    cross_group: bool,
    group_locked: &[bool],
) -> bool {
    if dst_idx == src_idx {
        return true;
    }
    if !cross_group {
        return false;
    }
    let src_locked = group_locked.get(src_idx).copied().unwrap_or(false);
    let dst_locked = group_locked.get(dst_idx).copied().unwrap_or(false);
    !src_locked && !dst_locked
}

/// Computes the static per-group allowance mask for an item originating in `from_group`.
///
/// Returns `None` when every group is statically allowed (zero allocation in the unconstrained
/// common case).
pub(crate) fn static_allowed_groups(
    layout: &SortableLayout,
    from_group: Option<&str>,
    cross_group: bool,
    group_locked: &[bool],
) -> Option<Vec<bool>> {
    let n = layout.groups.len();
    if n <= 1 {
        return None;
    }
    if cross_group && !group_locked.iter().any(|&locked| locked) {
        return None;
    }
    let src_idx = layout.groups.iter().position(|g| g.id.as_deref() == from_group);
    let mask: Vec<bool> = (0..n)
        .map(|dst_idx| match src_idx {
            Some(src) => is_group_statically_allowed(src, dst_idx, cross_group, group_locked),
            None => cross_group && !group_locked.get(dst_idx).copied().unwrap_or(false),
        })
        .collect();
    if mask.iter().all(|&allowed| allowed) { None } else { Some(mask) }
}

/// Computes the effective per-group allowance mask by intersecting static confinement
/// (`cross_group` and `SortableGroup::locked`) with an optional live `can_move` predicate.
///
/// Returns `None` when every group is allowed.
#[inline(never)]
pub(crate) fn allowed_groups_for(
    state: StateView<'_>,
    layout: &SortableLayout,
    confinement: Confinement<'_>,
    dragged_ids: &[String],
    can_move: Option<&CanMoveFn>,
) -> Option<Vec<bool>> {
    let n = layout.groups.len();
    if n == 0 {
        return None;
    }
    let static_mask =
        static_allowed_groups(layout, confinement.from_group, confinement.cross_group, confinement.group_locked);
    let Some(pred) = can_move else {
        return static_mask;
    };
    let mask: Vec<bool> = layout
        .groups
        .iter()
        .enumerate()
        .map(|(dst_idx, g)| {
            let statically_ok = static_mask.as_ref().is_none_or(|m| m[dst_idx]);
            statically_ok && pred(state, dragged_ids, g.id.as_deref())
        })
        .collect();
    if mask.iter().all(|&allowed| allowed) { None } else { Some(mask) }
}

/// Evaluates `can_move` alongside static confinement for every item in `layout` to compute
/// per-item `(can_move_up, can_move_down)` AccessKit action flags.
#[inline(never)]
pub(crate) fn compute_can_move_actions(
    state: StateRef<'_>,
    layout: &SortableLayout,
    cross_group: bool,
    group_locked: &[bool],
    can_move: &CanMoveFn,
) -> ActionMask {
    let mut map = ActionMask::default();
    let view = StateView::Erased(state);
    for g in &layout.groups {
        let gid = g.id.as_deref();
        for (idx, it) in g.items.iter().enumerate() {
            let allowed = allowed_groups_for(
                view,
                layout,
                Confinement { from_group: gid, cross_group, group_locked },
                std::slice::from_ref(&it.id),
                Some(can_move),
            );
            let up = can_step_from(layout, gid, idx, KeyboardStep::Up, allowed.as_deref());
            let down = can_step_from(layout, gid, idx, KeyboardStep::Down, allowed.as_deref());
            map.insert((g.id.clone(), it.id.clone()), (up, down));
        }
    }
    map
}

/// Extracts per-group `locked` flags aligned with `groups`.
pub(crate) fn group_locked_flags(groups: &[SortableGroup]) -> Vec<bool> {
    groups.iter().map(|g| g.locked).collect()
}

/// Collects ordered selected, draggable item ids eligible to travel with a drag originating in
/// `src_idx`, excluding peer groups that static confinement forbids from moving with `src_idx`.
pub(crate) fn collect_selected_ids_for_group(
    groups: &[SortableGroup],
    src_idx: usize,
    cross_group: bool,
) -> Option<Rc<[String]>> {
    let src_locked = groups.get(src_idx).is_some_and(|g| g.locked);
    let mut refs: Vec<&str> = Vec::new();
    let mut seen: Option<HashSet<&str, BuildHasherDefault<rune_motion::Fx>>> = None;
    for (peer_idx, group) in groups.iter().enumerate() {
        let peer_allowed = peer_idx == src_idx || (cross_group && !src_locked && !group.locked);
        if !peer_allowed {
            continue;
        }
        for item in &group.items {
            if !item.selected || !item.draggable {
                continue;
            }
            let id = item.id.as_str();
            if let Some(set) = &mut seen {
                if set.insert(id) {
                    refs.push(id);
                }
            } else if !refs.contains(&id) {
                refs.push(id);
                if refs.len() >= 16 {
                    seen = Some(refs.iter().copied().collect());
                }
            }
        }
    }
    (refs.len() > 1).then(|| refs.into_iter().map(str::to_owned).collect())
}
