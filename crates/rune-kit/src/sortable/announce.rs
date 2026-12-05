//! Screen-reader live-region announcement formatting for [`SortableState`](super::SortableState).

use super::labels::{LabelsFn, SortableLabel, resolve};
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

/// A resolved drop position: one-based slot, the size of the destination set, and the destination
/// group's display name when the list is grouped.
struct Placement<'a> {
    pos: usize,
    total: usize,
    group: Option<&'a str>,
}

impl<'a> Placement<'a> {
    fn new(
        target: &'a SortableTarget,
        layout: &'a SortableLayout,
        from_group: Option<&str>,
    ) -> Self {
        let group = target.group.as_deref().and_then(|gid| {
            layout
                .group(Some(gid))
                .map(|g| if g.label.is_empty() { gid } else { g.label.as_str() })
                .or(Some(gid))
        });
        Self { pos: target.index + 1, total: target_set_size(target, layout, from_group), group }
    }
}

pub(super) fn format_lift_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
    labels: Option<&LabelsFn>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    resolve(
        labels,
        SortableLabel::AnnounceLift {
            item: label,
            group: place.group,
            position: place.pos,
            total: place.total,
        },
    )
}

pub(super) fn format_move_preview_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
    labels: Option<&LabelsFn>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    resolve(
        labels,
        SortableLabel::AnnounceMovePreview {
            item: label,
            group: place.group,
            position: place.pos,
            total: place.total,
        },
    )
}

pub(super) fn format_drop_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
    labels: Option<&LabelsFn>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    resolve(
        labels,
        SortableLabel::AnnounceDrop {
            item: label,
            group: place.group,
            position: place.pos,
            total: place.total,
        },
    )
}

pub(super) fn format_kept_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
    labels: Option<&LabelsFn>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    resolve(
        labels,
        SortableLabel::AnnounceKept {
            item: label,
            group: place.group,
            position: place.pos,
            total: place.total,
        },
    )
}

pub(super) fn format_direct_move_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
    labels: Option<&LabelsFn>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    resolve(
        labels,
        SortableLabel::AnnounceDirectMove {
            item: label,
            group: place.group,
            position: place.pos,
            total: place.total,
        },
    )
}

pub(super) fn format_cancel_announcement(label: &str, labels: Option<&LabelsFn>) -> String {
    resolve(labels, SortableLabel::AnnounceCancelled { item: label })
}

pub(super) fn format_flat_lift(
    label: &str,
    index: usize,
    count: usize,
    labels: Option<&LabelsFn>,
) -> String {
    resolve(
        labels,
        SortableLabel::AnnounceLift {
            item: label,
            group: None,
            position: index + 1,
            total: count.max(1),
        },
    )
}

pub(super) fn format_flat_move_preview(
    label: &str,
    index: usize,
    count: usize,
    labels: Option<&LabelsFn>,
) -> String {
    resolve(
        labels,
        SortableLabel::AnnounceMovePreview {
            item: label,
            group: None,
            position: index + 1,
            total: count.max(1),
        },
    )
}

pub(super) fn format_flat_drop(
    label: &str,
    index: usize,
    count: usize,
    labels: Option<&LabelsFn>,
) -> String {
    resolve(
        labels,
        SortableLabel::AnnounceDrop {
            item: label,
            group: None,
            position: index + 1,
            total: count.max(1),
        },
    )
}

pub(super) fn format_flat_kept(
    label: &str,
    index: usize,
    count: usize,
    labels: Option<&LabelsFn>,
) -> String {
    resolve(
        labels,
        SortableLabel::AnnounceKept {
            item: label,
            group: None,
            position: index + 1,
            total: count.max(1),
        },
    )
}

pub(super) fn format_flat_direct_move(
    label: &str,
    index: usize,
    count: usize,
    labels: Option<&LabelsFn>,
) -> String {
    resolve(
        labels,
        SortableLabel::AnnounceDirectMove {
            item: label,
            group: None,
            position: index + 1,
            total: count.max(1),
        },
    )
}
