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

#[doc(hidden)] pub mod positioner;

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub mod surface;

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub mod wire;
