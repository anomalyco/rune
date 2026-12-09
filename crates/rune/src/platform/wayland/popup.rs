//! Wayland `xdg_popup` and `xdg_positioner` backend for [`crate::popup::PopupHost`].
//!
//! - [`positioner`] is pure portable integer translation from [`crate::popup::PopupPlacement`] to
//!   `xdg_positioner` wire parameters (compiled on Unix Wayland targets and under `#[cfg(test)]`).
//! - [`wire`] manages one cached foreign `Connection` per `wl_display` with `wl_compositor`,
//!   `xdg_wm_base`, lazy `wl_seat` pointer/keyboard listeners (bound only while popups are live),
//!   and a single `watch_display_queue` watch on winit's event loop.

pub(crate) mod positioner;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod wire;

#[cfg(test)]
#[path = "popup_tests.rs"]
mod tests;