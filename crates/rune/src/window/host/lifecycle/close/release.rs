//! Release a closed window's surface and park or drop its GPU resources.

use super::Host;

impl Host {
    /// Gives up the window and surface, and releases or parks the GPU and renderer when closed
    /// (`release_gpu_when_closed`). Outside macOS/wasm, if a healthy shared `Gpu` is kept alive
    /// by sibling windows/overlays, clears surface-specific textures/buffers and parks
    /// `(gpu, renderer)` for instant reopen without recompiling pipelines.
    pub(in crate::window) fn release(&mut self) {
        self.release_inner(true);
    }

    /// Unconditionally drops the window, GPU, and any parked renderer (used when giving up a
    /// repeatedly lost surface).
    pub(in crate::window) fn release_dropping_gpu(&mut self) {
        self.release_inner(false);
    }

    fn release_inner(&mut self, allow_park: bool) {
        #[cfg(target_os = "macos")]
        self.revoke_metal_pose_lease();
        self.reset_minimized_gpu();
        self.idle_inhibit.release(); self.release_shortcuts_inhibit();
        self.reset_frame_hold();
        self.assert_no_live_frame_texture();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(None);
        }
        self.notify_window_released();
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Destroy);
        #[cfg(target_os = "windows")]
        if let Some(w) = self.win.as_mut() {
            let native = &mut w.native;
            native.native_views.clear_under_visuals(native.mode.handover());
            native.under_alpha.reset();
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if let Some(w) = self.win.as_mut() {
            let native = &mut w.native;
            native.materials.teardown(native.mode.handover_mut());
        }
        if let Some(t) = self.gpu_telemetry.as_deref_mut() {
            t.invalidate_gpu_meta();
        }
        self.reset_frame_presented();
        self.shutdown_retained_present();
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        {
            self.menus.detach_window();
            self.app.rt_mut().set_has_native_menubar(false);
        }
        self.native_handle.clear_minimized_state();
        self.win = None;
        self.app.rt_mut().set_render_tier(None);
        self.sync_gpu_adapter_info(None);
        #[cfg(target_os = "macos")]
        self.app.rt_mut().paint.set_native_materials(false);
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);
        self.clear_native_handle();
        // Release compositor holds before inspecting `self.gpu` so `Arc::strong_count(&gpu)`
        // reflects sibling live windows/overlays rather than this window's own compositor.
        self.app.release_compositor_gpu();
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        {
            self.parked_gpu = None;
            self.parked_gpu_policy_epoch = 0;
        }
        self.recover_wake.disconnect();
        match self.gpu.take() {
            Some((gpu, mut renderer)) => {
                #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
                let can_park = should_park_released_gpu(
                    allow_park,
                    true,
                    gpu.is_lost(),
                    self.gpu_loss_failed(),
                    std::sync::Arc::strong_count(&gpu),
                    self.gpu_pool_matches(&gpu),
                );
                self.terminal_loss.prepare_clean_gpu_drop(Some(&gpu));
                #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
                if can_park {
                    renderer.clear_for_park();
                    crate::window::host::gpu_loss::publish_gpu_snapshots(&renderer, self.app.rt(), &self.native_handle);
                    self.retire.retire_now(&gpu, crate::time::now());
                    self.parked_gpu_policy_epoch = crate::gpu::selector::policy_epoch();
                    self.parked_gpu = Some((gpu, renderer));
                } else {
                    let lost_epoch = gpu.is_lost().then(|| renderer.device_key().as_u64());
                    self.clear_gpu_residency(lost_epoch);
                    drop(renderer);
                    if std::sync::Arc::strong_count(&gpu) > 1 {
                        self.retire.retire_now(&gpu, crate::time::now());
                    } else {
                        self.retire.clear();
                    }
                }
                #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
                {
                    let _ = (allow_park, &mut renderer);
                    let lost_epoch = gpu.is_lost().then(|| renderer.device_key().as_u64());
                    self.clear_gpu_residency(lost_epoch);
                    drop(renderer);
                    if std::sync::Arc::strong_count(&gpu) > 1 {
                        self.retire.retire_now(&gpu, crate::time::now());
                    } else {
                        self.retire.clear();
                    }
                }
            }
            None => {
                self.clear_gpu_residency(None);
                self.terminal_loss.prepare_clean_gpu_drop(None);
                self.retire.clear();
            }
        }
        let rt = self.app.rt_mut();
        #[cfg(target_os = "windows")]
        rt.set_keyboard_inset(0.0);
        rt.set_window_backdrop(crate::WindowBackdrop::None);
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
        ))]
        {
            rt.set_window_backdrop_supported_mask(0);
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            rt.set_wayland_blur_materials(false);
            rt.set_backdrop_opaque_fallback(false);
        }
        rt.release_hidden();
    }

    /// Drops this host's GPU-owning state (`trace`, `idle_inhibit`, `win`, compositor GPU holds,
    /// subtree readback buffers, `initial_gpu`, `parked_gpu`, and `gpu`'s `Renderer`) in safe
    /// teardown order, detaches any terminal GPU-loss latch once, and invokes `on_shared` once per
    /// distinct healthy `Arc<Gpu>` still kept alive by another window or overlay.
    ///
    /// Idempotent: after `Windows::cleanup` drains a finished host into its loop-level
    /// `RetireSet`, the subsequent `Drop for Host` returns without double-polling or detaching a
    /// sibling's shared terminal latch.
    pub(in crate::window) fn release_gpu_for_drop(
        &mut self,
        on_shared: impl FnMut(std::sync::Arc<crate::render::Gpu>),
    ) {
        #[cfg(target_os = "macos")]
        self.revoke_metal_pose_lease_for_drop();
        if self.gpu_dropped {
            return;
        }
        self.recover_wake.disconnect();
        self.terminal_loss.disconnect_wake();
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        let has_parked = self.parked_gpu.is_some();
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let has_parked = false;
        if self.gpu.is_some() || has_parked {
            // Preserve `Host` field drop order (`trace` -> `idle_inhibit` -> `win` -> `gpu`) so
            // tracing and Wayland idle inhibition settle before the surface drops, and surface,
            // compositor holds, and staging readbacks release before `strong_count` or polling.
            self.clear_trace();
            self.idle_inhibit.release(); self.release_shortcuts_inhibit();
            if self.win.is_some() {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                self.flush_wayland_external_links(None);
                self.notify_window_released();
                #[cfg(target_os = "windows")]
                self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Destroy);
                #[cfg(target_os = "windows")]
                if let Some(w) = self.win.as_mut() {
                    let native = &mut w.native;
                    native.native_views.clear_under_visuals(native.mode.handover());
                    native.under_alpha.reset();
                }
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                if let Some(w) = self.win.as_mut() {
                    let native = &mut w.native;
                    native.materials.teardown(native.mode.handover_mut());
                }
                #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
                {
                    self.menus.detach_window();
                    self.app.rt_mut().set_has_native_menubar(false);
                }
                self.native_handle.clear_minimized_state();
                self.win = None;
                self.clear_native_handle();
                self.sync_gpu_adapter_info(None);
                #[cfg(target_os = "windows")]
                self.reset_windows_input_pane_inset();
            }
            self.app.release_compositor_gpu();
            self.subtree_readbacks = Default::default();
        }
        self.clear_gpu_residency(None);
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        let parked = &mut self.parked_gpu;
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let mut no_parked = None;
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let parked = &mut no_parked;
        crate::window::retire::drain_host_gpus_for_drop(
            &mut self.gpu_dropped,
            &mut self.initial_gpu,
            parked,
            &mut self.gpu,
            &mut self.retire,
            &self.terminal_loss,
            on_shared,
        );
    }
}

/// Pure policy deciding whether `Host::release` parks `(gpu, renderer)` for instant reopen
/// instead of dropping the compiled `Renderer`.
#[cfg_attr(any(target_os = "macos", target_arch = "wasm32"), allow(dead_code))]
pub(in crate::window) const fn should_park_released_gpu(
    allow_park: bool,
    platform_supports_park: bool,
    gpu_lost: bool,
    gpu_loss_failed: bool,
    strong_count: usize,
    pool_matches: bool,
) -> bool {
    allow_park
        && platform_supports_park
        && !gpu_lost
        && !gpu_loss_failed
        && strong_count > 1
        && pool_matches
}
