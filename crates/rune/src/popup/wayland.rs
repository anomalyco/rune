//! Wayland `xdg_popup` and `xdg_positioner` backend for [`crate::popup::PopupHost`].
//!
//! - [`positioner`] is pure portable integer translation from [`crate::popup::PopupPlacement`] to
//!   `xdg_positioner` wire parameters and exact buffer/viewport scale sizing (compiled on Unix
//!   Wayland targets and under `#[cfg(test)]`).
//! - [`surface`] owns each popup's `wgpu::Surface`, `Renderer`, and straight-alpha conversion pass
//!   without ever exposing `RawWindowHandle` outside the module.
//! - [`wire`] manages one cached foreign `Connection` per `wl_display` with `wl_compositor`,
//!   `xdg_wm_base`, optional `wp_viewporter` / `wp_fractional_scale_manager_v1`, lazy `wl_seat`
//!   pointer/keyboard listeners (bound only while popups are live), and a single
//!   `watch_display_queue` watch on winit's event loop.

pub(crate) mod positioner;

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(crate) mod surface;

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(crate) mod wire;

#[cfg(test)]
#[path = "wayland/positioner_tests.rs"]
mod positioner_tests;

#[cfg(test)]
#[path = "wayland_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "wayland/surface_tests.rs"]
mod surface_tests;
