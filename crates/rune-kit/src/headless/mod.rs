//! Composable headless behavioural primitives and reusable interaction utilities.
//!
//! Everything in `rune_kit::headless` is decoupled from [`crate::Kit`]'s default visual chrome:
//! apps building custom design systems supply any [`rune::El`] appearance while reusing WAI-ARIA
//! roles and attributes, disabled-safe handler wiring, roving keyboard navigation, floating
//! placement math, disclosure state machines, and outside-press / Escape dismissal.
//!
//! Styled components in [`crate`] remain unchanged and share the underlying utilities (such as
//! [`crate::list_nav`], [`crate::Grip`], [`crate::ButtonSkin`], [`crate::Acts`], and [`crate::Kit`]
//! visual-state helpers).

mod controls;
mod disclosure;
mod dismiss;
mod floating;
mod listbox;
mod popover;
mod roving;
mod tabs;

pub use crate::Grip;
pub use crate::list_nav;
pub use controls::Button;
pub use controls::Checkbox;
pub use controls::Switch;
pub use controls::Toggle;
pub use disclosure::Disclosure;
pub use disclosure::DisclosureEffect;
pub use disclosure::DisclosureEvent;
pub use disclosure::DisclosurePhase;
pub use disclosure::DisclosureState;
pub use dismiss::Dismiss;
pub use dismiss::escape_dismiss;
pub use dismiss::escape_dismiss_tx;
pub use dismiss::modal_dismiss;
pub use dismiss::modal_dismiss_tx;
pub use dismiss::outside_dismiss;
pub use dismiss::outside_dismiss_tx;
pub use floating::DEFAULT_MARGIN;
pub use floating::FloatingPlacement;
pub use floating::FloatingRect;
pub use listbox::Listbox;
pub use listbox::ListboxItem;
pub use listbox::ListboxItemState;
pub use listbox::Menu;
pub use listbox::MenuItem;
pub use popover::Popover;
pub use roving::ListNav;
pub use roving::RovingAxis;
pub use roving::RovingFocus;
pub use roving::RovingOutcome;
pub use tabs::TabActivation;
pub use tabs::TabItem;
pub use tabs::TabState;
pub use tabs::Tabs;

#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;
