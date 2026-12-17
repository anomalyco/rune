//! System appearance updates and OS window backdrop synchronization for [`OverlayCore`].

use super::*;

impl OverlayCore {
    pub(in crate::overlay) fn accent_changed(
        &mut self,
        rt: &mut RuntimeCore,
        accent: crate::SystemAccent,
    ) {
        if accent == rt.system_accent() {
            return;
        }
        rt.set_system_accent(accent);
        self.dirty = true;
    }

    pub(in crate::overlay) fn scroll_bars_changed(
        &mut self,
        rt: &mut RuntimeCore,
        bars: crate::platform::scroll_bars::SystemScrollBars,
    ) {
        if bars == rt.system_scroll_bars_state() {
            return;
        }
        rt.set_system_scroll_bars_state(bars);
        self.dirty = true;
    }

    pub(in crate::overlay) fn theme_changed(&mut self, rt: &mut RuntimeCore, dark: bool) {
        self.dark = dark;
        rt.set_system_dark(dark);
        self.sync_window_backdrop(rt, true);
        self.dirty = true;
    }

    /// Applies any pending `Tx::set_window_backdrop` request queued on `rt` and synchronizes the
    /// native surface backdrop.
    pub(in crate::overlay) fn take_backdrop_request(&mut self, rt: &mut RuntimeCore) {
        if let Some(backdrop) = rt.host.window_backdrop_request.take() {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(rt, false);
        }
    }

    /// Synchronizes the overlay's OS system backdrop and updates `Cx::window_backdrop()`.
    /// When `WindowBackdrop::None` has never been activated on this `HWND`, makes zero DWM calls.
    pub(in crate::overlay) fn sync_window_backdrop(
        &mut self,
        rt: &mut RuntimeCore,
        force_reapply: bool,
    ) {
        #[cfg(target_os = "windows")]
        {
            if self.cpu.is_some() {
                if let Some(native) = self.native.as_ref() {
                    native.set_backdrop_active(false);
                }
                let inputs = cpu::cpu_backdrop_inputs(
                    self.window_backdrop,
                    crate::platform::win32::dark_mode::windows_build(),
                );
                let supported = crate::platform::win32::backdrop::windows_supported_mask(inputs);
                rt.set_window_backdrop(crate::WindowBackdrop::None);
                rt.set_window_backdrop_supported_mask(supported);
                if rt.stale() {
                    self.dirty = true;
                }
                return;
            }
            let Some(live) = self.surface.live() else {
                if let Some(native) = self.native.as_ref() {
                    native.set_backdrop_active(false);
                }
                rt.clear_window_backdrop();
                return;
            };
            let Some(window) = live.backing.window() else {
                if let Some(native) = self.native.as_ref() {
                    native.set_backdrop_active(false);
                }
                rt.clear_window_backdrop();
                return;
            };
            let Some(hwnd) = crate::platform::win32::hwnd(window) else {
                if let Some(native) = self.native.as_ref() {
                    native.set_backdrop_active(false);
                }
                rt.clear_window_backdrop();
                return;
            };
            let inputs = crate::platform::win32::backdrop::BackdropInputs {
                requested: self.window_backdrop,
                build: crate::platform::win32::dark_mode::windows_build(),
                transparent: true,
                swapchain: crate::render::Gpu::dx12_swapchain_kind(),
                alpha_mode: Some(live.config.alpha_mode),
                cpu_painter: false,
                device_type: self
                    .gpu
                    .as_ref()
                    .map(|gpu| gpu.adapter.get_info().device_type),
            };
            let supported = crate::platform::win32::backdrop::windows_supported_mask(inputs);
            let outcome = self.backdrop_tracker.sync(
                hwnd as isize,
                inputs,
                true,
                force_reapply,
                Some(self.dark),
                &mut crate::platform::win32::backdrop::RealBackdropSeam,
            );
            if let Some(native) = self.native.as_ref() {
                native.set_backdrop_active(outcome.active.is_active());
            }
            rt.set_window_backdrop(outcome.active);
            rt.set_window_backdrop_supported_mask(supported);
            if rt.stale() {
                self.dirty = true;
            }
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        {
            let requested = self.window_backdrop;
            let Some(live) = self.surface.live_mut() else {
                rt.clear_wayland_backdrop();
                return;
            };
            let is_wayland_live = match &live.backing {
                Backing::Layer(layer) => layer.is_live(),
                Backing::Window(window) => toplevel::is_toplevel(window),
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                Backing::Xwayland(_) => false,
            };
            if !is_wayland_live {
                if let Some(blur) = live.wayland_backdrop.as_mut() {
                    blur.mark_closed();
                }
                rt.clear_wayland_backdrop();
                return;
            }
            let alpha_mode = Some(live.config.alpha_mode);
            let translucent = live.config.alpha_mode != rune_gpu::CompositeAlphaMode::Opaque;
            // Bind the shared manager-only controller on translucent Wayland overlays before
            // Frame 1's view builds so `Cx::window_backdrop_supported(WindowBackdrop::Blur)`
            // and `El::system_material` blur mode are accurate on Frame 1. Never creates a
            // per-surface blur proxy until `WindowBackdrop::Blur` or an eligible material draw
            // is present.
            if live.wayland_backdrop.is_none() && translucent {
                live.wayland_backdrop = match &live.backing {
                    Backing::Layer(layer) => {
                        let (d, w) = layer.raw_handles();
                        crate::platform::wayland::backdrop::SurfaceBlur::from_raw_handles(d, w)
                    }
                    Backing::Window(window) => {
                        crate::platform::wayland::backdrop::SurfaceBlur::for_window(window)
                    }
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                    Backing::Xwayland(_) => None,
                };
            }
            if self.wayland_globals.is_none()
                && let Some(blur) = live.wayland_backdrop.as_ref()
            {
                self.wayland_globals = Some(blur.globals_handle());
            }
            let Some(blur) = live.wayland_backdrop.as_mut() else {
                rt.clear_wayland_backdrop();
                return;
            };
            let scale = if live.scale > 0.0 { live.scale } else { 1.0 };
            let region_spec = crate::platform::wayland::backdrop::region::RegionSpec::from_surface(
                (live.config.width, live.config.height),
                scale,
                0.0,
            );
            let outcome = blur.sync_backdrop(
                requested,
                true,
                alpha_mode,
                false,
                region_spec,
                rt.paint.wayland_material_blurs(),
                rt.paint.has_materials(),
                scale,
                true,
                force_reapply,
            );
            rt.set_window_backdrop(outcome.active);
            rt.set_window_backdrop_supported_mask(outcome.supported_mask);
            rt.set_wayland_blur_materials(outcome.material_blur_enabled);
            if rt.stale() || outcome.needs_commit {
                self.dirty = true;
            }
        }
        #[cfg(not(any(
            target_os = "windows",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )))]
        {
            let _ = force_reapply;
            rt.set_window_backdrop(crate::WindowBackdrop::None);
        }
    }

    /// Wayland: dispatches queued runtime capability events on the shared display controller and
    /// re-syncs this overlay if `Capability::Blur` changed.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    pub(in crate::overlay) fn poll_wayland_backdrop(&mut self, rt: &mut RuntimeCore) {
        let changed = self
            .surface
            .live_mut()
            .and_then(|l| l.wayland_backdrop.as_mut())
            .is_some_and(|b| b.poll_capability_change());
        if changed {
            self.sync_window_backdrop(rt, false);
        }
    }

    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    pub(in crate::overlay) fn has_live_wayland_backdrop_watch(&self) -> bool {
        self.surface
            .live()
            .and_then(|l| l.wayland_backdrop.as_ref())
            .is_some_and(|b| b.needs_wake_on_read())
    }

    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    pub(in crate::overlay) fn has_pending_wayland_backdrop_events(&self) -> bool {
        self.surface
            .live()
            .and_then(|l| l.wayland_backdrop.as_ref())
            .is_some_and(|b| b.has_pending_events())
    }
}
