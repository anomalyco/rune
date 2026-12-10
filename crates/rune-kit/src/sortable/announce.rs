//! Screen-reader live-region announcement formatting for [`SortableState`](super::SortableState).

use super::labels::{LabelsFn, SortableLabel, resolve};
use super::layout::SortableLayout;
use super::machine::SortableTarget;

#[derive(Clone, Copy)]
pub(super) enum AnnounceKind {
    Lift,
    MovePreview,
    Drop,
    Kept,
    DirectMove,
}

pub(super) fn format_announcement(
    kind: AnnounceKind,
    item: &str,
    group: Option<&str>,
    position: usize,
    total: usize,
    labels: Option<&LabelsFn>,
) -> String {
    let label = match kind {
        AnnounceKind::Lift => SortableLabel::AnnounceLift { item, group, position, total },
        AnnounceKind::MovePreview => SortableLabel::AnnounceMovePreview { item, group, position, total },
        AnnounceKind::Drop => SortableLabel::AnnounceDrop { item, group, position, total },
        AnnounceKind::Kept => SortableLabel::AnnounceKept { item, group, position, total },
        AnnounceKind::DirectMove => SortableLabel::AnnounceDirectMove { item, group, position, total },
    };
    resolve(labels, label)
}

fn format_target(
    kind: AnnounceKind,
    item: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
    labels: Option<&LabelsFn>,
) -> String {
    let total = match layout.group(target.group.as_deref()) {
        None => target.index + 1,
        Some(g) if target.group.as_deref() == from_group => g.items.len().max(1),
        Some(g) => g.items.len() + 1,
    };
    let group = target.group.as_deref().and_then(|gid| {
        layout.group(Some(gid)).map(|g| if g.label.is_empty() { gid } else { g.label.as_str() }).or(Some(gid))
    });
    format_announcement(kind, item, group, target.index + 1, total, labels)
}

macro_rules! layout_announcer {
    ($($fn_name:ident => $kind:ident),+ $(,)?) => {
        $(
            pub(super) fn $fn_name(
                label: &str,
                target: &SortableTarget,
                layout: &SortableLayout,
                from_group: Option<&str>,
                labels: Option<&LabelsFn>,
            ) -> String {
                format_target(AnnounceKind::$kind, label, target, layout, from_group, labels)
            }
        )+
    };
}

layout_announcer!(
    format_lift_announcement => Lift,
    format_move_preview_announcement => MovePreview,
    format_drop_announcement => Drop,
    format_kept_announcement => Kept,
    format_direct_move_announcement => DirectMove,
);

pub(super) fn format_cancel_announcement(label: &str, labels: Option<&LabelsFn>) -> String {
    resolve(labels, SortableLabel::AnnounceCancelled { item: label })
}
