//! Customizable screen-reader live-region announcements, ARIA helpers, callback wrappers, and
//! keyboard reorder transitions for [`crate::sortable`].

use std::fmt;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{El, Key, KeyEvent, LiveRegion, Orientation, Tx};

use super::layout::{is_group_locked, step_keyboard_in_groups};
use super::{
    SortableAxis, SortableEffect, SortableGroupBounds, SortableKeyboardMode, SortableMultiMove,
    SortablePhase, SortableState,
};
use crate::nonblank;

/// Structured keyboard-reorder lifecycle event passed to [`SortableAnnounceFn`] and
/// [`default_sortable_announcement`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortableAnnouncement<'a> {
    /// An item was lifted via `Space` / `Enter` in [`SortableKeyboardMode::Standard`].
    Lifted {
        /// Accessible label of the lifted item.
        label: &'a str,
        /// Display label of the item's group (`None` in a flat, ungrouped list).
        group: Option<&'a str>,
        /// 1-based position within the group.
        position: usize,
        /// Total item count in the group.
        total: usize,
    },
    /// An item moved to a new slot while lifted or via `Alt+Arrow`.
    Moved {
        /// Accessible label of the moved item.
        label: &'a str,
        /// Display label of the target group (`None` in a flat, ungrouped list).
        group: Option<&'a str>,
        /// 1-based target position within the group.
        position: usize,
        /// Total item count in the target group.
        total: usize,
    },
    /// A lifted item was dropped via `Space` / `Enter`.
    Dropped {
        /// Accessible label of the dropped item.
        label: &'a str,
        /// Display label of the target group (`None` in a flat, ungrouped list).
        group: Option<&'a str>,
        /// 1-based target position within the group.
        position: usize,
        /// Total item count in the target group.
        total: usize,
    },
    /// An active keyboard lift was cancelled via `Escape` or [`SortableState::cancel`].
    Cancelled {
        /// Accessible label of the restored item.
        label: &'a str,
        /// Display label of the restored origin group (`None` in a flat, ungrouped list).
        group: Option<&'a str>,
        /// 1-based restored position within the origin group.
        position: usize,
        /// Total item count in the origin group.
        total: usize,
    },
}

/// Custom formatter for [`SortableState`] live-region announcements.
pub type SortableAnnounceFn = Rc<dyn Fn(SortableAnnouncement<'_>) -> String>;

/// Default English screen-reader announcement formatter used when no custom formatter is set.
pub fn default_sortable_announcement(event: SortableAnnouncement<'_>) -> String {
    match event {
        SortableAnnouncement::Lifted { label, group: Some(g), position, total } => format!(
            "Picked up {label} in {g}, position {position} of {total}. Use arrow keys to move, Space or Enter to drop, Escape to cancel."
        ),
        SortableAnnouncement::Lifted { label, group: None, position, total } => format!(
            "Picked up {label}, position {position} of {total}. Use arrow keys to move, Space or Enter to drop, Escape to cancel."
        ),
        SortableAnnouncement::Moved { label, group: Some(g), position, total } => {
            format!("Moved {label} to position {position} of {total} in {g}.")
        }
        SortableAnnouncement::Moved { label, group: None, position, total } => {
            format!("Moved {label} to position {position} of {total}.")
        }
        SortableAnnouncement::Dropped { label, group: Some(g), position, total } => {
            format!("Dropped {label} at position {position} of {total} in {g}.")
        }
        SortableAnnouncement::Dropped { label, group: None, position, total } => {
            format!("Dropped {label} at position {position} of {total}.")
        }
        SortableAnnouncement::Cancelled { label, group: Some(g), position, total } => format!(
            "Reorder cancelled. {label} restored to position {position} of {total} in {g}."
        ),
        SortableAnnouncement::Cancelled { label, group: None, position, total } => {
            format!("Reorder cancelled. {label} restored to position {position} of {total}.")
        }
    }
}

/// `Debug` + pointer-equality `PartialEq` wrapper around a dynamic `can_drop_onto` predicate.
#[derive(Clone)]
pub(super) struct CanDropOntoPredicate(pub(super) Rc<dyn Fn(&str, &str) -> bool>);

impl fmt::Debug for CanDropOntoPredicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CanDropOntoPredicate(..)")
    }
}

impl PartialEq for CanDropOntoPredicate {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// `Debug` + pointer-equality `PartialEq` wrapper around a custom [`SortableAnnounceFn`].
#[derive(Clone)]
pub(super) struct AnnouncementFormatter(pub(super) SortableAnnounceFn);

impl fmt::Debug for AnnouncementFormatter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AnnouncementFormatter(..)")
    }
}

impl PartialEq for AnnouncementFormatter {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

struct KeyFlags {
    no_mods: bool,
    alt_only: bool,
    is_prev: bool,
    is_next: bool,
    is_space_or_enter: bool,
}

fn classify_key(ev: &KeyEvent, axis: SortableAxis) -> KeyFlags {
    let no_mods = !ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
    let alt_only = ev.mods.alt && !ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.logo;
    let (prev_key, next_key) = match axis {
        SortableAxis::Vertical => (Key::Up, Key::Down),
        SortableAxis::Horizontal => (Key::Left, Key::Right),
    };
    KeyFlags {
        no_mods,
        alt_only,
        is_prev: ev.key == prev_key,
        is_next: ev.key == next_key,
        is_space_or_enter: ev.key == Key::Enter || matches!(&ev.key, Key::Text(s) if s == " "),
    }
}

fn group_display_label<'a>(
    groups: &'a [SortableGroupBounds],
    gid: Option<&'a str>,
) -> Option<&'a str> {
    gid.map(|id| groups.iter().find(|g| g.id == id).map_or(id, SortableGroupBounds::display_label))
}

fn target_group_total(
    groups: &[SortableGroupBounds],
    origin_group: Option<&str>,
    target_group: Option<&str>,
) -> usize {
    match target_group.and_then(|id| groups.iter().find(|g| g.id == id)) {
        Some(g) if target_group == origin_group => g.item_count.max(1),
        Some(g) => g.item_count.saturating_add(1),
        None => 1,
    }
}

impl SortableState {
    /// Handles a keyboard event for the currently focused item `(item_id, label, group, index, len)`
    /// within a single flat list or group.
    ///
    /// Returns `(handled, effects)`:
    /// - In [`SortableKeyboardMode::Standard`]: bare `Space`/`Enter` lifts/drops; while lifted,
    ///   arrows (`Up`/`Down` for vertical, `Left`/`Right` for horizontal), `Home`, and `End` move
    ///   the item and emit live-region announcements; `Escape` cancels and restores original order.
    /// - In both `Standard` and `AltArrowsOnly`: `Alt+Arrow` moves immediately by one slot.
    pub fn handle_key(
        &mut self,
        ev: &KeyEvent,
        item_id: &str,
        label: &str,
        group: Option<&str>,
        index: usize,
        len: usize,
    ) -> (bool, Effects<SortableEffect>) {
        self.handle_key_inner(ev, item_id, label, group, index, len, None)
    }

    /// Handles a keyboard event for a focused item in a grouped sortable board, enabling
    /// cross-group movement across unlocked groups (including empty groups and collapsed headers)
    /// while blocking moves out of or into `locked: true` groups.
    pub fn handle_key_in_groups(
        &mut self,
        ev: &KeyEvent,
        item_id: &str,
        label: &str,
        group: &str,
        index: usize,
        groups: &[SortableGroupBounds],
    ) -> (bool, Effects<SortableEffect>) {
        self.handle_key_inner(ev, item_id, label, Some(group), index, 0, Some(groups))
    }

    fn handle_key_inner(
        &mut self,
        ev: &KeyEvent,
        item_id: &str,
        label: &str,
        group: Option<&str>,
        index: usize,
        len: usize,
        groups: Option<&[SortableGroupBounds]>,
    ) -> (bool, Effects<SortableEffect>) {
        if self.keyboard_mode == SortableKeyboardMode::Disabled {
            return (false, Effects::none());
        }
        if groups.is_some_and(<[SortableGroupBounds]>::is_empty) {
            return (false, Effects::none());
        }
        if groups.is_none() && (len == 0 || index >= len) {
            return (false, Effects::none());
        }
        let kf = classify_key(ev, self.axis);

        if matches!(self.phase, SortablePhase::KeyboardLifted { .. }) {
            if matches!(ev.key, Key::Escape) {
                let origin_lbl = groups.and_then(|gs| match &self.phase {
                    SortablePhase::KeyboardLifted { origin_group, .. } => {
                        group_display_label(gs, origin_group.as_deref()).map(str::to_owned)
                    }
                    _ => None,
                });
                return (true, self.cancel_with_group_label(origin_lbl.as_deref()));
            }
            if kf.is_space_or_enter && kf.no_mods {
                return (true, self.commit_keyboard_drop(groups));
            }
            let delta = match ev.key {
                _ if !kf.no_mods => None,
                _ if kf.is_prev => Some(-1isize),
                _ if kf.is_next => Some(1isize),
                Key::Home => Some(isize::MIN),
                Key::End => Some(isize::MAX),
                _ => None,
            };
            let Some(delta) = delta else { return (false, Effects::none()) };
            let moved = if let SortablePhase::KeyboardLifted {
                label,
                group: cur_group,
                origin_group,
                current_index,
                len,
                on_header,
                ..
            } = &mut self.phase
            {
                if let Some(gs) = groups {
                    let Some(next) = step_keyboard_in_groups(
                        gs,
                        origin_group.as_deref(),
                        cur_group.as_deref(),
                        *current_index,
                        delta,
                    ) else {
                        return (true, Effects::none());
                    };
                    if next.group == *cur_group
                        && next.index == *current_index
                        && next.on_header == *on_header
                    {
                        return (true, Effects::none());
                    }
                    *cur_group = next.group;
                    *current_index = next.index;
                    *on_header = next.on_header;
                    *len = target_group_total(gs, origin_group.as_deref(), cur_group.as_deref());
                } else {
                    let max_idx = (*len).saturating_sub(1);
                    let next_idx = if delta == isize::MIN {
                        0
                    } else if delta == isize::MAX {
                        max_idx
                    } else if delta < 0 {
                        current_index.saturating_sub(delta.unsigned_abs())
                    } else {
                        current_index.saturating_add(delta as usize).min(max_idx)
                    };
                    if next_idx == *current_index {
                        return (true, Effects::none());
                    }
                    *current_index = next_idx;
                }
                Some((label.clone(), cur_group.clone(), current_index.saturating_add(1), *len))
            } else {
                None
            };
            if let Some((lbl, grp, pos, total)) = moved {
                let grp_lbl = groups
                    .map(|gs| group_display_label(gs, grp.as_deref()))
                    .unwrap_or(grp.as_deref());
                let msg = self.format_announcement(SortableAnnouncement::Moved {
                    label: &lbl,
                    group: grp_lbl,
                    position: pos,
                    total,
                });
                self.set_announcement(&msg);
                return (true, Effects::one(SortableEffect::Announce(msg)));
            }
            return (true, Effects::none());
        }

        let (src_len, src_label) = match groups {
            Some(gs) => {
                let Some(src) = group.and_then(|gid| gs.iter().find(|g| g.id == gid)) else {
                    return (false, Effects::none());
                };
                if src.locked || src.item_count == 0 || index >= src.item_count {
                    return (false, Effects::none());
                }
                (src.item_count, Some(src.display_label()))
            }
            None => (len, group),
        };

        if kf.alt_only && (kf.is_prev || kf.is_next) {
            let delta = if kf.is_prev { -1isize } else { 1isize };
            let (to_group, to_index, total) = match groups {
                Some(gs) => {
                    let Some(next) = step_keyboard_in_groups(gs, group, group, index, delta) else {
                        return (true, Effects::none());
                    };
                    if next.group.as_deref() == group && next.index == index {
                        return (true, Effects::none());
                    }
                    let total = target_group_total(gs, group, next.group.as_deref());
                    (next.group, next.index, total)
                }
                None => {
                    let dst = if kf.is_prev {
                        index.saturating_sub(1)
                    } else {
                        index.saturating_add(1).min(src_len - 1)
                    };
                    if dst == index {
                        return (true, Effects::none());
                    }
                    (group.map(str::to_owned), dst, src_len)
                }
            };
            let grp_lbl = groups
                .map(|gs| group_display_label(gs, to_group.as_deref()))
                .unwrap_or(to_group.as_deref());
            let msg = self.format_announcement(SortableAnnouncement::Moved {
                label,
                group: grp_lbl,
                position: to_index.saturating_add(1),
                total,
            });
            self.set_announcement(&msg);
            let mut fx = Effects::none();
            fx.push(SortableEffect::CommitMove(SortableMultiMove {
                item_ids: vec![item_id.to_owned()],
                to_group,
                to_index,
            }));
            fx.push(SortableEffect::FocusItem(item_id.to_owned()));
            fx.push(SortableEffect::Announce(msg));
            return (true, fx);
        }

        if self.keyboard_mode == SortableKeyboardMode::Standard && kf.is_space_or_enter && kf.no_mods
        {
            let msg = self.format_announcement(SortableAnnouncement::Lifted {
                label,
                group: src_label,
                position: index.saturating_add(1),
                total: src_len,
            });
            self.set_announcement(&msg);
            self.phase = SortablePhase::KeyboardLifted {
                item_id: item_id.to_owned(),
                label: label.to_owned(),
                group: group.map(str::to_owned),
                origin_group: group.map(str::to_owned),
                origin_index: index,
                origin_len: src_len,
                current_index: index,
                len: src_len,
                on_header: false,
            };
            return (true, Effects::one(SortableEffect::Announce(msg)));
        }

        (false, Effects::none())
    }

    fn commit_keyboard_drop(
        &mut self,
        groups: Option<&[SortableGroupBounds]>,
    ) -> Effects<SortableEffect> {
        let locked_blocked = groups.is_some_and(|gs| match &self.phase {
            SortablePhase::KeyboardLifted { group, origin_group, .. } => {
                is_group_locked(gs, origin_group.as_deref())
                    || is_group_locked(gs, group.as_deref())
            }
            _ => false,
        });
        if locked_blocked {
            let origin_lbl = groups.and_then(|gs| match &self.phase {
                SortablePhase::KeyboardLifted { origin_group, .. } => {
                    group_display_label(gs, origin_group.as_deref()).map(str::to_owned)
                }
                _ => None,
            });
            return self.cancel_with_group_label(origin_lbl.as_deref());
        }
        let SortablePhase::KeyboardLifted {
            item_id,
            label,
            group,
            origin_group,
            origin_index,
            current_index,
            len,
            ..
        } = std::mem::replace(&mut self.phase, SortablePhase::Idle)
        else {
            return Effects::none();
        };
        let group_lbl = groups
            .map(|gs| group_display_label(gs, group.as_deref()))
            .unwrap_or(group.as_deref());
        let msg = self.format_announcement(SortableAnnouncement::Dropped {
            label: &label,
            group: group_lbl,
            position: current_index.saturating_add(1),
            total: len,
        });
        self.set_announcement(&msg);
        let mut fx = Effects::none();
        if group != origin_group || current_index != origin_index {
            fx.push(SortableEffect::CommitMove(SortableMultiMove {
                item_ids: vec![item_id.clone()],
                to_group: group,
                to_index: current_index,
            }));
        }
        fx.push(SortableEffect::FocusItem(item_id));
        fx.push(SortableEffect::Announce(msg));
        fx
    }
}

/// Applies `Announce` effects emitted by [`SortableState`] directly onto `tx` using
/// [`LiveRegion::Polite`].
pub fn announce_sortable(tx: &mut Tx, message: impl Into<String>) {
    tx.announce(message, LiveRegion::Polite);
}

/// Decorates `el` as a WAI-ARIA `list` container for a sortable collection.
pub fn aria_sortable_list(el: El, label: Option<&str>, orientation: Option<Orientation>) -> El {
    let mut e = el.role("list");
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    if let Some(o) = orientation {
        e = e.orientation(o);
    }
    e
}

/// Decorates `el` as a focusable WAI-ARIA `listitem` with 1-based position in set (`index + 1` of
/// `count`), accessible `label`, and `focus_selected(grabbed)` while lifted/dragged.
pub fn aria_sortable_item(
    el: El,
    label: impl Into<String>,
    index: usize,
    count: usize,
    grabbed: bool,
) -> El {
    let mut e = el
        .role("listitem")
        .label(label)
        .focusable(true)
        .position_in_set(index.saturating_add(1), count)
        .focus_selected(grabbed);
    if grabbed {
        e = e.role_description_static("reorderable item, grabbed");
    }
    e
}
