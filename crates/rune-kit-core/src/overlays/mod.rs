//! Anchored and modal overlay surfaces: popovers, menus, selects, comboboxes, dialogs and toasts.

pub(crate) mod combobox;
pub(crate) mod dialog;
#[cfg(feature = "extra-widgets")]
pub(crate) mod drawer;
pub(crate) mod hover_card;
#[cfg(feature = "menu")]
pub(crate) mod menu;
pub(crate) mod overlay;
pub mod popover;
pub(crate) mod popover_widget;
pub(crate) mod popup_list;
#[cfg(feature = "menu")]
mod popup_menu;
pub(crate) mod select;
#[cfg(feature = "extra-widgets")]
pub(crate) mod sheet;
pub(crate) mod toast;

#[cfg(test)]
mod anchor_rect_tests;
