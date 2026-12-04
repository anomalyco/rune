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

    /// `"in Group, position 2 of 5"` or `"at position 2 of 5"`.
    fn in_at(&self) -> String {
        match self.group {
            Some(g) => format!("in {g}, position {} of {}", self.pos, self.total),
            None => format!("at position {} of {}", self.pos, self.total),
        }
    }

    /// `"to Group, position 2 of 5"` or `"to position 2 of 5"`.
    fn to(&self) -> String {
        match self.group {
            Some(g) => format!("to {g}, position {} of {}", self.pos, self.total),
            None => format!("to position {} of {}", self.pos, self.total),
        }
    }

    /// `" in Group, position 2 of 5"` or `", position 2 of 5"`: the lift sentence puts the label
    /// straight before this, so an ungrouped lift still reads `"Picked up X, position …"`.
    fn lift(&self) -> String {
        match self.group {
            Some(g) => format!(" in {g}, position {} of {}", self.pos, self.total),
            None => format!(", position {} of {}", self.pos, self.total),
        }
    }

    /// `", Group, position 2 of 5"` or `", position 2 of 5"`.
    fn comma(&self) -> String {
        match self.group {
            Some(g) => format!(", {g}, position {} of {}", self.pos, self.total),
            None => format!(", position {} of {}", self.pos, self.total),
        }
    }
}

pub(super) fn format_lift_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    format!(
        "Picked up {label}{}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel.",
        place.lift()
    )
}

pub(super) fn format_move_preview_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    format!("{label}{}", place.comma())
}

pub(super) fn format_drop_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    format!("Dropped {label} {}", place.in_at())
}

pub(super) fn format_kept_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    format!("{label} kept {}", place.in_at())
}

pub(super) fn format_direct_move_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let place = Placement::new(target, layout, from_group);
    format!("Moved {label} {}", place.to())
}
