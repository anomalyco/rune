//! General-purpose sortable list beyond [`SidebarRow::reorder`](crate::SidebarRow::reorder).
//!
//! Supports arbitrary keyed [`El`](rune::El) rows of mixed heights, pointer drag with edge
//! auto-scroll, accessible keyboard reordering (lift-move-drop with `Space`/`Enter`, `ArrowUp`/
//! `ArrowDown`, `Escape`, direct `Alt+Arrow` moves, AccessKit custom actions, and live ARIA
//! announcements), and moves across groups (including into empty groups and onto group headers).
//!
//! All interaction phases are driven by an explicit [`rune::machine`] state machine
//! ([`SortableState`]).

mod auto_scroll;
mod handlers;
mod layout;
mod list;
mod machine;
mod measure;

#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod machine_tests;

pub use auto_scroll::{AutoScrollConfig, AutoScrollStep, compute_auto_scroll};
pub use layout::{
    KeyboardStep, SortableGroupLayout, SortableItemLayout, SortableLayout, resolve_pointer_target,
    step_keyboard_target,
};
pub use list::{
    SortableGroup, SortableItem, SortableList, group_header_key, group_key, item_key,
    scroll_viewport_key,
};
pub use machine::{
    SortableEffect, SortableEvent, SortableKeyboardMode, SortableMove, SortablePhase,
    SortableReveal, SortableState, SortableTarget,
};
pub use measure::watch_scroll_viewport;
