//! Wayland `wp_color_management_v1` bridge between `rune-window`, Vulkan
//! `VK_COLOR_SPACE_PASS_THROUGH_EXT` swapchains, and per-window [`EdrHeadroom`].

use winit::platform::wayland_color::{WaylandColorLuminance, WaylandSurfaceTransfer};

use crate::EdrHeadroom;

/// Maps an extended-range sRGB [`rune_gpu::SurfaceColorSpace`] to its Wayland transfer function.
#[inline]
#[must_use]
pub(crate) const fn transfer_for_color_space(
    color_space: rune_gpu::SurfaceColorSpace,
) -> Option<WaylandSurfaceTransfer> {
    match color_space {
        rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear => {
            Some(WaylandSurfaceTransfer::ExtendedLinear)
        }
        rune_gpu::SurfaceColorSpace::ExtendedSrgb => Some(WaylandSurfaceTransfer::ExtendedSrgb),
        _ => None,
    }
}

/// Whether a `wide_color` surface should request `VK_COLOR_SPACE_PASS_THROUGH_EXT` so Rune tags
/// the `wl_surface` itself via `wp_color_management_v1` instead of leaving tagging to the driver.
#[inline]
#[must_use]
pub(crate) fn should_use_pass_through(
    caps: &rune_gpu::SurfaceCapabilities,
    config: &rune_gpu::SurfaceConfiguration,
    compositor_supports_transfer: bool,
) -> bool {
    compositor_supports_transfer
        && super::is_wide_color_config(config)
        && caps.color_spaces(config.format).contains(rune_gpu::SurfaceColorSpaces::PASS_THROUGH)
}

/// Converts a verified `wp_color_management_v1` luminance snapshot into sanitized [`EdrHeadroom`]
/// (`peak_nits / reference_white_nits`, clamped to `>= 1.0`).
#[inline]
#[must_use]
pub(crate) fn headroom_from_luminance(lum: WaylandColorLuminance) -> Option<EdrHeadroom> {
    if lum.reference_white_nits == 0 || lum.peak_nits == 0 {
        return None;
    }
    let ratio = lum.peak_nits as f32 / lum.reference_white_nits as f32;
    let factor = rune_el::runtime::cx::edr_headroom::sanitize_factor(ratio);
    Some(EdrHeadroom::new(factor, factor, None))
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn prepare_with_caps(
    window: &winit::window::Window,
    surface: &rune_gpu::Surface<'_>,
    caps: &rune_gpu::SurfaceCapabilities,
    config: &rune_gpu::SurfaceConfiguration,
) -> Option<WaylandSurfaceTransfer> {
    use winit::platform::wayland_color::{
        set_surface_color_transfer, supports_surface_color_transfer,
    };
    let want = transfer_for_color_space(config.color_space).filter(|&tf| {
        should_use_pass_through(caps, config, supports_surface_color_transfer(window, tf))
    });
    if let Some(tf) = want
        && rune_gpu::set_surface_pass_through_color_space(surface, true)
    {
        return Some(tf);
    }
    // Release Rune's `wp_color_management_surface_v1` *before* configuring a driver-tagged
    // swapchain so the Vulkan WSI driver never hits `wp_color_manager_v1.error.surface_exists`.
    let _ = set_surface_color_transfer(window, None);
    let _ = rune_gpu::set_surface_pass_through_color_space(surface, false);
    None
}

/// Prepares `surface` and `window` right before `Surface::configure`.
///
/// Returns `Some(transfer)` when `surface` was opted into `VK_COLOR_SPACE_PASS_THROUGH_EXT`; pass
/// that value to [`finish_surface_color`] once configuration succeeds.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn prepare_surface_color(
    window: &winit::window::Window,
    surface: &rune_gpu::Surface<'_>,
    adapter: &rune_gpu::Adapter,
    config: &rune_gpu::SurfaceConfiguration,
) -> Option<WaylandSurfaceTransfer> {
    if !super::is_wide_color_config(config) {
        let _ = winit::platform::wayland_color::set_surface_color_transfer(window, None);
        let _ = rune_gpu::set_surface_pass_through_color_space(surface, false);
        return None;
    }
    let caps = surface.get_capabilities(adapter);
    prepare_with_caps(window, surface, &caps, config)
}

/// Claims Rune's `wp_color_management_surface_v1` after a `VK_COLOR_SPACE_PASS_THROUGH_EXT`
/// `Surface::configure` succeeds.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn finish_surface_color(
    window: &winit::window::Window,
    transfer: Option<WaylandSurfaceTransfer>,
) {
    if let Some(tf) = transfer {
        let _ = winit::platform::wayland_color::set_surface_color_transfer(window, Some(tf));
    }
}

/// Wraps [`super::reblend_core`] so live `wide_color` blend switches coordinate
/// `wp_color_management_surface_v1` ownership with the Vulkan WSI driver.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn reblend_window_surface(
    window: &winit::window::Window,
    surface: &rune_gpu::Surface,
    gpu: &crate::render::Gpu,
    config: &mut rune_gpu::SurfaceConfiguration,
    renderer: &mut crate::render::Renderer,
    alpha: &mut Option<crate::render::surface_alpha::AlphaSurface>,
    rt: &mut crate::runtime::RuntimeCore,
    wide_color_depth: &mut super::WideColorDepth,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> bool {
    if !super::is_wide_color_config(config) {
        return super::reblend_core(
            surface, gpu, config, renderer, alpha, rt, wide_color_depth, meter,
        );
    }
    let caps = surface.get_capabilities(&gpu.adapter);
    let (next_space, _) =
        super::wide_color::resolve_wide_color_reblend(&caps, config.color_space, rt.srgb_blend());
    let prev_cfg = config.clone();
    let mut next_cfg = config.clone();
    next_cfg.color_space = next_space;
    let want = prepare_with_caps(window, surface, &caps, &next_cfg);
    let ok =
        super::reblend_core(surface, gpu, config, renderer, alpha, rt, wide_color_depth, meter);
    if ok {
        finish_surface_color(window, want);
    } else {
        let prev_want = prepare_with_caps(window, surface, &caps, &prev_cfg);
        finish_surface_color(window, prev_want);
    }
    ok
}

/// Reads verified [`EdrHeadroom`] for `window` from Wayland `wp_color_management_v1`, or `None`
/// off Wayland or when the compositor has not reported luminance metadata.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[must_use]
pub(crate) fn window_edr_headroom(window: &winit::window::Window) -> Option<EdrHeadroom> {
    winit::platform::wayland_color::window_color_luminance(window).and_then(headroom_from_luminance)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
impl crate::window::host::Host {
    /// Wayland: forwards `wp_color_management_v1` luminance updates into `EdrWatch` and schedules
    /// a frame commit when a newly ready `wp_image_description_v1` was attached to the surface.
    pub(crate) fn poll_wayland_color(&mut self) {
        if !self.wayland {
            return;
        }
        let (gen_changed, pending_commit) = {
            let Some(w) = self.win.as_mut() else {
                return;
            };
            let cur = winit::platform::wayland_color::window_color_generation(&w.window);
            let changed = cur != w.native.wayland_color_gen;
            if changed {
                w.native.wayland_color_gen = cur;
            }
            let pending =
                winit::platform::wayland_color::take_surface_color_pending_commit(&w.window);
            if pending {
                w.damage.reset();
                w.request_redraw();
            }
            (changed, pending)
        };
        if gen_changed {
            self.note_edr_screen_change();
        }
        if pending_commit {
            self.app.rt_mut().invalidate();
        }
    }
}

#[cfg(test)]
#[path = "wayland_color_tests.rs"]
mod tests;
