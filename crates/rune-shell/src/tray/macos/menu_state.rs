//! Pure-Rust open-menu state machine, sync coalescing, and in-place leaf diffing for macOS tray
//! menus (`tray/macos.rs`).
//!
//! Compiled on macOS and under tests/test-hooks on every platform so lifecycle transitions,
//! background-thread dispatch coalescing, and in-place item patching are tested everywhere.

use rune_core::fx::FxHashMap;

use super::{MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem};
use crate::Shortcut;

/// Lifecycle phase of a macOS tray's menu on the main thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum MacMenuPhase {
    /// No menu is preparing or open on screen.
    #[default]
    Idle,
    /// `ButtonTarget::handle_click(ShowMenu)` emitted `TrayEvent::MenuOpened` and is preparing
    /// the pop-up `NSMenu` before calling `pop_up_menu`.
    PreparingPopup,
    /// `host.pop_up_menu(&menu)` is synchronously tracking `last_menu`.
    TrackingPopup,
    /// `menuNeedsUpdate:` is emitting `TrayEvent::MenuOpened` and repopulating `attached_menu`.
    RefillingAttached { was_tracking: bool },
    /// `menuWillOpen:` fired for `attached_menu` and AppKit is tracking it until `menuDidClose:`.
    TrackingAttached,
}

/// Which open `NSMenu` (if any) `apply_menu` should update in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum LiveMenuTarget {
    None,
    Attached,
    Popup,
}

impl MacMenuPhase {
    /// Whether `handle_click` should ignore a re-entrant click.
    #[doc(hidden)]
    pub fn blocks_click(self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// Whether `menuNeedsUpdate:` should ignore a re-entrant refill call.
    #[doc(hidden)]
    pub fn blocks_refill(self) -> bool {
        matches!(
            self,
            Self::PreparingPopup | Self::TrackingPopup | Self::RefillingAttached { .. }
        )
    }

    /// Which currently open menu should receive in-place item updates from `set_menu`.
    #[doc(hidden)]
    pub fn live_menu_target(self) -> LiveMenuTarget {
        match self {
            Self::TrackingAttached => LiveMenuTarget::Attached,
            Self::TrackingPopup => LiveMenuTarget::Popup,
            Self::Idle | Self::PreparingPopup | Self::RefillingAttached { .. } => {
                LiveMenuTarget::None
            }
        }
    }

    /// Whether detaching `attached_menu` from `NSStatusItem` must wait until tracking ends.
    #[doc(hidden)]
    pub fn defer_attached_detach(self) -> bool {
        matches!(
            self,
            Self::TrackingAttached
                | Self::TrackingPopup
                | Self::RefillingAttached { was_tracking: true }
        )
    }

    /// Whether a menu is currently tracking on screen (`model.menu_open`).
    #[doc(hidden)]
    pub fn is_tracking(self) -> bool {
        matches!(self, Self::TrackingAttached | Self::TrackingPopup)
    }

    /// Begins `handle_click(ShowMenu)`. Returns `false` if blocked by an in-flight menu action.
    #[doc(hidden)]
    pub fn begin_prepare_popup(&mut self) -> bool {
        if self.blocks_click() {
            return false;
        }
        *self = Self::PreparingPopup;
        true
    }

    /// Transitions from `PreparingPopup` to `TrackingPopup` right before `pop_up_menu`.
    #[doc(hidden)]
    pub fn begin_tracking_popup(&mut self) {
        if *self == Self::PreparingPopup {
            *self = Self::TrackingPopup;
        }
    }

    /// Ends `PreparingPopup` or `TrackingPopup` (including on unwind).
    #[doc(hidden)]
    pub fn end_popup(&mut self) {
        if matches!(*self, Self::PreparingPopup | Self::TrackingPopup) {
            *self = Self::Idle;
        }
    }

    /// Begins `refill_attached_menu` (`menuNeedsUpdate:`). Returns `false` if blocked.
    #[doc(hidden)]
    pub fn begin_refill_attached(&mut self) -> bool {
        if self.blocks_refill() {
            return false;
        }
        let was_tracking = *self == Self::TrackingAttached;
        *self = Self::RefillingAttached { was_tracking };
        true
    }

    /// Ends `refill_attached_menu` (including on unwind).
    #[doc(hidden)]
    pub fn end_refill_attached(&mut self, still_attached: bool) {
        if let Self::RefillingAttached { was_tracking } = *self {
            *self = if was_tracking && still_attached {
                Self::TrackingAttached
            } else {
                Self::Idle
            };
        }
    }

    /// Handles `menuWillOpen:` for the live attached menu.
    #[doc(hidden)]
    pub fn attached_will_open(&mut self) {
        if *self == Self::Idle {
            *self = Self::TrackingAttached;
        }
    }

    /// Handles `menuDidClose:` for the live attached menu. Returns `true` if it was tracking.
    #[doc(hidden)]
    pub fn attached_did_close(&mut self) -> bool {
        match *self {
            Self::TrackingAttached => {
                *self = Self::Idle;
                true
            }
            Self::RefillingAttached { was_tracking: true } => {
                *self = Self::RefillingAttached { was_tracking: false };
                true
            }
            _ => false,
        }
    }

    /// Resets the phase on tray teardown (`remove_item`).
    #[doc(hidden)]
    pub fn reset(&mut self) {
        *self = Self::Idle;
    }
}

/// Dispatch action chosen by `Native::set_menu` after storing the updated menu in `Model`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MenuSyncPlan {
    /// No attached menu and no open menu, or a main-queue sync is already pending.
    None,
    /// Already on the main thread: run `apply_menu` synchronously.
    RunNow,
    /// Off the main thread: post `apply_menu` to the main queue.
    PostToMain,
}

/// Decides how `Native::set_menu` should sync its update to the main thread, coalescing repeated
/// background-thread calls via `menu_sync_queued`.
#[doc(hidden)]
pub fn plan_menu_sync(
    menu_on_primary_click: bool,
    menu_open: bool,
    is_main_thread: bool,
    menu_sync_queued: &mut bool,
) -> MenuSyncPlan {
    if !menu_on_primary_click && !menu_open {
        return MenuSyncPlan::None;
    }
    if is_main_thread {
        return MenuSyncPlan::RunNow;
    }
    if *menu_sync_queued {
        return MenuSyncPlan::None;
    }
    *menu_sync_queued = true;
    MenuSyncPlan::PostToMain
}

/// Snapshot of one leaf (`Action` or `Check`) in an open macOS `NSMenu`, indexed by `NSMenuItem.tag`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OpenLeafState {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub label: String,
    #[doc(hidden)] pub enabled: bool,
    #[doc(hidden)] pub checked: bool,
    #[doc(hidden)] pub shortcut: Option<Shortcut>,
}

/// Property updates to apply to `ns_items[index]` in an open `NSMenu`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct LeafPatch {
    #[doc(hidden)] pub index: usize,
    #[doc(hidden)] pub label: Option<String>,
    #[doc(hidden)] pub enabled: Option<bool>,
    #[doc(hidden)] pub checked: Option<bool>,
    #[doc(hidden)] pub shortcut: Option<Option<Shortcut>>,
}

/// Collects every leaf (`Action` or `Check`) in depth-first order matching `add_menu_items`,
/// propagating `ancestors_enabled` and enforcing `MAX_SUBMENU_DEPTH`.
#[doc(hidden)]
pub fn collect_open_leaves(items: &[TrayItem]) -> Vec<OpenLeafState> {
    fn walk(
        items: &[TrayItem],
        depth: usize,
        ancestors_enabled: bool,
        out: &mut Vec<OpenLeafState>,
    ) {
        for item in items {
            match item.resolve() {
                ResolvedTrayItem::Action { id, label, enabled, shortcut } => {
                    out.push(OpenLeafState {
                        id: id.to_owned(),
                        label: label.to_owned(),
                        enabled: ancestors_enabled && enabled,
                        checked: false,
                        shortcut: shortcut.cloned(),
                    });
                }
                ResolvedTrayItem::Check { id, label, enabled, checked, shortcut } => {
                    out.push(OpenLeafState {
                        id: id.to_owned(),
                        label: label.to_owned(),
                        enabled: ancestors_enabled && enabled,
                        checked,
                        shortcut: shortcut.cloned(),
                    });
                }
                ResolvedTrayItem::Submenu { enabled, items: children, .. } => {
                    if depth < MAX_SUBMENU_DEPTH {
                        walk(children, depth + 1, ancestors_enabled && enabled, out);
                    }
                }
                ResolvedTrayItem::Separator => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(items, 0, true, &mut out);
    out
}

struct IncomingLeaf<'a> {
    label: &'a str,
    enabled: bool,
    checked: bool,
    shortcut: Option<&'a Shortcut>,
}

fn index_incoming<'a>(
    items: &'a [TrayItem],
    depth: usize,
    ancestors_enabled: bool,
    counts: &mut FxHashMap<&'a str, usize>,
    by_id: &mut FxHashMap<(&'a str, usize), IncomingLeaf<'a>>,
) {
    for item in items {
        match item.resolve() {
            ResolvedTrayItem::Action { id, label, enabled, shortcut } => {
                let slot = counts.entry(id).or_insert(0);
                let occ = *slot;
                *slot += 1;
                by_id.insert(
                    (id, occ),
                    IncomingLeaf {
                        label,
                        enabled: ancestors_enabled && enabled,
                        checked: false,
                        shortcut,
                    },
                );
            }
            ResolvedTrayItem::Check { id, label, enabled, checked, shortcut } => {
                let slot = counts.entry(id).or_insert(0);
                let occ = *slot;
                *slot += 1;
                by_id.insert(
                    (id, occ),
                    IncomingLeaf {
                        label,
                        enabled: ancestors_enabled && enabled,
                        checked,
                        shortcut,
                    },
                );
            }
            ResolvedTrayItem::Submenu { enabled, items: children, .. } => {
                if depth < MAX_SUBMENU_DEPTH {
                    index_incoming(children, depth + 1, ancestors_enabled && enabled, counts, by_id);
                }
            }
            ResolvedTrayItem::Separator => {}
        }
    }
}

/// Computes in-place patches for every open leaf whose `(id, occurrence)` matches an item in
/// `next_items`, updating `current` in place so subsequent diffs and click validation see the
/// latest state. Added or removed items wait for the next menu open.
#[doc(hidden)]
pub fn diff_open_leaves(current: &mut [OpenLeafState], next_items: &[TrayItem]) -> Vec<LeafPatch> {
    if current.is_empty() || next_items.is_empty() {
        return Vec::new();
    }
    let mut incoming_counts: FxHashMap<&str, usize> = FxHashMap::default();
    let mut incoming: FxHashMap<(&str, usize), IncomingLeaf<'_>> = FxHashMap::default();
    index_incoming(next_items, 0, true, &mut incoming_counts, &mut incoming);

    let mut seen: FxHashMap<&str, usize> = FxHashMap::default();
    let mut patches = Vec::new();
    for (index, leaf) in current.iter_mut().enumerate() {
        let Some((&key, _)) = incoming_counts.get_key_value(leaf.id.as_str()) else {
            continue;
        };
        let slot = seen.entry(key).or_insert(0);
        let occ = *slot;
        *slot += 1;
        let Some(next) = incoming.get(&(key, occ)) else {
            continue;
        };

        let label = if leaf.label != next.label {
            leaf.label.clear();
            leaf.label.push_str(next.label);
            Some(next.label.to_owned())
        } else {
            None
        };
        let enabled = if leaf.enabled != next.enabled {
            leaf.enabled = next.enabled;
            Some(next.enabled)
        } else {
            None
        };
        let checked = if leaf.checked != next.checked {
            leaf.checked = next.checked;
            Some(next.checked)
        } else {
            None
        };
        let shortcut = if leaf.shortcut.as_ref() != next.shortcut {
            leaf.shortcut = next.shortcut.cloned();
            Some(next.shortcut.cloned())
        } else {
            None
        };

        if label.is_some() || enabled.is_some() || checked.is_some() || shortcut.is_some() {
            patches.push(LeafPatch { index, label, enabled, checked, shortcut });
        }
    }
    patches
}
