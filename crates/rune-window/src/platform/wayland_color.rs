//! Wayland `wp_color_management_v1` luminance queries and surface image-description ownership.
//!
//! Compiled unconditionally with safe no-op fallbacks off Wayland and on minimal `wayland-core`
//! builds that omit `wayland-full`.

#![forbid(unsafe_code)]

use crate::window::Window;

macro_rules! if_wayland_color {
    ($window:expr, |$w:ident| $then:expr, else $fallback:expr) => {{
        #[cfg(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox"
            )),
            feature = "wayland-full"
        ))]
        {
            match $window.inner.as_wayland() {
                Some($w) => $then,
                None => $fallback,
            }
        }
        #[cfg(not(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox"
            )),
            feature = "wayland-full"
        )))]
        {
            let _ = $window;
            $fallback
        }
    }};
}

/// Extended-range sRGB transfer function tagged on a Wayland surface via `wp_color_management_v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WaylandSurfaceTransfer {
    /// `wp_color_manager_v1.transfer_function.ext_linear` (linear extended sRGB, `1.0` = SDR white).
    ExtendedLinear,
    /// `wp_color_manager_v1.transfer_function.ext_srgb` (piece-wise extended sRGB, `1.0` = SDR white).
    ExtendedSrgb,
}

/// Display luminance snapshot reported by `wp_color_management_surface_feedback_v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaylandColorLuminance {
    /// Minimum luminance in `cd/m² * 10_000`.
    pub min_lum_x10000: u32,
    /// Peak (target) luminance in `cd/m²`.
    pub peak_nits: u32,
    /// SDR reference white luminance in `cd/m²`.
    pub reference_white_nits: u32,
}

/// Returns `window`'s latest verified preferred luminance from `wp_color_management_v1`, or `None`
/// off Wayland, when the compositor lacks the global, or before the first reply arrives.
#[must_use]
pub fn window_color_luminance(window: &Window) -> Option<WaylandColorLuminance> {
    if_wayland_color!(window, |w| w.wayland_color_luminance(), else None)
}

/// Returns `true` when the compositor supports creating a parametric sRGB image description with
/// explicit luminances, `transfer`, and at least one rendering intent.
#[must_use]
pub fn supports_surface_color_transfer(window: &Window, transfer: WaylandSurfaceTransfer) -> bool {
    if_wayland_color!(window, |w| w.wayland_supports_color_transfer(transfer), else {
        let _ = transfer;
        false
    })
}

/// Claims (`Some(transfer)`) or releases (`None`) Rune's `wp_color_management_surface_v1` for
/// `window`.
///
/// Wayland allows only one `wp_color_management_surface_v1` per `wl_surface`. Call with `None`
/// **before** configuring a driver-tagged swapchain, and with `Some(transfer)` **after**
/// configuring a `VK_COLOR_SPACE_PASS_THROUGH_EXT` swapchain.
pub fn set_surface_color_transfer(
    window: &Window,
    transfer: Option<WaylandSurfaceTransfer>,
) -> bool {
    if_wayland_color!(window, |w| w.wayland_set_color_transfer(transfer), else {
        let _ = transfer;
        false
    })
}

/// Returns a monotonically increasing generation counter bumped whenever `window`'s preferred
/// luminance changes or a newly ready image description is attached to its surface.
#[must_use]
pub fn window_color_generation(window: &Window) -> u64 {
    if_wayland_color!(window, |w| w.wayland_color_generation(), else 0)
}

/// Takes whether a newly ready `wp_image_description_v1` was attached via `set_image_description`
/// and still awaits a `wl_surface.commit` from a presented frame.
#[must_use]
pub fn take_surface_color_pending_commit(window: &Window) -> bool {
    if_wayland_color!(window, |w| w.wayland_take_color_pending_commit(), else false)
}
