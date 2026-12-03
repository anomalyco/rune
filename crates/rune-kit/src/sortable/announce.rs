//! Screen-reader live-region announcement formatting for [`SortableState`](super::SortableState).

use super::layout::SortableLayout;
use super::machine::SortableTarget;

fn target_set_size(target: &SortableTarget, layout: &SortableLayout, from_group: Option<&str>) -> usize {
    let Some(g) = layout.group(target.group.as_deref()) else {
        return target.index + 1;
    };
    if target.group.as_deref() == from_group {
        g.items.len().max(1)
    } else {
        g.items.len() + 1
    }
}

fn group_name<'a>(target: &'a SortableTarget, layout: &'a SortableLayout) -> Option<&'a str> {
    let gid = target.group.as_deref()?;
    layout
        .group(Some(gid))
        .map(|g| if g.label.is_empty() { gid } else { g.label.as_str() })
        .or(Some(gid))
}

pub(super) fn format_lift_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!(
            "Picked up {label} in {g}, position {pos} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
        ),
        None => format!(
            "Picked up {label}, position {pos} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
        ),
    }
}

pub(super) fn format_move_preview_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("{label}, {g}, position {pos} of {total}"),
        None => format!("{label}, position {pos} of {total}"),
    }
}

pub(super) fn format_drop_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("Dropped {label} in {g}, position {pos} of {total}"),
        None => format!("Dropped {label} at position {pos} of {total}"),
    }
}

pub(super) fn format_kept_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("{label} kept in {g}, position {pos} of {total}"),
        None => format!("{label} kept at position {pos} of {total}"),
    }
}

pub(super) fn format_direct_move_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("Moved {label} to {g}, position {pos} of {total}"),
        None => format!("Moved {label} to position {pos} of {total}"),
    }
}