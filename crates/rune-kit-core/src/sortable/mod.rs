//! General-purpose sortable list beyond [`SidebarRow::reorder`](crate::SidebarRow::reorder).
//!
//! Supports arbitrary keyed [`El`](rune::El) rows of mixed heights, flat virtualized rows backed
//! by [`El::virtual_rows`](rune::El::virtual_rows), pointer drag with lifted or ghost visual
//! presentation and display-frame-paced edge auto-scroll, accessible keyboard reordering
//! (lift-move-drop with `Space`/`Enter`, `ArrowUp`/`ArrowDown`/`PageUp`/`PageDown`/`Home`/`End`,
//! `Escape`, direct `Alt+Arrow` moves, AccessKit custom actions, and live ARIA announcements),
//! and moves across groups (including into empty groups and onto group headers).
//!
//! All interaction phases are driven by an explicit [`rune::machine`] state machine
//! ([`SortableState`]).

mod announce;
mod auto_scroll;
mod confinement;
mod eager;
mod ghost;
mod handlers;
mod items;
mod keyboard;
mod labels;
mod layout;
mod list;
mod machine;
mod measure;
mod roles;
mod types;
mod virtual_rows;

#[cfg(test)]
mod description_tests;
#[cfg(test)]
mod drag_handle_tests;
#[cfg(test)]
mod drop_indicator_tests;
#[cfg(test)]
mod drop_onto_tests;
#[cfg(test)]
mod focus_and_return_tests;
#[cfg(test)]
mod ghost_and_bounds_tests;
#[cfg(test)]
mod hit_policy_tests;
#[cfg(test)]
mod lift_and_clamp_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod machine_tests;
#[cfg(test)]
mod multi_drag_tests;
#[cfg(test)]
mod press_and_hooks_tests;
#[cfg(test)]
mod roles_and_confinement_tests;
#[cfg(test)]
mod roles_virtual_tests;
#[cfg(test)]
mod scroll_resync_tests;
#[cfg(test)]
mod tree_dnd_tests;
#[cfg(test)]
mod virtual_rows_tests;

pub use auto_scroll::{
    AutoScrollConfig, AutoScrollStep, DEFAULT_EDGE_ZONE, DEFAULT_INTERVAL, DEFAULT_MAX_SPEED, DEFAULT_MIN_SPEED,
    MAX_AUTO_SCROLL_DT, auto_scroll_velocity, can_auto_scroll, can_auto_scroll_axis, compute_auto_scroll,
    compute_auto_scroll_axis,
};
pub use labels::SortableLabel;
pub use layout::{
    KeyboardStep, SortableGroupLayout, SortableItemLayout, SortableLayout, resolve_pointer_target,
    resolve_pointer_target_with_policy, step_keyboard_target,
};
pub use list::{
    DEFAULT_GHOST_OPACITY, DEFAULT_GHOST_SOURCE_OPACITY, SortableDragPresentation, SortableGroup, SortableHandle,
    SortableItem, SortableList, drag_count_badge_key, drag_ghost_key, group_header_key, group_key, item_handle_key,
    item_key, scroll_viewport_key,
};
pub use machine::{
    SortableCancelXPolicy, SortableDropOnto, SortableEffect, SortableEvent, SortableHitPolicy, SortableKeyboardMode,
    SortableMove, SortableMultiMove, SortablePhase, SortableReveal, SortableState, SortableTarget,
};
pub use measure::{watch_ghost_host, watch_scroll_viewport};
pub use roles::SortableItemRole;
pub use types::{DEFAULT_FLAT_LIFT_OPACITY, SortableAxis, SortableLiftStyle};
