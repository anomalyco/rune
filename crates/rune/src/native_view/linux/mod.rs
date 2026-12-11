//! Linux and desktop Unix native view hosting (`El::native_view`, [`NativeView`](super::NativeView)).
//!
//! ## Lazy backing and handles
//!
//! Unlike macOS, Windows, and web, [`NativeView::new`](super::NativeView::new) on Linux does not
//! know whether the slot will be mounted in an X11 or Wayland window (or which `wl_display` /
//! X11 screen it belongs to) until the first frame presents into a live window. Consequently:
//!
//! - [`NativeView::is_supported`](super::NativeView::is_supported) returns `true` on Linux (with
//!   X11 compiled behind the `x11` feature and Wayland always available).
//! - [`NativeView::is_backed`](super::NativeView::is_backed) and
//!   [`NativeView::in_window`](super::NativeView::in_window) stay `false` until the slot is
//!   attached to a live window, and return to `false` when that window closes.
//! - [`NativeView`](super::NativeView) implements both
//!   [`HasWindowHandle`](winit::raw_window_handle::HasWindowHandle) and
//!   [`HasDisplayHandle`](winit::raw_window_handle::HasDisplayHandle), returning
//!   `Err(HandleError::Unavailable)` while unbacked and the host X11 display + child window or
//!   winit's shared `wl_display` + `wl_surface` while attached.
//!
//! ## X11 host (`x11` feature, `x11rb` + `shape`)
//!
//! Each X11-backed slot owns a two-window child pair (`clip_win` + `container_win`) parented to
//! the host top-level X11 window:
//!
//! - `clip_win` matches the visible clipped physical-pixel rect (clipping scrolled/ancestor-clipped
//!   content without resizing `container_win`), applies X SHAPE bounding/input cutouts for
//!   non-modal `occluders`, and applies an empty X SHAPE 1.1 input region for `El::inert`.
//! - `container_win` is exposed via `HasWindowHandle`, preserves full unclipped dimensions,
//!   applies X SHAPE bounding scanline bands for `radius > 0`, auto-resizes direct child windows
//!   on `CreateNotify` / `ReparentNotify` and frame updates, and reports attached children via
//!   `query_tree` (unioned with [`NativeView::set_occupied`](super::NativeView::set_occupied)).
//! - If X SHAPE bounding is unavailable while non-modal occluders intersect the slot, or X SHAPE
//!   1.1 input shaping is unavailable while `El::inert` is active, `clip_win` is hidden (unmapped)
//!   rather than drawing misclipped or clickable pixels above Rune content.
//!
//! ## Wayland host (`wl_subsurface` on `SharedGlobals`) and v1 limits
//!
//! On Wayland, each attached slot creates a `wl_surface` on winit's shared `wl_display` and maps
//! it as a synchronized `wl_subsurface` (`wl_subsurface.set_sync`) above the host window surface:
//!
//! - **Same-connection renderers only (no GTK / WebKitGTK in v1):** A raw `wl_subsurface` works
//!   for embedders that render on winit's shared `wl_display` (for example WPE WebKit, Servo,
//!   GStreamer/mpv, or EGL/Vulkan surfaces). GTK and WebKitGTK open their own private `wl_display`
//!   connection and cannot attach to a `wl_surface` on winit's display; GTK-backed web views are
//!   explicitly out of scope for raw `El::native_view` in v1.
//! - **No conflicting `wp_viewport`:** Rune never attaches `wp_viewport` to the embedder's
//!   `wl_surface` so embedder-managed viewports never trigger protocol errors.
//! - **Hide rather than misclip:** Core `wl_subsurface` has no visual pixel clipping or cutout
//!   regions (`wl_region` only affects input, not pixels). Whenever a Wayland slot is unmounted,
//!   behind a modal, partially clipped by a scroll view/ancestor/window edge, or intersected by
//!   any non-modal occluder, Rune destroys its `wl_subsurface` (unmapping it immediately while
//!   keeping its `wl_surface` and [`NativeView::in_window`](super::NativeView::in_window) live)
//!   and sets an empty input region so no misclipped or clickable surface remains above Rune
//!   content.
//! - **Occupied bit and focus handoff boundaries:** Core Wayland provides no client API to query
//!   child subsurfaces or move `wl_keyboard` focus into a subsurface on Tab. Apps should declare
//!   content via [`NativeView::set_occupied`](super::NativeView::set_occupied) for
//!   [`NativeView::has_subviews`](super::NativeView::has_subviews). Wayland-backed hosts opt out
//!   of Rune's programmatic Tab-entry order in v1 (`Enter` focus commands are explicitly refused),
//!   while [`NativeView::tabbed_out`](super::NativeView::tabbed_out) remains wired for embedders
//!   that forward keyboard input themselves.

pub(crate) mod events;
pub(crate) mod plan;
#[cfg(test)]
mod plan_tests;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod backend;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod host;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wayland;
#[cfg(x11)]
mod x11;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use self::backend::Backend;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use self::host::NativeViews;